//! `dq lint [PATH]...` — run lint rules over a repository or over files.

use camino::Utf8PathBuf;
use clap::Args;

/// Arguments for `dq lint`.
///
/// Lint runs every rule from each `--rules` source over the files. When
/// `--rules` is empty, the loader auto-binds every `@std/<namespace>` whose
/// rules apply to at least one of the discovered formats plus `.dq/rules/` if
/// that directory exists.
///
/// Without an argument, with a directory among them, or with `--staged` or
/// `--changed`, the run is over the git repository around the working
/// directory: paths are those from its root, its `.dq/config.yaml` counts, and
/// `files` only narrow what is checked. Otherwise `files` are the files.
#[derive(Debug, Args)]
pub struct LintArgs {
    /// Files, glob patterns or directories to lint; none for the whole git
    /// repository.
    ///
    /// Named files alone are linted as they are. With a directory among them,
    /// or --staged or --changed, only files of the repository git does not
    /// ignore are linted, by their paths from its root.
    #[arg(value_parser = clap::value_parser!(Utf8PathBuf))]
    pub files: Vec<Utf8PathBuf>,

    /// Lint what the next commit changes, as it is in the index of git and not
    /// on the disk; every file when that touches `.dq/` or the rules. Nothing to
    /// check is a success.
    #[arg(long, conflicts_with_all = ["changed", "require_used"])]
    pub staged: bool,

    /// Lint what differs from the merge base of BASE and HEAD, files git does
    /// not know yet included; every file when that touches `.dq/` or the rules.
    /// Nothing to check is a success.
    #[arg(long, value_name = "BASE", conflicts_with = "require_used")]
    pub changed: Option<String>,

    /// Rule source(s): `@std/<namespace>`, file path, or directory.
    ///
    /// Repeatable. With no `--rules`, the loader auto-binds every `@std/*`
    /// matching the input file formats plus `./.dq/rules/*.yml` if the
    /// directory exists. Over a repository, `rules` of `.dq/config.yaml` comes
    /// before that, and `.dq/` is the one at the root.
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
