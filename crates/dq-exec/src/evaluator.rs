//! Pre-compiled rule runner.
//!
//! [`Evaluator::new`] takes one or more [`crate::ruleset::RuleSet`]s and
//! compiles every rule's `match.filter`, `check.jq`, `loc.pointer`,
//! `loc.file`, `loc.line` and `except` `where` jq expressions, plus its
//! `match.glob`, `match.not`, `check.pattern` and `except` `path` patterns, up-front.
//! [`Evaluator::evaluate_file`] runs the compiled rules against a pre-parsed
//! document IR and emits one [`Diagnostic`] per violation no `except` entry
//! covers.
//!
//! ## Per-rule pipeline
//!
//! For each rule, in declaration order:
//!
//! 1. Format match: `format_name` must appear in `match.format`.
//! 2. Glob match: when `match.glob` is set, the file path must match one of
//!    it, and none of `match.not`; a leading `./` of either does not count.
//! 3. Filter match: when `match.filter` is set, run it and require a
//!    truthy first output (anything non-null / non-`false`).
//! 4. Check eval: run `check.jq`; each emitted value is one violation.
//! 5. Diagnostic build: render `check.message`, resolve `loc.pointer` /
//!    `loc.file` / `loc.line` overrides, attach severity / references /
//!    fix payload.
//! 6. Exceptions: a violation an `except` entry covers goes to
//!    [`Evaluation::suppressed`] instead of the diagnostics.
//!
//! A rule over several files ([`Check::Collect`]) is left out: one document
//! is only a part of what it checks. [`Evaluator::run_facts`] runs those.
//!
//! A rule on text ([`Check::Pattern`]) is left out too: it is about the bytes
//! of a file, not about a document. [`Evaluator::evaluate_text_reporting`] runs
//! those, once per file, by the same pipeline without the steps 3 and 5.
//!
//! ## Position metadata
//!
//! Phase 2 of `add-ir-foundation` switched the evaluator to take a
//! borrowed [`dq_core::Ir<'_>`] instead of a `serde_json::Value`. The
//! IR carries the parser's `original_bytes` and a provenance map keyed
//! by canonical RFC 6901 pointer strings. Rules now have a typed
//! `loc.pointer` expression: when it produces a non-empty pointer
//! string, the evaluator looks the pointer up via
//! [`dq_core::Ir::line_col_for`] and resolves `(line, col)` from the
//! source bytes. The legacy `loc.line` path stays as a fallback so M8
//! rules keep working unchanged.
//!
//! ## Robustness
//!
//! Compile-time failures (jq parse errors, glob parse errors) surface as
//! [`crate::error::ExecError`] from [`Evaluator::new`]. A rule that raises
//! at run time does not crash the run: a `match.filter` or `check.jq` that
//! raises on a particular input shape skips the rule for that document,
//! and a `loc.file` / `loc.line` that raises falls back to the file under
//! check / the document start. An `except` entry whose `where` raises
//! does not cover the finding. Each of these is a [`RuleError`], returned
//! beside the diagnostics by [`Evaluator::evaluate`] so a caller can act
//! on it: the fixture runner fails the case. `dq lint`, which fails the run
//! when what it found may be wrong ([`RuleErrorStage::fails_run`]), takes
//! those from [`Evaluator::evaluate_reporting`]; the others are logged as a
//! `tracing::warn!`, as [`Evaluator::evaluate_file`]
//! (`dq lint --allow-rule-errors`) logs them all. Fall-through cases that
//! are normal (a `loc.pointer` with no span, a `loc.line` that returns a
//! non-integer) are `tracing::trace!` only and not rule errors.

use std::sync::Arc;

use camino::{Utf8Path, Utf8PathBuf};
use dq_core::Pointer;
use indexmap::IndexSet;

use crate::composite::{
    CompiledCompositeCheck, MAX_EXTRACT_DEPTH, compile_composite, run_composite,
};
use crate::diagnostic::Diagnostic;
use crate::error::{ExecError, Result};
use crate::exceptions::{
    CompiledException, ExceptionRun, ExceptionUse, SuppressedFinding, compile_exceptions,
};
use crate::file_globs::FileGlobs;
use crate::over_files::{CompiledCollect, RunFacts, compile_collect};
use crate::pattern::{CompiledPattern, Text, TextViolation};
use crate::rule::{Check, Rule};
use crate::ruleset::{RuleSet, RuleSource};
use crate::schema_check::{
    CompiledSchemaCheck, compile_from_embedded, compile_from_file, compile_inline,
};
use crate::template;
use dq_transform::JqEngine;

/// Pre-compiled rule runner — see the module-level docs for the pipeline.
///
/// `Evaluator` is `Send + Sync + Clone`. The clone is cheap: each
/// compiled rule is wrapped in an [`Arc`], so cloning the evaluator only
/// bumps a refcount per rule.
#[derive(Debug, Clone)]
pub struct Evaluator {
    rules: Vec<Arc<CompiledRule>>,
    /// Composite-rule recursion bound (Phase 4 of M11). Defaults to
    /// [`crate::composite::MAX_EXTRACT_DEPTH`] (`= 4`); overridable via
    /// [`Evaluator::with_max_extract_depth`] for unit tests only — the
    /// CLI does not surface this knob.
    max_extract_depth: usize,
}

/// The jq expression of a rule that raised at run time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuleErrorStage {
    /// `match.filter` raised; the rule was skipped for the document.
    MatchFilter,
    /// `check.jq` raised; the rule was skipped for the document.
    CheckJq,
    /// `loc.file` raised; the diagnostic names the file under check.
    LocFile,
    /// `loc.line` raised; the diagnostic points at the document start.
    LocLine,
    /// The `where` of an `except` entry raised; the entry does not cover the
    /// finding.
    ExceptWhere {
        /// The place of the entry in the list, from 1.
        number: usize,
    },
    /// The `match.filter` of a source of a rule over several files raised;
    /// the rule does not run. The error names the source.
    CollectFilter {
        /// The place of the source under `collect`, from 1.
        number: usize,
    },
    /// The `jq` of a source of a rule over several files raised; the rule
    /// does not run. The error names the source.
    CollectJq {
        /// The place of the source under `collect`, from 1.
        number: usize,
    },
    /// The `check.jq` of a rule over several files raised, or gave a violation
    /// that is at no place of a file of the run. The error is about no one
    /// file, and the rule reports nothing.
    CollectedCheck,
}

impl RuleErrorStage {
    /// The rule field that raised, as a rule author writes it
    /// (`"check.jq"`).
    #[must_use]
    pub fn field(self) -> &'static str {
        match self {
            Self::MatchFilter => "match.filter",
            Self::CheckJq => "check.jq",
            Self::LocFile => "loc.file",
            Self::LocLine => "loc.line",
            Self::ExceptWhere { .. } => "except.where",
            Self::CollectFilter { .. } => "collect.match.filter",
            Self::CollectJq { .. } => "collect.jq",
            Self::CollectedCheck => "check.jq",
        }
    }

    /// Whether the rule did not run on the document, so that its findings
    /// may be missing: `match.filter` and `check.jq`, and every expression
    /// of a rule over several files, which then runs on none. A `loc.file` or
    /// `loc.line` that raises only moves a finding, and an `except.where`
    /// comes after the check.
    #[must_use]
    pub fn skips_rule(self) -> bool {
        match self {
            Self::MatchFilter
            | Self::CheckJq
            | Self::CollectFilter { .. }
            | Self::CollectJq { .. }
            | Self::CollectedCheck => true,
            Self::LocFile | Self::LocLine | Self::ExceptWhere { .. } => false,
        }
    }

    /// Whether the findings of the document may be other than the rule's
    /// author meant, so that a run must not pass: the rule was skipped
    /// ([`Self::skips_rule`]), or it is not known whether an `except` entry
    /// covers a finding.
    #[must_use]
    pub fn fails_run(self) -> bool {
        self.skips_rule() || matches!(self, Self::ExceptWhere { .. })
    }

    /// What the evaluator did about it, worded for [`RuleError::warn`].
    fn consequence(self) -> &'static str {
        match self {
            Self::MatchFilter | Self::CheckJq => "skipping rule for this file",
            Self::LocFile => "falling back to file under check",
            Self::LocLine => "defaulting to line 1",
            Self::ExceptWhere { .. } => "the entry does not cover the finding",
            Self::CollectFilter { .. } | Self::CollectJq { .. } | Self::CollectedCheck => {
                "the rule reports nothing"
            }
        }
    }
}

impl std::fmt::Display for RuleErrorStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.field())?;
        match self {
            // A rule may have many entries, and many sources.
            Self::ExceptWhere { number }
            | Self::CollectFilter { number }
            | Self::CollectJq { number } => write!(f, " #{number}"),
            _ => Ok(()),
        }
    }
}

/// A rule's jq expression raised a runtime error on a document — a bug
/// in the rule (it indexes a field of a type it did not expect), not in
/// the document. The evaluator recovers (see [`RuleErrorStage`]) and
/// reports it here instead of failing the run.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RuleError {
    /// Id of the rule that raised (for a composite rule's `nested` rule,
    /// the nested rule's id).
    pub rule_id: String,
    /// Which of the rule's expressions raised.
    pub stage: RuleErrorStage,
    /// The jq error, as `jq runtime error: …`.
    pub error: String,
}

impl RuleError {
    pub(crate) fn new(
        rule: &CompiledRule,
        stage: RuleErrorStage,
        error: &dq_transform::JqError,
    ) -> Self {
        Self {
            rule_id: rule.rule.id.clone(),
            stage,
            error: error.to_string(),
        }
    }

    /// Log the error as a `tracing::warn!` naming the field, what the
    /// evaluator did, the rule id and the jq error.
    pub fn warn(&self) {
        tracing::warn!(
            rule_id = %self.rule_id,
            error = %self.error,
            "{} raised a runtime error; {}",
            self.stage,
            self.stage.consequence(),
        );
    }
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "rule={} {}: {}", self.rule_id, self.stage, self.error)
    }
}

/// How far a rule got on a document: the gate that closed, or the check.
///
/// The variants are in the order of the pipeline, so the greatest of a
/// stream's documents is how far the rule got on the file, and the greatest
/// of the files is what kept a rule that checked nothing from checking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RuleReach {
    /// The rule is one over several files, which no document alone can say
    /// anything of: [`crate::RunFacts::evaluate`] does. A source of such a
    /// rule reaches one of the variants below.
    OverFiles,
    /// The document's format is not in `match.format`.
    OtherFormat,
    /// `match.glob` does not match the file, or `match.not` does.
    GlobMissed,
    /// `match.format` and `match.glob` let the rule through, and no document
    /// was there to go on with ([`Evaluator::reach_before_documents`]).
    NoDocument,
    /// `match` lets a rule on text through, and there was no text to go on
    /// with: none was read yet, or the file is binary.
    NoText,
    /// `match.filter` did not let the document through.
    FilteredOut,
    /// `match.filter`, `check.jq` or, in a composite rule, one of a nested
    /// rule raised ([`RuleErrorStage::skips_rule`]).
    Raised,
    /// The `extract` of a composite rule gave no array to check. A
    /// diagnostic of the rule says so.
    ExtractFailed,
    /// The check ran to the end, whatever it found.
    Checked,
}

/// What [`Evaluator::evaluate`] found in one document: the diagnostics and
/// the findings accepted by an exception, the rules that raised on the way
/// (in rule order), and how far each rule got.
#[derive(Debug, Clone, Default)]
pub struct Evaluation {
    /// One per violation no `except` entry covers, in rule order.
    pub diagnostics: Vec<Diagnostic>,
    /// One per violation an `except` entry covers, in rule order.
    pub suppressed: Vec<SuppressedFinding>,
    /// What became of the `except` entries: for each rule, in the order of
    /// [`Evaluator::rules`], one per entry in the order of [`Rule::except`].
    /// The lists have the same lengths for every document, so those of a run
    /// can be folded position by position.
    pub exceptions: Vec<Vec<ExceptionUse>>,
    /// For each rule, in the order of [`Evaluator::rules`], whether a part of
    /// the document was not checked: the rule raised, or a composite one, at
    /// any depth, got no items or had one it could not read. An `except` entry
    /// that covered nothing may belong to that part.
    pub partial: Vec<bool>,
    /// One per rule expression that raised, and per `except` entry whose
    /// `where` did. What each means for the findings depends on its
    /// [`RuleError::stage`]: some may be missing, misplaced, or reported
    /// though an entry was meant to cover them.
    pub rule_errors: Vec<RuleError>,
    /// How far each rule got, in the order of [`Evaluator::rules`]. A rule
    /// nested in a composite one has no entry: it is part of the outer
    /// rule's check.
    pub reached: Vec<RuleReach>,
    /// How many of `diagnostics` each rule has, in the order of
    /// [`Evaluator::rules`]: rules may share an id, and a nested rule has one of
    /// its own.
    pub(crate) found: Vec<usize>,
    /// Which rule errors are logged instead of kept in `rule_errors`.
    logged: LoggedRuleErrors,
}

