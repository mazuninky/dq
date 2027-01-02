//! A run over a repository prints the same on any number of threads, also when
//! it ends before the last file.

use pretty_assertions::assert_eq;

use crate::parallel_corpus::{PARALLEL, RULES, UNREADABLE, files};
use crate::repo::{Repo, Run};

/// `stderr` without the time each log line starts with.
fn without_times(stderr: &str) -> String {
    let is_time = |word: &str| word.starts_with("20") && word.ends_with('Z');
    stderr
        .split_inclusive('\n')
        .map(|line| match line.split_once(' ') {
            Some((word, rest)) if is_time(word) => rest.trim_start_matches(' '),
            _ => line,
        })
        .collect()
}

/// The rules committed, and the files of the corpus staged, with a link or two.
fn corpus() -> Repo {
    let repo = Repo::empty();
    for (name, rule) in RULES {
        repo.write(format!(".dq/rules/{name}"), rule);
    }
    repo.write(".dq/config.yaml", "rules: [.dq/rules]\n");
    repo.commit("rules");
    for (path, text) in files() {
        repo.write(path, &text);
    }
    #[cfg(unix)]
    for (link, target) in [("f/050-link", "TODO9"), ("f/250-link", "001.yaml")] {
        std::os::unix::fs::symlink(target, repo.path(link)).expect("link");
    }
    repo.add();
    repo
}

/// Run `FLAGS lint ARGS` with `--parallel 1`, assert that every other number of
/// threads gives the same, and return that run.
#[track_caller]
fn same_on_any_threads(repo: &Repo, flags: &[&str], args: &[&str]) -> Run {
    let run = |parallel: Option<&str>| {
        let parallel = parallel.map(|n| ["--parallel", n]);
        let parallel = parallel.as_ref().map_or(&[][..], |p| &p[..]);
        let mut run = repo.dq(&[parallel, flags, &["lint"], args].concat());
        run.stderr = without_times(&run.stderr);
        run
    };
    let one = run(Some("1"));
    for parallel in PARALLEL {
        let other = run(parallel);
        let at = format!("{flags:?} {args:?} --parallel {parallel:?}");
        assert_eq!(other.code, one.code, "{at}\n{}", other.stderr);
        assert_eq!(other.stdout, one.stdout, "{at}");
        assert_eq!(other.stderr, one.stderr, "{at}");
    }
    one
}

#[test]
fn over_a_repository_the_output_is_the_same_on_any_number_of_threads() {
    let repo = corpus();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(repo.path(UNREADABLE), mode).expect("chmod");
    }
    let rows: [(&[&str], &[&str]); 5] = [
        (&["-F", "json"], &[]),
        (&["-v"], &["--require-used"]),
        (&["-F", "sarif"], &["--staged"]),
        (&["-F", "json"], &["--changed", "HEAD"]),
        (&["-F", "tap"], &["f"]),
    ];
    for (flags, args) in rows {
        let run = same_on_any_threads(&repo, flags, args);
        let all = format!("{}{}", run.stdout, run.stderr);
        assert!(
            all.contains("t.bad") && all.contains("f/299.yaml"),
            "{args:?}: nothing to compare: {all:.2000}"
        );
    }
}

/// Take the content of `file` out of the index of `repo`.
fn lose(repo: &Repo, file: &str) {
    let id = repo.git_fed(&["rev-parse", &format!(":{file}")], "");
    let (directory, name) = id.split_at(2);
    repo.remove(&format!(".git/objects/{directory}/{name}"));
}

#[test]
fn a_run_that_stops_in_the_middle_shows_nothing_of_the_later_files() {
    let repo = corpus();
    // Each lost file has a content of its own, so its object is its own.
    for (file, text) in [("f/150.yaml", "lost: 1\n"), ("f/170.yaml", "lost: 2\n")] {
        repo.write(file, text);
    }
    repo.add();
    lose(&repo, "f/150.yaml");
    lose(&repo, "f/170.yaml");
    for flags in [&[][..], &["-v"], &["-F", "json"]] {
        for args in [&["--staged"][..], &["--staged", "--allow-rule-errors"]] {
            let run = same_on_any_threads(&repo, flags, args);
            assert_eq!(run.code, 6, "{}", run.stderr);
            assert_eq!(run.stdout, "", "{flags:?} {args:?}");
            // Files before the one that ends the run are named, those after
            // it are not.
            assert!(run.stderr.contains("f/004.yaml"), "{}", run.stderr);
            assert!(run.stderr.contains("f/150.yaml"), "{}", run.stderr);
            for i in 151..300 {
                let later = format!("f/{i:03}.yaml");
                assert!(!run.stderr.contains(&later), "{later}: {}", run.stderr);
            }
        }
    }
}
