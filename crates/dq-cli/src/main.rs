//! `dq` binary entry point.
//!
//! Exactly seven things happen here: SIGPIPE restoration on Unix, the turn to
//! `dq::jq` when dq is called in the place of jq (`dq jq`, a link named `jq`,
//! or `dq EXPR`) — which ends there —, clap parse, tracing init, dependency
//! wiring (color resolution + locked stdio), dispatch to `dq::run` with
//! exit-code mapping, and — once the output is out and the exit code is
//! settled — the update of an installed skill (`dq::skill::FirstRun`). All
//! command logic lives in `dq::commands::*` and `dq::jq`.
//!
//! A process that ends before that — clap's own exit (`--help`, `--version`,
//! a usage error it raises while parsing), a death by SIGPIPE, a panic —
//! does without: the next run does it.

use std::ffi::OsString;
use std::io::Write;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use dq::Cli;

#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(unix)]
fn restore_sigpipe() {
    // Without this, piping output into `head` (or any consumer that closes
    // stdin early) panics with "failed printing to stdout: Broken pipe".
    // SAFETY: `signal(2)` is async-signal-safe; we install the default
    // handler before any output happens.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn restore_sigpipe() {}

/// Install the `tracing` subscriber. Logs go to stderr — stdout carries the
/// command's output — with ANSI escapes only when `ansi` is set (see
/// `dq::output::resolve_log_color`).
fn init_tracing(verbose: u8, quiet: bool, ansi: bool) {
    let default_directive = if quiet {
        "error"
    } else {
        match verbose {
            0 => "warn",
            1 => "info",
            2 => "debug",
            _ => "trace",
        }
    };
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_directive));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(dq::log::LogWriter::default)
        .with_ansi(ansi)
        .with_target(false)
        .fmt_fields(dq::output::log_fields())
        .try_init();
}

/// Runs as jq, with `words` for its command line.
fn run_jq(words: impl Iterator<Item = OsString>, is_short_call: bool) -> i32 {
    use std::io::IsTerminal;

    let (mut stdin, mut stdout, mut stderr) =
        (std::io::stdin(), std::io::stdout(), std::io::stderr());
    let program = std::env::args_os().next().unwrap_or_default();
    let origin = std::path::Path::new(&program).parent();
    let around = dq::jq::Surroundings {
        stdin_is_terminal: stdin.is_terminal(),
        stdout_is_terminal: stdout.is_terminal(),
        stdin: &mut stdin,
        stdout: &mut stdout,
        stderr: &mut stderr,
        variable: &|name| std::env::var_os(name),
        origin: match origin {
            Some(dir) if !dir.as_os_str().is_empty() => dir.to_owned(),
            _ => ".".into(),
        },
        is_short_call,
    };
    dq::jq::run(words, around)
}

fn main() {
    restore_sigpipe();
    let line: Vec<OsString> = std::env::args_os().collect();
    if let Some(words) = dq::jq::words(line.iter().cloned()) {
        std::process::exit(run_jq(words, false));
    }
    let words = line.get(1..).unwrap_or_default();
    if dq::jq::is_short_call(words) {
        std::process::exit(run_jq(words.iter().cloned(), true));
    }
    let cli = Cli::try_parse_from(&line).unwrap_or_else(|e| dq::jq::with_tip(e, words).exit());
    let streams = dq::output::Streams::of_process(cli.no_color);
    init_tracing(cli.verbose, cli.quiet, streams.colors.stderr);
    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    // Not locked for the run, unlike stdout: the subscriber logs to stderr
    // from the `--parallel` workers too, which would wait for this thread
    // while it waits for them.
    let mut stderr = std::io::stderr();
    let result = dq::run(&cli, streams, &mut stdout, &mut stderr);
    let code = match result {
        Ok(()) => dq::exit_code::SUCCESS,
        Err(err) => {
            if err.downcast_ref::<dq::SilentError>().is_none() {
                let _ = dq::render_error(&err, streams.colors.stderr, &mut stderr);
            }
            dq::exit_code::exit_code_for_error(&err)
        }
    };
    // As at a process exit, where nobody is left to be told of a failure.
    let _ = stdout.flush();
    let exe = std::env::current_exe().ok();
    let first_run = dq::skill::FirstRun::after(&cli.command, !cfg!(debug_assertions), exe);
    first_run.update_skill(&dq::skill::Edition::embedded());
    std::process::exit(code);
}
