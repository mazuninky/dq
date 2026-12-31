//! Rules that raise, as `lint`, `check` and `fix` report them.
//!
//! A rule whose `match.filter` or `check.jq` raises a jq error is skipped
//! for the document, so its findings may be missing. The run goes on — every
//! other rule and file is handled and the report written — and then fails:
//! each rule error is a [`RULE_ID`] result of a structured report
//! ([`diagnostic`]) and a line on stderr ([`RuleErrors::log`]), and the run's
//! error is [`RuleErrorFail`] (exit 3). `--allow-rule-errors` keeps all of it
//! off: the rule runtime logs a warning and the run passes.
//!
//! The `where` of an `except` entry that raises is a rule error too. In
//! `lint` and `check` the rule did run, and the entry does not cover the
//! finding it raised on; `fix` does not apply the rule's fix
//! ([`RuleErrors::log_fix`]).

use camino::{Utf8Path, Utf8PathBuf};
use dq_exec::{Diagnostic, RuleError, RuleErrorStage, Severity};
use indexmap::IndexSet;

use crate::error::RuleErrorFail;

/// The rule id a rule error is reported under.
pub(crate) const RULE_ID: &str = "lint.rule_error";

/// What a rule error is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Place {
    /// The file it was raised on.
    File(Utf8PathBuf),
    /// No one file: the last step of a rule over several files, from this
    /// rule file ([`crate::commands::rule_coverage::RuleCoverage::rule_file`]);
    /// `None` when it is from none.
    Rule(Option<Utf8PathBuf>),
}

impl Place {
    fn file(&self) -> Option<&Utf8Path> {
        match self {
            Self::File(file) => Some(file),
            Self::Rule(_) => None,
        }
    }

    fn source(&self) -> Option<&Utf8Path> {
        match self {
            Self::File(_) => None,
            Self::Rule(source) => source.as_deref(),
        }
    }
}

/// The rule errors of one run, in the order they were recorded. One per
/// file, rule, field and error text, however many documents of a stream
/// raised it.
#[derive(Debug, Default)]
pub(crate) struct RuleErrors {
    errors: IndexSet<(Place, RuleError)>,
}

impl RuleErrors {
    /// Record that `error` was raised on `file`; `false` when the run
    /// already holds it.
    pub(crate) fn record(&mut self, file: &Utf8Path, error: RuleError) -> bool {
        self.record_at(Place::File(file.to_owned()), error)
    }

    /// [`Self::record`] for an error that may be about no file.
    pub(crate) fn record_at(&mut self, place: Place, error: RuleError) -> bool {
        self.errors.insert((place, error))
    }

    /// Whether no rule raised.
    pub(crate) fn is_empty(&self) -> bool {
        self.errors.is_empty()
    }

    /// Name every rule error of `lint` or `check` on stderr, one line each.
    /// At `error` level, so `-q` shows them too.
    pub(crate) fn log(&self) {
        self.log_as(|stage| {
            if in_exception(stage) {
                "exception raised on a finding"
            } else {
                "rule did not run"
            }
        });
    }

    /// [`Self::log`] for `fix`, which does not apply the fix of a rule that
    /// cannot say whether it accepts a finding.
    pub(crate) fn log_fix(&self) {
        self.log_as(|stage| {
            if in_exception(stage) {
                "fix was not applied"
            } else {
                "rule did not run"
            }
        });
    }

    /// A line per error, with what `consequence` says its stage led to.
    fn log_as(&self, consequence: impl Fn(RuleErrorStage) -> &'static str) {
        for (place, error) in &self.errors {
            tracing::error!(
                rule_id = %error.rule_id,
                file = place.file().map(tracing::field::display),
                source = place.source().map(tracing::field::display),
                field = %error.stage,
                error = %error.error,
                "{}",
                consequence(error.stage),
            );
        }
    }

    /// What a [`RULE_ID`] result of the run means, for a rule catalogue.
    pub(crate) fn description(&self) -> &'static str {
        if self
            .errors
            .iter()
            .any(|(_, error)| in_exception(error.stage))
        {
            "A jq expression of a rule raised an error: findings of the rule may be missing, or \
             reported though an exception was meant to cover them."
        } else if self.errors.iter().any(|(_, error)| over_files(error.stage)) {
            "A rule raised a jq error and did not run: its findings may be missing."
        } else {
            "A rule raised a jq error and did not run on the file: its findings may be missing."
        }
    }

    /// The run's error; `None` when no rule raised.
    pub(crate) fn failure(&self) -> Option<RuleErrorFail> {
        let count = self.errors.len();
        (count > 0).then_some(RuleErrorFail {
            count,
            exceptions_only: self
                .errors
                .iter()
                .all(|(_, error)| in_exception(error.stage)),
        })
    }
}

