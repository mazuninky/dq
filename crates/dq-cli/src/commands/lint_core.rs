//! Shared lint pipeline implementation for `dq lint` and `dq check`.
//!
//! Pipeline:
//!
//! 1. The caller lists the files with their formats
//!    ([`crate::commands::lint_files`]): the ones the user named, or those of
//!    a repository.
//! 2. Resolve the rule sources (or auto-bind on empty, by the formats of the
//!    files) into a `Vec<RuleSet>`, and apply the `override` of a repository's
//!    config to it ([`Overrides::apply`]).
//! 3. Compile every rule via [`Evaluator::new`].
//! 4. Per-file: load + parse the document, evaluate each rule, collect
//!    diagnostics. A file of a repository is read only when format and glob of
//!    a rule let it through; a named one always is. A rule on text gets the
//!    bytes of the file, which is not parsed if no other rule is for it. A
//!    file that does not parse is a `lint.parse` diagnostic of its own
//!    (structured reporters only — the console prints the error) and the run
//!    goes on to the next file; so is one that cannot be read, a `lint.io`
//!    diagnostic no rule sees. So is a rule that raised and did not run on
//!    the file: `lint.rule_error`, see
//!    [`crate::commands::rule_errors`]. A finding the rule's `except` covers
//!    is kept apart from the diagnostics
//!    ([`crate::commands::rule_exceptions`]). A rule over several files
//!    gathers its facts from the same documents and is checked once, after
//!    the last file: its findings come after all the others.
//! 5. Hand the canonical `{ "diagnostics": [...] }` shape to the configured
//!    reporter, with how many files each rule checked for a data format
//!    ([`crate::commands::rule_coverage`]), and the covered findings under
//!    `suppressed` when a rule has `except`.
//! 6. Compute the lint exit code:
//!    - a file that cannot be read → exit 5.
//!    - a file that does not parse, a rule that raised, one that checked
//!      no file under `--require-used`, an `except` entry that covers
//!      nothing, or a run over a repository that checked no file → exit 3.
//!    - any `Severity::Error` diagnostic → [`LintFail`] (exit 4).
//!    - any `Severity::Warn` diagnostic AND `cli.strict` → [`LintWarnStrict`]
//!      (exit 1).
//!    - otherwise `Ok(())`.
//!
//! Both `lint` (multi-rule, multi-source) and `check` (single rule from path
//! / `--inline` / std lookup) funnel through [`run`] — the only difference
//! is how the caller materialises the rulesets list ([`LintRun`]).

use std::io::Write;

use camino::{Utf8Path, Utf8PathBuf};
use dq_exec::{
    Diagnostic, Evaluation, Evaluator, ExecError, FileFacts, LoaderArgs, Rule, RuleError,
    RuleLoader, RuleReach, RuleSet, RuleSource, RunEvaluation, RunOutcome, Severity,
    SuppressedFinding,
};
use indexmap::IndexSet;

use crate::cli::{Cli, DocSelector};
use crate::commands::io_helpers::{
    checked_index, every_file_lacks, parse_for_lint, pick_format, skip_out_of_range,
};
use crate::commands::lint_config::{self, Overrides};
use crate::commands::lint_files::{self, LintFile, RunFiles, Scope};
use crate::commands::plugin_loader::{self, LoadedPlugins};
use crate::commands::rule_coverage::{self, FileReach, RequireUsed, RuleCoverage, UnusedRules};
use crate::commands::rule_errors::{self, Place, RuleErrors};
use crate::commands::rule_exceptions::{
    self, ExceptionCoverage, UnusedExceptions, suppressed_list,
};
use crate::commands::rule_file::error_from;
use crate::error::{InvalidInput, LintFail, LintWarnStrict, NothingCheckedFail, position_note};
use crate::output::{OutputFormat, Reporter};

/// The rule id a run that checked no file is reported under.
pub(crate) const NOTHING_CHECKED: &str = "lint.nothing_checked";

