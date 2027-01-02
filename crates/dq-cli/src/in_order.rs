//! Work on many things at once, with the results, and the log, in the order of
//! the things.
//!
//! The calling thread hands out the work and takes the results; each worker has
//! a channel of its own, so no two of them ever wait for each other. Things are
//! handed out in groups, as waking a thread costs more than a small file.
//!
//! What is in memory does not grow with the number of things: the results that
//! wait for an earlier one are limited in number ([`GROUPS_AHEAD`]), and what is
//! being worked on in size ([`MOST_IN_WORK`]).

use std::collections::VecDeque;
use std::iter::Peekable;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::mpsc;

use crate::log;

/// A group is closed at so many things,
const MOST_IN_GROUP: usize = 16;
/// or at this weight.
const GROUP_WEIGHT: u64 = 128 * 1024;
/// The weight of the groups being worked on together, unless one alone is
/// heavier. A parsed document takes many times the bytes of its text.
const MOST_IN_WORK: u64 = 16 * 1024 * 1024;
/// For each thread, the groups handed out of which the result is not taken.
const GROUPS_AHEAD: usize = 4;
/// What the main thread usually has; the default of other threads is less, and
/// a deeply nested document would not fit there.
const STACK_SIZE: usize = 8 * 1024 * 1024;

/// How many threads `--parallel` asks for: all there are for 0 and without it.
pub(crate) fn threads(parallel: Option<usize>) -> usize {
    match parallel {
        None | Some(0) => std::thread::available_parallelism().map_or(1, usize::from),
        Some(number) => number,
    }
}

/// Do `work` on each of `things`, which come with their weights in bytes, on no
/// more than `most_threads` threads, and give each result to `take`, in the
/// order of the things. An error of `take` ends it: nothing more is taken, and
/// what was logged on later things is dropped.
///
/// With one thread, or things for one group only, everything runs on the
/// calling one. With more, `things` is asked for the next one while `work` runs
/// on earlier ones: it must not log.
///
/// # Errors
///
/// The one of `take`.
pub(crate) fn in_order<T: Send, R: Send, E>(
    most_threads: usize,
    things: impl Iterator<Item = (u64, T)>,
    work: impl Fn(T) -> R + Sync,
    mut take: impl FnMut(R) -> Result<(), E>,
) -> Result<(), E> {
    if most_threads <= 1 {
        for (_, thing) in things {
            take(work(thing))?;
        }
        return Ok(());
    }
    let mut groups = Groups(things.peekable());
    let first = groups.next();
    match groups.next() {
        Some(second) => {
            let groups = first.into_iter().chain([second]).chain(groups).peekable();
            on_threads(most_threads, groups, &work, take)
        }
        None => {
            for thing in first.into_iter().flat_map(|group| group.things) {
                take(work(thing))?;
            }
            Ok(())
        }
    }
}

/// Some things that are handed out together.
struct Group<T> {
    weight: u64,
    things: Vec<T>,
}

/// The things an iterator gives, in [`Group`]s.
struct Groups<I: Iterator>(Peekable<I>);

impl<T, I: Iterator<Item = (u64, T)>> Iterator for Groups<I> {
    type Item = Group<T>;

    fn next(&mut self) -> Option<Group<T>> {
        let (mut weight, first) = self.0.next()?;
        let mut things = vec![first];
        while things.len() < MOST_IN_GROUP
            && let Some((more, thing)) = self
                .0
                .next_if(|(more, _)| weight.saturating_add(*more) <= GROUP_WEIGHT)
        {
            weight += more;
            things.push(thing);
        }
        Some(Group { weight, things })
    }
}

/// What became of one thing: the result with what was logged, or the panic.
type Outcome<R> = std::thread::Result<(R, Vec<u8>)>;

/// A group a worker is done with.
struct Done<R> {
    worker: usize,
    /// The place of the group among all.
    number: usize,
    weight: u64,
    outcomes: Vec<Outcome<R>>,
}

