//! Composite-rule runtime — Phase 4 of `add-validation-and-extended-formats`.
//!
//! A composite rule has the shape `check.extract: <jq>` +
//! `check.nested: <Rule>`: the runtime evaluates `extract` against the
//! input IR to produce an array of `{value, format, anchor}` items, parses
//! each `value` according to the per-item `format`, recursively runs the
//! `nested` rule against the parsed sub-document, and projects the
//! resulting diagnostics back to outer-file coordinates via the `anchor`
//! pointer + the outer IR's `inline_offset_for` / `line_col_for` lookup
//! chain (per design D3).
//!
//! The recursion bound is enforced by [`MAX_EXTRACT_DEPTH`] (`= 4`); the
//! [`crate::Evaluator::with_max_extract_depth`] builder method overrides
//! it for unit tests only — the constant is otherwise non-configurable
//! from rule YAML.
//!
//! ## Compile-time work
//!
//! [`compile_composite`] runs once per composite rule at
//! `Evaluator::new`. It compiles the `extract` jq expression and
//! recursively compiles the `nested` rule into a [`CompiledRule`] sitting
//! behind a `Box`. Compile errors land as [`crate::ExecError::RuleCompile`]
//! tagged with the offending rule id; recursion that would exceed
//! [`MAX_EXTRACT_DEPTH`] at compile time surfaces as
//! [`crate::ExecError::CompositeDepthExceeded`].
//!
//! ## Runtime work
//!
//! [`run_composite`] is the per-evaluate entry point. It does six things,
//! in order:
//!
//! 1. Run the compiled `extract` jq filter against the outer IR's
//!    serde-json shape; require exactly one output that is an array
//!    (`ExecError::CompositeExtractNotArray` otherwise — surfaced as a
//!    parse-failed diagnostic so the rule continues with the next file).
//! 2. For each item: validate the `{value, format, anchor}` shape
//!    (`ExecError::CompositeExtractMalformed` on missing field;
//!    `ExecError::CompositeExtractUnknownFormat` on unrecognised format).
//! 3. Look up the format's parser via [`dq_core::by_name`] and call
//!    `parse(value.as_bytes())`. Parse failure → emit a
//!    `<outer-rule>.parse-failed` diagnostic anchored at the outer
//!    coordinates and continue with the next item.
//! 4. Build the inner IR from the parsed [`dq_core::Document`] and
//!    recursively call the inner evaluator.
//! 5. Project each inner diagnostic's `(line, col)` back to the outer
//!    file via the formula in design D3.
//! 6. Prefix every projected diagnostic's message with the outer
//!    `message` template so users see `<outer message>: <inner message>`.
//!
//! The `except` entries of the outermost rule are tried where a finding is
//! made, on the nested rule's violation; the findings they cover are projected
//! like the others. A parse failure has no violation value, so only an entry
//! without `where` covers it, and the diagnostics about the rule itself
//! (`composite-*`) are pushed past the entries.

use std::collections::HashMap;
use std::sync::Arc;

use camino::Utf8Path;

use dq_core::{FormatTag, Pointer};
use dq_transform::JqEngine;

use crate::diagnostic::{Diagnostic, Severity};
use crate::error::{ExecError, Result};
use crate::evaluator::{CompiledRule, Evaluation, JqCache, RuleReach, compile_rule_to_depth};
use crate::exceptions::{ExceptionRun, SuppressedFinding};
use crate::finding_limit::MORE;
use crate::rule::Rule;
use crate::rule_input::RuleInput;
use crate::ruleset::RuleSource;

/// Hard recursion bound for composite-rule evaluation, counted from the
/// outermost rule (depth 0).
///
/// Per design D7: 4 levels covers every realistic case (yaml-in-md,
/// yaml-in-helm-template-in-yaml-in-md, …). Hardcoded — the
/// [`crate::Evaluator::with_max_extract_depth`] builder method overrides
/// the limit for unit tests only and is intentionally not exposed via the
/// rule YAML or the CLI.
pub(crate) const MAX_EXTRACT_DEPTH: usize = 4;

/// One compiled composite check, cached on the per-rule
/// [`CompiledRule`] alongside its outer-rule metadata.
///
/// Cloning is cheap: the inner [`CompiledRule`] sits behind a `Box`, but
/// the surrounding [`crate::Evaluator`] wraps every compiled rule in
/// [`Arc`] so the runtime never needs to clone the box itself.
pub(crate) struct CompiledCompositeCheck {
    /// Compiled `extract` jq expression — produced once at
    /// [`crate::Evaluator::new`]. Shared via [`Arc`] so two composite
    /// rules with the same `extract` expression amortise one compile,
    /// driven by the [`crate::evaluator::JqCache`].
    pub(crate) extract: Arc<JqEngine>,
    /// Recursively compiled inner rule. May itself be a `Jq` / `Schema` /
    /// `SchemaFile` / `Composite` — recursion is bounded by
    /// [`MAX_EXTRACT_DEPTH`] at compile time as well as at runtime.
    pub(crate) nested: Box<CompiledRule>,
    /// Required outer-rule message template — prepended to every
    /// projected inner diagnostic's message and to per-item parse-failed
    /// diagnostics. Stored as the raw string; the template renderer is
    /// not used here because the outer message has no per-violation
    /// substitutions to bind against (the violation lives inside the
    /// recursive evaluation).
    pub(crate) message_prefix: String,
}

impl std::fmt::Debug for CompiledCompositeCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledCompositeCheck")
            .field("message_prefix", &self.message_prefix)
            .field("nested_rule_id", &self.nested.rule.id)
            .finish_non_exhaustive()
    }
}