/// What one `lint` or `check` run covers.
pub(crate) struct LintRun {
    /// The files.
    pub(crate) files: RunFiles,
    /// What the paths of the files, and so of the report, are relative to: the
    /// working directory, or the root of the repository.
    pub(crate) dir: Utf8PathBuf,
    /// The rule sources, as `--rules` names them. When empty *and* the caller
    /// has not opted out via `suppress_auto_bind`, the loader falls back to
    /// auto-binding `@std/*` namespaces matching the discovered file formats
    /// plus `.dq/rules/` of `rules_dir`.
    pub(crate) rules: Vec<String>,
    /// The file that names `rules`, unless the command line does: an error
    /// about them says so.
    pub(crate) rules_named_in: Option<&'static str>,
    /// What `rules` are relative to.
    pub(crate) rules_dir: Utf8PathBuf,
    /// Pre-built rulesets the caller already resolved (`--inline` YAML, the
    /// single-rule [`RuleSet`] of `check`), appended to whatever the loader
    /// produces from `rules`. A non-empty `extra` does NOT, by itself,
    /// suppress the auto-bind path.
    pub(crate) extra: Vec<RuleSet>,
    /// Skip the auto-bind path. `check` sets it: the user has named exactly
    /// one rule via `--rule` / `--inline`, and auto-binding would silently
    /// run unrelated `@std/*` rules alongside. `lint` does not: no `--rules`
    /// picks sensible defaults.
    pub(crate) suppress_auto_bind: bool,
    /// The rules that are off or have another severity: those of the config of
    /// a repository, none in any other run.
    pub(crate) overrides: Overrides,
    /// `--allow-rule-errors`: a rule that raises is a warning and leaves the
    /// report and the exit code alone.
    pub(crate) allow_rule_errors: bool,
    /// `--require-used`: the rules that must check a file, and whose every
    /// `except` entry must cover a finding.
    pub(crate) require_used: RequireUsed,
}