/// Which [`RuleError`]s an evaluation logs with [`RuleError::warn`] instead
/// of returning them — the moment each is recorded, so the warnings
/// interleave with the ones other stages log.
#[derive(Debug, Clone, Copy, Default)]
enum LoggedRuleErrors {
    /// None: [`Evaluator::evaluate`].
    #[default]
    None,
    /// Those that do not fail a run ([`RuleErrorStage::fails_run`]):
    /// [`Evaluator::evaluate_reporting`].
    Recovered,
    /// All: [`Evaluator::evaluate_file`] and [`Evaluator::evaluate_logging`].
    All,
}

impl Evaluation {
    /// An empty evaluation that logs the errors `logged` says.
    fn logging(logged: LoggedRuleErrors) -> Self {
        Self {
            logged,
            ..Self::default()
        }
    }

    /// An empty evaluation that reports errors the way `self` does, for a
    /// nested rule's run.
    pub(crate) fn empty_like(&self) -> Self {
        Self::logging(self.logged)
    }

    /// Log a rule error or keep it.
    fn record_rule_error(&mut self, error: RuleError) {
        let log = match self.logged {
            LoggedRuleErrors::None => false,
            LoggedRuleErrors::Recovered => !error.stage.fails_run(),
            LoggedRuleErrors::All => true,
        };
        if log {
            error.warn();
        } else {
            self.rule_errors.push(error);
        }
    }

    /// Add a finding of the rule `exceptions` is of, as a diagnostic or, when
    /// an entry covers it, as a suppressed finding. `violation` is what the
    /// `where` of an entry sees; `None` for a finding without a value.
    pub(crate) fn record_finding(
        &mut self,
        diagnostic: Diagnostic,
        violation: Option<&dq_core::Value>,
        exceptions: &mut ExceptionRun<'_>,
    ) {
        match exceptions.reason_for(violation, |error| self.record_rule_error(error)) {
            Some(reason) => self.suppressed.push(SuppressedFinding {
                diagnostic,
                reason: reason.to_owned(),
            }),
            None => self.diagnostics.push(diagnostic),
        }
    }
}

/// Per-[`Evaluator::new`] cache for compiled jq filters.
///
/// `Evaluator::new` walks every rule's six potential jq-bearing fields
/// (`match.filter`, `loc.pointer`, `loc.file`, `loc.line`, `fix.jq`,
/// `fix.ops`) plus each `check.jq` / composite `extract` and each `where` of
/// an `except` entry, and pays
/// `JqEngine::compile` per occurrence. In real rulesets the same
/// expression repeats — `@std/k8s` has 4 distinct `match.filter`s shared
/// across 14 rules — so a per-`Evaluator::new` cache hashed on the
/// expression string deduplicates those compiles down to one
/// `JqEngine` per unique expression, shared through `Arc`.
///
/// ## Invariants
///
/// - **Per-`Evaluator::new`, not global.** The cache is allocated at the
///   start of [`Evaluator::new`] and dropped when it returns; the
///   resulting [`Evaluator`] holds onto its [`Arc<JqEngine>`]s
///   independently. Two consecutive [`Evaluator::new`] calls with the
///   same expression therefore produce *different* `Arc` instances —
///   intentional: a global cache would leak in long-lived processes and
///   would have to thread test isolation through every fixture that
///   pokes at a bad expression on purpose.
/// - **Exact-string cache key.** No hashing, no whitespace
///   normalisation — `". + 1"` and ".+1" are different keys. The miss
///   cost is one compile; the hit cost is an `Arc::clone` (refcount
///   bump). We do not normalise because two superficially-identical
///   strings could compile against different `defs` chains in the
///   future, and a normalisation step would mask that.
/// - **Concurrent `run()` is safe.** `JqEngine` is `Send + Sync` (the
///   `sync` feature on `jaq-json` swaps the internal `Rc` for `Arc`),
///   so an `Arc<JqEngine>` shared across multiple [`CompiledRule`]s is
///   safe to invoke concurrently from rayon workers.
pub(crate) type JqCache = std::collections::HashMap<String, Arc<JqEngine>>;

/// Look `expr` up in `cache`; compile-on-miss and store; return
/// the (cached-or-fresh) [`Arc<JqEngine>`].
///
/// On compile failure the error is wrapped in [`ExecError::RuleCompile`]
/// tagged with `rule_id` so the caller can surface a useful diagnostic
/// to the user. The cache key is the raw `expr` string; see
/// [`JqCache`] for the invariants this helper enforces.
pub(crate) fn compile_or_cached(
    cache: &mut JqCache,
    expr: &str,
    rule_id: &str,
) -> Result<Arc<JqEngine>> {
    if let Some(engine) = cache.get(expr) {
        return Ok(Arc::clone(engine));
    }
    let engine = Arc::new(
        JqEngine::compile(expr).map_err(|err| ExecError::RuleCompile {
            rule_id: rule_id.to_string(),
            source: err,
        })?,
    );
    cache.insert(expr.to_string(), Arc::clone(&engine));
    Ok(engine)
}

/// Pre-compiled `check` block, dispatched on at evaluate-time.
///
/// Each variant of [`Check`] turns into the matching variant here:
/// `Jq` carries a [`JqEngine`] and a message template; the schema
/// variants carry a [`CompiledSchemaCheck`] (validator + optional
/// message prefix); `Composite` is a Phase 4 placeholder that emits no
/// diagnostics.
pub(crate) enum CompiledCheck {
    /// Variant 1 — jq-driven check. The legacy path; existing rules
    /// continue to use this.
    Jq {
        /// Compiled jq evaluator for `check.jq`. Shared via [`Arc`] so
        /// two rules with the same `check.jq` expression amortise one
        /// compile — see [`JqCache`].
        engine: Arc<JqEngine>,
        /// Message template — substitution happens via
        /// [`crate::template::render`].
        message: String,
    },
    /// Variants 2 / 3 — JSON Schema 2020-12 (inline or sibling file).
    /// Both compile through [`crate::schema_check`] into the same
    /// [`CompiledSchemaCheck`] shape, so the runtime dispatch arm is
    /// shared.
    Schema(CompiledSchemaCheck),
    /// Variant 4 — composite (Phase 4). Carries a recursively-compiled
    /// inner rule plus the compiled `extract` jq filter; the runtime
    /// arm dispatches into [`crate::composite::run_composite`].
    Composite(Box<CompiledCompositeCheck>),
    /// A check over several files, run by [`RunFacts`].
    Collect(CompiledCollect),
    /// A check of the text of a file, run by [`Evaluator::evaluate_text`].
    Pattern(CompiledPattern),
}

impl std::fmt::Debug for CompiledCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Jq { message, .. } => f
                .debug_struct("Jq")
                .field("message", message)
                .finish_non_exhaustive(),
            Self::Schema(s) => f
                .debug_struct("Schema")
                .field("message_prefix", &s.message_prefix)
                .finish_non_exhaustive(),
            Self::Composite(c) => f
                .debug_struct("Composite")
                .field("message_prefix", &c.message_prefix)
                .finish_non_exhaustive(),
            Self::Collect(c) => f.debug_tuple("Collect").field(c).finish(),
            Self::Pattern(p) => f.debug_tuple("Pattern").field(p).finish(),
        }
    }
}

/// One rule with all its jq filters and glob matchers pre-compiled.
///
/// Stored behind [`Arc`] in the [`Evaluator`] so cloning the evaluator
/// (e.g. one clone per rayon worker in a future parallel evaluation
/// path) is cheap.
pub(crate) struct CompiledRule {
    pub(crate) rule: Rule,
    pub(crate) filter_engine: Option<Arc<JqEngine>>,
    pub(crate) check: CompiledCheck,
    pub(crate) globs: FileGlobs,
    pub(crate) loc_file_engine: Option<Arc<JqEngine>>,
    pub(crate) loc_line_engine: Option<Arc<JqEngine>>,
    /// Phase 2 of `add-ir-foundation`: pre-compiled `loc.pointer` jq
    /// expression. Populated when the rule's `loc:` block declares a
    /// `pointer:` field. Consumed by [`resolve_loc_position`] which
    /// walks the new `loc.pointer → loc.line → intrinsic` chain.
    pub(crate) loc_pointer_engine: Option<Arc<JqEngine>>,
    /// M10 — pre-compiled `fix.jq` engine. Populated when the rule
    /// declares a `fix:` block with a `jq:` field; consumed by
    /// [`crate::Fixer`] as the legacy whole-document transform path.
    pub(crate) fix_engine: Option<Arc<JqEngine>>,
    /// Phase 4 — pre-compiled `fix.ops` engine. Populated when the rule
    /// declares a `fix:` block with an `ops:` field; consumed by
    /// [`crate::Fixer`] as the per-violation [`dq_core::EditScript`]
    /// vocabulary path. When both `fix.jq` and `fix.ops` are set, the
    /// fixer prefers `fix.ops` and logs a `tracing::warn!` shadowing
    /// notice. See `data-query-exec` Requirement "`Fixer` runtime".
    pub(crate) fix_ops_engine: Option<Arc<JqEngine>>,
    /// The `except` entries, in the order of the list. Those of a rule nested
    /// in a composite one are not looked at: the outer rule's count for the
    /// whole check.
    pub(crate) exceptions: Vec<CompiledException>,
}

impl CompiledRule {
    /// Whether the rule declares a `loc.pointer` or `loc.line` override
    /// that should drive the diagnostic's `(line, col)` instead of the
    /// intrinsic span lookup.
    ///
    /// Used by [`run_schema_check`] to decide whether to fall back to
    /// `Ir::line_col_for(instance_path)` when no override is set —
    /// preserving the pre-Phase-2 schema behaviour for rules that did
    /// not opt into the chain.
    pub(crate) fn has_position_override(&self) -> bool {
        self.loc_pointer_engine.is_some() || self.loc_line_engine.is_some()
    }

    /// The gate that keeps the rule off the file at `path` whatever is in
    /// it — `match.format`, then `match.glob` and `match.not` — or `None` when
    /// they let it through. A rule over several files stops here, whatever the file is.
    fn closed_to_file(&self, path: &Utf8Path, format_name: &str) -> Option<RuleReach> {
        if matches!(self.check, CompiledCheck::Collect(_)) {
            Some(RuleReach::OverFiles)
        } else if !self.rule.match_.takes_format(format_name) {
            Some(RuleReach::OtherFormat)
        } else if !self.globs.admit(path.as_str()) {
            Some(RuleReach::GlobMissed)
        } else {
            None
        }
    }

    /// How far the rule gets on the file at `path` before anything of it is
    /// read: the gate that is closed, or what the rule needs to go on.
    fn reach_before_reading(&self, path: &Utf8Path, format_name: &str) -> RuleReach {
        self.closed_to_file(path, format_name)
            .unwrap_or(match self.check {
                CompiledCheck::Pattern(_) => RuleReach::NoText,
                _ => RuleReach::NoDocument,
            })
    }
}

impl std::fmt::Debug for CompiledRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledRule")
            .field("rule_id", &self.rule.id)
            .field("check", &self.check)
            .field("has_filter", &self.filter_engine.is_some())
            .field("globs", &self.globs)
            .field("has_loc_pointer", &self.loc_pointer_engine.is_some())
            .field("has_loc_file", &self.loc_file_engine.is_some())
            .field("has_loc_line", &self.loc_line_engine.is_some())
            .field("has_fix_jq", &self.fix_engine.is_some())
            .field("has_fix_ops", &self.fix_ops_engine.is_some())
            .field("exceptions", &self.exceptions.len())
            .finish()
    }
}

