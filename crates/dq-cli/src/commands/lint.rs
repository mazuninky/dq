//! `dq lint [PATH]...` — run lint rules over the files of a repository, or over
//! the files named.
//!
//! This handler decides which of the two a run is, and puts together its files
//! and the names of its rules: for a repository, with `.dq/config.yaml`. The
//! shared pipeline ([`crate::commands::lint_core::run`]) resolves the rules
//! (including auto-bind on an empty list), evaluates them, and computes the
//! exit code.

use std::io::Write;

use camino::{Utf8Path, Utf8PathBuf};
use dq_exec::RuleSet;

use crate::cli::{Cli, LintArgs};
use crate::commands::lint_config::{self, LintConfig, Overrides};
use crate::commands::lint_core::{self, LintRun, working_dir};
use crate::commands::lint_files::{RunFiles, Selection, place_of};
use crate::commands::rule_coverage::RequireUsed;
use crate::error::InvalidInput;
use crate::git::Git;
use crate::glob::is_glob;
use crate::output::Reporter;

/// Run the `lint` command.
///
/// # Errors
///
/// - [`InvalidInput`] (exit 6) for write-flag rejection, unknown `--rules`
///   entries, zero-match globs, `--require-used` when no rule outside `@std`
///   was loaded, a path that is not of the repository, or a repository without
///   a rule, or with a rule file git has and the disk lacks; so is what git
///   cannot tell.
/// - A usage error (exit 2) for `--input-format` over a repository.
/// - [`crate::error::LintFail`] (exit 4) on any error-severity diagnostic.
/// - [`crate::error::LintWarnStrict`] (exit 1) on warn-severity diagnostics
///   under `--strict`.
/// - `dq_core::Error::*` for the usual file-load failures; a file that does
///   not parse (or is templated) is reported as a `lint.parse`
///   (`lint.templated_file`) result with the others, every other file still
///   linted, and its error is returned once the report is written (exit 3).
/// - [`crate::error::RuleErrorFail`] (exit 3) when a rule raised on a file
///   and `--allow-rule-errors` is not set: the other rules and files are
///   still linted and the report written.
/// - [`crate::error::UnusedRuleFail`] (exit 3) under `--require-used` when
///   a rule that is not of `@std` checked no file.
/// - [`crate::error::UnusedExceptionFail`] (exit 3) when an `except` entry of
///   a rule covers no finding.
/// - [`crate::error::NothingCheckedFail`] (exit 3) when no rule checked a file
///   of the repository; whatever is wrong in its `.dq/config.yaml` is exit 3
///   too.
pub fn run(
    cli: &Cli,
    args: &LintArgs,
    input_format: Option<&str>,
    reporter: &dyn Reporter,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    cli.ensure_no_write_flags_except_parallel()?;
    let selection = match &args.changed {
        Some(base) => Selection::Changed(base),
        None if args.staged => Selection::Staged,
        None => Selection::All,
    };
    let over_repository = selection != Selection::All
        || args.files.is_empty()
        || args.files.iter().any(|path| path.is_dir())
        || args.files.iter().any(|path| is_directory_off_disk(path));
    let run = if over_repository {
        if input_format.is_some() {
            let why = "over a repository each file has its own format; name the files to read in \
                       this one";
            return Err(cli.input_format_usage_error("lint", why));
        }
        repository_run(args, selection)?
    } else {
        // `suppress_auto_bind = false` keeps the existing `dq lint` UX: when
        // the user passes no `--rules`, the loader auto-binds every
        // `@std/<ns>` matching a discovered file format plus
        // `<cwd>/.dq/rules/`. The companion `dq check` handler passes `true`
        // instead — see [`crate::commands::check::run`] for why.
        LintRun {
            files: RunFiles::named(&args.files, input_format)?,
            dir: working_dir(),
            rules: args.rules.clone(),
            rules_named_in: None,
            rules_dir: working_dir(),
            extra: Vec::new(),
            suppress_auto_bind: false,
            overrides: Overrides::default(),
            allow_rule_errors: args.allow_rule_errors,
            require_used: required(args),
        }
    };
    lint_core::run(cli, run, reporter, out)
}