/// Run the lint pipeline.
///
/// # Errors
///
/// - [`InvalidInput`] (exit 6) when `--rules` references an unknown
///   `@std/<ns>` or a non-existent path, [`LintRun::require_used`] covers
///   none of the rules it must ([`RequireUsed::AllButStd`]), there is no
///   rule for a repository, or a file the user named is of no format dq knows
///   and no rule on text takes it.
/// - [`lint_config::ConfigError`] (exit 3) when [`LintRun::overrides`] has an
///   id no rule has.
/// - `dq_core::Error::*` for the usual file-load failures; a file that does
///   not parse (or is templated) is reported as a `lint.parse`
///   (`lint.templated_file`) result with the others, every other file still
///   linted, and its error is returned once the report is written (exit 3).
///   A file that cannot be read goes the same way as `lint.io`, and its error
///   is the one returned (exit 5).
/// - [`crate::error::RuleErrorFail`] (exit 3) when a rule raised in its
///   filter, its check or the `where` of an `except` entry and
///   [`LintRun::allow_rule_errors`] is off: the report
///   is written first, with every other rule's findings. A file that does
///   not parse gives the run's error; the rule errors are still reported.
/// - [`crate::error::UnusedRuleFail`] (exit 3) when a rule that
///   [`LintRun::require_used`] covers checked no file, reported the same way;
///   the two errors above come first.
/// - [`crate::error::UnusedExceptionFail`] (exit 3) when an `except` entry
///   covers nothing ([`ExceptionCoverage::unused`]), reported the same way;
///   the three errors above come first.
/// - [`NothingCheckedFail`] (exit 3) when the run is over a repository and no
///   rule checked a file of it, reported the same way; the four errors above
///   come first.
/// - [`LintFail`] (exit 4) when any error-severity diagnostic is emitted.
/// - [`LintWarnStrict`] (exit 1) when warnings are emitted under `--strict`.
pub(crate) fn run(
    cli: &Cli,
    what: LintRun,
    reporter: &dyn Reporter,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let LintRun {
        mut files,
        dir,
        rules,
        rules_named_in,
        rules_dir,
        extra,
        suppress_auto_bind,
        overrides,
        allow_rule_errors,
        require_used,
    } = what;

    let cwd = working_dir();
    // With `--rules` the rules are not those `override` was written for.
    let unknown_allowed = !rules.is_empty() && rules_named_in.is_none();
    let loader_args = LoaderArgs {
        rules,
        cwd: rules_dir,
        // Of every file, checked or not: which rules there are does not depend
        // on what a change touches.
        discovered_formats: lint_files::formats(&files.files),
        suppress_auto_bind,
    };
    let mut rulesets =
        RuleLoader::resolve(&loader_args).map_err(|err| match (err, rules_named_in) {
            (err @ ExecError::UnknownRule { .. }, Some(file)) => {
                anyhow::Error::new(InvalidInput::new(format!("'{file}': rules: {err}")))
            }
            (err, _) => error_from(&cwd, &dir)(err),
        })?;
    rulesets.extend(extra);
    // Before anything reads the rules: nothing further on knows of overrides.
    let off = overrides.apply(&mut rulesets, unknown_allowed)?;
    for rule_id in &off.ids {
        tracing::info!(rule_id = %rule_id, "rule is off in {}", lint_config::PATH);
    }
    let sources = rule_sources(&rulesets);
    require_used.ensure_covers_any(&sources, off.has_own)?;

    let evaluator = Evaluator::new(rulesets).map_err(error_from(&cwd, &dir))?;

    if files.scope == Scope::Named {
        for file in files.files.iter().filter(|file| file.format.is_none()) {
            let reach = evaluator.reach_before_documents(&file.path, "");
            if !reach.contains(&RuleReach::NoText) {
                pick_format(&file.path, None)?;
            }
        }
    }

    // Phase 5 (`add-ir-foundation`): load plugins from `--plugins <DIR>` once
    // up front and reuse the runtime / handles across every file. When the
    // flag is absent or the directory contains no `*.wasm` files, `plugins`
    // is `None` and the per-file loop skips the plugin invocation entirely.
    let plugins: Option<LoadedPlugins> = match cli.plugins.as_deref() {
        Some(dir) => {
            let loaded = plugin_loader::load_all(dir)?;
            if loaded.handles.is_empty() {
                None
            } else {
                Some(loaded)
            }
        }
        None => None,
    };

    let engine = Engine { evaluator, plugins };
    let evaluator = &engine.evaluator;
    if files.scope != Scope::Named && evaluator.rules().next().is_none() && engine.plugins.is_none()
    {
        let why = if off.ids.is_empty() {
            "no rule to lint the repository with; put rules in .dq/rules, or name them with \
             --rules or in .dq/config.yaml"
        } else {
            "no rule to lint the repository with: `override` in .dq/config.yaml turns off every \
             one there is"
        };
        return Err(anyhow::Error::new(InvalidInput::new(why)));
    }

    // In a structured report a rule error is a result; the console lists
    // findings only.
    let console = matches!(cli.format, OutputFormat::Console);
    let mut report = Report {
        diagnostics: Vec::new(),
        suppressed: Vec::new(),
        faults: Vec::new(),
        rule_errors: RuleErrors::default(),
        exceptions: ExceptionCoverage::new(evaluator.rules(), sources.iter().cloned()),
        coverage: RuleCoverage::new(evaluator.rules(), sources),
        plugins_ran: false,
        structured: !console,
        allow_rule_errors,
        dir: &dir,
    };
    let linted = lint_files(cli, &mut files, &engine, &mut report);
    let Report {
        mut diagnostics,
        suppressed,
        mut faults,
        rule_errors,
        coverage,
        exceptions,
        plugins_ran,
        ..
    } = report;
    if let Err(err) = linted {
        // The run stopped before the last file: a rule that checked none so
        // far might have checked one of the others, and an exception might
        // have covered a finding there.
        let (rules, entries) = (UnusedRules::default(), UnusedExceptions::default());
        log_unreported(&faults, &rule_errors, &rules, &entries);
        return Err(err);
    }
    let unused = coverage.unused(require_used, allow_rule_errors, &dir);
    let unused_exceptions = exceptions.unused(require_used, allow_rule_errors, &dir);
    let mut failed = !faults.is_empty()
        || !rule_errors.is_empty()
        || !unused.is_empty()
        || !unused_exceptions.is_empty();
    let nothing_checked = files.scope == Scope::Repository
        && !failed
        && !plugins_ran
        && coverage.is_nothing_checked();
    failed |= nothing_checked;
    let nothing_checked = nothing_checked.then_some(NothingCheckedFail {
        rules_off: off.has_own,
    });
    if !console {
        diagnostics.extend(unused.diagnostics());
        diagnostics.extend(unused_exceptions.diagnostics());
        if let Some(fail) = &nothing_checked {
            diagnostics.push(nothing_checked_diagnostic(fail));
        }
    }
    let mut envelope = build_envelope(&diagnostics);
    if exceptions.declared() && reporter.wants_suppressed() {
        envelope["suppressed"] = suppressed_list(&suppressed);
    }
    if reporter.wants_rule_catalog() {
        let mut catalog = rule_catalog(evaluator.rules());
        if let Some(rules) = catalog.as_array_mut() {
            rules.extend(own_catalog(&diagnostics, &rule_errors));
        }
        envelope["rules"] = catalog;
    } else if reporter.wants_rule_counts() {
        envelope["rules"] = coverage.counts();
    }
    // The console with nothing but errors prints them alone: an empty list
    // of findings would read as "all clear".
    let reported = if console && diagnostics.is_empty() && failed {
        Ok(())
    } else {
        let no_file_checked = !plugins_ran && coverage.is_no_rule_run();
        reporter.report_findings(&envelope, no_file_checked, out)
    };
    if let Err(err) = reported {
        coverage.log_not_run(allow_rule_errors);
        log_unreported(&faults, &rule_errors, &unused, &unused_exceptions);
        return Err(err);
    }
    coverage.log();
    coverage.log_not_run(allow_rule_errors);
    if exceptions.declared() {
        tracing::info!(findings = suppressed.len(), "findings suppressed by except");
    }
    rule_errors.log();
    unused.log();
    unused_exceptions.log();

    // A file that cannot be read is the run's error, and its exit code,
    // before one that does not parse.
    faults.sort_by_key(|err| !is_unread(err));
    let mut faults = faults.into_iter();
    if let Some(first) = faults.next() {
        // The first is printed as the run's error; the console names the
        // others here, each with its position, as it names a file skipped.
        for err in faults {
            tracing::warn!("{err}{}", position_note(&err));
        }
        return Err(first);
    }
    if let Some(err) = rule_errors.failure() {
        return Err(anyhow::Error::new(err));
    }
    if let Some(err) = unused.failure() {
        return Err(anyhow::Error::new(err));
    }
    if let Some(err) = unused_exceptions.failure() {
        return Err(anyhow::Error::new(err));
    }
    if let Some(fail) = nothing_checked {
        return Err(anyhow::Error::new(fail));
    }
    classify_exit(&diagnostics, cli.strict)
}

