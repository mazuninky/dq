//! `dq fix FILE...` — apply every applicable rule's fix (`fix.ops` / `fix.jq`) to the
//! given files.
//!
//! Pipeline mirrors [`crate::commands::lint_core::run`] up
//! to the evaluator-build step, then forks: instead of collecting
//! diagnostics through a [`crate::output::Reporter`], it builds a
//! [`dq_exec::Fixer`] and dispatches per-file work through
//! [`crate::bulk::run_per_file`].
//!
//! ## Comment preservation
//!
//! Phase 4 of `add-ir-foundation` introduced two paths:
//!
//! - **`fix.ops` (preferred)**: rules emit a JSON Patch array
//!   (`add`/`replace`/`remove`); the patch is applied via
//!   `EditScript::apply` against the parsed [`Document`], which routes
//!   through the per-format `ScalarRenderer` to splice individual byte
//!   ranges. Comments and surrounding whitespace are preserved
//!   byte-for-byte. The handler then writes `doc.original_bytes()` to
//!   disk directly.
//! - **`fix.jq` (legacy, deprecated)**: whole-document jq transform
//!   replaces the document tree, dropping `original_bytes` and the
//!   span map. The handler re-emits via `Format::write_with_options`,
//!   same comment-loss trade-off as `dq set --jq`.
//!
//! `FixOutcome::legacy_jq_applied` distinguishes the two paths: when
//! `false`, `original_bytes` is canonical and goes to disk verbatim;
//! when `true`, the document is re-emitted to recover a renderable
//! byte buffer.
//!
//! ## Write-mode flags
//!
//! - `-i` → atomic in-place write (via [`dq_core::atomic_write::rewrite`]).
//! - `--diff` → unified diff to stdout, no write.
//! - `--check` → exit 1 if any file would be modified, no write. M10
//!   reuses [`crate::error::CheckPending`] (already mapped to exit 1)
//!   rather than introducing a new marker.
//! - `--continue-on-error`, `--parallel`, `--backup` work the same as
//!   for `dq set` / `dq del` / `dq fmt` because the bulk driver is the
//!   same code path.
//!
//! ## Rules that raise
//!
//! A rule whose `match.filter` or `check.jq` raises is skipped for the
//! document, so its fix may be missing: the other rules' fixes are applied
//! and written, and the run ends with exit 3 (see
//! [`crate::commands::rule_errors`]), also under `--check`.
//! `--allow-rule-errors` turns that into a warning.
//!
//! ## Template guard
//!
//! Templated files (Helm / Argo / GitHub Actions) cannot round-trip
//! through the re-emit path. `--allow-templates` and
//! `--raw-template-strings` are explicitly rejected with `InvalidInput`
//! (exit 6), mirroring the `dq set --jq` rejection.

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError};

use camino::{Utf8Path, Utf8PathBuf};
use dq_core::template_guard::TemplateMode;
use dq_core::{Document, Pointer, Segment};
use dq_exec::{Evaluator, FixOutcome, Fixer, LoaderArgs, RuleError, RuleLoader};
use indexmap::IndexSet;

use crate::bulk::{self, FileOp, FileOpResult};
use crate::cli::{Cli, DocSelector, FixArgs};
use crate::commands::io_helpers::{
    checked_index, parse_for_lint, pick_format, read_for_edit, skip_out_of_range,
};
use crate::commands::lint_core::expand_lint_inputs;
use crate::commands::plugin_loader::{self, LoadedPlugins};
use crate::commands::rule_errors::RuleErrors;
use crate::error::{CheckPending, InvalidInput};