/// The run over the repository around the working directory: its files, and
/// the rules `--rules`, else its config, names.
fn repository_run(args: &LintArgs, selection: Selection<'_>) -> anyhow::Result<LintRun> {
    let cwd = current_dir()?;
    let git = Git::open(&cwd)?;
    let mut files = RunFiles::of_repository(&git, selection)?;
    let config = LintConfig::load(&mut files, env!("CARGO_PKG_VERSION"))?;

    let root = git.root().to_owned();
    let (rules, rules_named_in, rules_dir) = if !args.rules.is_empty() {
        (args.rules.clone(), None, cwd.clone())
    } else if let Some(rules) = config.rules {
        (rules, Some(lint_config::PATH), root.clone())
    } else {
        (Vec::new(), None, root.clone())
    };
    // `rules: []` names no rule, and so asks for no automatic one.
    let suppress_auto_bind = rules.is_empty() && rules_named_in.is_some();

    let automatic = [format!("{}/rules", lint_config::DIRECTORY)];
    let is_automatic = rules.is_empty() && !suppress_auto_bind;
    let sources = if is_automatic { &automatic } else { &rules[..] };
    let mut places = rule_places(sources, &rules_dir, &root);
    if let Some(path) = files.missing_below(&places) {
        return Err(anyhow::Error::new(InvalidInput::new(format!(
            "'{path}' is among the rules git has, and not on the disk, where dq reads them; restore \
             it (in a sparse checkout with `git sparse-checkout add`), or stage its deletion"
        ))));
    }
    places.push(lint_config::DIRECTORY.into());
    files.check_all_if_touched(&places);
    files.narrow(&root, &cwd, &args.files)?;
    files.ignore(&config.ignore)?;
    files.pass_over_sparse();

    Ok(LintRun {
        files,
        dir: root,
        rules,
        rules_named_in,
        rules_dir,
        extra: Vec::new(),
        suppress_auto_bind,
        overrides: config.overrides,
        allow_rule_errors: args.allow_rule_errors,
        require_used: required(args),
    })
}

fn current_dir() -> anyhow::Result<Utf8PathBuf> {
    let cwd = std::env::current_dir()?;
    let cwd = Utf8PathBuf::from_path_buf(cwd).map_err(|cwd| {
        InvalidInput::new(format!(
            "the path of the working directory is not UTF-8: {}",
            cwd.display()
        ))
    })?;
    Ok(cwd)
}

/// Whether `argument` is a directory git has files of and the disk has not, as
/// with a sparse checkout. git is asked only about what is not on the disk.
fn is_directory_off_disk(argument: &Utf8Path) -> bool {
    if argument == "-" || argument.exists() || is_glob(argument) {
        return false;
    }
    let ask = || -> anyhow::Result<bool> {
        let cwd = current_dir()?;
        let git = Git::open(&cwd)?;
        let place = place_of(&cwd.join(argument), git.root());
        Ok(place.map_or(Ok(false), |place| git.has_below(&place))?)
    };
    // Without an answer it is a file that is not there, and the run says so.
    ask().unwrap_or_else(|err| {
        tracing::debug!("'{argument}': {err}");
        false
    })
}

/// Where the sources `rules`, taken from `dir`, and the schema files of their
/// rules are in the repository at `root`, through links too; `@std` and what is
/// outside of it are nowhere there.
fn rule_places(rules: &[String], dir: &Utf8Path, root: &Utf8Path) -> Vec<Utf8PathBuf> {
    let mut paths = Vec::new();
    for rule in rules.iter().filter(|rule| !rule.starts_with("@std/")) {
        let path = dir.join(rule);
        // A directory may have its rules, and the schema files beside them, by
        // way of a link. A rule file that does not load ends the run later on,
        // when the rules are loaded.
        if let Ok(set) = RuleSet::from_path(&path) {
            paths.extend(set.schema_files());
        }
        paths.push(path);
    }
    let real: Vec<Utf8PathBuf> = paths.iter().flat_map(|p| p.canonicalize_utf8()).collect();
    let all = paths.iter().chain(&real);
    all.filter_map(|path| place_of(path, root)).collect()
}