/// The working directory; `.` when its path is not UTF-8.
pub(crate) fn working_dir() -> Utf8PathBuf {
    std::env::current_dir()
        .ok()
        .and_then(|p| Utf8PathBuf::from_path_buf(p).ok())
        .unwrap_or_else(|| Utf8PathBuf::from("."))
}

/// The source of each rule of `rulesets`, in the order of
/// [`Evaluator::rules`].
fn rule_sources(rulesets: &[RuleSet]) -> Vec<RuleSource> {
    rulesets
        .iter()
        .flat_map(|set| set.rules.iter().map(|_| set.source.clone()))
        .collect()
}

/// Name every file that does not parse or cannot be read, every rule error,
/// every unused rule and every unused exception on stderr: no report does, and
/// the run's error is another one.
fn log_unreported(
    faults: &[anyhow::Error],
    rule_errors: &RuleErrors,
    unused: &UnusedRules,
    unused_exceptions: &UnusedExceptions,
) {
    for err in faults {
        tracing::error!("{err}{}", position_note(err));
    }
    rule_errors.log();
    unused.log();
    unused_exceptions.log();
}

/// What checks one document: the rules, and the plugins of `--plugins`.
struct Engine {
    evaluator: Evaluator,
    /// `None` when there is not one.
    plugins: Option<LoadedPlugins>,
}

/// A file a run has opened.
struct Opened<'a> {
    path: &'a Utf8Path,
    format_name: &'a str,
    /// The run checks the file. If not, it was opened for its facts alone.
    checks: bool,
}