/// Run the `dq fix` command.
///
/// # Errors
///
/// - [`InvalidInput`] (exit 6) for inconsistent write flags, template-
///   guard incompatibilities, unknown `--rules` entries, zero-match
///   globs, missing format hints, etc.
/// - [`CheckPending`] (exit 1) when `--check` finds at least one fixable
///   file.
/// - [`crate::error::RuleErrorFail`] (exit 3) when a rule raised before its
///   fix could run and `--allow-rule-errors` is not set. It replaces
///   [`CheckPending`]; a run that failed on a file keeps that error, and the
///   rule errors are still reported.
/// - [`crate::error::BulkPartialFailure`] (exit 7) when
///   `--continue-on-error` finishes with one or more failed files.
/// - [`dq_core::Error::*`] for the usual file-load / write failures.
/// - [`dq_exec::ExecError::FixApply`] (exit 3) for `fix.jq` runtime or
///   wrong-arity errors.
pub fn run(
    cli: &Cli,
    args: &FixArgs,
    input_format: Option<&str>,
    use_color: bool,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    cli.ensure_write_flags_consistent()?;

    // The re-emit path can't preserve template placeholder positions;
    // mirror `dq set --jq`'s rejection.
    if cli.allow_templates {
        return Err(anyhow::Error::new(InvalidInput::new(
            "dq fix is incompatible with --allow-templates: the re-emit path does not preserve template placeholders. Use point-edits for templated files.",
        )));
    }
    if cli.raw_template_strings {
        return Err(anyhow::Error::new(InvalidInput::new(
            "dq fix is incompatible with --raw-template-strings: the re-emit path does not restore template placeholders. Use point-edits for templated files.",
        )));
    }

    tracing::debug!(
        "dq fix routes through Format::write_with_options; comments will be lost in re-emit"
    );

    let expanded = expand_lint_inputs(&args.files)?;
    if expanded.is_empty() {
        // No files to process — nothing to do.
        return Ok(());
    }
    super::io_helpers::check_write_targets(cli, "fix", &expanded, input_format)?;

    // Detect formats up front so the loader can pick which `@std/*`
    // namespaces to auto-bind. Same approach as `dq lint`.
    let mut discovered_formats: IndexSet<String> = IndexSet::new();
    for file in &expanded {
        let fmt = pick_format(file, input_format)?;
        discovered_formats.insert(fmt.name().to_owned());
    }

    let cwd = std::env::current_dir()
        .ok()
        .and_then(|p| Utf8PathBuf::from_path_buf(p).ok())
        .unwrap_or_else(|| Utf8PathBuf::from("."));

    let loader_args = LoaderArgs {
        rules: args.rules.clone(),
        cwd,
        discovered_formats,
        // `dq fix` mirrors `dq lint`'s "no `--rules` ⇒ auto-bind" behaviour:
        // a user running `dq fix file.yaml` expects every applicable rule's
        // autofix to run, not zero rules.
        suppress_auto_bind: false,
    };
    let rulesets = RuleLoader::resolve(&loader_args).map_err(anyhow::Error::new)?;
    let evaluator = Evaluator::new(rulesets).map_err(anyhow::Error::new)?;
    let fixer = Arc::new(Fixer::new(&evaluator));

    // Phase 5 (`add-ir-foundation`): load `--plugins <DIR>` once up front. The
    // shared `Arc<PluginRuntime>` is cloned into every `FixFileOp` so rayon
    // workers reuse the same wasmtime engine. When the flag is absent or the
    // directory contains no `*.wasm` files, `plugins` is `None` and the
    // per-file path skips plugin invocation entirely.
    let plugins: Option<Arc<LoadedPlugins>> = match cli.plugins.as_deref() {
        Some(dir) => {
            let loaded = plugin_loader::load_all(dir)?;
            if loaded.handles.is_empty() {
                None
            } else {
                Some(Arc::new(loaded))
            }
        }
        None => None,
    };

    let op = FixFileOp {
        cli,
        input_format,
        use_color,
        fixer,
        plugins,
        several: expanded.len() > 1,
        allow_rule_errors: args.allow_rule_errors,
        rule_errors: Mutex::default(),
    };

    let result = bulk::run_per_file(expanded.clone(), &op, cli, out);
    let rule_errors = in_file_order(&expanded, op.rule_errors);
    rule_errors.log_fix();
    match (result, rule_errors.failure()) {
        (Ok(()), Some(failure)) => Err(anyhow::Error::new(failure)),
        // "Some files would change" does not answer whether every rule ran.
        (Err(err), Some(failure)) if err.is::<CheckPending>() => Err(anyhow::Error::new(failure)),
        // A file that failed is the run's error, and under
        // `--continue-on-error` its exit 7: a script acts on files that
        // were not written before it acts on a rule.
        (result, _) => result,
    }
}