impl Evaluator {
    /// Compile every rule across the given rulesets up-front.
    ///
    /// On any compile failure (jq compile error in `match.filter`,
    /// `check.jq`, `loc.file`, `loc.line`, or an `except` entry's `where`; or
    /// glob parse error in `match.glob`, `match.not` or an entry's `path`; or
    /// regex parse error in `check.pattern`), returns the
    /// corresponding [`ExecError`] tagged with
    /// the offending rule id so the CLI can point the user at the rule.
    ///
    /// # Errors
    ///
    /// Each in an [`ExecError::InRuleFile`] for a rule that has a file:
    ///
    /// - [`ExecError::RuleCompile`] when a jq expression fails to compile.
    /// - [`ExecError::GlobCompile`] when a `match.glob`, `match.not` or
    ///   `except` `path` pattern fails to compile.
    /// - [`ExecError::InvalidPattern`] when a `check.pattern` fails to compile
    ///   or can match no text.
    pub fn new(rulesets: Vec<RuleSet>) -> Result<Self> {
        let mut compiled = Vec::new();
        // Per-invocation jq compile cache. Lives only for the duration
        // of this `Evaluator::new` call so that two consecutive calls
        // don't share state (see [`JqCache`] for the full rationale).
        // Rules within a single ruleset OR across rulesets in the same
        // call get deduplication; rules across separate evaluators do
        // not.
        let mut cache: JqCache = JqCache::new();
        for set in rulesets {
            // Each ruleset's source flows into per-rule compilation so
            // schema_file resolution and embedded-schema lookups can
            // pick the right strategy per rule.
            let source = set.source;
            for rule in set.rules {
                let file = rule.file.clone();
                let rule = compile_rule_to_depth(rule, &source, 0, MAX_EXTRACT_DEPTH, &mut cache)
                    .map_err(|err| err.in_rule_file(file.as_deref()))?;
                compiled.push(Arc::new(rule));
            }
        }
        Ok(Self {
            rules: compiled,
            max_extract_depth: MAX_EXTRACT_DEPTH,
        })
    }

    /// Override the composite-rule recursion bound (Phase 4 of M11).
    ///
    /// Intended for unit tests that exercise the depth-exceeded branch
    /// without authoring 4 levels of self-similar composite rules. The
    /// production default is [`crate::composite::MAX_EXTRACT_DEPTH`]
    /// (`= 4`); the CLI does not surface this knob.
    ///
    /// Returns `self` for chaining: `Evaluator::new(...)?.with_max_extract_depth(2)`.
    #[must_use]
    pub fn with_max_extract_depth(mut self, depth: usize) -> Self {
        self.max_extract_depth = depth;
        self
    }

    /// Composite-rule recursion bound currently in effect — used by the
    /// per-evaluate dispatch and exposed for tests that pin the
    /// builder-method override.
    #[must_use]
    pub fn max_extract_depth(&self) -> usize {
        self.max_extract_depth
    }

    /// Run every applicable rule against `ir` and collect the resulting
    /// diagnostics.
    ///
    /// `format_name` is the canonical format name of the parsed document
    /// (e.g. `"yaml"`, `"json"`). Only rules whose `match.format` list
    /// includes that name are considered.
    ///
    /// Phase 2 of `add-ir-foundation` switched the input from
    /// `&serde_json::Value` to a borrowed [`dq_core::Ir<'_>`] so the
    /// evaluator can resolve `loc.pointer` against the input's provenance
    /// map / source bytes via [`dq_core::Ir::line_col_for`]. The
    /// document-level jq engines run over `ir.value()` (a NaN in the file
    /// is a jq number there); the borrowed `Ir` also carries the metadata
    /// needed for span-aware diagnostic positions without forcing every
    /// caller onto a span-preserving jaq fork.
    ///
    /// A rule that raises is logged as a `tracing::warn!` (see
    /// [`RuleError::warn`]) at the moment it raises, in step with the
    /// composite-rule warnings, and otherwise ignored; [`Evaluator::evaluate`]
    /// returns those errors instead. The findings an `except` entry covers are
    /// not among the diagnostics; [`Evaluator::evaluate_logging`] returns
    /// them too.
    ///
    /// A rule over several files ([`Check::Collect`]) does not run here, nor
    /// in any other call for one document: `ir` is only a part of what it
    /// checks. [`Evaluator::run_facts`] is how it runs.
    #[must_use]
    pub fn evaluate_file(
        &self,
        path: &Utf8Path,
        ir: &dq_core::Ir<'_>,
        format_name: &str,
    ) -> Vec<Diagnostic> {
        self.evaluate_logging(path, ir, format_name).diagnostics
    }

    /// Run every applicable rule against `ir` and log the ones that raise,
    /// as [`Evaluator::evaluate_file`] does, and return the diagnostics
    /// together with the findings an `except` entry covers
    /// ([`Evaluation::suppressed`]), what became of the entries
    /// ([`Evaluation::exceptions`]) and how far each rule got
    /// ([`Evaluation::reached`]).
    #[must_use]
    pub fn evaluate_logging(
        &self,
        path: &Utf8Path,
        ir: &dq_core::Ir<'_>,
        format_name: &str,
    ) -> Evaluation {
        let evaluation = Evaluation::logging(LoggedRuleErrors::All);
        self.evaluate_into(evaluation, path, Some(path), ir, format_name)
    }

    /// Start a run of the rules over several files, which none of the calls
    /// for one document runs ([`RuleReach::OverFiles`]): give the returned
    /// value every file of the run, then ask it for the findings.
    pub fn run_facts(&self) -> RunFacts<'_> {
        RunFacts::new(&self.rules)
    }

    /// How far each rule gets on the file at `path` before anything of it is
    /// read, in the order of [`Evaluator::rules`]:
    /// [`RuleReach::NoDocument`] where format and globs let the rule through,
    /// and [`RuleReach::NoText`] for a rule on text.
    /// It is all there is to say of a file that does not parse, or no
    /// document of which is evaluated; of any other, every evaluation says it
    /// too ([`Evaluation::reached`]).
    #[must_use]
    pub fn reach_before_documents(&self, path: &Utf8Path, format_name: &str) -> Vec<RuleReach> {
        self.rules
            .iter()
            .map(|rule| rule.reach_before_reading(path, format_name))
            .collect()
    }

    /// What [`Evaluation::exceptions`] says of the file at `path` before a
    /// document of it is read: the entries whose `path` matches it. It is all
    /// there is to say of a file that does not parse, or no document of which
    /// is evaluated.
    #[must_use]
    pub fn exceptions_before_documents(&self, path: &Utf8Path) -> Vec<Vec<ExceptionUse>> {
        self.rules
            .iter()
            .map(|rule| ExceptionRun::new(rule, Some(path)).into_uses())
            .collect()
    }

    /// Run every applicable rule against `ir`, as
    /// [`Evaluator::evaluate_file`] does, and return the diagnostics
    /// together with every [`RuleError`] a run must not pass with
    /// ([`RuleErrorStage::fails_run`]). The others, which only move a
    /// finding, are logged as `evaluate_file` logs them.
    #[must_use]
    pub fn evaluate_reporting(
        &self,
        path: &Utf8Path,
        ir: &dq_core::Ir<'_>,
        format_name: &str,
    ) -> Evaluation {
        let evaluation = Evaluation::logging(LoggedRuleErrors::Recovered);
        self.evaluate_into(evaluation, path, Some(path), ir, format_name)
    }

    /// Run every applicable rule against `ir`, as
    /// [`Evaluator::evaluate_file`] does, and return the diagnostics
    /// together with every [`RuleError`] — a rule expression that raised
    /// on this document. Nothing is logged.
    #[must_use]
    pub fn evaluate(&self, path: &Utf8Path, ir: &dq_core::Ir<'_>, format_name: &str) -> Evaluation {
        self.evaluate_into(Evaluation::default(), path, Some(path), ir, format_name)
    }

    /// [`Evaluator::evaluate`] for a document of no file, which no `except`
    /// entry with a `path` matches. `path` stands in for the file everywhere
    /// else.
    pub(crate) fn evaluate_unnamed(
        &self,
        path: &Utf8Path,
        ir: &dq_core::Ir<'_>,
        format_name: &str,
    ) -> Evaluation {
        self.evaluate_into(Evaluation::default(), path, None, ir, format_name)
    }

    /// Run every rule into `evaluation`. `except_path` is what the `path` of an
    /// `except` entry is matched against.
    fn evaluate_into(
        &self,
        evaluation: Evaluation,
        path: &Utf8Path,
        except_path: Option<&Utf8Path>,
        ir: &dq_core::Ir<'_>,
        format_name: &str,
    ) -> Evaluation {
        // The jq engines and the JSON Schema validator both run over
        // `ir.value()` itself (see [`run_on_document`] and
        // [`crate::schema_value`]); the `Ir` also gives the per-rule
        // helpers [`dq_core::Ir::line_col_for`] for `loc.pointer`
        // resolution.
        self.each_rule_into(evaluation, except_path, |rule, exceptions, out| {
            evaluate_one_rule_at_depth(
                rule,
                path,
                ir,
                format_name,
                0,
                self.max_extract_depth,
                exceptions,
                out,
            )
        })
    }

    /// Run every rule on text ([`Check::Pattern`]) against `text`, the whole
    /// file at `path`, and report as [`Evaluator::evaluate_reporting`] does for
    /// a document. `format_name` is the name of its format, or empty for a file
    /// of none dq knows. Every other rule gets as far as
    /// [`Evaluator::reach_before_documents`] says, so this and the evaluations
    /// of the documents of a file count as those of two documents do.
    #[must_use]
    pub fn evaluate_text_reporting(
        &self,
        path: &Utf8Path,
        text: &[u8],
        format_name: &str,
    ) -> Evaluation {
        let evaluation = Evaluation::logging(LoggedRuleErrors::Recovered);
        self.evaluate_text(evaluation, path, Some(path), text, format_name)
    }

    /// Run every rule on text into `evaluation`. `except_path` is what the
    /// `path` of an `except` entry is matched against.
    pub(crate) fn evaluate_text(
        &self,
        evaluation: Evaluation,
        path: &Utf8Path,
        except_path: Option<&Utf8Path>,
        text: &[u8],
        format_name: &str,
    ) -> Evaluation {
        let text = Text::of(text);
        self.each_rule_into(evaluation, except_path, |rule, exceptions, out| {
            let reach = rule.reach_before_reading(path, format_name);
            match (&rule.check, reach, &text) {
                (CompiledCheck::Pattern(pattern), RuleReach::NoText, Some(text)) => {
                    for violation in pattern.violations(text) {
                        let diagnostic = text_diagnostic(rule, path, pattern, &violation);
                        out.record_finding(diagnostic, Some(&violation.value), exceptions);
                    }
                    RuleReach::Checked
                }
                _ => reach,
            }
        })
    }

    /// Run `evaluate` for every rule and note in `evaluation` what it found and
    /// how far the rule got, which `evaluate` returns.
    fn each_rule_into(
        &self,
        mut evaluation: Evaluation,
        except_path: Option<&Utf8Path>,
        mut evaluate: impl FnMut(&CompiledRule, &mut ExceptionRun<'_>, &mut Evaluation) -> RuleReach,
    ) -> Evaluation {
        for rule in &self.rules {
            let mut exceptions = ExceptionRun::new(rule, except_path);
            let found_before = evaluation.diagnostics.len();
            let reach = evaluate(rule, &mut exceptions, &mut evaluation);
            evaluation.partial.push(
                exceptions.partial()
                    || matches!(reach, RuleReach::Raised | RuleReach::ExtractFailed),
            );
            evaluation.reached.push(reach);
            evaluation
                .found
                .push(evaluation.diagnostics.len() - found_before);
            evaluation.exceptions.push(exceptions.into_uses());
        }
        evaluation
    }

    /// Iterate over the rules compiled into this evaluator.
    ///
    /// Order matches the declaration order in the input rulesets — useful
    /// for `dq rules list` and `dq explain` callers that want a stable
    /// listing.
    pub fn rules(&self) -> impl Iterator<Item = &Rule> + '_ {
        self.rules.iter().map(|r| &r.rule)
    }

    /// Number of compiled rules — convenience for tests and reporters
    /// that want a count without iterating.
    #[must_use]
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// Slice of pre-compiled rules.
    ///
    /// Crate-internal accessor used by [`crate::Fixer`] so the autofix
    /// driver can re-run `match.format` / `match.glob` / `match.filter`
    /// gates and the `check.jq` "violation present?" check before
    /// applying `fix.jq`. Public iteration over `Rule` is exposed via
    /// [`Evaluator::rules`].
    #[must_use]
    pub(crate) fn compiled_rules(&self) -> &[Arc<CompiledRule>] {
        &self.rules
    }
}