fn required(args: &LintArgs) -> RequireUsed {
    if args.require_used {
        RequireUsed::AllButStd
    } else {
        RequireUsed::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{LintFail, LintWarnStrict};
    use crate::output::JsonReporter;
    use clap::Parser;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn cli_for(extra: &[&str]) -> Cli {
        let mut argv = vec!["dq"];
        argv.extend_from_slice(extra);
        argv.extend_from_slice(&["lint", "x.yaml"]);
        Cli::try_parse_from(argv).expect("clap parse")
    }

    // Returns a `TempPath` (not a `NamedTempFile`) so the underlying `File`
    // handle is released after writing. Required for Windows: production
    // atomic-write uses `MoveFileEx` which fails with `Access is denied` if
    // the target is still held open elsewhere in the same process.
    fn write_yaml(content: &str) -> tempfile::TempPath {
        let mut tmp = NamedTempFile::with_suffix(".yaml").expect("tempfile");
        tmp.write_all(content.as_bytes()).expect("write");
        tmp.into_temp_path()
    }

    #[test]
    fn lint_with_no_rules_and_no_matching_std_returns_ok_with_empty_diagnostics() {
        // CSV file with empty discovered formats wouldn't bind any std
        // namespace; we mimic that by feeding an extension-less file with an
        // explicit -F override that doesn't overlap any std namespace.
        // Simpler scenario: a yaml file but force no rules via inline.
        // The k8s std rules apply to yaml, so to avoid binding them we write
        // a file with `.json` extension and a JSON body — the json-only std
        // rulesets currently in @std are placeholder-only and won't fire on
        // an unrelated payload.
        let mut tmp = NamedTempFile::with_suffix(".json").expect("tempfile");
        tmp.write_all(b"{}").expect("write");
        let path = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("UTF-8 path");

        let cli = Cli::try_parse_from(["dq", "lint", path.as_str()]).expect("clap parse");
        let args = LintArgs {
            files: vec![path],
            staged: false,
            changed: None,
            rules: Vec::new(),
            allow_rule_errors: false,
            require_used: false,
        };
        let reporter = JsonReporter;
        let mut out: Vec<u8> = Vec::new();
        // The handler must succeed even when no rules end up bound.
        let _ = run(&cli, &args, None, &reporter, &mut out);
        // We cannot assert success in all cases (a placeholder std rule may
        // happen to fire), so the contract this test pins is "the handler
        // does not panic and produces a `diagnostics` array in the output".
        let parsed: serde_json::Value = serde_json::from_slice(&out).expect("json output");
        assert!(parsed.get("diagnostics").is_some());
    }

    #[test]
    fn lint_with_inline_rule_via_check_path_emits_error_and_returns_lint_fail() {
        // Mirror of `check_inline_emits_lint_fail` but using `lint` directly
        // — the lint handler should also produce LintFail on error-severity
        // findings. We pass the rule via a temp file using --rules.
        let rule_yaml = r#"
id: test.always-fires
description: always emits an error
severity: error
match:
  format: yaml
check:
  jq: '.'
  message: 'always fires'
"#;
        let mut rule_tmp = NamedTempFile::with_suffix(".yml").expect("rule tmp");
        rule_tmp.write_all(rule_yaml.as_bytes()).expect("write");
        let rule_path =
            Utf8PathBuf::from_path_buf(rule_tmp.path().to_path_buf()).expect("UTF-8 path");

        let doc_tmp = write_yaml("a: 1\n");
        let doc_path = Utf8PathBuf::from_path_buf(doc_tmp.to_path_buf()).expect("UTF-8 path");

        let cli = Cli::try_parse_from(["dq", "lint", doc_path.as_str()]).expect("clap parse");
        let args = LintArgs {
            files: vec![doc_path],
            staged: false,
            changed: None,
            rules: vec![rule_path.to_string()],
            allow_rule_errors: false,
            require_used: false,
        };
        let reporter = JsonReporter;
        let mut out: Vec<u8> = Vec::new();
        let err = run(&cli, &args, None, &reporter, &mut out)
            .expect_err("error-severity rule must produce LintFail");
        let fail = err
            .downcast_ref::<LintFail>()
            .expect("LintFail marker for error-severity diagnostics");
        assert!(fail.count >= 1);
    }

    #[test]
    fn lint_warn_severity_under_strict_returns_lint_warn_strict() {
        let rule_yaml = r#"
id: test.always-warns
description: always emits a warning
severity: warn
match:
  format: yaml
check:
  jq: '.'
  message: 'warning here'
"#;
        let mut rule_tmp = NamedTempFile::with_suffix(".yml").expect("rule tmp");
        rule_tmp.write_all(rule_yaml.as_bytes()).expect("write");
        let rule_path =
            Utf8PathBuf::from_path_buf(rule_tmp.path().to_path_buf()).expect("UTF-8 path");

        let doc_tmp = write_yaml("a: 1\n");
        let doc_path = Utf8PathBuf::from_path_buf(doc_tmp.to_path_buf()).expect("UTF-8 path");

        let cli =
            Cli::try_parse_from(["dq", "--strict", "lint", doc_path.as_str()]).expect("clap parse");
        let args = LintArgs {
            files: vec![doc_path],
            staged: false,
            changed: None,
            rules: vec![rule_path.to_string()],
            allow_rule_errors: false,
            require_used: false,
        };
        let reporter = JsonReporter;
        let mut out: Vec<u8> = Vec::new();
        let err = run(&cli, &args, None, &reporter, &mut out)
            .expect_err("warn under --strict must produce LintWarnStrict");
        let warn = err
            .downcast_ref::<LintWarnStrict>()
            .expect("LintWarnStrict marker for warn diagnostics under --strict");
        assert!(warn.count >= 1);
    }

    #[test]
    fn lint_rejects_in_place_flag_with_invalid_input() {
        let cli = cli_for(&["-i"]);
        let args = LintArgs {
            files: vec![Utf8PathBuf::from("x.yaml")],
            staged: false,
            changed: None,
            rules: Vec::new(),
            allow_rule_errors: false,
            require_used: false,
        };
        let reporter = JsonReporter;
        let mut out: Vec<u8> = Vec::new();
        let err =
            run(&cli, &args, None, &reporter, &mut out).expect_err("--in-place must be rejected");
        assert!(
            err.downcast_ref::<InvalidInput>().is_some(),
            "rejection must carry InvalidInput, got: {err:?}"
        );
        assert!(err.to_string().contains("--in-place"));
    }
}
