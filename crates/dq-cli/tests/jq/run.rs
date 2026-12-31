//! Running `dq jq`, many times at once, and what a run left.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use assert_cmd::Command;
use serde::Deserialize;

/// How long one run may take before it is killed. A run takes milliseconds;
/// one that never ends must not hang the suite.
const DEADLINE: Duration = Duration::from_secs(30);

/// Bytes, in a recording: text, or a list of numbers when they are not UTF-8.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "TextOrBytes")]
pub struct Bytes(pub Vec<u8>);

#[derive(Deserialize)]
#[serde(untagged)]
enum TextOrBytes {
    Text(String),
    Bytes(Vec<u8>),
}

impl From<TextOrBytes> for Bytes {
    fn from(value: TextOrBytes) -> Self {
        match value {
            TextOrBytes::Text(text) => Self(text.into_bytes()),
            TextOrBytes::Bytes(bytes) => Self(bytes),
        }
    }
}

impl From<&str> for Bytes {
    fn from(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }
}

/// How much of an output a failure shows: a wrong answer may be gigabytes.
const SHOWN: usize = 4000;

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = &self.0[..self.0.len().min(SHOWN)];
        match std::str::from_utf8(shown) {
            Ok(text) => write!(f, "{text:?}")?,
            Err(_) => write!(f, "b\"{}\"", shown.escape_ascii())?,
        }
        if shown.len() < self.0.len() {
            write!(f, "... {} bytes", self.0.len())?;
        }
        Ok(())
    }
}

/// What one run left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The exit code; -1 when a signal ended it.
    pub code: i32,
    pub stdout: Bytes,
    pub stderr: Bytes,
}

impl Outcome {
    pub fn new(code: i32, stdout: &str, stderr: &str) -> Self {
        Self {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }
}

/// Runs `command` in `dir` with nothing in the environment but what the
/// recordings had and `env`. `dir` is spelled `ROOT` in what it prints.
pub fn run(
    mut command: Command,
    dir: &Path,
    env: &BTreeMap<String, String>,
    stdin: &[u8],
) -> Outcome {
    command.env_clear();
    if let Ok(path) = std::env::var("PATH") {
        command.env("PATH", path);
    }
    let out = command
        .env("HOME", dir)
        .envs([("LC_ALL", "C"), ("PAGER", "less"), ("TZ", "UTC")])
        .envs(env)
        .current_dir(dir)
        .timeout(DEADLINE)
        .write_stdin(stdin)
        .output()
        .expect("run");
    // The canonical spelling first: the other may be its suffix.
    let real = std::fs::canonicalize(dir).expect("canonicalize");
    let without_dir = |bytes: Vec<u8>| match String::from_utf8(bytes) {
        Ok(mut text) => {
            for root in [real.as_path(), dir] {
                text = text.replace(root.to_str().expect("UTF-8 path"), "ROOT");
            }
            Bytes(text.into_bytes())
        }
        Err(err) => Bytes(err.into_bytes()),
    };
    Outcome {
        code: out.status.code().unwrap_or(-1),
        stdout: without_dir(out.stdout),
        stderr: without_dir(out.stderr),
    }
}

/// The binary, with no home directory: [`run`] gives it one.
pub fn dq() -> Command {
    let mut command = Command::cargo_bin("dq").expect("dq binary built");
    command.env("HOME", "/no/such/home");
    command
}

/// `dq jq ARGS`.
pub fn dq_jq<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Command {
    let mut command = dq();
    command.arg("jq").args(args);
    command
}

/// `each` of `items`, on all cores; what it returned, in the order of
/// `items`.
pub fn in_parallel<T: Sync, R: Send>(items: &[T], each: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let threads = thread::available_parallelism().map_or(4, usize::from);
    let mut done: Vec<(usize, R)> = thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let at = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(at) else {
                            return done;
                        };
                        done.push((at, each(item)));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("a worker"))
            .collect()
    });
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, result)| result).collect()
}