/// Compile one [`Rule`] into a [`CompiledRule`] at the given recursion
/// depth.
///
/// `current_depth` is the position of `rule` in the composite chain
/// (0 = top level, 1 = nested inside a top-level composite, …). The
/// helper bumps `current_depth` when descending into a `Check::Composite`
/// `nested` rule and surfaces
/// [`crate::ExecError::CompositeDepthExceeded`] if the chain would
/// exceed `max_depth` at compile time. Production callers (the
/// [`Evaluator::new`] entry point and the recursive
/// [`crate::composite::compile_composite`]) drive this through
/// [`crate::composite::MAX_EXTRACT_DEPTH`]; tests can dial it down via
/// [`Evaluator::with_max_extract_depth`].
pub(crate) fn compile_rule_to_depth(
    rule: Rule,
    source: &RuleSource,
    current_depth: usize,
    max_depth: usize,
    cache: &mut JqCache,
) -> Result<CompiledRule> {
    let filter_engine = match rule.match_.filter.as_deref() {
        Some(expr) => Some(compile_or_cached(cache, expr, &rule.id)?),
        None => None,
    };
    let check = compile_check(&rule, source, current_depth, max_depth, cache)?;
    let globs = FileGlobs::compile(&rule.match_, &rule.id)?;
    let (loc_pointer_engine, loc_file_engine, loc_line_engine) = match rule.loc.as_ref() {
        Some(loc) => {
            let pointer = match loc.pointer.as_deref() {
                Some(expr) => Some(compile_or_cached(cache, expr, &rule.id)?),
                None => None,
            };
            let file = match loc.file.as_deref() {
                Some(expr) => Some(compile_or_cached(cache, expr, &rule.id)?),
                None => None,
            };
            let line = match loc.line.as_deref() {
                Some(expr) => Some(compile_or_cached(cache, expr, &rule.id)?),
                None => None,
            };
            (pointer, file, line)
        }
        None => (None, None, None),
    };
    // M10 + Phase 4: compile both `fix.jq` and `fix.ops` (each
    // `Option<String>`) up-front so per-file autofix runs don't pay
    // re-compilation cost. Compile-time failures surface here as the
    // same `RuleCompile` shape the lint runtime uses.
    let fix_engine = match rule.fix.as_ref().and_then(|f| f.jq.as_deref()) {
        Some(expr) => Some(compile_or_cached(cache, expr, &rule.id)?),
        None => None,
    };
    let fix_ops_engine = match rule.fix.as_ref().and_then(|f| f.ops.as_deref()) {
        Some(expr) => Some(compile_or_cached(cache, expr, &rule.id)?),
        None => None,
    };
    let exceptions = compile_exceptions(&rule, cache)?;

    Ok(CompiledRule {
        rule,
        filter_engine,
        check,
        globs,
        loc_pointer_engine,
        loc_file_engine,
        loc_line_engine,
        fix_engine,
        fix_ops_engine,
        exceptions,
    })
}

/// Compile the `check` block of a rule into a [`CompiledCheck`].
///
/// Routes the schema-bearing variants through [`crate::schema_check`],
/// the jq variant through [`JqEngine::compile`], and the composite
/// variant through [`crate::composite::compile_composite`] which
/// recursively compiles the `nested` rule and bumps the depth counter.
fn compile_check(
    rule: &Rule,
    source: &RuleSource,
    current_depth: usize,
    max_depth: usize,
    cache: &mut JqCache,
) -> Result<CompiledCheck> {
    match &rule.check {
        Check::Jq { jq, message } => {
            let engine = compile_or_cached(cache, jq, &rule.id)?;
            Ok(CompiledCheck::Jq {
                engine,
                message: message.clone(),
            })
        }
        Check::Schema {
            schema,
            message,
            notes,
        } => {
            let compiled = compile_inline(&rule.id, schema, notes, message.clone())?;
            Ok(CompiledCheck::Schema(compiled))
        }
        Check::SchemaFile {
            schema_file,
            message,
        } => {
            // For `@std/<ns>` rulesets, the schema file is embedded in
            // dq-lint and accessed via `dq_lint::std_schema(ns, file)`.
            // For local rules, we resolve the path against the directory
            // the rule file is in.
            if let RuleSource::Std(namespace) = source {
                let key = schema_file.as_str();
                // Strip any leading `./` so callers can write the
                // sibling path either way.
                let key = key.strip_prefix("./").unwrap_or(key);
                let text = dq_lint::std_schema(namespace, key).ok_or_else(|| {
                    ExecError::SchemaCompile {
                        rule_id: rule.id.clone(),
                        message: format!(
                            "embedded schema not found in @std/{namespace}: {schema_file}"
                        ),
                    }
                })?;
                let compiled = compile_from_embedded(&rule.id, text, message.clone())?;
                Ok(CompiledCheck::Schema(compiled))
            } else {
                let compiled = compile_from_file(
                    &rule.id,
                    schema_file,
                    rule.schema_dir.as_deref(),
                    message.clone(),
                )?;
                Ok(CompiledCheck::Schema(compiled))
            }
        }
        Check::Composite {
            extract,
            nested,
            message,
        } => {
            // Phase 4: recursively compile the nested rule and the
            // extract jq expression. Depth bumps inside
            // `compile_composite` so the entire chain is validated up
            // front; depth-exceeded surfaces as
            // `ExecError::CompositeDepthExceeded`.
            let compiled = compile_composite(
                &rule.id,
                extract,
                nested,
                message,
                source,
                current_depth,
                max_depth,
                cache,
            )?;
            Ok(CompiledCheck::Composite(Box::new(compiled)))
        }
        Check::Collect {
            sources,
            jq,
            message,
        } => {
            let compiled = compile_collect(&rule.id, sources, jq, message, cache)?;
            Ok(CompiledCheck::Collect(compiled))
        }
        Check::Pattern {
            pattern,
            absent,
            secret,
            message,
        } => {
            let compiled = CompiledPattern::compile(&rule.id, pattern, *absent, *secret, message)?;
            Ok(CompiledCheck::Pattern(compiled))
        }
    }
}

/// Run the per-rule pipeline against `(path, ir, format_name)` and
/// push any resulting findings and rule errors into `out`. `exceptions` are
/// those of the top-level rule, also for a nested one. Returns how far
/// the rule got; the caller keeps it, as only a top-level rule has an entry
/// in [`Evaluation::reached`]. `current_depth` /
/// `max_depth` carry the composite-recursion budget so a `Composite`
/// dispatch can recurse into its `nested` rule and trip the bound
/// without crashing. Every check runs over `ir.value()` itself.
///
/// Crate-internal: [`crate::composite::run_composite`] re-enters this
/// helper on the `nested` rule with `current_depth + 1`, so the composite
/// runtime can pin diagnostics to the inner rule's identity while the
/// outer evaluator keeps the depth budget honest.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_one_rule_at_depth(
    rule: &CompiledRule,
    path: &Utf8Path,
    ir: &dq_core::Ir<'_>,
    format_name: &str,
    current_depth: usize,
    max_depth: usize,
    exceptions: &mut ExceptionRun<'_>,
    out: &mut Evaluation,
) -> RuleReach {
    // 1. Format match. 2. Glob match.
    if let Some(gate) = rule.closed_to_file(path, format_name) {
        return gate;
    }

    // 3. Filter match.
    if let Some(filter) = rule.filter_engine.as_ref() {
        match run_on_document(filter, ir.value()) {
            Ok(out) => {
                if !out.first().is_some_and(is_truthy) {
                    return RuleReach::FilteredOut;
                }
            }
            Err(err) => {
                out.record_rule_error(RuleError::new(rule, RuleErrorStage::MatchFilter, &err));
                return RuleReach::Raised;
            }
        }
    }

    // 4. Check eval — dispatch on the compiled check variant.
    match &rule.check {
        CompiledCheck::Jq { engine, message } => {
            let violations = match run_on_document(engine, ir.value()) {
                Ok(v) => v,
                Err(err) => {
                    out.record_rule_error(RuleError::new(rule, RuleErrorStage::CheckJq, &err));
                    return RuleReach::Raised;
                }
            };
            for violation in &violations {
                let diagnostic = build_jq_diagnostic(rule, path, ir, violation, message, out);
                out.record_finding(diagnostic, Some(violation), exceptions);
            }
            RuleReach::Checked
        }
        CompiledCheck::Schema(compiled) => {
            run_schema_check(rule, compiled, path, ir, exceptions, out);
            RuleReach::Checked
        }
        CompiledCheck::Composite(compiled) => run_composite(
            rule,
            compiled,
            path,
            ir,
            current_depth,
            max_depth,
            exceptions,
            out,
        ),
        // `closed_to_file` has returned already.
        CompiledCheck::Collect(_) => RuleReach::OverFiles,
        // A document is not the text of the file.
        CompiledCheck::Pattern(_) => RuleReach::NoText,
    }
}

/// Run a document-level jq engine (`match.filter`, `check.jq`, a
/// composite `extract`, a fix) over the document's own value.
///
/// The document goes to jq as a [`dq_core::Value`], so a NaN or an
/// infinity in the file is a jq number there (`type == "number"`,
/// `isnan`), not the string `serde_json::Value` would make of it, and a
/// big number keeps its exact literal. The outputs stay
/// [`dq_core::Value`]s for the same reason: they feed `loc.*`
/// expressions, messages, `extract:` items and truthiness checks, and a
/// NaN a check returns is a number for `loc.*` too.
pub(crate) fn run_on_document(
    engine: &JqEngine,
    value: &dq_core::Value,
) -> std::result::Result<Vec<dq_core::Value>, dq_transform::JqError> {
    engine.run_value(value)
}

/// jq truthiness: everything but `false` and `null` holds. The first
/// output of a `match.filter` (or a fix's gate) must hold for the rule to
/// run.
pub(crate) fn is_truthy(value: &dq_core::Value) -> bool {
    !matches!(value, dq_core::Value::Bool(false) | dq_core::Value::Null)
}

/// Render a diagnostic for one jq-driven violation value.
fn build_jq_diagnostic(
    rule: &CompiledRule,
    path: &Utf8Path,
    ir: &dq_core::Ir<'_>,
    violation: &dq_core::Value,
    message_template: &str,
    out: &mut Evaluation,
) -> Diagnostic {
    let message = template::render(message_template, violation);
    let file = resolve_loc_file(rule, path, violation, out);
    let (line, col) = resolve_loc_position(rule, ir, violation, out);
    Diagnostic {
        rule_id: rule.rule.id.clone(),
        severity: rule.rule.severity,
        message,
        file,
        line,
        col,
        span: None,
        references: rule.rule.references.clone(),
        fix: rule.rule.fix.clone(),
    }
}

/// The finding of `rule` on text at `violation` in the file at `path`.
fn text_diagnostic(
    rule: &CompiledRule,
    path: &Utf8Path,
    pattern: &CompiledPattern,
    violation: &TextViolation,
) -> Diagnostic {
    Diagnostic {
        rule_id: rule.rule.id.clone(),
        severity: rule.rule.severity,
        message: pattern.message_of(violation),
        file: Some(path.to_path_buf()),
        line: violation.line,
        col: violation.col,
        span: None,
        references: rule.rule.references.clone(),
        fix: None,
    }
}