fn on_threads<T: Send, R: Send, E>(
    most_threads: usize,
    mut groups: Peekable<impl Iterator<Item = Group<T>>>,
    work: &(impl Fn(T) -> R + Sync),
    mut take: impl FnMut(R) -> Result<(), E>,
) -> Result<(), E> {
    std::thread::scope(|scope| {
        let (done, results) = mpsc::channel::<Done<R>>();
        // The channel of each worker. Dropping them ends the workers.
        let mut workers: Vec<mpsc::Sender<(usize, Group<T>)>> = Vec::new();
        let mut idle: Vec<usize> = Vec::new();
        let mut most_threads = most_threads;
        // The groups handed out and not taken, the next to take first.
        let mut ahead: VecDeque<Option<Vec<Outcome<R>>>> = VecDeque::new();
        let mut taken = 0;
        let mut in_work = 0;
        loop {
            while ahead.len() < most_threads * GROUPS_AHEAD {
                if idle.is_empty() && workers.len() < most_threads {
                    if groups.peek().is_none() {
                        break;
                    }
                    let (sender, mine) = mpsc::channel();
                    let worker = workers.len();
                    let done = done.clone();
                    let started = std::thread::Builder::new()
                        .name(format!("worker-{worker}"))
                        .stack_size(STACK_SIZE)
                        .spawn_scoped(scope, move || serve(worker, &mine, &done, work));
                    if started.is_ok() {
                        workers.push(sender);
                        idle.push(worker);
                    } else {
                        // The system has no more of them: go on with those there are.
                        most_threads = workers.len();
                    }
                }
                let Some(&worker) = idle.last() else { break };
                let fits = |weight| in_work == 0 || in_work + weight <= MOST_IN_WORK;
                let Some(group) = groups.next_if(|group| fits(group.weight)) else {
                    break;
                };
                idle.pop();
                in_work += group.weight;
                // A worker ends only after its channel does.
                let _ = workers[worker].send((taken + ahead.len(), group));
                ahead.push_back(None);
            }
            if workers.is_empty() {
                for thing in groups.by_ref().flat_map(|group| group.things) {
                    take(work(thing))?;
                }
            }
            if ahead.is_empty() {
                return Ok(());
            }
            // Never an error: `done` is here.
            let Ok(group) = results.recv() else {
                return Ok(());
            };
            in_work -= group.weight;
            idle.push(group.worker);
            ahead[group.number - taken] = Some(group.outcomes);
            while let Some(outcomes) = ahead.front_mut().and_then(Option::take) {
                ahead.pop_front();
                taken += 1;
                for outcome in outcomes {
                    let (result, held) = outcome.unwrap_or_else(|panic| resume_unwind(panic));
                    log::write_out(&held);
                    take(result)?;
                }
            }
        }
    })
}