/// The rule errors the per-file runs collected, in the order of `files` —
/// not the one the workers finished in.
fn in_file_order(
    files: &[Utf8PathBuf],
    by_file: Mutex<HashMap<Utf8PathBuf, Vec<RuleError>>>,
) -> RuleErrors {
    let mut by_file = by_file.into_inner().unwrap_or_else(PoisonError::into_inner);
    let mut rule_errors = RuleErrors::default();
    for file in files {
        for error in by_file.remove(file).unwrap_or_default() {
            rule_errors.record(file, error);
        }
    }
    rule_errors
}

/// Per-file `FileOp` adapter for `dq fix`. Holds an [`Arc<Fixer>`] so
/// rayon workers share the compiled rule engines without cloning every
/// per-rule `JqEngine`.
struct FixFileOp<'a> {
    cli: &'a Cli,
    input_format: Option<&'a str>,
    use_color: bool,
    fixer: Arc<Fixer>,
    /// Loaded `--plugins <DIR>` runtime + handles, shared across rayon
    /// workers via the outer `Arc`. `None` when the flag is absent or the
    /// directory contains no `*.wasm` files.
    plugins: Option<Arc<LoadedPlugins>>,
    /// The run covers several files: one without document `--doc N` is
    /// skipped.
    several: bool,
    /// `--allow-rule-errors`: rule errors are logged as warnings instead of
    /// collected.
    allow_rule_errors: bool,
    /// The rules that raised before their fix could run, by file, filled by
    /// the workers.
    rule_errors: Mutex<HashMap<Utf8PathBuf, Vec<RuleError>>>,
}

impl FixFileOp<'_> {
    /// Apply the rules' fixes to `document`, or to its document `only`.
    fn apply_rules(
        &self,
        path: &Utf8Path,
        document: &mut Document,
        format_name: &str,
        only: Option<usize>,
    ) -> anyhow::Result<FixOutcome> {
        if self.allow_rule_errors {
            return self
                .fixer
                .apply_to(path, document, format_name, only)
                .map_err(anyhow::Error::new);
        }
        let mut raised = Vec::new();
        let outcome = self
            .fixer
            .apply_reporting(path, document, format_name, only, &mut raised);
        if !raised.is_empty() {
            self.rule_errors
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(path.to_owned())
                .or_default()
                .append(&mut raised);
        }
        outcome.map_err(anyhow::Error::new)
    }
}