/// Run a JSON Schema check and append one finding per validation
/// error.
///
/// Each error's `instance_path` is parsed as an RFC 6901 [`Pointer`];
/// when the IR has a span for that pointer, the diagnostic's
/// `(line, col)` come from `Ir::line_col_for`. The message is
/// `[<message_prefix>: ]<keyword_location>: <error>` (see
/// [`schema_message`]) so reporters can show both the schema location and
/// the human-readable explanation.
///
/// `loc.file`, `loc.pointer`, and `loc.line` overrides on the rule are
/// honored via the same [`resolve_loc_file`] / [`resolve_loc_position`]
/// helpers that the jq path uses. The `violation` argument passed to
/// those helpers is the document's value at the schema error's
/// `instance_path` (or `Null` when the pointer is unresolvable), so any
/// jq expressions in the `loc.*` fields run against meaningful context. An
/// `except` entry's `where` sees the same value.
///
/// The validator reads `ir.value()` through [`crate::schema_value`]: a
/// NaN, an infinity and a big number are numbers to it, and its messages
/// spell them `.nan` / `.inf` / `-.inf` / the exact literal.
fn run_schema_check(
    rule: &CompiledRule,
    compiled: &CompiledSchemaCheck,
    path: &Utf8Path,
    ir: &dq_core::Ir<'_>,
    exceptions: &mut ExceptionRun<'_>,
    out: &mut Evaluation,
) {
    let value = ir.value();
    // Dedup key per `run_schema_check` invocation. JSON Schemas may
    // declare the same constraint at multiple schema locations
    // (e.g. a top-level `required` plus an `allOf`/`oneOf` subschema
    // that repeats it), and the validator dutifully yields one error
    // per location. To the user, two errors with the same
    // `(rule_id, instance_path, error_text)` are indistinguishable —
    // collapse them to one diagnostic while preserving emission order.
    //
    // Scope: one invocation only. Never share across files or rules,
    // because two legitimately-distinct rules can produce the same
    // `(instance_path, error_text)` against the same file.
    let mut seen: IndexSet<(String, String, String)> = IndexSet::new();
    let mut evaluation_paths =
        crate::schema_value::EvaluationPaths::new(&compiled.validator, value);
    for error in compiled
        .validator
        .iter_errors(crate::schema_value::DqNode(value))
    {
        let evaluation_path = evaluation_paths.of(&error);
        let pointer_str = error.instance_path().as_str();
        // The validator's error text (without the schema_path prefix)
        // is what the user sees as the actual violation. Use it for
        // dedup so duplicates at different `schema_path` locations
        // collapse, while distinct violations at the same path
        // (different `error_text`) are preserved.
        let error_text = crate::schema_value::error_text(&error);
        let dedup_key = (
            rule.rule.id.clone(),
            pointer_str.to_owned(),
            error_text.clone(),
        );
        if !seen.insert(dedup_key) {
            continue;
        }

        // Lift the offending sub-value out of the document so any
        // `loc.*` jq expressions run against the same shape an
        // equivalent jq check would have produced.
        let violation = Pointer::parse(pointer_str)
            .ok()
            .and_then(|pointer| pointer.resolve(value).ok().cloned())
            .unwrap_or(dq_core::Value::Null);
        let file = resolve_loc_file(rule, path, &violation, out);
        let (line, col) = if rule.has_position_override() {
            // The user opted into overrides; trust whatever the chain
            // returned, including the (1, 1) default that signals an
            // override miss.
            resolve_loc_position(rule, ir, &violation, out)
        } else {
            // No override set — fall back to the intrinsic
            // `instance_path → span` lookup the schema check used
            // before Phase 2.
            match Pointer::parse(pointer_str) {
                Ok(pointer) => ir
                    .line_col_for(&pointer)
                    .unwrap_or_else(|| ir.origin_line_col()),
                Err(parse_err) => {
                    tracing::trace!(
                        rule_id = %rule.rule.id,
                        pointer = %pointer_str,
                        error = %parse_err,
                        "schema instance_path failed to parse as RFC 6901; defaulting to the document start",
                    );
                    ir.origin_line_col()
                }
            }
        };
        // `evaluation_path()` is the dynamic path *including* `$ref`
        // traversals (`/properties/x/$ref/enum`) — what jsonschema
        // ≤ 0.38 exposed as `schema_path`. Since 0.39 `schema_path()` is
        // the canonical location without `$ref` (`/$defs/codes/enum`);
        // using it would silently change every diagnostic under a `$ref`.
        // dq's own keywords get theirs from `EvaluationPaths`.
        let keyword = evaluation_path.as_str();
        let message = schema_message(compiled.message_prefix.as_deref(), keyword, &error_text);
        let diagnostic = Diagnostic {
            rule_id: rule.rule.id.clone(),
            severity: rule.rule.severity,
            message,
            file,
            line,
            col,
            span: None,
            references: rule.rule.references.clone(),
            fix: rule.rule.fix.clone(),
        };
        out.record_finding(diagnostic, Some(&violation), exceptions);
    }
}

/// The message of one schema validation error: `<keyword>: <error_text>`,
/// behind the rule's `message` prefix and `: ` when the rule has one — the
/// separator a composite puts between its `message` and a nested
/// diagnostic. Trailing whitespace and one trailing `:` of the prefix are
/// dropped first, so `shape`, `shape:` and `shape: ` all give
/// `shape: /required: …`; a blank prefix is no prefix.
fn schema_message(prefix: Option<&str>, keyword: &str, error_text: &str) -> String {
    prefixed(
        prefix.unwrap_or_default(),
        &format!("{keyword}: {error_text}"),
    )
}

/// `rest` behind a rule's `message` prefix and `: ` — how a schema rule
/// puts its prefix ahead of each error and a composite rule ahead of each
/// nested diagnostic and parse failure. Trailing whitespace and one
/// trailing `:` of the prefix are dropped first, so `shape`, `shape:` and
/// `shape: ` read alike; a blank prefix is no prefix and `rest` stands
/// alone.
pub(crate) fn prefixed(prefix: &str, rest: &str) -> String {
    let prefix = prefix.trim_end();
    let prefix = prefix.strip_suffix(':').unwrap_or(prefix).trim_end();
    if prefix.is_empty() {
        rest.to_owned()
    } else {
        format!("{prefix}: {rest}")
    }
}

/// Resolve the `file` field for the diagnostic. When `loc.file` is set
/// and produces a non-empty string, use that; otherwise default to the
/// file under check. A `loc.file` that raises is a [`RuleError`] recorded
/// on the [`Evaluation`].
fn resolve_loc_file(
    rule: &CompiledRule,
    path: &Utf8Path,
    violation: &dq_core::Value,
    errors: &mut Evaluation,
) -> Option<Utf8PathBuf> {
    if let Some(engine) = rule.loc_file_engine.as_ref() {
        match engine.run_value(violation) {
            Ok(out) => {
                if let Some(dq_core::Value::String(s)) = out.first()
                    && !s.is_empty()
                {
                    return Some(Utf8PathBuf::from(s));
                }
            }
            Err(err) => {
                errors.record_rule_error(RuleError::new(rule, RuleErrorStage::LocFile, &err));
            }
        }
    }
    Some(path.to_path_buf())
}

/// Resolve the diagnostic's `(line, col)` per the new Phase 2 chain:
/// `loc.pointer` → `loc.line` → intrinsic.
///
/// 1. **`loc.pointer`** (preferred): evaluate the jq expression. If the
///    first output is a non-empty string AND parses as a [`Pointer`] AND
///    [`dq_core::Ir::line_col_for`] resolves to `Some((line, col))`,
///    return it. Any failure (jq runtime error, non-string output, empty
///    string, parse failure, span miss, no source bytes on the IR) falls
///    through to step 2.
/// 2. **`loc.line`** (deprecated, M8 fallback): evaluate the jq
///    expression and coerce the first output to a positive `u32`. On
///    success, return `(line, 1)`. On any failure or out-of-range
///    integer, fall through to step 3. `col` is hard-coded to `1` in the
///    legacy path because `loc.line` was only ever a line override —
///    matching the M8 semantics byte-for-byte.
/// 3. **Default**: `(1, 1)`.
///
/// Each step in the chain emits a `tracing::trace!` describing which
/// branch won — useful for rule authors debugging why their `loc.pointer`
/// did not resolve. Failures inside `loc.pointer` are deliberately *not*
/// `warn!`-level: a missing span is a normal fall-through case (the rule
/// emits a synthesised pointer like `/missing` for a violation that was
/// not present in the source).
fn resolve_loc_position(
    rule: &CompiledRule,
    ir: &dq_core::Ir<'_>,
    violation: &dq_core::Value,
    errors: &mut Evaluation,
) -> (u32, u32) {
    // Step 1: loc.pointer.
    if let Some(engine) = rule.loc_pointer_engine.as_ref()
        && let Some(position) =
            pointer_position(engine, &rule.rule.id, "loc.pointer", ir, violation)
    {
        return position;
    }

    // Step 2: loc.line (M8 legacy path).
    if let Some(engine) = rule.loc_line_engine.as_ref() {
        match engine.run_value(violation) {
            Ok(out) => {
                if let Some(dq_core::Value::Int(n)) = out.first()
                    && let Ok(line) = u32::try_from(*n)
                    && line >= 1
                {
                    tracing::trace!(
                        rule_id = %rule.rule.id,
                        line,
                        "loc.line legacy path resolved",
                    );
                    return (line, 1);
                }
            }
            Err(err) => {
                errors.record_rule_error(RuleError::new(rule, RuleErrorStage::LocLine, &err));
            }
        }
    }

    // Step 3: default — the top of the file, or of the document for one
    // document of a stream.
    ir.origin_line_col()
}