/// Compile a composite [`Check::Composite`] payload into a
/// [`CompiledCompositeCheck`] at `Evaluator::new` time.
///
/// `outer_rule_id` flows into [`ExecError::RuleCompile`] / depth-exceeded
/// errors so the user sees which rule blew up. `current_depth` is the
/// recursion depth of the outer rule (0 for top-level rules; 1 for the
/// `nested` rule of a top-level composite; …); when it equals or exceeds
/// `max_depth` the function returns
/// [`ExecError::CompositeDepthExceeded`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_composite(
    outer_rule_id: &str,
    extract: &str,
    nested: &Rule,
    message: &str,
    source: &RuleSource,
    current_depth: usize,
    max_depth: usize,
    cache: &mut JqCache,
) -> Result<CompiledCompositeCheck> {
    if current_depth >= max_depth {
        return Err(ExecError::CompositeDepthExceeded {
            rule_id: outer_rule_id.to_owned(),
            depth: current_depth,
            max: max_depth,
        });
    }
    // Cache the `extract` jq expression alongside the rest of the
    // rule's filters — two composite rules with the same `extract`
    // share one `JqEngine` instance via Arc-refcount.
    let extract_engine = {
        if let Some(engine) = cache.get(extract) {
            Arc::clone(engine)
        } else {
            let engine =
                Arc::new(
                    JqEngine::compile(extract).map_err(|err| ExecError::RuleCompile {
                        rule_id: outer_rule_id.to_owned(),
                        source: err,
                    })?,
                );
            cache.insert(extract.to_string(), Arc::clone(&engine));
            engine
        }
    };
    // Recursively compile the nested rule. The depth+1 here mirrors the
    // runtime depth counter: the outer compile reaches `nested` at
    // `current_depth + 1`. If the nested rule is itself composite,
    // `compile_composite` runs again with the bumped depth and the same
    // `max_depth`, so the entire chain is bounded by a single threshold.
    let compiled_nested =
        compile_rule_to_depth(nested.clone(), source, current_depth + 1, max_depth, cache)?;
    Ok(CompiledCompositeCheck {
        extract: extract_engine,
        nested: Box::new(compiled_nested),
        message_prefix: message.to_owned(),
    })
}

/// Run a compiled composite check against `(path, ir)`, appending one or
/// more [`Diagnostic`]s to `out`.
///
/// The function never returns `Result`: per spec scenario "Multiple
/// extracted items, partial failure" composite errors are surfaced as
/// per-item diagnostics so the rule keeps going. Hard runtime errors
/// (extract returned a non-array, item missing a required field, unknown
/// format) become diagnostics tagged with `rule_id =
/// "<outer-id>.composite-error"` and `severity = error`. Per-item parse
/// failures land at `rule_id = "<outer-id>.parse-failed"`. Inner
/// diagnostics keep their original `rule_id` (the spec contract: composite
/// rules carry the nested rule's id; the outer message is a prefix on
/// inner messages).
///
/// Depth-exceeded errors at runtime emit a `composite-depth-exceeded`
/// diagnostic and return immediately — this branch should only fire when
/// the test override drops `max_depth` below the compile-time bound.
///
/// Returns how far the outer rule got: [`RuleReach::Checked`] when every item
/// was gone through, [`RuleReach::Raised`] when the nested rule raised on
/// one, [`RuleReach::ExtractFailed`] when there was no array of items. An
/// item that was not checked, at any depth, is noted in `exceptions`
/// ([`ExceptionRun::mark_partial`]).
// Crate-internal entry point with the same plural-context surface as
// the existing `evaluate_one_rule_at_depth` (rule, path, ir, depth
// budget, output buffer). Bundling the arguments into a struct
// adds indirection without removing any of them; the alternative would
// force every caller to assemble a tagged context type per evaluation.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_composite(
    outer_rule: &CompiledRule,
    composite: &CompiledCompositeCheck,
    path: &Utf8Path,
    input: &RuleInput<'_>,
    current_depth: usize,
    max_depth: usize,
    exceptions: &mut ExceptionRun<'_>,
    out: &mut Evaluation,
) -> RuleReach {
    let ir = input.ir();
    let outer_id = outer_rule.rule.id.as_str();
    if current_depth >= max_depth {
        let error = error_diagnostic(
            outer_rule,
            path,
            ir,
            format!(
                "composite recursion exceeded depth bound (depth={current_depth}, max={max_depth})"
            ),
            "composite-depth-exceeded",
        );
        out.record_uncovered(error, exceptions);
        return RuleReach::ExtractFailed;
    }

    let extract_outputs = match input.run(&composite.extract) {
        Ok(o) => o,
        Err(err) => {
            tracing::warn!(
                rule_id = %outer_id,
                error = %err,
                "composite extract jq raised a runtime error; emitting composite-error diagnostic",
            );
            let error = error_diagnostic(
                outer_rule,
                path,
                ir,
                format!("composite extract jq runtime error: {err}"),
                "composite-error",
            );
            out.record_uncovered(error, exceptions);
            return RuleReach::ExtractFailed;
        }
    };
    let array = match extract_outputs.as_slice() {
        [dq_core::Value::Array(items)] => items,
        [other] => {
            tracing::warn!(
                rule_id = %outer_id,
                shape = %describe_value_shape(other),
                "composite extract did not return an array",
            );
            let error = error_diagnostic(
                outer_rule,
                path,
                ir,
                "composite extract did not return an array".to_owned(),
                "composite-extract-not-array",
            );
            out.record_uncovered(error, exceptions);
            return RuleReach::ExtractFailed;
        }
        [] => {
            tracing::warn!(
                rule_id = %outer_id,
                "composite extract produced empty stream; expected one array",
            );
            let error = error_diagnostic(
                outer_rule,
                path,
                ir,
                "composite extract produced no outputs (expected exactly one array)".to_owned(),
                "composite-extract-not-array",
            );
            out.record_uncovered(error, exceptions);
            return RuleReach::ExtractFailed;
        }
        [_, _, ..] => {
            let count = extract_outputs.len();
            tracing::warn!(
                rule_id = %outer_id,
                count,
                "composite extract produced multiple outputs; expected exactly one array",
            );
            let error = error_diagnostic(
                outer_rule,
                path,
                ir,
                format!("composite extract produced {count} outputs (expected exactly one array)"),
                "composite-extract-not-array",
            );
            out.record_uncovered(error, exceptions);
            return RuleReach::ExtractFailed;
        }
    };

    // Items of one anchor share its position: finding it reads every line
    // of the content there.
    let mut anchors = HashMap::new();
    let mut reach = RuleReach::Checked;
    for item in array {
        let nested = process_extract_item(
            outer_rule,
            composite,
            path,
            ir,
            &mut anchors,
            item,
            current_depth,
            max_depth,
            exceptions,
            out,
        );
        match nested {
            Some(RuleReach::Raised) => {
                reach = RuleReach::Raised;
                exceptions.mark_partial();
            }
            None | Some(RuleReach::ExtractFailed) => exceptions.mark_partial(),
            Some(_) => {}
        }
    }
    reach
}