impl<'a> FileOp for FixFileOp<'a> {
    fn apply(&self, path: &Utf8Path) -> anyhow::Result<FileOpResult> {
        // Read the bytes once — for the diff renderer below too, and
        // stdin cannot be read twice; parse them as the lint path does so
        // YAML / JSON pick up the span-aware parsers (otherwise
        // `EditScript::apply` would fail with `WriteUnavailable` against a
        // value-only `Document`).
        let format = pick_format(path, self.input_format)?;
        let (original_bytes, original) = read_for_edit(path)?;
        let mut document = parse_for_lint(path, format, &original_bytes, TemplateMode::Guard)?;
        // A multi-document stream is fixed one document at a time, and
        // written back with every document; `--doc N` fixes document N
        // alone.
        let only = match self.cli.doc {
            Some(DocSelector::Index(index)) => {
                match skip_out_of_range(checked_index(&document, index, path), self.several)? {
                    Ok(index) => Some(index),
                    Err(reason) => return Ok(FileOpResult::Skipped(reason)),
                }
            }
            Some(DocSelector::All) | None => None,
        };

        let outcome = self.apply_rules(path, &mut document, format.name(), only)?;

        // Audit log — visible at `-v` (info) verbosity. The check path
        // also benefits from this so users see what would change.
        log_outcome(path, &outcome);

        // Phase 5 of `add-ir-foundation`: after the rule-engine fixer
        // finishes, give every loaded plugin a chance to contribute its
        // own `EditScript`. Plugin scripts are applied AFTER all
        // rule-based fixes; if a script fails to apply (e.g. format
        // mismatch — the script targets pointers that no longer exist
        // post-rule-fix), we log a warning and skip rather than aborting,
        // mirroring the existing rule-fixer's idempotency-failure
        // semantics. Plugin INVOCATION errors (PluginError) propagate so
        // the exit-code mapper can route via `kind_name()`.
        let mut plugin_fixed = false;
        if let Some(loaded) = self.plugins.as_ref()
            && let Some(runtime) = loaded.runtime.as_ref()
        {
            for handle in &loaded.handles {
                let mut slots = document_slots(&document, only);
                let mut at = 0;
                while let Some(&slot) = slots.get(at) {
                    at += 1;
                    // The plugin sees one document of a stream as a document
                    // of its own; its script then applies below that
                    // document's `/N`.
                    let script = match slot {
                        None => runtime
                            .invoke_fix(handle, &document.as_ir())
                            .map_err(anyhow::Error::new)?,
                        Some(index) => {
                            let Some(part) = document
                                .stream_documents()
                                .and_then(|parts| parts.into_iter().nth(index))
                            else {
                                continue;
                            };
                            runtime
                                .invoke_fix(handle, &part.as_ir())
                                .map_err(anyhow::Error::new)?
                                .under(&Pointer::new(vec![Segment::Key(index.to_string())]))
                        }
                    };
                    if script.is_noop() {
                        continue;
                    }
                    if let Some(why) = unappliable_removal(&script, slot) {
                        tracing::warn!(path = %path, "plugin EditScript {why}; skipping");
                        continue;
                    }
                    let documents = document.values().map_or(1, <[_]>::len);
                    match script.apply(&mut document) {
                        Ok(()) => {
                            plugin_fixed = true;
                        }
                        Err(e) => {
                            // The feature-disabled `PluginHandle` stub does not
                            // expose `rule_id()`, so we keep the warning
                            // log path-keyed. The path uniquely identifies the
                            // file under fix; per-plugin attribution is
                            // recoverable from the load order printed at -vv.
                            tracing::warn!(
                                path = %path,
                                error = %e,
                                "plugin EditScript failed to apply; skipping",
                            );
                        }
                    }
                    // `remove ""` took the document out of its stream: the
                    // next one moved into its place, and a stream down to
                    // one document is a document of its own.
                    if only.is_none()
                        && let Some(index) = slot
                        && document.values().map_or(1, <[_]>::len) != documents
                    {
                        slots = match document.values() {
                            Some(left) => (index..left.len()).map(Some).collect(),
                            None if index == 0 => vec![None],
                            None => Vec::new(),
                        };
                        at = 0;
                    }
                }
            }
        }

        if !outcome.fixed && !plugin_fixed {
            return Ok(FileOpResult::Unchanged);
        }

        // Phase 4: choose the output path based on which engine ran.
        //
        // - Only `fix.ops` (rule-engine) and/or plugin EditScripts ran →
        //   `document.original_bytes()` is the canonical post-fix byte
        //   buffer; comments are preserved.
        // - A `fix.jq` ran and left a value-only document (no spans, no
        //   `original_bytes`) → re-emit through the format writer, same
        //   trade-off as `dq set --jq`. In a YAML stream a `fix.jq`
        //   normally rewrites only its own document inside
        //   `original_bytes`, which then stay canonical.
        let final_bytes = if outcome.legacy_jq_applied && document.original_bytes().is_empty() {
            let mut buf = Vec::new();
            format
                .write_with_options(&document, &mut buf, &self.cli.write_options())
                .map_err(anyhow::Error::new)?;
            buf
        } else {
            document.original_bytes().to_vec()
        };

        // The guard let the file's templates through: what is written must
        // hold every template of the fixed data as the same string, and
        // still read the same with its templates as placeholders — a
        // `fix.jq` re-emit or a rewritten format goes through the writer.
        if dq_core::template_guard::detect_templates(&original_bytes).is_some() {
            dq_core::template_guard::check_templates_kept(
                document.value(),
                &[],
                &original_bytes,
                false,
                &final_bytes,
                |b| super::io_helpers::parse_for_edit(format, b),
            )
            .map_err(anyhow::Error::new)?;
        }

        let diff = if self.cli.diff {
            let original_str = String::from_utf8_lossy(&original_bytes);
            let modified_str = String::from_utf8_lossy(&final_bytes);
            Some(crate::diff::render_unified(
                &original_str,
                &modified_str,
                path.as_str(),
                self.use_color,
            ))
        } else {
            None
        };

        Ok(FileOpResult::Modified {
            output_bytes: final_bytes,
            diff,
            original,
        })
    }
}