/// Lint `files` into `report`. A file that does not parse or cannot be read is
/// kept there with its error, and is a `lint.<kind>`
/// result of its own in a structured report (the console prints the error
/// itself): the run still lints every other file before it fails, with exit 5
/// for a file that cannot be read and 3 for one that does not parse.
///
/// Over a repository a file is opened only when a rule that runs is for its
/// format and path, or a plugin may be for it. It is read once, for the rules
/// on text and the others, and not parsed for the former alone. A rule over
/// several files runs when a file under check, or one a change took away, is of
/// its sources, and then gathers from every file.
///
/// # Errors
///
/// What ends the run: git failing on a file, a file that does not load for
/// another reason, a plugin that fails, a `--doc N` no file holds. `report`
/// keeps what was found before; the rules over several files are not checked
/// then, as they have seen a part of the files.
fn lint_files(
    cli: &Cli,
    files: &mut RunFiles,
    engine: &Engine,
    report: &mut Report<'_>,
) -> anyhow::Result<()> {
    let evaluator = &engine.evaluator;
    let named = files.scope == Scope::Named;
    let several = !named || files.files.len() > 1;
    let mut opened = 0;
    let mut missing = Vec::new();
    let mut facts = evaluator.run_facts();
    if !named {
        let checked = files.files.iter().filter(|file| file.checked);
        let touched = checked.chain(&files.gone);
        facts = facts.only_touched_by(touched.map(|file| (&*file.path, file.format_name())));
    }
    for listed in &files.files {
        let (file, format_name) = (&*listed.path, listed.format_name());
        let gathers = !facts.is_idle() && !listed.is_link;
        let mut gathered = gathers.then(|| facts.file(file, format_name));
        let without_document = evaluator.reach_before_documents(file, format_name);
        let on_text = listed.checked && without_document.contains(&RuleReach::NoText);
        // A file the user named is parsed even if no rule is for it.
        let checks = listed.checked
            && (named && !on_text
                || without_document.contains(&RuleReach::NoDocument)
                || engine.plugins.is_some() && listed.format.is_some());
        let gathers = gathered.as_ref().is_some_and(FileFacts::is_wanted);
        let format = listed.format.filter(|_| checks || gathers);
        let read = if on_text || format.is_some() {
            files.reader.read_listed(listed)
        } else {
            Ok(Vec::new())
        };
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(err) => {
                let Some(diagnostic) = fault_diagnostic(file, &err) else {
                    return Err(err);
                };
                // Which documents it holds is not known, so `--doc N` does
                // not count it among the files that lack one.
                opened += 1;
                // No rule has seen the text either: to those on it the file is
                // as unknown as to the others.
                let unseen = without_document.iter().map(|reach| match reach {
                    RuleReach::NoText => RuleReach::NoDocument,
                    other => *other,
                });
                let unseen: Vec<_> = unseen.collect();
                let reach = FileReach::before_documents(unseen.clone());
                report.set_aside(evaluator, listed, diagnostic, err, &unseen, reach);
                if let Some(mut gathered) = gathered {
                    gathered.mark_unread();
                    facts.add(gathered);
                }
                continue;
            }
        };
        let mut reach = FileReach::before_documents(if on_text {
            report.evaluate_text(evaluator, file, &bytes, format_name)
        } else {
            without_document.clone()
        });
        let Some(format) = format else {
            if listed.checked && listed.is_link {
                report.coverage.record_link(&reach);
            } else if listed.checked {
                report.coverage.record(file, reach);
            }
            if let Some(gathered) = gathered {
                facts.add(gathered);
            }
            continue;
        };
        opened += 1;
        // YAML and JSON go through their span-aware parsers: the evaluator's
        // `loc.pointer` chain resolves to a `(line, col)` through the
        // provenance they record. See `parse_for_lint` for the rationale.
        let doc = match parse_for_lint(file, format, &bytes, cli.template_mode()) {
            Ok(doc) => doc,
            Err(err) => match fault_diagnostic(file, &err) {
                Some(diagnostic) => {
                    report.set_aside(evaluator, listed, diagnostic, err, &without_document, reach);
                    if let Some(mut gathered) = gathered {
                        gathered.mark_unparsed();
                        facts.add(gathered);
                    }
                    continue;
                }
                None => return Err(err),
            },
        };
        // Each document of a multi-document stream is linted as a document
        // of its own — `match.filter`, `check`, `loc.*`, composite
        // `extract` and plugins all see one document, as they would in a
        // file of its own. `--doc N` keeps only document N.
        // Over several files, one without document N is skipped with a
        // note on stderr; a single file without it — or a run where no
        // file holds it — is exit 2.
        let only = match cli.doc {
            Some(DocSelector::Index(index)) => {
                match skip_out_of_range(checked_index(&doc, index, file), several)? {
                    Ok(index) => Some(index),
                    Err(reason) => {
                        if listed.checked {
                            report.coverage.record(file, reach);
                        }
                        if let Some(gathered) = gathered {
                            facts.add(gathered);
                        }
                        missing.push((file, reason));
                        continue;
                    }
                }
            }
            Some(DocSelector::All) | None => None,
        };
        let this = Opened {
            path: file,
            format_name,
            checks,
        };
        match doc.stream_documents() {
            Some(parts) => {
                if checks && only.is_some() && parts.len() > 1 && !report.exceptions.is_empty() {
                    let uses = evaluator.exceptions_before_documents(file);
                    report.exceptions.record_left_out(&without_document, &uses);
                }
                for part in parts.iter().filter(|p| only.is_none_or(|i| p.index() == i)) {
                    let ir = part.as_ir();
                    reach.add_document(lint_document(
                        engine,
                        &this,
                        &ir,
                        gathered.as_mut(),
                        report,
                    )?);
                }
            }
            None => {
                let ir = doc.as_ir();
                reach.add_document(lint_document(
                    engine,
                    &this,
                    &ir,
                    gathered.as_mut(),
                    report,
                )?);
            }
        }
        if let Some(gathered) = gathered {
            facts.add(gathered);
        }
        if listed.checked {
            report.coverage.record(file, reach);
        }
    }

    if let Some(err) = every_file_lacks(&missing, opened) {
        return Err(anyhow::Error::new(err));
    }
    for (file, reason) in &missing {
        tracing::warn!("skipped {file}: {reason}");
    }
    for evaluation in facts.evaluate() {
        report.record_run(evaluation);
    }
    Ok(())
}

/// The result a run over a repository that checked no file is in a structured
/// report. It is about no file.
fn nothing_checked_diagnostic(fail: &NothingCheckedFail) -> Diagnostic {
    Diagnostic {
        rule_id: NOTHING_CHECKED.to_owned(),
        severity: Severity::Error,
        message: fail.to_string(),
        file: None,
        line: 1,
        col: 1,
        span: None,
        references: Vec::new(),
        fix: None,
    }
}

/// Whether `err` says that a file cannot be read.
fn is_unread(err: &anyhow::Error) -> bool {
    matches!(err.downcast_ref(), Some(dq_core::Error::Io { .. }))
}