/// Work on what comes through `mine`, until it is closed.
fn serve<T, R>(
    worker: usize,
    mine: &mpsc::Receiver<(usize, Group<T>)>,
    done: &mpsc::Sender<Done<R>>,
    work: impl Fn(T) -> R,
) {
    for (number, Group { weight, things }) in mine {
        // A panic goes to the calling thread, which would wait for ever.
        let outcomes = things
            .into_iter()
            .map(|thing| catch_unwind(AssertUnwindSafe(|| log::held_back(|| work(thing)))))
            .collect();
        let group = Done {
            worker,
            number,
            weight,
            outcomes,
        };
        if done.send(group).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::collections::HashSet;
    use std::convert::Infallible;
    use std::io::Write as _;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::thread::ThreadId;
    use std::time::Duration;

    /// The results of `work` on `things`, in the order they are taken.
    fn run<R: Send>(
        threads: usize,
        things: impl Iterator<Item = (u64, usize)>,
        work: impl Fn(usize) -> R + Sync,
    ) -> Vec<R> {
        let mut results = Vec::new();
        let Ok(()) = in_order(threads, things, work, |result| {
            results.push(result);
            Ok::<_, Infallible>(())
        });
        results
    }

    /// Things so heavy that each is a group.
    fn heavy(count: usize) -> impl Iterator<Item = (u64, usize)> {
        (0..count).map(|thing| (GROUP_WEIGHT, thing))
    }

    #[test]
    fn results_come_in_the_order_of_the_things() {
        for threads in [1, 2, 3, 8, 200] {
            for (weight, count) in [(0, 1000), (GROUP_WEIGHT / 3, 200), (MOST_IN_WORK * 2, 20)] {
                let found = run(threads, (0..count).map(|thing| (weight, thing)), |thing| {
                    // The earlier, the later it is done.
                    let pause = count.saturating_sub(thing) % 7;
                    std::thread::sleep(Duration::from_micros(50 * pause as u64));
                    thing
                });
                assert_eq!(found, (0..count).collect::<Vec<_>>(), "{threads} {weight}");
            }
        }
        assert!(run(8, heavy(0), |thing| thing).is_empty());
    }

    #[test]
    fn several_threads_work_at_the_same_time() {
        // Nobody gets past the barrier before all three are there.
        let all_there = Barrier::new(3);
        let used = run(3, heavy(3), |_| {
            all_there.wait();
            std::thread::current().id()
        });
        let used: HashSet<ThreadId> = used.into_iter().collect();
        assert_eq!(used.len(), 3);
        assert!(!used.contains(&std::thread::current().id()));
    }

    #[test]
    fn one_thread_and_little_work_stay_on_the_calling_one() {
        let here = std::thread::current().id();
        let of = |threads, things: Vec<(u64, usize)>| {
            run(threads, things.into_iter(), |_| std::thread::current().id())
        };
        assert_eq!(of(1, heavy(3).collect()), [here; 3]);
        assert_eq!(of(8, vec![(10, 0); MOST_IN_GROUP]), [here; MOST_IN_GROUP]);
        assert_eq!(of(8, vec![(u64::MAX, 0)]), [here]);
    }

    #[test]
    fn what_is_in_work_is_limited_in_weight_and_results_in_number() {
        let (weight, in_work, most) = (MOST_IN_WORK / 3, AtomicU64::new(0), AtomicU64::new(0));
        run(16, (0..50).map(|thing| (weight, thing)), |_| {
            let now = in_work.fetch_add(weight, Ordering::SeqCst) + weight;
            most.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(1));
            in_work.fetch_sub(weight, Ordering::SeqCst);
        });
        assert!(most.load(Ordering::SeqCst) <= MOST_IN_WORK);

        // While the first is not done, no more are handed out than may wait.
        let asked = AtomicUsize::new(0);
        let limit = 2 * GROUPS_AHEAD;
        let things = heavy(100).inspect(|_| {
            asked.fetch_add(1, Ordering::SeqCst);
        });
        run(2, things, |thing| {
            if thing == 0 {
                std::thread::sleep(Duration::from_millis(50));
                // One more is looked at ahead by each of the two iterators.
                assert!(asked.load(Ordering::SeqCst) <= limit + 2);
            }
        });
    }

    #[test]
    fn an_error_ends_it_and_the_log_of_later_things_is_dropped() {
        for threads in [1, 4] {
            let mut taken = Vec::new();
            let (ended, held) = log::held_back(|| {
                in_order(
                    threads,
                    (0..200).map(|thing| (GROUP_WEIGHT / 4, thing)),
                    |thing| {
                        writeln!(log::LogWriter, "{thing}").expect("write");
                        thing
                    },
                    |thing| {
                        taken.push(thing);
                        if thing == 9 { Err("stop") } else { Ok(()) }
                    },
                )
            });
            assert_eq!(ended, Err("stop"));
            assert_eq!(taken, (0..10).collect::<Vec<_>>());
            let log: String = (0..10).map(|thing| format!("{thing}\n")).collect();
            assert_eq!(String::from_utf8(held).expect("utf-8"), log, "{threads}");
        }
    }

    #[test]
    fn a_panic_reaches_the_calling_thread() {
        let run = || run(4, heavy(20), |thing| assert_ne!(thing, 5, "the fifth"));
        let panic = catch_unwind(AssertUnwindSafe(run)).expect_err("a panic");
        let said = panic.downcast_ref::<String>().expect("its message");
        assert!(said.contains("the fifth"), "{said}");
    }

    #[test]
    fn all_threads_is_the_default() {
        assert_eq!(threads(Some(3)), 3);
        assert_eq!(threads(None), threads(Some(0)));
        assert!(threads(None) >= 1);
    }
}
