//! Where the log lines of `tracing` go: to stderr, at once.
//!
//! A thread that works on one of many files holds its lines back instead
//! ([`held_back`]), so that they can be written in the order of the files
//! ([`write_out`]), whichever thread is done first.

use std::cell::RefCell;
use std::io::{self, Write};

thread_local! {
    /// The lines this thread holds back, when it does.
    static HELD: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

/// The writer of the log.
#[derive(Debug, Clone, Copy, Default)]
pub struct LogWriter;

impl Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.write_all(bytes)?;
        Ok(bytes.len())
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        HELD.with_borrow_mut(|held| match held {
            Some(held) => {
                held.extend_from_slice(bytes);
                Ok(())
            }
            None => io::stderr().write_all(bytes),
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stderr().flush()
    }
}

/// Run `work`, and return with its result what this thread logged meanwhile.
pub(crate) fn held_back<T>(work: impl FnOnce() -> T) -> (T, Vec<u8>) {
    HELD.set(Some(Vec::new()));
    let result = work();
    (result, HELD.take().unwrap_or_default())
}

/// Write what was [`held_back`].
pub(crate) fn write_out(held: &[u8]) {
    if !held.is_empty() {
        // As with any log line: there is nowhere left to say that it failed.
        let _ = LogWriter.write_all(held);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn a_thread_holds_back_its_own_lines_alone() {
        let (other, held) = held_back(|| {
            LogWriter.write_all(b"one\n").expect("write");
            let other = std::thread::scope(|scope| {
                let other = scope.spawn(|| held_back(|| LogWriter.write(b"two\n")).1);
                other.join().expect("the thread")
            });
            write_out(&other);
            other
        });
        assert_eq!(other, b"two\n");
        assert_eq!(held, b"one\ntwo\n");
    }
}