/// The diagnostic for `file`, which did not load with `err`, when that is a
/// fault of the file: `lint.<kind>` — `lint.parse`, `lint.templated_file`
/// (exit 3) as `validate` reports under `validate.<kind>`, at the error's line
/// and column, and `lint.io` (exit 5), on line 1. `None` for any other error.
fn fault_diagnostic(file: &Utf8Path, err: &anyhow::Error) -> Option<Diagnostic> {
    let core = err.downcast_ref::<dq_core::Error>()?;
    let (line, col, message) = match core {
        dq_core::Error::Parse {
            line, col, message, ..
        } => (*line, *col, message.clone()),
        dq_core::Error::TemplatedFile { line, .. } => (*line, 0, core.to_string()),
        dq_core::Error::Io { source, .. } => (1, 1, format!("cannot be read: {source}")),
        _ => return None,
    };
    Some(Diagnostic {
        rule_id: format!("lint.{}", core.kind_name()),
        severity: Severity::Error,
        message,
        file: Some(file.to_path_buf()),
        line,
        col,
        span: None,
        references: Vec::new(),
        fix: None,
    })
}

/// The rule catalogue entries of dq's own ids — the `lint.<kind>` ones
/// [`fault_diagnostic`] reports under, [`rule_errors::RULE_ID`],
/// [`rule_coverage::RULE_ID`], [`rule_exceptions::RULE_ID`] and
/// [`NOTHING_CHECKED`] — one per id `diagnostics` holds. `rule_errors` are those of the run.
fn own_catalog(diagnostics: &[Diagnostic], rule_errors: &RuleErrors) -> Vec<serde_json::Value> {
    let mut ids: IndexSet<&str> = IndexSet::new();
    for diagnostic in diagnostics {
        ids.insert(&diagnostic.rule_id);
    }
    ids.into_iter()
        .filter_map(|id| {
            let description = match id {
                "lint.io" => "The file cannot be read.",
                "lint.parse" => "The file does not parse in its format.",
                "lint.templated_file" => {
                    "The file holds template syntax dq reads only with --allow-templates or \
                     --raw-template-strings."
                }
                rule_errors::RULE_ID => rule_errors.description(),
                rule_coverage::RULE_ID => {
                    "A rule checked no file: its format, glob or filter let none through, or it \
                     raised on every one."
                }
                rule_exceptions::RULE_ID => {
                    "An `except` entry of a rule covers no finding: remove it, or correct its \
                     `path` or `where`."
                }
                NOTHING_CHECKED => "No rule checked any file of the repository; those of `@std` count only when there \
                     is no other.",
                _ => return None,
            };
            Some(serde_json::json!({ "id": id, "description": description, "references": [] }))
        })
        .collect()
}

/// What a run has found so far.
struct Report<'a> {
    /// The findings, in file and rule order.
    diagnostics: Vec<Diagnostic>,
    /// The findings an `except` entry covers, in the same order.
    suppressed: Vec<SuppressedFinding>,
    /// The errors of the files that do not parse or cannot be read, in file
    /// order.
    faults: Vec<anyhow::Error>,
    /// The rules that raised on a file, in a check or an exception.
    rule_errors: RuleErrors,
    /// What the `except` entries covered.
    exceptions: ExceptionCoverage<'a>,
    /// How many files each rule checked.
    coverage: RuleCoverage<'a>,
    /// A plugin has checked a document.
    plugins_ran: bool,
    /// The report is a structured one: a file that does not parse or cannot be
    /// read and a rule error are results among `diagnostics`.
    structured: bool,
    /// `--allow-rule-errors`: rule errors are logged as warnings instead.
    allow_rule_errors: bool,
    /// [`LintRun::dir`]: what the files of the rules are named from.
    dir: &'a Utf8Path,
}