/// Process one item from the extract result array — validate its shape,
/// look up the format, parse `value`, and either emit a parse-failed
/// diagnostic or recurse into the nested rule. Returns how far the nested
/// rule got, or `None` for an item it was not given: one of a wrong shape, or
/// a text that does not parse.
#[allow(clippy::too_many_arguments)]
fn process_extract_item<'i>(
    outer_rule: &CompiledRule,
    composite: &CompiledCompositeCheck,
    path: &Utf8Path,
    outer_ir: &dq_core::Ir<'_>,
    anchors: &mut HashMap<&'i str, AnchorPosition>,
    item: &'i dq_core::Value,
    current_depth: usize,
    max_depth: usize,
    exceptions: &mut ExceptionRun<'_>,
    out: &mut Evaluation,
) -> Option<RuleReach> {
    let outer_id = outer_rule.rule.id.as_str();
    let map = match item {
        dq_core::Value::Map(m) => m,
        _ => {
            tracing::warn!(
                rule_id = %outer_id,
                shape = %describe_value_shape(item),
                "composite extract item is not an object",
            );
            let error = error_diagnostic(
                outer_rule,
                path,
                outer_ir,
                "composite extract item is not an object".to_owned(),
                "composite-extract-malformed",
            );
            out.record_uncovered(error, exceptions);
            return None;
        }
    };
    let fields = ["value", "format", "anchor"].map(|field| string_field(map, field));
    let [value_str, format_str, anchor_str] = match fields {
        [Ok(value), Ok(format), Ok(anchor)] => [value, format, anchor],
        fields => {
            let message = fields
                .into_iter()
                .find_map(std::result::Result::err)
                .unwrap_or_default();
            let error = error_diagnostic(
                outer_rule,
                path,
                outer_ir,
                message,
                "composite-extract-malformed",
            );
            out.record_uncovered(error, exceptions);
            return None;
        }
    };

    if FormatTag::from_name(format_str).is_none() {
        let error = error_diagnostic(
            outer_rule,
            path,
            outer_ir,
            format!("composite extract item names unknown format `{format_str}`"),
            "composite-extract-unknown-format",
        );
        out.record_uncovered(error, exceptions);
        return None;
    }
    let parser = match dq_core::by_name(format_str) {
        Some(p) => p,
        None => {
            // FormatTag::from_name accepted the name but no parser is
            // registered — defensive catch (e.g. feature-gated format
            // disabled at build time). Surfaced as an unknown-format
            // diagnostic so the user gets the same actionable message.
            let error = error_diagnostic(
                outer_rule,
                path,
                outer_ir,
                format!(
                    "composite extract item names format `{format_str}` with no registered parser"
                ),
                "composite-extract-unknown-format",
            );
            out.record_uncovered(error, exceptions);
            return None;
        }
    };

    // Resolve outer anchor coordinates up front — used for both the
    // parse-failed branch and the projected-diagnostic branch.
    let anchor_position = anchors
        .entry(anchor_str)
        .or_insert_with(|| resolve_anchor_position(outer_id, outer_ir, anchor_str));

    let inner_doc = match parser.parse(value_str.as_bytes()) {
        Ok(doc) => doc,
        Err(err) => {
            // Parse failure: emit a `<outer>.parse-failed` diagnostic
            // anchored at the outer coordinates. Per spec scenario
            // "Inner-format parse failure becomes outer-rule diagnostic"
            // we do NOT recurse into `nested` for this item.
            // The outer document of a nested composite rule is itself a
            // part of the file: its positions are not the file's.
            let severity = outer_rule.rule.parse_failed_severity;
            out.record_finding(severity, None, exceptions, |_| {
                let text = in_outer_context(&err, |line, col| {
                    (current_depth == 0)
                        .then(|| anchor_position.locate(outer_ir.bytes(), value_str, line, col))
                        .flatten()
                });
                let message = crate::evaluator::prefixed(
                    &composite.message_prefix,
                    &format!("{format_str} parse failed: {text}"),
                );
                // A parse error that knows where it is lands there, projected
                // onto the outer file the way a nested diagnostic is; one that
                // does not lands on the anchor.
                let (line, col) = match err.place() {
                    Some((line, col)) => anchor_position.project(line, col),
                    None => (anchor_position.line, anchor_position.col),
                };
                Diagnostic {
                    rule_id: format!("{outer_id}.parse-failed"),
                    severity,
                    message,
                    file: Some(path.to_path_buf()),
                    line,
                    col,
                    references: outer_rule.rule.references.clone(),
                }
            });
            return None;
        }
    };

    // Build the inner IR from the parsed Document and run the nested
    // rule's evaluation. The nested rule is bounded by depth+1.
    let inner_input = RuleInput::new(inner_doc.as_ir());
    let inner_format = parser.name();

    let mut inner_evaluation = out.empty_like();
    let nested_reach = crate::evaluator::evaluate_one_rule_at_depth(
        &composite.nested,
        path,
        &inner_input,
        inner_format,
        current_depth + 1,
        max_depth,
        exceptions,
        &mut inner_evaluation,
    );
    // A nested rule that raised is reported under its own id, as a
    // top-level rule would be.
    out.rule_errors.append(&mut inner_evaluation.rule_errors);

    // Project every inner finding onto outer-file coordinates and
    // prepend the outer message prefix.
    let project = |inner: Diagnostic| {
        let (projected_line, projected_col) = anchor_position.project(inner.line, inner.col);
        // That of the limit is the outer rule's already.
        let projected_message = if inner.message == MORE {
            inner.message
        } else {
            crate::evaluator::prefixed(&composite.message_prefix, &inner.message)
        };
        Diagnostic {
            rule_id: inner.rule_id,
            severity: inner.severity,
            message: projected_message,
            file: inner.file.or_else(|| Some(path.to_path_buf())),
            line: projected_line,
            col: projected_col,
            references: inner.references,
        }
    };
    out.diagnostics
        .extend(inner_evaluation.diagnostics.into_iter().map(project));
    out.suppressed
        .extend(
            inner_evaluation
                .suppressed
                .into_iter()
                .map(|covered| SuppressedFinding {
                    diagnostic: project(covered.diagnostic),
                    reason: covered.reason,
                }),
        );
    Some(nested_reach)
}