/// Whether the error is of an `except` entry: it comes after the check, so
/// no finding is missing.
fn in_exception(stage: RuleErrorStage) -> bool {
    matches!(stage, RuleErrorStage::ExceptWhere { .. })
}

/// Whether the error keeps a rule over several files from running at all,
/// not only on the file it was raised on.
fn over_files(stage: RuleErrorStage) -> bool {
    matches!(
        stage,
        RuleErrorStage::CollectFilter { .. }
            | RuleErrorStage::CollectJq { .. }
            | RuleErrorStage::CollectedCheck
    )
}

/// The result `error` is in a structured report: on the file or the rule
/// source of `place`, at its start — the error is the rule's, not a place in
/// the file.
pub(crate) fn diagnostic(place: &Place, error: &RuleError) -> Diagnostic {
    let what = if in_exception(error.stage) {
        format!(
            "an exception of rule '{}' raised on a finding",
            error.rule_id
        )
    } else {
        format!("rule '{}' did not run", error.rule_id)
    };
    Diagnostic {
        rule_id: RULE_ID.to_owned(),
        severity: Severity::Error,
        message: format!("{what}: {}: {}", error.stage, error.error),
        file: place.file().or(place.source()).map(Utf8Path::to_owned),
        line: 1,
        col: 1,
        span: None,
        references: Vec::new(),
        fix: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dq_exec::RuleErrorStage;

    fn raised(rule_id: &str, stage: RuleErrorStage) -> RuleError {
        RuleError {
            rule_id: rule_id.to_owned(),
            stage,
            error: "jq runtime error: boom".to_owned(),
        }
    }

    #[test]
    fn one_error_per_file_rule_field_and_text() {
        let mut errors = RuleErrors::default();
        assert!(errors.failure().is_none());
        let [a, b] = ["a.yaml", "b.yaml"].map(Utf8Path::new);
        assert!(errors.record(a, raised("t.r", RuleErrorStage::CheckJq)));
        assert!(!errors.record(a, raised("t.r", RuleErrorStage::CheckJq)));
        assert!(errors.record(a, raised("t.r", RuleErrorStage::MatchFilter)));
        assert!(errors.record(a, raised("t.s", RuleErrorStage::CheckJq)));
        assert!(errors.record(b, raised("t.r", RuleErrorStage::CheckJq)));
        assert_eq!(
            errors.failure().map(|f| f.to_string()).as_deref(),
            Some("4 rule error(s): findings may be missing (--allow-rule-errors to accept)")
        );
    }

    #[test]
    fn the_diagnostic_names_the_rule_the_field_and_the_error() {
        let found = diagnostic(
            &Place::File("a.yaml".into()),
            &raised("t.r", RuleErrorStage::MatchFilter),
        );
        assert_eq!(
            found.message,
            "rule 't.r' did not run: match.filter: jq runtime error: boom"
        );
        assert_eq!(found.rule_id, "lint.rule_error");
        assert_eq!(found.severity, Severity::Error);
        assert_eq!((found.line, found.col), (1, 1));
    }

    #[test]
    fn the_last_step_of_a_rule_over_several_files_is_placed_at_the_rule() {
        let error = raised("t.r", RuleErrorStage::CollectedCheck);
        for source in [Some(Utf8PathBuf::from("r.yml")), None] {
            let place = Place::Rule(source.clone());
            let found = diagnostic(&place, &error);
            assert_eq!(found.file, source);
            assert_eq!(
                found.message,
                "rule 't.r' did not run: check.jq: jq runtime error: boom"
            );
            let mut errors = RuleErrors::default();
            assert!(errors.record_at(place.clone(), error.clone()));
            assert!(!errors.record_at(place, error.clone()));
            assert!(!errors.description().contains("on the file"));
        }
    }

    #[test]
    fn an_exception_that_raised_is_not_a_rule_that_did_not_run() {
        let file = Utf8Path::new("a.yaml");
        let error = raised("t.r", RuleErrorStage::ExceptWhere { number: 2 });
        assert_eq!(
            diagnostic(&Place::File(file.to_owned()), &error).message,
            "an exception of rule 't.r' raised on a finding: except.where #2: \
             jq runtime error: boom"
        );
        let message = |errors: &RuleErrors| errors.failure().map(|fail| fail.to_string());
        let mut errors = RuleErrors::default();
        errors.record(file, error);
        assert_eq!(
            message(&errors).as_deref(),
            Some(
                "1 rule error(s): an exception raised on a finding (--allow-rule-errors to accept)"
            )
        );
        assert!(errors.description().contains("an exception was meant"));
        // Beside a rule that did not run, a finding may be missing again.
        errors.record(file, raised("t.r", RuleErrorStage::CheckJq));
        let message = message(&errors).expect("a failure");
        assert!(message.contains("findings may be missing"), "{message}");
    }
}