/// The documents a plugin fixes in `document`: `[None]` (the whole file)
/// for a file that is not a stream, otherwise `Some(index)` for every
/// document of the stream, or for `only` alone.
fn document_slots(document: &Document, only: Option<usize>) -> Vec<Option<usize>> {
    match (document.values(), only) {
        (Some(_), Some(index)) => vec![Some(index)],
        (Some(values), None) => (0..values.len()).map(Some).collect(),
        (None, _) => vec![None],
    }
}

/// Why a plugin's `script` that removes its document (`remove ""`, below
/// `/N` in a stream) cannot be applied to the document in `slot`: a file
/// that is no stream would be emptied, and ops after the removal would
/// edit the document that moves into its place. `None` when it can be.
fn unappliable_removal(script: &dq_core::EditScript, slot: Option<usize>) -> Option<&'static str> {
    let document = match slot {
        None => Pointer::new(Vec::new()),
        Some(index) => Pointer::new(vec![Segment::Key(index.to_string())]),
    };
    let ops = script.ops();
    let at = ops
        .iter()
        .position(|op| matches!(op, dq_core::EditOp::Remove { path } if *path == document))?;
    if slot.is_none() {
        Some("would remove the whole file")
    } else if at + 1 < ops.len() {
        Some("removes its document and then runs more ops")
    } else {
        None
    }
}