/// Outer anchor position resolved from an `anchor` pointer string.
///
/// `span_line` / `span_col` come from [`dq_core::Ir::line_col_for`];
/// `inline_col` comes from [`dq_core::Ir::inline_offset_for`]. All three
/// are `Option` because the anchor pointer may be empty (`""` — the
/// document root) or may not have an entry among its positions (in
/// which case the projection falls back to inner coordinates and emits a
/// `tracing::warn!`).
struct AnchorPosition {
    /// 1-based line for the diagnostic. Defaults to 1 when no span is
    /// known — that matches the behaviour of every other diagnostic
    /// emitter (schema, jq) when the IR has no source bytes.
    line: u32,
    /// 1-based column for the diagnostic. Defaults to 1 when no span
    /// is known.
    col: u32,
    /// `Some(span_line)` when [`dq_core::Ir::line_col_for`] resolved the
    /// anchor — used to compute `final_line = span_line + inner_line - 1`.
    span_line: Option<u32>,
    /// `Some(span_col)` when [`dq_core::Ir::line_col_for`] resolved the
    /// anchor — used as the column-projection base when no
    /// inline-offset is available.
    span_col: Option<u32>,
    /// `Some(col)` when the anchor pointer has an associated
    /// [`dq_core::InlineBaseline`] — used as the column-projection base
    /// for inner_line == 1.
    inline_col: Option<u32>,
    /// The column each content line starts at, where a line may start left
    /// of `inline_col` ([`dq_core::Ir::inline_line_cols_for`]); `[n]` is
    /// inner line `n + 1`. Empty when every line starts at `inline_col`.
    inline_line_cols: Vec<u32>,
}

impl AnchorPosition {
    /// Project an inner-document `(line, col)` onto the outer file.
    ///
    /// The line counts from the anchor's span line when there is one. The
    /// column of every line starts at the inline-offset column when the
    /// anchor has one (the markdown parser gives a fenced code block's
    /// content the column its lines start at; YAML block scalars give 1,
    /// which leaves the column as it is) — or, on a line indented less
    /// than the fence, at its own first non-blank; without one, only the
    /// first line starts at the anchor span's column.
    fn project(&self, line: u32, col: u32) -> (u32, u32) {
        let projected_line = match self.span_line {
            Some(span_line) => span_line.saturating_add(line).saturating_sub(1),
            None => line,
        };
        let base_col = match (self.inline_col, line) {
            (Some(inline_col), _) => line
                .checked_sub(1)
                .and_then(|i| self.inline_line_cols.get(i as usize))
                .copied()
                .unwrap_or(inline_col),
            (None, 1) => self.span_col.unwrap_or(1),
            (None, _) => 1,
        };
        (
            projected_line,
            base_col.saturating_add(col).saturating_sub(1),
        )
    }

    /// [`Self::project`], where that is exact: where the rest of the line
    /// there in `outer`, the source of the outer document, is the rest of
    /// the line of `inner`. `None` elsewhere — an escaped string has its
    /// line breaks in one line, the lines of a YAML block scalar their
    /// indent — and without the outer source.
    fn locate(&self, outer: &[u8], inner: &str, line: u32, col: u32) -> Option<(u32, u32)> {
        fn rest(bytes: &[u8], line: u32, col: u32) -> Option<&[u8]> {
            let nth = usize::try_from(line.checked_sub(1)?).ok()?;
            let from = usize::try_from(col.checked_sub(1)?).ok()?;
            let rest = bytes.split(|&b| b == b'\n').nth(nth)?.get(from..)?;
            Some(rest.strip_suffix(b"\r").unwrap_or(rest))
        }
        let (at_line, at_col) = self.project(line, col);
        (rest(outer, at_line, at_col)? == rest(inner.as_bytes(), line, col)?)
            .then_some((at_line, at_col))
    }
}