/// The `(line, col)` of the place in `ir` that `engine`, the expression
/// `field` of the rule `rule_id`, points to from `value`. `None` when it
/// raises, gives no pointer, or gives one without a position, each with a
/// `trace` line.
pub(crate) fn pointer_position(
    engine: &JqEngine,
    rule_id: &str,
    field: &str,
    ir: &dq_core::Ir<'_>,
    value: &dq_core::Value,
) -> Option<(u32, u32)> {
    let out = match engine.run_value(value) {
        Ok(out) => out,
        Err(err) => {
            // Runtime errors here are normal fall-through territory (the
            // value may not have the field the expression expects). Logged
            // at `trace!` rather than `warn!` to avoid noise; the legacy
            // `loc.line` warns for backward compatibility.
            tracing::trace!(
                rule_id = %rule_id,
                error = %err,
                "{field} raised a runtime error; falling through",
            );
            return None;
        }
    };
    let text = match out.first() {
        Some(dq_core::Value::String(text)) if !text.is_empty() => text,
        Some(_) => {
            tracing::trace!(
                rule_id = %rule_id,
                "{field} first output was not a non-empty string; falling through",
            );
            return None;
        }
        None => {
            tracing::trace!(
                rule_id = %rule_id,
                "{field} produced empty output stream; falling through",
            );
            return None;
        }
    };
    let pointer = match Pointer::parse(text) {
        Ok(pointer) => pointer,
        Err(err) => {
            tracing::trace!(
                rule_id = %rule_id,
                pointer = %text,
                error = %err,
                "{field} output failed to parse; falling through",
            );
            return None;
        }
    };
    let position = ir.line_col_for(&pointer);
    match position {
        Some((line, col)) => tracing::trace!(
            rule_id = %rule_id,
            pointer = %text,
            line,
            col,
            "{field} resolved span via Ir::line_col_for",
        ),
        None => tracing::trace!(
            rule_id = %rule_id,
            pointer = %text,
            "{field} parsed but no span on Ir; falling through",
        ),
    }
    position
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::Severity;
    use crate::ruleset::RuleSource;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn prefixed_trims_one_colon_and_blanks_and_drops_a_blank_prefix() {
        for prefix in ["cfg", "cfg:", "cfg: ", "cfg :  "] {
            assert_eq!(prefixed(prefix, "rest"), "cfg: rest", "{prefix:?}");
        }
        assert_eq!(prefixed("cfg::", "rest"), "cfg:: rest");
        for blank in ["", "  ", " : "] {
            assert_eq!(prefixed(blank, "rest"), "rest", "{blank:?}");
        }
    }

    /// Build a minimal ruleset by parsing one or more YAML rule documents.
    fn ruleset_from_yaml(yaml: &str) -> RuleSet {
        RuleSet::from_str(yaml, RuleSource::Inline).expect("parse ruleset for test")
    }

    fn evaluator_from_yaml(yaml: &str) -> Evaluator {
        Evaluator::new(vec![ruleset_from_yaml(yaml)]).expect("build evaluator")
    }

    /// Build an [`OwnedIr`] for the test path so existing call sites can
    /// keep constructing a `serde_json::Value` and feed the evaluator
    /// through the new Phase 2 IR signature without rewriting every
    /// fixture. The returned `OwnedIr` carries an empty
    /// [`dq_core::ProvenanceMap`] (no spans available — these tests
    /// pre-date span propagation, so `loc.pointer` resolution will
    /// correctly fall through to the legacy `loc.line` / default path).
    fn ir_for_test(value: &serde_json::Value, format: &str) -> dq_core::OwnedIr {
        use dq_core::FormatTag;
        let dq_value = dq_core::Value::from_serde_json(value);
        let format_tag = match format {
            "yaml" => FormatTag::Yaml,
            "json" => FormatTag::Json,
            _ => FormatTag::Json,
        };
        dq_core::OwnedIr::new(dq_value, dq_core::ProvenanceMap::new(), format_tag)
    }

    const RULE_NAME_NOT_EMPTY: &str = r#"
id: test.name-not-empty
description: name must not be empty
severity: error
match:
  format: yaml
check:
  jq: 'select(.name == "") | .'
  message: 'name is empty'
"#;

    #[test]
    fn evaluator_matches_format_and_emits_one_diagnostic() {
        let eval = evaluator_from_yaml(RULE_NAME_NOT_EMPTY);
        let path = Utf8PathBuf::from("doc.yaml");
        let value = json!({"name": ""});
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(&path, &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].rule_id, "test.name-not-empty");
        assert_eq!(diags[0].severity, Severity::Error);
        assert_eq!(diags[0].message, "name is empty");
        assert_eq!(diags[0].file.as_ref().unwrap(), &path);
        assert_eq!(diags[0].line, 1);
        assert_eq!(diags[0].col, 1);
    }

    #[test]
    fn evaluator_runs_jq_over_a_yaml_nan_as_a_number() {
        let rule = r#"
id: test.x-is-nan
description: x must not be NaN
severity: error
match:
  format: yaml
  filter: '.x | type == "number"'
check:
  jq: 'select(.x | isnan) | {t: (.x | type)}'
  message: 'x is a NaN {{ .t }}'
"#;
        let eval = evaluator_from_yaml(rule);
        let doc = dq_core::parse_yaml_with_spans(b"x: .nan\n").expect("parse yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &doc.as_ir(), "yaml");
        let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(messages, ["x is a NaN number"]);
    }

    #[test]
    fn loc_runs_over_a_violation_nan_as_a_number() {
        // The violation is the NaN itself; `loc.pointer` / `loc.file` /
        // `loc.line` see a jq number, so `isnan` holds instead of raising
        // on the string a serde_json copy made of it.
        let rule = r#"
id: test.loc-nan
description: x
severity: error
match:
  format: yaml
check:
  jq: '.x | select(isnan)'
  message: 'x is {{ . }}'
loc:
  pointer: 'if isnan then "/x" else "/nope" end'
  file: 'if isnan then "nan.yaml" else "other.yaml" end'
"#;
        let eval = evaluator_from_yaml(rule);
        let doc = dq_core::parse_yaml_with_spans(b"a: 1\nx: .nan\n").expect("parse yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &doc.as_ir(), "yaml");
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].message, "x is .nan");
        assert_eq!((diags[0].line, diags[0].col), (2, 4));
        assert_eq!(diags[0].file.as_deref(), Some(Utf8Path::new("nan.yaml")));
    }

    #[test]
    fn schema_check_reads_a_yaml_nan_as_a_number() {
        let rule = r#"
id: test.schema-nan
description: x
severity: error
match:
  format: yaml
check:
  schema:
    properties:
      n: { type: number }
      s: { type: string }
loc:
  line: 'if isnan then 7 else 9 end'
"#;
        let eval = evaluator_from_yaml(rule);
        let doc = dq_core::parse_yaml_with_spans(b"n: .nan\ns: -.inf\n").expect("parse yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("doc.yaml"), &doc.as_ir(), "yaml");
        let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(
            messages,
            [r#"/properties/s/type: -.inf is not of type "string""#]
        );
        assert_eq!(diags[0].line, 9, "loc.line ran over the -.inf: not a NaN");
    }

    #[test]
    fn evaluator_skips_rules_with_non_matching_format() {
        let eval = evaluator_from_yaml(RULE_NAME_NOT_EMPTY);
        let value = json!({"name": ""});
        let owned = ir_for_test(&value, "json");
        let diags =
            eval.evaluate_file(&Utf8PathBuf::from("doc.json"), &owned.to_borrowed(), "json");
        assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
    }

    #[test]
    fn evaluator_template_substitutes_violation_field() {
        let yaml = r#"
id: test.template
description: x
severity: warn
match:
  format: yaml
check:
  jq: '.containers[]'
  message: "container '{{ .name }}' uses image {{ .image }}"
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({"containers": [{"name": "web", "image": "nginx:latest"}]});
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].message, "container 'web' uses image nginx:latest");
    }

    #[test]
    fn filter_returning_false_skips_check() {
        let yaml = r#"
id: test.filter-false
description: x
severity: error
match:
  format: yaml
  filter: 'false'
check:
  jq: '.'
  message: 'should not fire'
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({"a": 1});
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.yaml"), &owned.to_borrowed(), "yaml");
        assert!(diags.is_empty());
    }

    #[test]
    fn filter_returning_null_skips_check() {
        let yaml = r#"
id: test.filter-null
description: x
severity: error
match:
  format: yaml
  filter: 'null'
check:
  jq: '.'
  message: 'should not fire'
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({"a": 1});
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.yaml"), &owned.to_borrowed(), "yaml");
        assert!(diags.is_empty());
    }

    #[test]
    fn filter_returning_true_runs_check() {
        let yaml = r#"
id: test.filter-true
description: x
severity: error
match:
  format: yaml
  filter: 'true'
check:
  jq: '.'
  message: 'fires'
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({"a": 1});
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1);
    }

    #[test]
    fn filter_returning_string_runs_check() {
        // Any non-null, non-false output is truthy (matches D5 contract).
        let yaml = r#"
id: test.filter-string
description: x
severity: error
match:
  format: yaml
  filter: '"yes"'
check:
  jq: '.'
  message: 'fires'
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({"a": 1});
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1);
    }

    #[test]
    fn glob_match_filters_by_path() {
        let yaml = r#"
id: test.glob
description: x
severity: error
match:
  format: yaml
  glob: '**/foo.yaml'
check:
  jq: '.'
  message: 'fires'
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({});
        let owned = ir_for_test(&value, "yaml");
        let matched = eval.evaluate_file(
            &Utf8PathBuf::from("dir/foo.yaml"),
            &owned.to_borrowed(),
            "yaml",
        );
        assert_eq!(matched.len(), 1, "expected glob match for dir/foo.yaml");

        let skipped = eval.evaluate_file(
            &Utf8PathBuf::from("dir/bar.yaml"),
            &owned.to_borrowed(),
            "yaml",
        );
        assert!(skipped.is_empty(), "expected glob to skip dir/bar.yaml");
    }

    #[test]
    fn check_emitting_multiple_violations_produces_multiple_diagnostics() {
        let yaml = r#"
id: test.multi
description: x
severity: warn
match:
  format: yaml
check:
  jq: '.containers[]'
  message: 'name={{ .name }}'
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({"containers": [{"name": "a"}, {"name": "b"}, {"name": "c"}]});
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 3);
        let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(messages, vec!["name=a", "name=b", "name=c"]);
    }

    #[test]
    fn loc_file_jq_override_replaces_path() {
        let yaml = r#"
id: test.loc-file
description: x
severity: error
match:
  format: yaml
check:
  jq: '.'
  message: 'msg'
loc:
  file: '"override.yaml"'
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({});
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(
            &Utf8PathBuf::from("real.yaml"),
            &owned.to_borrowed(),
            "yaml",
        );
        assert_eq!(diags.len(), 1);
        assert_eq!(
            diags[0].file.as_ref().unwrap(),
            &Utf8PathBuf::from("override.yaml")
        );
    }

    #[test]
    fn loc_line_jq_override_sets_line_number() {
        let yaml = r#"
id: test.loc-line
description: x
severity: error
match:
  format: yaml
check:
  jq: '.'
  message: 'msg'
loc:
  line: '42'
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({});
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(
            &Utf8PathBuf::from("real.yaml"),
            &owned.to_borrowed(),
            "yaml",
        );
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].line, 42);
    }

    #[test]
    fn unknown_jq_function_produces_rule_compile_error() {
        let yaml = r#"
id: test.bad-jq
description: x
severity: error
match:
  format: yaml
check:
  jq: 'no_such_function'
  message: 'msg'
"#;
        let err = Evaluator::new(vec![ruleset_from_yaml(yaml)]).expect_err("expected RuleCompile");
        match err {
            ExecError::RuleCompile { rule_id, .. } => {
                assert_eq!(rule_id, "test.bad-jq");
            }
            other => panic!("expected RuleCompile, got {other:?}"),
        }
    }

    #[test]
    fn a_leading_dot_slash_does_not_count_for_a_glob() {
        for (glob, path, admits) in [
            ("k8s/*.yaml", "k8s/a.yaml", true),
            ("k8s/*.yaml", "./k8s/a.yaml", true),
            ("./k8s/*.yaml", "k8s/a.yaml", true),
            ("./k8s/*.yaml", "./k8s/a.yaml", true),
            ("k8s/*.yaml", "../k8s/a.yaml", false),
            ("k8s/*.yaml", "/k8s/a.yaml", false),
            (".k8s/*.yaml", ".k8s/a.yaml", true),
        ] {
            let evaluator = evaluator_from_yaml(&format!(
                "id: t.g\ndescription: d\nseverity: error\nmatch: {{ format: yaml, glob: '{glob}' }}\n\
                 check: {{ jq: '.', message: m }}\n"
            ));
            let rule = &evaluator.rules[0];
            assert_eq!(rule.globs.admit(path), admits, "{glob} {path}");
        }
    }

    #[test]
    fn invalid_glob_produces_glob_compile_error() {
        let yaml = r#"
id: test.bad-glob
description: x
severity: error
match:
  format: yaml
  glob: '[unbalanced'
check:
  jq: '.'
  message: 'msg'
"#;
        let err = Evaluator::new(vec![ruleset_from_yaml(yaml)]).expect_err("expected GlobCompile");
        match err {
            ExecError::GlobCompile { rule_id, .. } => {
                assert_eq!(rule_id, "test.bad-glob");
            }
            other => panic!("expected GlobCompile, got {other:?}"),
        }
    }

    #[test]
    fn check_runtime_error_is_logged_and_skipped_not_panic() {
        // `.foo + 1` against a string crashes at runtime — the evaluator
        // must not panic; instead it logs a warning and skips the rule
        // for this file.
        let yaml = r#"
id: test.runtime-fail
description: x
severity: error
match:
  format: yaml
check:
  jq: '. + 1'
  message: 'msg'
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!("a-string");
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.yaml"), &owned.to_borrowed(), "yaml");
        // No diagnostics emitted — but no panic either.
        assert!(diags.is_empty());
    }

    #[test]
    fn rules_iterator_yields_rules_in_declaration_order() {
        let yaml = r#"
id: alpha.one
description: x
severity: warn
match:
  format: yaml
check:
  jq: '.'
  message: 'm'
---
id: beta.two
description: x
severity: warn
match:
  format: yaml
check:
  jq: '.'
  message: 'm'
"#;
        let eval = evaluator_from_yaml(yaml);
        let ids: Vec<&str> = eval.rules().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["alpha.one", "beta.two"]);
        assert_eq!(eval.rule_count(), 2);
    }

    #[test]
    fn assert_evaluator_send_sync_clone() {
        fn require_send_sync_clone<T: Send + Sync + Clone>(_: &T) {}
        let eval = evaluator_from_yaml(RULE_NAME_NOT_EMPTY);
        require_send_sync_clone(&eval);
        // Cloning bumps the per-rule Arc refcount; both clones still run.
        let cloned = eval.clone();
        let value = json!({"name": ""});
        let owned = ir_for_test(&value, "yaml");
        let diags =
            cloned.evaluate_file(&Utf8PathBuf::from("d.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1);
    }

    // -- Phase 2: `loc.pointer` chain tests -------------------------------
    //
    // These pin the four spec scenarios under "Location override via `loc:`"
    // (the `loc.file` scenario is already covered by
    // `loc_file_jq_override_replaces_path` above):
    //
    //   1. `loc.pointer` resolves to span line/col.
    //   2. `loc.pointer` falls through to `loc.line` when span is missing.
    //   3. `loc.line`-only override (legacy path) still works after Phase 2.
    //   4. `loc:` absent → default (1, 1).
    //
    // The first test reaches into `dq_core` and constructs a provenance map
    // by hand so the test owns the byte offset / span / pointer mapping
    // without depending on a real parser (the `tests/` integration test
    // pins the same chain against a real YAML parse).

    /// Build a 1-indexed `(line, col)` → byte-offset lookup against `bytes`.
    /// Mirrors the Phase 2 evaluator helper byte-for-byte; used to point a
    /// constructed `ValueSpan` at a known position.
    fn byte_offset(bytes: &[u8], line: u32, col: u32) -> usize {
        let mut cur_line: u32 = 1;
        let mut cur_col: u32 = 1;
        for (i, &b) in bytes.iter().enumerate() {
            if cur_line == line && cur_col == col {
                return i;
            }
            if b == b'\n' {
                cur_line = cur_line.saturating_add(1);
                cur_col = 1;
            } else {
                cur_col = cur_col.saturating_add(1);
            }
        }
        bytes.len()
    }

    /// Construct synthetic source bytes with `name: web` placed at the
    /// requested 1-indexed (line, col). Returned tuple is
    /// `(bytes, span_start)` — span_start is the byte offset corresponding
    /// to the requested `(line, col)`. Tests then assert the diagnostic's
    /// resolved position equals the requested `(line, col)`.
    fn synthesize_bytes_with_span_at(line: u32, col: u32) -> (Vec<u8>, usize) {
        // Pad with N-1 newlines, then col-1 spaces, then the value `web`.
        let line_padding = (line.saturating_sub(1)) as usize;
        let col_padding = (col.saturating_sub(1)) as usize;
        let mut bytes: Vec<u8> = Vec::with_capacity(line_padding + col_padding + 4);
        bytes.extend(std::iter::repeat_n(b'\n', line_padding));
        bytes.extend(std::iter::repeat_n(b' ', col_padding));
        bytes.extend_from_slice(b"web\n");
        let start = byte_offset(&bytes, line, col);
        (bytes, start)
    }

    #[test]
    fn loc_pointer_resolves_to_span_line_and_col() {
        // Spec scenario 1: `loc.pointer` resolves to span line.
        // Build an `Ir<'_>` whose provenance map carries an `Original` entry
        // for `/spec/containers/0` with a span pointing at byte offset
        // corresponding to (line 12, col 5). Then run a rule whose
        // `loc.pointer` jq emits `"/spec/containers/0"` and assert the
        // diagnostic resolved to (12, 5).
        use dq_core::document::spans::{SpanContext, ValueSpan};
        use dq_core::{FormatTag, Pointer, Provenance, ProvenanceMap, Value};

        let yaml = r#"
id: test.loc-pointer-span
description: x
severity: error
match:
  format: yaml
check:
  jq: '{"idx": 0}'
  message: 'msg'
loc:
  pointer: '"/spec/containers/" + (.idx|tostring)'
"#;
        let eval = evaluator_from_yaml(yaml);

        let (bytes, start) = synthesize_bytes_with_span_at(12, 5);
        let pointer = Pointer::parse("/spec/containers/0").expect("pointer parses");
        let mut provenance = ProvenanceMap::new();
        provenance.insert(
            pointer.as_canonical(),
            Provenance::original(
                pointer.clone(),
                Some(ValueSpan {
                    value_range: start..(start + 3),
                    line_range: 0..0,
                    indent: 0,
                    context: SpanContext::BlockMapValue,
                }),
            ),
        );
        // The actual `Value` shape is irrelevant — `loc.pointer` is the
        // jq-emitted string `/spec/containers/0`, looked up against the
        // provenance map. The check.jq emits a synthetic violation
        // independent of the document.
        let value = Value::Map(indexmap::IndexMap::new());
        let ir = dq_core::Ir::with_bytes(&value, &provenance, FormatTag::Yaml, &bytes);

        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.yaml"), &ir, "yaml");
        assert_eq!(diags.len(), 1, "expected one diagnostic, got: {diags:?}");
        assert_eq!(
            diags[0].line, 12,
            "loc.pointer must resolve span line via Ir::line_col_for"
        );
        assert_eq!(
            diags[0].col, 5,
            "loc.pointer must resolve span col via Ir::line_col_for"
        );
    }

    #[test]
    fn loc_pointer_falls_through_to_loc_line_when_span_missing() {
        // Spec scenario 2: `loc.pointer` falls through to `loc.line` when
        // the span is missing. The IR has NO entry for `/missing`, so the
        // pointer resolution returns `None` and the chain falls through
        // to `loc.line`, which evaluates `.line` against `{"line": 7}`.
        let yaml = r#"
id: test.loc-pointer-fallthrough
description: x
severity: error
match:
  format: yaml
check:
  jq: '{"line": 7}'
  message: 'msg'
loc:
  pointer: '"/missing"'
  line: '.line'
"#;
        let eval = evaluator_from_yaml(yaml);
        // Empty provenance map means `/missing` lookup yields `None`; the
        // evaluator MUST then fall through to `loc.line`.
        let value = json!({});
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1, "expected one diagnostic, got: {diags:?}");
        assert_eq!(
            diags[0].line, 7,
            "loc.pointer with no span must fall through to loc.line",
        );
    }

    #[test]
    fn loc_line_jq_override_alone_still_works() {
        // Spec scenario 3 (legacy path): `loc.line` jq-only override still
        // works after the Phase 2 chain refactor. Pins backward
        // compatibility — M8-era rules with no `loc.pointer` must be
        // unaffected by the new chain.
        let yaml = r#"
id: test.loc-line-only
description: x
severity: error
match:
  format: yaml
check:
  jq: '{"position": {"line": 42}}'
  message: 'msg'
loc:
  line: '.position.line'
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({});
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1, "expected one diagnostic, got: {diags:?}");
        assert_eq!(
            diags[0].line, 42,
            "legacy `loc.line` jq override must still resolve",
        );
        assert_eq!(diags[0].col, 1, "legacy loc.line path hard-codes col=1");
    }

    #[test]
    fn loc_block_absent_uses_default_line_one() {
        // Spec scenario 4: `loc:` absent → default (1, 1).
        // Mirrors `evaluator_matches_format_and_emits_one_diagnostic` but
        // pins the contract explicitly — a regression that, say, started
        // returning `(0, 0)` on an absent `loc:` block would surface here
        // even if the broader smoke test continued to pass.
        let yaml = r#"
id: test.loc-absent
description: x
severity: error
match:
  format: yaml
check:
  jq: '.'
  message: 'msg'
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({"a": 1});
        let owned = ir_for_test(&value, "yaml");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(diags.len(), 1, "expected one diagnostic, got: {diags:?}");
        assert_eq!(
            (diags[0].line, diags[0].col),
            (1, 1),
            "absent `loc:` block must default to (1, 1)",
        );
    }

    #[test]
    fn schema_check_deduplicates_identical_diagnostics_per_path() {
        // Regression: jsonschema validators yield one error per schema
        // location, so a schema that declares the same `required`
        // constraint twice (once at the top level, once inside an
        // `allOf` subschema) produced two duplicate diagnostics for a
        // single missing-property violation — the user-visible bug
        // reported as `jsonschema.kubernetes-crd-shape` emitting two
        // identical "metadata is required" rows.
        //
        // After the fix, `run_schema_check` keys each emitted
        // diagnostic by `(rule_id, instance_path, error_text)` per
        // invocation and skips repeats, so the same violation yields
        // exactly one diagnostic regardless of how many schema
        // locations declared the constraint.
        let yaml = r#"
id: test.schema-dedup
description: x
severity: error
match:
  format: json
check:
  schema:
    type: object
    required: [metadata]
    allOf:
      - required: [metadata]
"#;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({});
        let owned = ir_for_test(&value, "json");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.json"), &owned.to_borrowed(), "json");
        assert_eq!(
            diags.len(),
            1,
            "duplicate diagnostics for the same (instance_path, error_text) must collapse, got: {diags:?}",
        );
        assert_eq!(diags[0].rule_id, "test.schema-dedup");
        assert!(
            diags[0].message.to_lowercase().contains("metadata"),
            "expected the surviving diagnostic to mention the missing property, got: {}",
            diags[0].message,
        );
    }

    #[test]
    fn schema_check_message_keyword_location_keeps_ref_traversal() {
        // Pins the `<keyword_location>: <error>` message shape for an
        // error reached through `$ref`. jsonschema ≥ 0.39 split the old
        // `schema_path` (which included `$ref`) into `evaluation_path()`
        // (still includes it) and `schema_path()` (canonical target,
        // `/$defs/code/enum`). The diagnostic must keep the former.
        let yaml = r##"
id: test.schema-ref-location
description: x
severity: error
match:
  format: json
check:
  schema:
    type: object
    properties:
      code:
        $ref: "#/$defs/code"
    $defs:
      code:
        enum: [AA, BB]
"##;
        let eval = evaluator_from_yaml(yaml);
        let value = json!({"code": "CC"});
        let owned = ir_for_test(&value, "json");
        let diags = eval.evaluate_file(&Utf8PathBuf::from("d.json"), &owned.to_borrowed(), "json");
        assert_eq!(diags.len(), 1, "expected one diagnostic, got: {diags:?}");
        assert_eq!(
            diags[0].message,
            r#"/properties/code/$ref/enum: "CC" is not one of "AA" or "BB""#,
        );
    }

    /// Build an evaluator around a one-rule ruleset whose `check.schema` is
    /// the given inline JSON text.
    fn compile_root_schema(schema: &str) -> Result<Evaluator> {
        Evaluator::new(vec![ruleset_from_yaml(&format!(
            "id: test.schema-root-draft\ndescription: x\nseverity: error\nmatch:\n  format: \
             json\ncheck:\n  schema: {schema}\n"
        ))])
    }

    /// Diagnostic messages the schema produces for `value`.
    fn root_schema_messages(schema: &str, value: serde_json::Value) -> Vec<String> {
        let owned = ir_for_test(&value, "json");
        compile_root_schema(schema)
            .expect("build evaluator")
            .evaluate_file(&Utf8PathBuf::from("d.json"), &owned.to_borrowed(), "json")
            .into_iter()
            .map(|diag| diag.message)
            .collect()
    }

    /// The compile error the schema is rejected with, rendered.
    fn root_schema_compile_error(schema: &str) -> String {
        match compile_root_schema(schema) {
            Ok(_) => panic!("schema must fail to compile: {schema}"),
            Err(err) => err.to_string(),
        }
    }

    #[test]
    fn schema_check_validates_a_root_draft_07_schema_as_2020_12() {
        // jsonschema 0.34 compiled a root `$schema` of draft-04/06/07 but
        // validated nothing. 0.61 validates it — with 2020-12 semantics,
        // since the validator is built with an explicit 2020-12 draft. The
        // owner kept the new behaviour; this pins it.
        let draft7 = r##""http://json-schema.org/draft-07/schema#""##;

        assert_eq!(
            root_schema_messages(
                &format!(r#"{{"$schema": {draft7}, "required": ["zz"]}}"#),
                json!({}),
            ),
            vec![r#"/required: "zz" is a required property"#.to_owned()],
        );
        assert_eq!(
            root_schema_messages(
                &format!(r#"{{"$schema": {draft7}, "type": "object"}}"#),
                json!([1]),
            ),
            vec![r#"/type: [1] is not of type "object""#.to_owned()],
        );
        // 2020-12, not draft-07: a keyword next to `$ref` still applies...
        assert_eq!(
            root_schema_messages(
                &format!(
                    r##"{{"$schema": {draft7}, "$ref": "#/definitions/x",
                        "definitions": {{"x": {{}}}}, "required": ["zz"]}}"##
                ),
                json!({}),
            ),
            vec![r#"/required: "zz" is a required property"#.to_owned()],
        );
        // ...and the draft-07 array form of `items` fails the compile.
        let err = root_schema_compile_error(&format!(
            r#"{{"$schema": {draft7}, "items": [{{"type": "string"}}]}}"#
        ));
        assert!(
            err.contains("schema failed to compile")
                && err.contains(r#"[{"type":"string"}] is not of types "boolean", "object""#),
            "array-form `items` must be rejected as under 2020-12, got: {err}",
        );
    }

    #[test]
    fn schema_check_validates_root_draft_04_and_06_schemas_as_2020_12() {
        // Same silent-to-validating change as draft-07 (see above): the
        // root `$schema` of an older draft no longer disables validation.
        for draft in [
            "http://json-schema.org/draft-04/schema#",
            "http://json-schema.org/draft-06/schema#",
        ] {
            assert_eq!(
                root_schema_messages(
                    &format!(r#"{{"$schema": "{draft}", "required": ["zz"]}}"#),
                    json!({}),
                ),
                vec![r#"/required: "zz" is a required property"#.to_owned()],
                "{draft}: `required` must produce a diagnostic",
            );
            assert_eq!(
                root_schema_messages(
                    &format!(r#"{{"$schema": "{draft}", "type": "object"}}"#),
                    json!([1]),
                ),
                vec![r#"/type: [1] is not of type "object""#.to_owned()],
                "{draft}: `type` must produce a diagnostic",
            );
            // Negative of the pair: a conforming instance stays clean.
            assert!(
                root_schema_messages(
                    &format!(r#"{{"$schema": "{draft}", "required": ["zz"], "type": "object"}}"#),
                    json!({"zz": 1}),
                )
                .is_empty(),
                "{draft}: a conforming instance must not be flagged",
            );
        }
    }

    #[test]
    fn schema_check_rejects_boolean_exclusive_minimum_under_a_root_draft_04_schema() {
        // Draft-04 spelled `exclusiveMinimum` as a boolean modifier of
        // `minimum`. Under the 2020-12 semantics the schema is compiled with
        // it is a number keyword, so the draft-04 form no longer compiles
        // (the rule fails to load, exit 3); jsonschema 0.34 accepted it.
        let err = root_schema_compile_error(
            r#"{"$schema": "http://json-schema.org/draft-04/schema#", "exclusiveMinimum": true}"#,
        );
        assert!(
            err.contains("schema failed to compile")
                && err.contains(r#"true is not of type "number""#),
            "boolean `exclusiveMinimum` must be rejected as non-numeric, got: {err}",
        );
        // Pair: the 2020-12 numeric form of the same keyword compiles and validates.
        assert_eq!(
            root_schema_messages(
                r#"{"$schema": "http://json-schema.org/draft-04/schema#", "exclusiveMinimum": 5}"#,
                json!(5),
            )
            .len(),
            1,
            "numeric `exclusiveMinimum` must compile and flag the boundary value",
        );
    }

    // --- perf-jq-compile-cache regression tests ----------------------------
    //
    // The cache is invisible from `Evaluator`'s public API; we reach into
    // `compiled_rules()` (a crate-internal accessor already in use by the
    // `Fixer`) and use `Arc::ptr_eq` to assert the cache identity contract:
    //
    //   - Two rules with the *same* `match.filter` share one `JqEngine`
    //     instance (cache hit).
    //   - Two rules with *different* `match.filter`s have distinct
    //     instances (cache key is exact-string).
    //   - Two `Evaluator::new` calls do not share state (per-invocation
    //     cache lifetime — see `JqCache` doc-comment).

    #[test]
    fn cache_dedupes_identical_filters() {
        // Two rules with byte-identical `match.filter` strings must
        // resolve to the same `Arc<JqEngine>` instance after compile —
        // this is the headline cache hit case.
        let yaml = r#"
id: rule_a
description: a
severity: warn
match:
  format: yaml
  filter: '.kind == "Deployment"'
check:
  jq: 'true'
  message: 'a'
---
id: rule_b
description: b
severity: warn
match:
  format: yaml
  filter: '.kind == "Deployment"'
check:
  jq: 'true'
  message: 'b'
"#;
        let eval = evaluator_from_yaml(yaml);
        let compiled = eval.compiled_rules();
        assert_eq!(compiled.len(), 2, "expected two compiled rules");
        let a = compiled[0]
            .filter_engine
            .as_ref()
            .expect("rule_a has filter_engine");
        let b = compiled[1]
            .filter_engine
            .as_ref()
            .expect("rule_b has filter_engine");
        assert!(
            Arc::ptr_eq(a, b),
            "identical match.filter expressions must share one Arc<JqEngine> instance",
        );
    }

    #[test]
    fn cache_does_not_collapse_different_filters() {
        // Sanity: two rules with *different* filter strings get distinct
        // `Arc<JqEngine>` instances. Pins that the cache key is the
        // exact-string and does not, e.g., glob-collapse.
        let yaml = r#"
id: rule_a
description: a
severity: warn
match:
  format: yaml
  filter: '.kind == "Deployment"'
check:
  jq: 'true'
  message: 'a'
---
id: rule_b
description: b
severity: warn
match:
  format: yaml
  filter: '.kind == "Service"'
check:
  jq: 'true'
  message: 'b'
"#;
        let eval = evaluator_from_yaml(yaml);
        let compiled = eval.compiled_rules();
        assert_eq!(compiled.len(), 2, "expected two compiled rules");
        let a = compiled[0]
            .filter_engine
            .as_ref()
            .expect("rule_a has filter_engine");
        let b = compiled[1]
            .filter_engine
            .as_ref()
            .expect("rule_b has filter_engine");
        assert!(
            !Arc::ptr_eq(a, b),
            "different match.filter expressions must NOT share an Arc<JqEngine> instance",
        );
    }

    #[test]
    fn cache_does_not_persist_across_evaluator_news() {
        // Two `Evaluator::new` calls with the same filter must produce
        // distinct `Arc<JqEngine>` instances — the cache is lexically
        // scoped to a single `Evaluator::new`, not global per-process.
        // This pins the design decision documented in `JqCache`.
        let yaml = r#"
id: rule_a
description: a
severity: warn
match:
  format: yaml
  filter: '.kind == "Deployment"'
check:
  jq: 'true'
  message: 'a'
"#;
        let eval_one = evaluator_from_yaml(yaml);
        let eval_two = evaluator_from_yaml(yaml);
        let a = eval_one.compiled_rules()[0]
            .filter_engine
            .as_ref()
            .expect("first evaluator has filter_engine");
        let b = eval_two.compiled_rules()[0]
            .filter_engine
            .as_ref()
            .expect("second evaluator has filter_engine");
        assert!(
            !Arc::ptr_eq(a, b),
            "cache must not persist across two `Evaluator::new` invocations",
        );
    }

    /// A rule expression that raises comes back as a [`RuleError`] per
    /// stage — the rule id, the field, the jq error — beside whatever
    /// diagnostics the other rules produced.
    #[test]
    fn evaluate_returns_a_rule_error_per_raising_expression() {
        let eval = evaluator_from_yaml(
            r#"
id: t.filter
description: d
severity: error
match:
  format: yaml
  filter: '.spec.x'
check:
  jq: '.'
  message: m
---
id: t.check
description: d
severity: error
match:
  format: yaml
check:
  jq: '.spec.x'
  message: m
---
id: t.loc
description: d
severity: error
match:
  format: yaml
check:
  jq: '.'
  message: fired
loc:
  file: '.spec.x'
  line: '.spec.y'
"#,
        );
        let owned = ir_for_test(&json!({"spec": "s"}), "yaml");
        let path = Utf8PathBuf::from("doc.yaml");
        let evaluation = eval.evaluate(&path, &owned.to_borrowed(), "yaml");
        let error = |rule: &str, stage, field: &str| RuleError {
            rule_id: rule.to_owned(),
            stage,
            error: format!("jq runtime error: cannot index \"s\" with \"{field}\""),
        };
        assert_eq!(
            evaluation.rule_errors,
            vec![
                error("t.filter", RuleErrorStage::MatchFilter, "x"),
                error("t.check", RuleErrorStage::CheckJq, "x"),
                error("t.loc", RuleErrorStage::LocFile, "x"),
                error("t.loc", RuleErrorStage::LocLine, "y"),
            ]
        );
        // `loc.*` raising degrades the position; the diagnostic stays.
        assert_eq!(evaluation.diagnostics.len(), 1);
        assert_eq!(evaluation.diagnostics[0].rule_id, "t.loc");
        assert_eq!(evaluation.diagnostics[0].file, Some(path.clone()));
        assert_eq!(
            evaluation.rule_errors[1].to_string(),
            "rule=t.check check.jq: jq runtime error: cannot index \"s\" with \"x\""
        );
        // `evaluate_reporting` keeps those that skipped a rule.
        let reported = eval.evaluate_reporting(&path, &owned.to_borrowed(), "yaml");
        assert_eq!(reported.rule_errors, evaluation.rule_errors[..2]);
        assert_eq!(reported.diagnostics.len(), 1);
        // `evaluate_file` logs the same errors and returns the same
        // diagnostics.
        let logged = eval.evaluate_file(&path, &owned.to_borrowed(), "yaml");
        assert_eq!(logged.len(), 1);
        assert_eq!(logged[0].message, evaluation.diagnostics[0].message);
    }

    #[test]
    fn evaluate_reports_no_rule_error_for_a_clean_run() {
        let eval = evaluator_from_yaml(RULE_NAME_NOT_EMPTY);
        let owned = ir_for_test(&json!({"name": ""}), "yaml");
        let evaluation =
            eval.evaluate(&Utf8PathBuf::from("doc.yaml"), &owned.to_borrowed(), "yaml");
        assert_eq!(evaluation.diagnostics.len(), 1);
        assert!(evaluation.rule_errors.is_empty());
    }

    /// Every gate, and the ways a check does not run to the end; a nested
    /// rule has no entry of its own.
    #[test]
    fn evaluate_says_how_far_each_rule_got() {
        use RuleReach::{Checked, ExtractFailed, FilteredOut, GlobMissed, OtherFormat, Raised};
        let jq = |match_: &str, check: &str| {
            format!(
                "{{id: t, description: d, severity: error, match: {{{match_}}}, \
                 check: {{jq: '{check}', message: m}}}}"
            )
        };
        let composite = |extract: &str, nested: &str| {
            format!(
                "{{id: t, description: d, severity: error, match: {{format: yaml}}, \
                 check: {{extract: '{extract}', nested: {nested}, message: m}}}}"
            )
        };
        let item = r#"[{value: "1", format: "json", anchor: "/spec"}]"#;
        let rules = [
            (jq("format: json", "."), OtherFormat),
            (jq("format: yaml, glob: 'b/*'", "."), GlobMissed),
            (jq("format: yaml, filter: .absent", "."), FilteredOut),
            (jq("format: yaml, filter: .spec.x", "."), Raised),
            (jq("format: yaml", ".spec.x"), Raised),
            (jq("format: yaml", "empty"), Checked),
            (composite(".spec", &jq("format: json", ".")), ExtractFailed),
            (composite(item, &jq("format: json", ".x")), Raised),
            (composite(item, &jq("format: json", ".")), Checked),
        ];
        let yaml: Vec<&str> = rules.iter().map(|(rule, _)| rule.as_str()).collect();
        let eval = evaluator_from_yaml(&yaml.join("\n---\n"));
        let expected: Vec<RuleReach> = rules.iter().map(|(_, reach)| *reach).collect();

        let owned = ir_for_test(&json!({"spec": "x"}), "yaml");
        let path = Utf8PathBuf::from("a/doc.yaml");
        let ir = owned.to_borrowed();
        assert_eq!(eval.evaluate(&path, &ir, "yaml").reached, expected);
        let logged = eval.evaluate_logging(&path, &ir, "yaml");
        assert_eq!(logged.reached, expected);
        assert!(logged.rule_errors.is_empty());
        assert_eq!(
            eval.reach_before_documents(&path, "yaml")[..3],
            [OtherFormat, GlobMissed, RuleReach::NoDocument]
        );
    }

    #[test]
    fn a_text_and_its_document_are_two_parts_of_one_file() {
        use RuleReach::{Checked, GlobMissed, NoDocument, NoText};
        let eval = evaluator_from_yaml(
            "{id: t.data, description: d, severity: error, match: {format: yaml}, \
              check: {jq: ., message: data}}\n---\n\
             {id: t.text, description: d, severity: error, check: {pattern: 'x+', message: text}, \
              except: [{where: '.match == \"xx\"', reason: r}]}\n---\n\
             {id: t.other, description: d, severity: error, match: {glob: b}, \
              check: {pattern: x, message: m}}",
        );
        let path = Utf8Path::new("a.yaml");
        let before = [NoDocument, NoText, GlobMissed];
        assert_eq!(eval.reach_before_documents(path, "yaml"), before);

        let text = eval.evaluate_text_reporting(path, b"x xx\n", "yaml");
        assert_eq!(text.reached, [NoDocument, Checked, GlobMissed]);
        assert_eq!(text.found, [0, 1, 0]);
        assert_eq!(text.diagnostics[0].message, "text");
        assert_eq!(text.suppressed[0].diagnostic.col, 3);
        assert!(text.exceptions[1][0].covered);

        let document = eval.evaluate(path, &ir_for_test(&json!(1), "yaml").to_borrowed(), "yaml");
        assert_eq!(document.reached, [Checked, NoText, GlobMissed]);
        assert_eq!(document.found, [1, 0, 0]);

        let binary = eval.evaluate_text_reporting(path, b"x\0", "yaml");
        assert_eq!(binary.reached, before);
        assert!(binary.diagnostics.is_empty());
    }
}