impl Report<'_> {
    /// Evaluate the rules on one document of `file`. Returns how far each
    /// rule got ([`dq_exec::Evaluation::reached`]).
    fn evaluate(
        &mut self,
        evaluator: &Evaluator,
        file: &Utf8Path,
        ir: &dq_core::Ir<'_>,
        format_name: &str,
    ) -> Vec<RuleReach> {
        let evaluation = if self.allow_rule_errors {
            evaluator.evaluate_logging(file, ir, format_name)
        } else {
            evaluator.evaluate_reporting(file, ir, format_name)
        };
        self.record_evaluation(file, evaluation)
    }

    /// Evaluate the rules on text on that of `file`. Returns how far each rule
    /// got, as [`Self::evaluate`] does.
    fn evaluate_text(
        &mut self,
        evaluator: &Evaluator,
        file: &Utf8Path,
        text: &[u8],
        format_name: &str,
    ) -> Vec<RuleReach> {
        let evaluation = evaluator.evaluate_text_reporting(file, text, format_name);
        self.record_evaluation(file, evaluation)
    }

    /// Keep `listed`, which does not parse or cannot be read, with its error:
    /// `diagnostic` is the result it is in a structured report. `about` and
    /// `reach` say which rules might have checked it.
    fn set_aside(
        &mut self,
        evaluator: &Evaluator,
        listed: &LintFile,
        diagnostic: Diagnostic,
        err: anyhow::Error,
        about: &[RuleReach],
        reach: FileReach,
    ) {
        if self.structured {
            self.diagnostics.push(diagnostic);
        }
        self.faults.push(err);
        if listed.checked {
            if !self.exceptions.is_empty() {
                let uses = evaluator.exceptions_before_documents(&listed.path);
                self.exceptions.record_fault(about, &uses);
            }
            self.coverage.record_fault(&listed.path, reach);
        }
    }

    /// Add what the rules found in `file`. Returns how far each got.
    fn record_evaluation(&mut self, file: &Utf8Path, mut evaluation: Evaluation) -> Vec<RuleReach> {
        self.diagnostics.append(&mut evaluation.diagnostics);
        self.suppressed.append(&mut evaluation.suppressed);
        self.exceptions.record_document(
            &evaluation.reached,
            &evaluation.partial,
            &evaluation.exceptions,
        );
        for error in evaluation.rule_errors {
            self.record_run_error(Place::File(file.to_owned()), error);
        }
        evaluation.reached
    }

    /// Keep `error`, once, as a result too in a structured report.
    fn record_rule_error(&mut self, place: Place, error: RuleError) {
        let diagnostic = rule_errors::diagnostic(&place, &error);
        if self.rule_errors.record_at(place, error) && self.structured {
            self.diagnostics.push(diagnostic);
        }
    }

    /// [`Self::record_rule_error`] for one the evaluator returns under
    /// `--allow-rule-errors` too: of a rule over several files, or on text.
    fn record_run_error(&mut self, place: Place, error: RuleError) {
        if self.allow_rule_errors {
            error.warn();
        } else {
            self.record_rule_error(place, error);
        }
    }

    /// Add what became of a rule over several files.
    fn record_run(&mut self, evaluation: RunEvaluation) {
        let RunEvaluation {
            rule,
            mut diagnostics,
            mut suppressed,
            exceptions,
            rule_errors,
            outcome,
        } = evaluation;
        self.diagnostics.append(&mut diagnostics);
        self.suppressed.append(&mut suppressed);
        if matches!(outcome, RunOutcome::Checked { .. }) {
            self.exceptions.record_run(rule, &exceptions);
        }
        for raised in rule_errors {
            let place = match raised.file {
                Some(file) => Place::File(file),
                None => Place::Rule(self.coverage.rule_file(rule, self.dir)),
            };
            self.record_run_error(place, raised.error);
        }
        self.coverage.record_run(rule, outcome);
    }
}

/// Lint one document of `file` — a whole file, or one document of a stream —
/// with the rule engine and then every loaded plugin, into `report`, and gather
/// its `facts` for the rules over several files. Returns how far each rule
/// got; nothing for a file that is not checked.
///
/// After the rule engine runs every `@std/*` and `--rules`-loaded rule,
/// every plugin loaded from `--plugins <DIR>` gets a chance to contribute
/// its own diagnostics. Plugin invocation errors propagate — they bubble
/// through `exit_code_for_error` and route via `PluginError::kind_name()`;
/// they are not swallowed.
fn lint_document(
    engine: &Engine,
    file: &Opened<'_>,
    ir: &dq_core::Ir<'_>,
    facts: Option<&mut FileFacts<'_>>,
    report: &mut Report<'_>,
) -> anyhow::Result<Vec<RuleReach>> {
    let mut reached = Vec::new();
    if file.checks {
        reached = report.evaluate(&engine.evaluator, file.path, ir, file.format_name);
    }
    if let Some(facts) = facts {
        for error in facts.add_document(ir) {
            report.record_run_error(Place::File(file.path.to_owned()), error);
        }
    }
    if file.checks
        && let Some(loaded) = &engine.plugins
        && let Some(runtime) = loaded.runtime.as_ref()
    {
        for handle in &loaded.handles {
            let mut plugin_diags = runtime
                .invoke_lint(handle, ir, Some(file.path))
                .map_err(anyhow::Error::new)?;
            report.diagnostics.append(&mut plugin_diags);
            report.plugins_ran = true;
        }
    }
    Ok(reached)
}

/// Expand each input path: a glob ([`crate::glob::is_glob`]) becomes the
/// files it matches; anything else passes through unchanged. Returns a
/// flat, deterministically-ordered list of files.
///
/// A glob failure (invalid pattern, missing walk root, zero matches) is an
/// `InvalidInput` so the exit-code mapper picks 6 — distinct from
/// `bulk::expand_glob`'s "I/O error" mapping because lint is read-only and
/// "no files matched" is a caller-side mistake, not a write failure.
///
/// Visibility: `pub(crate)` so the M10 `dq fix` handler can reuse the
/// same read-mode glob expansion semantics (zero-match → InvalidInput).
pub(crate) fn expand_lint_inputs(paths: &[Utf8PathBuf]) -> anyhow::Result<Vec<Utf8PathBuf>> {
    let mut out = Vec::new();
    for p in paths {
        if crate::glob::is_glob(p) {
            let matched = crate::glob::expand(p)
                .map_err(|err| anyhow::Error::new(InvalidInput::new(err.to_string())))?;
            out.extend(matched);
        } else {
            out.push(p.clone());
        }
    }
    Ok(out)
}

