//! `dq-exec` — rule runtime for the dq lint engine.
//!
//! Public surface:
//! - [`Diagnostic`] / [`Severity`] — the structured violation type.
//! - [`Rule`] / [`RuleSet`] / [`RuleSource`] — parsed rule schema.
//! - `Evaluator` — pre-compiled rule runner (filled in §3.2).
//! - `RuleLoader` — `--rules` and auto-discovery (filled in §3.3).
//! - `RuleTester` — `*.test.yml` fixture runner (filled in §3.4).
//! - [`ExecError`] — `thiserror`-based error enum with stable [`ExecError::kind_name`].

/// M11 Phase 4: composite-rule runtime — recursive cross-format
/// evaluation for `Check::Composite { extract, nested, message }`.
pub(crate) mod composite;
/// Structured diagnostic emitted by the lint engine — see `crates/dq-cli/src/output/sarif.rs`
/// for the canonical envelope shape this module mirrors.
pub mod diagnostic;
/// Domain error type — `thiserror` enum with a stable `kind_name()` selector.
pub mod error;
/// Pre-compiled rule runner — `Evaluator::evaluate_file` is the per-file entry point.
pub mod evaluator;
/// Which findings the `except` entries of a rule accept.
pub(crate) mod exceptions;
/// Which files `match.glob` and `match.not` take.
pub(crate) mod file_globs;
/// How many findings of one rule a file shows.
pub(crate) mod finding_limit;
/// M10 autofix runtime — `Fixer::apply` runs every applicable rule's
/// `fix.jq` against a document.
pub mod fixer;
/// `--rules` resolution and implicit auto-binding — `RuleLoader::resolve`.
pub mod loader;
/// Rules over several files — `RunFacts` gathers their facts file by file and
/// runs their checks once.
pub mod over_files;
/// Rules on text — `check.pattern`, matched line by line.
pub(crate) mod pattern;
/// Parsed rule schema — `Rule`, `RuleMatch`, [`Check`], `RuleLoc`.
pub mod rule;
/// The files of a rule directory — the walk, and rule or fixture by name.
pub mod rule_dir;
/// A document as the rules see it, its jq value made once.
pub(crate) mod rule_input;
/// Multi-rule containers and the three loaders (`from_str` / `from_path` / `from_std`).
pub mod ruleset;
/// M11 Phase 3: JSON Schema 2020-12 compilation + validation for the
/// `Check::Schema` / `Check::SchemaFile` rule variants.
pub(crate) mod schema_check;
/// A `dq_core::Value` as a JSON Schema instance — NaN, infinities and big
/// numbers stay numbers for the validator.
pub(crate) mod schema_value;
/// Mustache-style template renderer for `check.message` — `template::render`.
pub mod template;
/// `*.test.yml` fixture runner — `RuleTester::run_dir`.
pub mod test_runner;

pub use diagnostic::{Diagnostic, Severity};
pub use error::{ExecError, Result};
pub use evaluator::{Evaluation, Evaluator, FileEvaluation, RuleError, RuleErrorStage, RuleReach};
pub use exceptions::{ExceptionUse, SuppressedFinding};
pub use fixer::{FixOutcome, Fixer};
pub use loader::{LoaderArgs, RuleLoader};
pub use over_files::{FileFacts, MissingFacts, RunError, RunEvaluation, RunFacts, RunOutcome};
pub use rule::{
    Check, CollectSource, Rule, RuleCheck, RuleException, RuleFix, RuleLoc, RuleMatch, SchemaNotes,
};
pub use rule_input::RuleInput;
pub use ruleset::{FoundSchema, RuleSet, RuleSource};
pub use test_runner::{
    ExpectedOutcome, ExpectedViolation, RuleTestCase, RuleTestFile, RuleTestInput, RuleTester,
    TestOutcome,
};