/// The text of `err`, raised on an inner document, with the place a YAML
/// message ends with — the one of its context, `…, while parsing a flow
/// sequence at line 2 column 4` — where `locate` finds it in the outer file,
/// and without that place where it finds none.
fn in_outer_context(
    err: &dq_core::Error,
    locate: impl FnOnce(u32, u32) -> Option<(u32, u32)>,
) -> String {
    let text = err.to_string();
    let context = text.rsplit_once(" at line ").and_then(|(problem, place)| {
        let (line, col) = place.split_once(" column ")?;
        let place = (line.parse().ok()?, col.parse().ok()?);
        problem.contains(", while ").then_some((problem, place))
    });
    match context {
        Some((problem, (line, col))) => match locate(line, col) {
            Some((line, col)) => format!("{problem} at line {line} column {col}"),
            None => problem.to_owned(),
        },
        None => text,
    }
}

/// Resolve `anchor_str` against the outer IR. Logs a `tracing::warn!` on
/// missing anchor span (per spec scenario "Missing anchor span warns and
/// degrades").
fn resolve_anchor_position(
    outer_rule_id: &str,
    outer_ir: &dq_core::Ir<'_>,
    anchor_str: &str,
) -> AnchorPosition {
    let pointer = match Pointer::parse(anchor_str) {
        Ok(p) => p,
        Err(err) => {
            tracing::warn!(
                rule_id = %outer_rule_id,
                anchor = %anchor_str,
                error = %err,
                "composite rule: anchor pointer failed to parse; retaining inner coordinates",
            );
            let (line, col) = outer_ir.origin_line_col();
            return AnchorPosition {
                line,
                col,
                span_line: None,
                span_col: None,
                inline_col: None,
                inline_line_cols: Vec::new(),
            };
        }
    };
    let span = outer_ir.line_col_for(&pointer);
    if span.is_none() {
        tracing::debug!(
            rule_id = %outer_rule_id,
            anchor = %anchor_str,
            "composite rule: anchor span lookup failed; retaining inner coordinates",
        );
    }
    let inline = outer_ir.inline_offset_for(&pointer);
    let (line, col) = span.unwrap_or_else(|| outer_ir.origin_line_col());
    AnchorPosition {
        line,
        col,
        span_line: span.map(|(l, _)| l),
        span_col: span.map(|(_, c)| c),
        inline_col: inline.map(|b| b.col),
        inline_line_cols: outer_ir.inline_line_cols_for(&pointer).unwrap_or_default(),
    }
}

/// Build a synthetic outer-rule diagnostic for a runtime error
/// (composite-extract-not-array, composite-extract-malformed, etc.).
///
/// `kind` is appended to the outer rule id so reporters can disambiguate
/// the failure mode (`<outer>.composite-error`,
/// `<outer>.composite-extract-malformed`, …). Severity is always `error`
/// — composite runtime errors are programming bugs, not lint findings.
fn error_diagnostic(
    outer_rule: &CompiledRule,
    path: &Utf8Path,
    ir: &dq_core::Ir<'_>,
    message: String,
    kind: &str,
) -> Diagnostic {
    let (line, col) = ir.origin_line_col();
    Diagnostic {
        rule_id: format!("{}.{}", outer_rule.rule.id, kind),
        severity: Severity::Error,
        message,
        file: Some(path.to_path_buf()),
        line,
        col,
        references: outer_rule.rule.references.clone(),
    }
}

/// Short type-name string for `tracing::warn!` payloads. Uses a closed set
/// of names (the JSON types) so log lines stay grep-friendly.
fn describe_value_shape(v: &dq_core::Value) -> &'static str {
    match v {
        dq_core::Value::Null => "null",
        dq_core::Value::Bool(_) => "bool",
        dq_core::Value::Int(_)
        | dq_core::Value::BigInt(_)
        | dq_core::Value::Float(_)
        | dq_core::Value::BigFloat(_) => "number",
        dq_core::Value::String(_) => "string",
        dq_core::Value::Array(_) => "array",
        dq_core::Value::Map(_) => "object",
    }
}

/// The string an extract item holds under `field`, or what is wrong with
/// it: missing, or present but not a string (`.nan` is a number).
fn string_field<'v>(item: &'v dq_core::Map, field: &str) -> std::result::Result<&'v str, String> {
    match item.get(field) {
        None => Err(format!("composite extract item missing field `{field}`")),
        Some(value) => as_str(value).ok_or_else(|| {
            let got = match describe_value_shape(value) {
                "null" => "null".to_owned(),
                shape @ ("array" | "object") => format!("an {shape}"),
                shape => format!("a {shape}"),
            };
            format!("composite extract item field `{field}` must be a string, got {got}")
        }),
    }
}

