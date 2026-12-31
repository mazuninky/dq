//! `dq jq ARGS…` — dq in the place of jq ([`crate::jq`]).
//!
//! The binary goes there before clap sees the command line. The command is
//! here for the help, the completions and the man page.

use std::ffi::OsString;

use clap::{Args, Command};

/// Arguments for `dq jq`.
#[derive(Debug, Args)]
#[command(disable_help_flag = true)]
pub struct JqArgs {
    /// The options, the program and the files, as jq takes them.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<OsString>,
}

/// Takes the global options of dq out of the help for `dq jq`, which refuses
/// them. An option the command has itself is not handed down to it.
pub(super) fn hide_what_it_refuses(dq: Command) -> Command {
    let refused: Vec<_> = dq
        .get_arguments()
        .filter(|arg| arg.is_global_set())
        .map(|arg| arg.clone().global(false).hide(true))
        .collect();
    dq.mut_subcommand("jq", |jq| jq.args(refused))
}