/// Build the canonical `{ "diagnostics": [...] }` envelope every lint
/// reporter consumes; [`run`] adds the `rules` a reporter asks for.
pub(crate) fn build_envelope(diagnostics: &[Diagnostic]) -> serde_json::Value {
    let arr: Vec<serde_json::Value> = diagnostics.iter().map(Diagnostic::to_serde_json).collect();
    serde_json::json!({ "diagnostics": arr })
}

/// The rule catalogue a reporter asks for through
/// [`Reporter::wants_rule_catalog`]: `[{ "id", "description",
/// "references" }]`, one entry per loaded rule, in load order.
///
/// A diagnostic whose id is not here — a plugin's, a composite's
/// `<outer>.parse-failed`, a nested rule's — is still reported; the
/// reporter describes it by id alone.
pub(crate) fn rule_catalog<'a>(rules: impl Iterator<Item = &'a Rule>) -> serde_json::Value {
    rules
        .map(|rule| {
            serde_json::json!({
                "id": rule.id,
                "description": rule.description,
                "references": rule.references,
            })
        })
        .collect()
}

/// Compute the exit-code marker for a finished run.
pub(crate) fn classify_exit(diagnostics: &[Diagnostic], strict: bool) -> anyhow::Result<()> {
    let error_count = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    if error_count > 0 {
        return Err(anyhow::Error::new(LintFail { count: error_count }));
    }
    if strict {
        let warn_count = diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warn)
            .count();
        if warn_count > 0 {
            return Err(anyhow::Error::new(LintWarnStrict { count: warn_count }));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8PathBuf;
    use dq_exec::diagnostic::Severity as Sev;

    fn diag_with_severity(severity: Sev) -> Diagnostic {
        Diagnostic {
            rule_id: "test.rule".to_owned(),
            severity,
            message: "msg".to_owned(),
            file: Some(Utf8PathBuf::from("x.yaml")),
            line: 1,
            col: 1,
            span: None,
            references: Vec::new(),
            fix: None,
        }
    }

    #[test]
    fn a_file_that_cannot_be_read_is_a_result_of_its_own() {
        let err = anyhow::Error::new(dq_core::Error::Io {
            path: Utf8PathBuf::from("b.yaml"),
            source: std::io::Error::other("no access"),
        });
        let diagnostic = fault_diagnostic(Utf8Path::new("b.yaml"), &err).expect("a result");
        assert_eq!(diagnostic.rule_id, "lint.io");
        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(diagnostic.message, "cannot be read: no access");
        assert_eq!((diagnostic.line, diagnostic.col), (1, 1));
    }

    #[test]
    fn classify_exit_returns_ok_when_no_diagnostics() {
        let res = classify_exit(&[], false);
        assert!(res.is_ok());
    }

    #[test]
    fn classify_exit_returns_lint_fail_for_error_severity() {
        let diags = vec![diag_with_severity(Sev::Error)];
        let err = classify_exit(&diags, false).unwrap_err();
        let fail = err
            .downcast_ref::<LintFail>()
            .expect("error severity must produce LintFail");
        assert_eq!(fail.count, 1);
    }

    #[test]
    fn classify_exit_ignores_warn_without_strict() {
        let diags = vec![diag_with_severity(Sev::Warn), diag_with_severity(Sev::Info)];
        let res = classify_exit(&diags, false);
        assert!(
            res.is_ok(),
            "warn-only without --strict must succeed, got: {res:?}"
        );
    }

    #[test]
    fn classify_exit_returns_warn_strict_under_strict() {
        let diags = vec![diag_with_severity(Sev::Warn)];
        let err = classify_exit(&diags, true).unwrap_err();
        let warn = err
            .downcast_ref::<LintWarnStrict>()
            .expect("warn under --strict must produce LintWarnStrict");
        assert_eq!(warn.count, 1);
    }

    #[test]
    fn classify_exit_error_takes_precedence_over_strict_warn() {
        // When both error and warn are present under --strict, the error
        // marker wins (exit 4 beats exit 1).
        let diags = vec![
            diag_with_severity(Sev::Error),
            diag_with_severity(Sev::Warn),
        ];
        let err = classify_exit(&diags, true).unwrap_err();
        assert!(err.downcast_ref::<LintFail>().is_some());
        assert!(err.downcast_ref::<LintWarnStrict>().is_none());
    }

    #[test]
    fn build_envelope_wraps_in_diagnostics_array() {
        let diags = vec![diag_with_severity(Sev::Error)];
        let envelope = build_envelope(&diags);
        let arr = envelope
            .get("diagnostics")
            .expect("envelope must carry diagnostics")
            .as_array()
            .expect("diagnostics must be an array");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["severity"], "error");
    }
}