/// Audit log entry — info level so `-v` users see which fixes ran.
fn log_outcome(path: &Utf8Path, outcome: &FixOutcome) {
    tracing::info!(
        path = %path,
        applied = ?outcome.applied_rules,
        skipped_non_idempotent = ?outcome.skipped_non_idempotent,
        "dq fix",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::io::Write;
    use tempfile::NamedTempFile;

    // Returns a `TempPath` (not a `NamedTempFile`) so the underlying `File`
    // handle is released after writing. Required for Windows: production
    // atomic-write uses `MoveFileEx` which fails with `Access is denied` if
    // the target is still held open elsewhere in the same process.
    fn write_yaml(content: &str) -> tempfile::TempPath {
        let mut tmp = NamedTempFile::with_suffix(".yaml").expect("tempfile");
        tmp.write_all(content.as_bytes()).expect("write");
        tmp.into_temp_path()
    }

    /// Write an inline rule YAML to disk so we can pass it via
    /// `--rules <path>`. Returns the tempfile (kept alive by the
    /// caller) and its UTF-8 path.
    fn write_rule(yaml: &str) -> (NamedTempFile, Utf8PathBuf) {
        let mut rule_tmp = NamedTempFile::with_suffix(".yml").expect("rule tmp");
        rule_tmp.write_all(yaml.as_bytes()).expect("write");
        let path = Utf8PathBuf::from_path_buf(rule_tmp.path().to_path_buf()).expect("UTF-8 path");
        (rule_tmp, path)
    }

    /// A canonical "always-fires + idempotent fix" rule used by several
    /// happy-path tests below. The fix sets `.fixed = true`; the check
    /// only fires when `.fixed` is not already true so the second
    /// invocation is a no-op (proves idempotency).
    const SET_FIXED_RULE: &str = r#"
id: test.set-fixed
description: ensure .fixed is true
severity: warn
match:
  format: yaml
check:
  jq: 'select(.fixed != true) | .'
  message: 'not fixed'
fix:
  jq: '.fixed = true'
"#;

    #[test]
    fn fix_with_inline_rule_writes_diff_to_stdout() {
        let (_rule_tmp, rule_path) = write_rule(SET_FIXED_RULE);
        let doc_tmp = write_yaml("name: x\n");
        let path = Utf8PathBuf::from_path_buf(doc_tmp.to_path_buf()).expect("UTF-8 path");

        let cli = Cli::try_parse_from([
            "dq",
            "--diff",
            "fix",
            "--rules",
            rule_path.as_str(),
            path.as_str(),
        ])
        .expect("clap parse");
        let args = FixArgs {
            files: vec![path.clone()],
            rules: vec![rule_path.to_string()],
            allow_rule_errors: false,
        };
        let mut out: Vec<u8> = Vec::new();
        run(&cli, &args, None, false, &mut out).expect("--diff fix should succeed");
        let s = String::from_utf8(out).unwrap();
        assert!(
            s.contains("+fixed: true") || s.contains("+ fixed: true") || s.contains("fixed: true"),
            "expected fix in diff output, got:\n{s}",
        );
        // File on disk untouched in --diff mode.
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert_eq!(on_disk, "name: x\n");
    }

    #[test]
    fn fix_with_inline_rule_returns_check_pending_under_check_flag() {
        let (_rule_tmp, rule_path) = write_rule(SET_FIXED_RULE);
        let doc_tmp = write_yaml("name: x\n");
        let path = Utf8PathBuf::from_path_buf(doc_tmp.to_path_buf()).expect("UTF-8 path");

        let cli = Cli::try_parse_from([
            "dq",
            "--check",
            "fix",
            "--rules",
            rule_path.as_str(),
            path.as_str(),
        ])
        .expect("clap parse");
        let args = FixArgs {
            files: vec![path.clone()],
            rules: vec![rule_path.to_string()],
            allow_rule_errors: false,
        };
        let mut out: Vec<u8> = Vec::new();
        let err = run(&cli, &args, None, false, &mut out)
            .expect_err("--check must error when fixes are pending");
        let pending = err
            .downcast_ref::<CheckPending>()
            .expect("expected CheckPending marker so exit code is 1");
        assert_eq!(pending.count, 1);
        // File untouched.
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert_eq!(on_disk, "name: x\n");
    }

    #[test]
    fn fix_writes_in_place_with_i_flag() {
        let (_rule_tmp, rule_path) = write_rule(SET_FIXED_RULE);
        let doc_tmp = write_yaml("name: x\n");
        let path = Utf8PathBuf::from_path_buf(doc_tmp.to_path_buf()).expect("UTF-8 path");

        let cli = Cli::try_parse_from([
            "dq",
            "-i",
            "fix",
            "--rules",
            rule_path.as_str(),
            path.as_str(),
        ])
        .expect("clap parse");
        let args = FixArgs {
            files: vec![path.clone()],
            rules: vec![rule_path.to_string()],
            allow_rule_errors: false,
        };
        let mut out: Vec<u8> = Vec::new();
        run(&cli, &args, None, false, &mut out).expect("-i fix should succeed");
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(
            on_disk.contains("fixed: true"),
            "expected .fixed = true on disk, got:\n{on_disk}",
        );
        assert!(
            on_disk.contains("name: x"),
            "expected name preserved, got:\n{on_disk}",
        );
    }

    #[test]
    fn fix_rejects_allow_templates() {
        // `dq fix --allow-templates` cannot round-trip — reject up
        // front with InvalidInput (exit 6). Mirrors the `dq set --jq`
        // rejection in `set.rs`.
        let (_rule_tmp, rule_path) = write_rule(SET_FIXED_RULE);
        let doc_tmp = write_yaml("name: x\n");
        let path = Utf8PathBuf::from_path_buf(doc_tmp.to_path_buf()).expect("UTF-8 path");

        let cli = Cli::try_parse_from([
            "dq",
            "--allow-templates",
            "-i",
            "fix",
            "--rules",
            rule_path.as_str(),
            path.as_str(),
        ])
        .expect("clap parse");
        let args = FixArgs {
            files: vec![path],
            rules: vec![rule_path.to_string()],
            allow_rule_errors: false,
        };
        let mut out: Vec<u8> = Vec::new();
        let err = run(&cli, &args, None, false, &mut out)
            .expect_err("--allow-templates must be rejected");
        assert!(
            err.downcast_ref::<InvalidInput>().is_some(),
            "rejection must carry InvalidInput, got: {err:?}",
        );
        let msg = err.to_string();
        assert!(
            msg.contains("--allow-templates"),
            "error must name --allow-templates, got: {msg}",
        );
    }

    #[test]
    fn fix_rejects_raw_template_strings() {
        let (_rule_tmp, rule_path) = write_rule(SET_FIXED_RULE);
        let doc_tmp = write_yaml("name: x\n");
        let path = Utf8PathBuf::from_path_buf(doc_tmp.to_path_buf()).expect("UTF-8 path");

        let cli = Cli::try_parse_from([
            "dq",
            "--raw-template-strings",
            "-i",
            "fix",
            "--rules",
            rule_path.as_str(),
            path.as_str(),
        ])
        .expect("clap parse");
        let args = FixArgs {
            files: vec![path],
            rules: vec![rule_path.to_string()],
            allow_rule_errors: false,
        };
        let mut out: Vec<u8> = Vec::new();
        let err = run(&cli, &args, None, false, &mut out)
            .expect_err("--raw-template-strings must be rejected");
        assert!(err.downcast_ref::<InvalidInput>().is_some());
        assert!(err.to_string().contains("--raw-template-strings"));
    }

    #[test]
    fn fix_with_no_matching_rules_returns_unchanged() {
        // Inline rule is report-only (no `fix:`). The handler must
        // succeed with no writes and leave the file alone.
        let report_only = r#"
id: test.report-only
description: no fix
severity: warn
match:
  format: yaml
check:
  jq: '.'
  message: 'fires'
"#;
        let (_rule_tmp, rule_path) = write_rule(report_only);
        let doc_tmp = write_yaml("name: x\n");
        let path = Utf8PathBuf::from_path_buf(doc_tmp.to_path_buf()).expect("UTF-8 path");

        let cli = Cli::try_parse_from([
            "dq",
            "-i",
            "fix",
            "--rules",
            rule_path.as_str(),
            path.as_str(),
        ])
        .expect("clap parse");
        let args = FixArgs {
            files: vec![path.clone()],
            rules: vec![rule_path.to_string()],
            allow_rule_errors: false,
        };
        let mut out: Vec<u8> = Vec::new();
        run(&cli, &args, None, false, &mut out).expect("no-fix run should succeed");
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert_eq!(on_disk, "name: x\n");
    }

    #[test]
    fn fix_default_stdout_path_emits_full_doc() {
        // Without -i / --diff / --check, the bulk driver writes the
        // resulting bytes to stdout (single-file path).
        let (_rule_tmp, rule_path) = write_rule(SET_FIXED_RULE);
        let doc_tmp = write_yaml("name: x\n");
        let path = Utf8PathBuf::from_path_buf(doc_tmp.to_path_buf()).expect("UTF-8 path");

        let cli = Cli::try_parse_from(["dq", "fix", "--rules", rule_path.as_str(), path.as_str()])
            .expect("clap parse");
        let args = FixArgs {
            files: vec![path.clone()],
            rules: vec![rule_path.to_string()],
            allow_rule_errors: false,
        };
        let mut out: Vec<u8> = Vec::new();
        run(&cli, &args, None, false, &mut out).expect("fix should succeed");
        let s = String::from_utf8(out).unwrap();
        assert!(
            s.contains("fixed: true"),
            "expected fix in output, got:\n{s}"
        );
        // File on disk untouched.
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert_eq!(on_disk, "name: x\n");
    }
}