/// The text of a string value; `None` for any other.
fn as_str(v: &dq_core::Value) -> Option<&str> {
    match v {
        dq_core::Value::String(s) => Some(s),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{AnchorPosition, in_outer_context};
    use crate::evaluator::Evaluator;
    use crate::ruleset::{RuleSet, RuleSource};

    use camino::Utf8PathBuf;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    /// Build an `OwnedIr` from a serde-json value (no positions).
    /// Composite extract jq runs against the IR's serde shape, which
    /// `evaluate_file` materialises via `to_serde_json()`. Tests can
    /// therefore start from a `serde_json::Value` and let the conversion
    /// happen at the boundary.
    fn ir_for_test(value: &serde_json::Value) -> dq_core::OwnedIr {
        let dq_value = dq_core::Value::from_serde_json(value);
        dq_core::OwnedIr::new(dq_value, dq_core::FormatTag::Yaml)
    }

    /// Build an evaluator from one inline-source rule YAML string.
    fn evaluator(yaml: &str) -> Evaluator {
        let rs = RuleSet::from_str(yaml, RuleSource::Inline).expect("parse rule");
        Evaluator::new(vec![rs]).expect("compile evaluator")
    }

    /// Build an evaluator with a custom max_extract_depth.
    fn evaluator_with_depth(yaml: &str, depth: usize) -> Evaluator {
        let rs = RuleSet::from_str(yaml, RuleSource::Inline).expect("parse rule");
        Evaluator::new(vec![rs])
            .expect("compile evaluator")
            .with_max_extract_depth(depth)
    }

    /// Composite rule that expects each input element under `.items[]`
    /// (an array of `{value, format, anchor}` already in the right
    /// shape) — useful for unit-testing the extract validation gates
    /// without authoring a markdown source.
    const PASSTHROUGH_COMPOSITE_RULE: &str = r#"
id: test.composite
description: Composite under test.
severity: error
match:
  format: yaml
check:
  extract: '.items'
  nested:
    id: test.composite.inner
    description: inner check that always fires.
    severity: error
    match:
      format: yaml
    check:
      jq: '"violation"'
      message: 'inner-fired'
  message: 'composite outer'
"#;

    #[test]
    fn extract_returning_valid_array_runs_nested_for_each_item() {
        let eval = evaluator(PASSTHROUGH_COMPOSITE_RULE);
        let value = json!({
            "items": [
                {"value": "name: a", "format": "yaml", "anchor": ""},
                {"value": "name: b", "format": "yaml", "anchor": ""},
            ],
        });
        let owned = ir_for_test(&value);
        let diags =
            eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        // Inner rule fires twice — once per extract item.
        assert_eq!(diags.len(), 2, "expected 2 diagnostics, got: {diags:?}");
        for d in &diags {
            assert_eq!(d.rule_id, "test.composite.inner");
            // Outer message acts as a prefix on each projected inner
            // diagnostic message.
            assert!(d.message.starts_with("composite outer:"));
            assert!(d.message.contains("inner-fired"));
        }
    }

    #[test]
    fn extract_returning_non_array_emits_composite_error_diagnostic() {
        let yaml = r#"
id: test.bad-extract
description: x
severity: error
match:
  format: yaml
check:
  extract: '"not-an-array"'
  nested:
    id: test.bad-extract.inner
    description: i
    severity: warn
    match:
      format: yaml
    check:
      jq: '.'
      message: m
  message: 'outer'
"#;
        let eval = evaluator(yaml);
        let value = json!({});
        let owned = ir_for_test(&value);
        let diags =
            eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].rule_id,
            "test.bad-extract.composite-extract-not-array"
        );
        assert!(diags[0].message.contains("did not return an array"));
    }

    #[test]
    fn extract_returning_multiple_outputs_emits_composite_error_diagnostic() {
        // The contract is: extract must produce *exactly one* array. A jq
        // filter that emits a stream of multiple outputs (comma-separated)
        // is buggy — even if the first happens to be an array, dropping
        // the rest would give the user falsely confident diagnostics. The
        // runtime must surface this with a `composite-extract-not-array`
        // diagnostic that names the count.
        let yaml = r#"
id: test.multi-extract
description: x
severity: error
match:
  format: yaml
check:
  extract: '[{value: "a", format: "yaml", anchor: ""}], [{value: "b", format: "yaml", anchor: ""}]'
  nested:
    id: test.multi-extract.inner
    description: i
    severity: warn
    match:
      format: yaml
    check:
      jq: '.'
      message: m
  message: 'outer'
"#;
        let eval = evaluator(yaml);
        let value = json!({});
        let owned = ir_for_test(&value);
        let diags =
            eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].rule_id,
            "test.multi-extract.composite-extract-not-array"
        );
        assert!(
            diags[0].message.contains("2 outputs"),
            "expected message to name the output count; got: {}",
            diags[0].message
        );
        assert!(diags[0].message.contains("expected exactly one array"));
    }

    #[test]
    fn extract_item_missing_value_field_emits_malformed_diagnostic() {
        let eval = evaluator(PASSTHROUGH_COMPOSITE_RULE);
        let value = json!({
            "items": [{"format": "yaml", "anchor": ""}],
        });
        let owned = ir_for_test(&value);
        let diags =
            eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].rule_id,
            "test.composite.composite-extract-malformed"
        );
        assert!(
            diags[0].message.contains("`value`"),
            "got: {}",
            diags[0].message
        );
    }

    #[test]
    fn extract_item_missing_format_field_emits_malformed_diagnostic() {
        let eval = evaluator(PASSTHROUGH_COMPOSITE_RULE);
        let value = json!({
            "items": [{"value": "x", "anchor": ""}],
        });
        let owned = ir_for_test(&value);
        let diags =
            eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1);
        assert!(diags[0].message.contains("`format`"));
    }

    #[test]
    fn extract_item_field_of_another_type_says_what_it_got() {
        let eval = evaluator(PASSTHROUGH_COMPOSITE_RULE);
        for (item, message) in [
            (
                json!({"value": 1.5, "format": "yaml", "anchor": ""}),
                "composite extract item field `value` must be a string, got a number",
            ),
            (
                json!({"value": "x", "format": ["yaml"], "anchor": ""}),
                "composite extract item field `format` must be a string, got an array",
            ),
            (
                json!({"value": "x", "format": "yaml", "anchor": null}),
                "composite extract item field `anchor` must be a string, got null",
            ),
        ] {
            let owned = ir_for_test(&json!({ "items": [item] }));
            let diags =
                eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
            assert_eq!(diags.len(), 1, "{diags:?}");
            assert!(diags[0].message.contains(message), "{}", diags[0].message);
        }
    }

    #[test]
    fn locate_gives_the_places_the_outer_file_holds_the_inner_text_at() {
        let at = |line, span_col, inline_col| AnchorPosition {
            line,
            col: 1,
            span_line: Some(line),
            span_col,
            inline_col,
            inline_line_cols: Vec::new(),
        };
        let inner = "a: 1\r\nb: [1, 2\r\n";
        // A fence indented by two.
        let fence = at(2, Some(1), Some(3));
        let outer = b"```yaml\r\n  a: 1\r\n  b: [1, 2\r\n```\r\n";
        assert_eq!(fence.locate(outer, inner, 2, 4), Some((3, 6)));
        // The outer line holds more, or other text; it is no line.
        for outer in [
            &b"|\n  a: 1\n   b: [1, 2\n"[..],
            b"|\n  a: 1\n  b: [1, 3\n",
            b"|\n  a: 1\n",
            b"",
        ] {
            assert_eq!(fence.locate(outer, inner, 2, 4), None, "{outer:?}");
        }
        // An escaped string.
        let string = at(1, Some(6), None);
        let outer = br#"{"s": "a: 1\r\nb: [1, 2\r\n"}"#;
        assert_eq!(string.locate(outer, inner, 2, 4), None);
        assert_eq!(string.locate(outer, inner, 1, 1), None);
    }

    #[test]
    fn in_outer_context_moves_or_drops_the_place_of_a_context() {
        let err = |message: &str| dq_core::Error::parse_at(b"x", 0..0, message);
        let moved = err("m, while parsing a y at line 2 column 4");
        assert_eq!(
            in_outer_context(&moved, |line, col| Some((line + 5, col + 1))),
            "parse error: m, while parsing a y at line 7 column 5"
        );
        assert_eq!(
            in_outer_context(&moved, |_, _| None),
            "parse error: m, while parsing a y"
        );
        for message in ["m", "m, while parsing a y", "m at line 2 column 4"] {
            assert_eq!(
                in_outer_context(&err(message), |_, _| None),
                format!("parse error: {message}")
            );
        }
    }

    #[test]
    fn extract_item_missing_anchor_field_emits_malformed_diagnostic() {
        let eval = evaluator(PASSTHROUGH_COMPOSITE_RULE);
        let value = json!({
            "items": [{"value": "x", "format": "yaml"}],
        });
        let owned = ir_for_test(&value);
        let diags =
            eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1);
        assert!(diags[0].message.contains("`anchor`"));
    }

    #[test]
    fn unknown_format_emits_unknown_format_diagnostic() {
        let eval = evaluator(PASSTHROUGH_COMPOSITE_RULE);
        let value = json!({
            "items": [{"value": "x", "format": "fortran", "anchor": ""}],
        });
        let owned = ir_for_test(&value);
        let diags =
            eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].rule_id,
            "test.composite.composite-extract-unknown-format"
        );
        assert!(
            diags[0].message.contains("fortran"),
            "got: {}",
            diags[0].message
        );
    }

    #[test]
    fn parse_failed_emits_outer_parse_failed_diagnostic_and_continues() {
        // Three items: two parse cleanly (inner rule fires on each),
        // the middle one has invalid YAML (parse-failed diagnostic
        // emitted, no recursion). Total expected: 3 diagnostics
        // (two inner-fired, one parse-failed).
        let eval = evaluator(PASSTHROUGH_COMPOSITE_RULE);
        let value = json!({
            "items": [
                {"value": "name: ok-1", "format": "yaml", "anchor": ""},
                {"value": "key: : invalid", "format": "yaml", "anchor": ""},
                {"value": "name: ok-3", "format": "yaml", "anchor": ""},
            ],
        });
        let owned = ir_for_test(&value);
        let diags =
            eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 3, "expected 3 diagnostics, got: {diags:?}");
        let parse_failed: Vec<_> = diags
            .iter()
            .filter(|d| d.rule_id == "test.composite.parse-failed")
            .collect();
        assert_eq!(parse_failed.len(), 1, "expected 1 parse-failed");
        assert!(
            parse_failed[0].message.contains("yaml parse failed"),
            "expected parse-failed message to mention yaml parse failure: {}",
            parse_failed[0].message
        );
        // The other two items recurse and fire the inner rule.
        let inner_fired: Vec<_> = diags
            .iter()
            .filter(|d| d.rule_id == "test.composite.inner")
            .collect();
        assert_eq!(inner_fired.len(), 2, "expected 2 inner-fired");
    }

    /// Self-similar composite: every non-leaf level is a composite rule
    /// that re-emits the document as another JSON sub-document for a
    /// deeper recursive evaluation. With `max_depth = 2` the third level
    /// (`inner.inner`) is itself composite, so its `run_composite` arm
    /// runs the depth check `current_depth >= max_depth` (2 >= 2) and
    /// emits a `composite-depth-exceeded` diagnostic before descending
    /// further.
    ///
    /// The chain has four `id`s in total — `outer` (composite, depth 0),
    /// `inner` (composite, depth 1), `inner.inner` (composite, depth 2 —
    /// trips at runtime when override is 2), and `leaf` (a plain `Jq`
    /// rule that would only run at depth 3). With the default
    /// `MAX_EXTRACT_DEPTH = 4`, the entire chain compiles cleanly because
    /// each composite level satisfies `current_depth < max_depth` at
    /// `compile_composite` time.
    const SELF_SIMILAR_COMPOSITE_RULE: &str = r#"
