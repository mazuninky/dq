//! `dq lint FILE...` — run lint rules over one or more files.

use camino::Utf8PathBuf;
use clap::Args;

/// Arguments for `dq lint`.
///
/// Lint runs every rule from each `--rules` source over the given files (or
/// glob patterns). When `--rules` is empty, the loader auto-binds every
/// `@std/<namespace>` whose rules apply to at least one of the discovered
/// formats plus `<cwd>/.dq/rules/` if that directory exists.
#[derive(Debug, Args)]
pub struct LintArgs {
    /// File paths or glob patterns to lint. At least one required.
    #[arg(required = true, value_parser = clap::value_parser!(Utf8PathBuf))]
    pub files: Vec<Utf8PathBuf>,

    /// Rule source(s): `@std/<namespace>`, file path, or directory.
    ///
    /// Repeatable. With no `--rules`, the loader auto-binds every `@std/*`
    /// matching the input file formats plus `./.dq/rules/*.yml` if the
    /// directory exists.
    #[arg(long)]
    pub rules: Vec<String>,

    /// Accept rules that raise a jq error in `match.filter` or `check.jq`
    /// and so did not run, or in the `where` of an `except` entry: warn
    /// instead of failing the run (exit 3).
    #[arg(long)]
    pub allow_rule_errors: bool,

    /// Fail the run (exit 3) when a rule not from `@std` checked no file,
    /// and on every `except` entry that covers nothing, not only those for
    /// one file, so give it all the files the rules are for; refused (exit 6)
    /// when no rule outside `@std` was loaded.
    #[arg(long)]
    pub require_used: bool,
}