id: outer
description: Recurses into itself via a yaml-encoded extract.
severity: error
match:
  format: yaml
check:
  extract: '[{value: tojson, format: "json", anchor: ""}]'
  nested:
    id: inner
    description: Recurses again.
    severity: error
    match:
      format: json
    check:
      extract: '[{value: tojson, format: "json", anchor: ""}]'
      nested:
        id: inner.inner
        description: Recurses one more level — would trip the runtime
          depth bound when override is 2.
        severity: error
        match:
          format: json
        check:
          extract: '[{value: tojson, format: "json", anchor: ""}]'
          nested:
            id: leaf
            description: Innermost — a plain Jq rule, only reached when
              the runtime depth bound permits depth >= 3.
            severity: error
            match:
              format: json
            check:
              jq: '.'
              message: 'leaf-fired'
          message: 'inner-inner-msg'
      message: 'mid'
  message: 'outer-msg'
"#;

    #[test]
    fn self_similar_composite_trips_at_configured_depth() {
        // depth=2 means: depth 0 (outer) runs OK, depth 1 (inner) runs
        // OK, depth 2 (inner.inner) trips because 2 >= max=2 before
        // the `Composite` arm executes. The runtime emits a
        // `composite-depth-exceeded` diagnostic on the inner rule,
        // which the projection layer prefixes with the mid message.
        let eval = evaluator_with_depth(SELF_SIMILAR_COMPOSITE_RULE, 2);
        let value = json!({"hello": "world"});
        let owned = ir_for_test(&value);
        let diags =
            eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        // At least one diagnostic carries the depth-exceeded marker.
        let depth_exceeded: Vec<_> = diags
            .iter()
            .filter(|d| d.rule_id.contains("composite-depth-exceeded"))
            .collect();
        assert!(
            !depth_exceeded.is_empty(),
            "expected at least one composite-depth-exceeded diagnostic; got: {diags:?}"
        );
    }

    #[test]
    fn self_similar_composite_compiles_cleanly_at_default_depth() {
        // The default `MAX_EXTRACT_DEPTH = 4` is bigger than any chain we
        // construct in this test file. To pin the compile-time depth
        // bound, build the same self-similar shape with a reduced depth.
        // depth=1 should reject the rule at compile because the outer
        // composite's nested rule is itself composite (depth 1) — and
        // 1 >= max_depth=1.
        let yaml = SELF_SIMILAR_COMPOSITE_RULE;
        let rs = RuleSet::from_str(yaml, RuleSource::Inline).expect("parse rule");
        // We exercise compile-time depth by passing the rule through
        // the evaluator builder with a very low max. We can't override
        // before `Evaluator::new` (depth tracking happens during compile),
        // so this case asserts only the runtime behaviour at depth 1 —
        // the outer rule compiles fine at depth 0 with default budget.
        let eval = Evaluator::new(vec![rs]).expect("default-depth compile must succeed");
        // At default depth, the rule compiles cleanly. This sub-test
        // is the "default budget allows the chain" half of the contract.
        assert!(eval.rule_count() >= 1);
    }

    #[test]
    fn extract_outputting_array_with_one_anchor_string_value_passes() {
        // Smoke test: the simplest possible composite rule — extract an
        // array of one item with an empty anchor, parse the inner value
        // as YAML, and run a no-violation inner rule.
        let yaml = r#"
id: outer
description: smoke.
severity: error
match:
  format: yaml
check:
  extract: '[{value: "name: ok", format: "yaml", anchor: ""}]'
  nested:
    id: inner
    description: never fires.
    severity: warn
    match:
      format: yaml
    check:
      jq: 'select(false) | .'
      message: 'no-fire'
  message: 'wrap'
"#;
        let eval = evaluator(yaml);
        let value = json!({});
        let owned = ir_for_test(&value);
        let diags =
            eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
    }

    #[test]
    fn missing_anchor_span_warns_and_uses_inner_coords() {
        // The IR has no position for the anchor pointer; the
        // projection layer falls back to inner-only coordinates and
        // emits a tracing warn (we don't assert on tracing here, just
        // on the diagnostic shape).
        let yaml = r#"
id: outer
description: outer.
severity: error
match:
  format: yaml
check:
  extract: '[{value: "name: ok", format: "yaml", anchor: "/no/such/pointer"}]'
  nested:
    id: inner
    description: fires.
    severity: error
    match:
      format: yaml
    check:
      jq: '.'
      message: 'inner-msg'
  message: 'outer-msg'
"#;
        let eval = evaluator(yaml);
        let value = json!({});
        let owned = ir_for_test(&value);
        let diags =
            eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1);
        // No span lookup → inner coordinates retained → (line=1, col=1)
        // which is the default for IRs without source bytes.
        assert_eq!(diags[0].line, 1);
        assert_eq!(diags[0].col, 1);
    }

    /// A nested rule that raises is a rule error under the nested
    /// rule's id, as it would be at the top level.
    #[test]
    fn nested_rule_that_raises_reports_a_rule_error() {
        let yaml = r#"
id: test.outer
description: x
severity: error
match:
  format: yaml
check:
  extract: '[{value: "spec: x", format: "yaml", anchor: ""}]'
  nested:
    id: test.outer.inner
    description: i
    severity: error
    match:
      format: yaml
    check:
      jq: '.spec.template'
      message: m
  message: 'outer'
"#;
        let eval = evaluator(yaml);
        let owned = ir_for_test(&json!({}));
        let evaluation =
            eval.evaluate(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        assert!(evaluation.diagnostics.is_empty());
        assert_eq!(
            evaluation
                .rule_errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec![
                "rule=test.outer.inner check.jq: jq runtime error: cannot index \"x\" with \"template\""
            ]
        );
    }
}
