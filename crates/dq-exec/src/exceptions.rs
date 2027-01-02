//! `except` at run time: which findings of a rule its entries accept.
//!
//! [`ExceptionRun`] tries the entries of one rule on the findings of one
//! document. Every entry is tried on every finding, so what an entry covered
//! ([`ExceptionUse`]) does not depend on its place in the list; the place only
//! decides whose reason a finding gets when several cover it. A covered finding
//! is a [`SuppressedFinding`] of the evaluation instead of a diagnostic.

use std::sync::Arc;

use camino::Utf8Path;
use dq_transform::{JqEngine, JqError};
use globset::GlobMatcher;

use crate::diagnostic::{Diagnostic, Severity};
use crate::error::{ExecError, Result};
use crate::evaluator::{
    CompiledRule, JqCache, RuleError, RuleErrorStage, compile_or_cached, is_truthy,
};
use crate::file_globs::{compile_glob, without_current_dir};
use crate::finding_limit::{Finding, FindingLimit, MORE};
use crate::rule::{Rule, RuleException};

/// A finding an `except` entry of its rule covers.
#[derive(Debug, Clone)]
pub struct SuppressedFinding {
    /// The finding as it would have been reported.
    pub diagnostic: Diagnostic,
    /// The `reason` of the first entry in the list that covers it.
    pub reason: String,
}

/// What became of one `except` entry on one document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExceptionUse {
    /// The entry's `path` matches the file, or it has none. Says nothing of
    /// whether the rule checked the file: that is [`crate::RuleReach`].
    pub path_matched: bool,
    /// The entry covered a finding, also when an earlier entry covered it too.
    pub covered: bool,
    /// The entry's `where` raised on a finding.
    pub raised: bool,
}

/// One [`RuleException`], compiled.
pub(crate) struct CompiledException {
    path: Option<GlobMatcher>,
    where_engine: Option<Arc<JqEngine>>,
    reason: String,
}

/// Compile the `except` entries of `rule`.
///
/// # Errors
///
/// [`ExecError::GlobCompile`] and [`ExecError::RuleCompile`], as for
/// `match.glob` and `match.filter`; the latter names the entry.
pub(crate) fn compile_exceptions(
    rule: &Rule,
    cache: &mut JqCache,
) -> Result<Vec<CompiledException>> {
    let entries = rule.except.as_deref().unwrap_or_default();
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| compile_exception(entry, index + 1, &rule.id, cache))
        .collect()
}

fn compile_exception(
    entry: &RuleException,
    number: usize,
    rule_id: &str,
    cache: &mut JqCache,
) -> Result<CompiledException> {
    let path = match entry.path.as_deref() {
        Some(pattern) => Some(compile_glob(pattern, false, rule_id)?),
        None => None,
    };
    let where_engine = match entry.where_.as_deref() {
        Some(expr) => {
            Some(compile_or_cached(cache, expr, rule_id).map_err(|err| in_where_of(err, number))?)
        }
        None => None,
    };
    Ok(CompiledException {
        path,
        where_engine,
        reason: entry.reason.clone(),
    })
}

/// `err` with the entry named: a rule may have many of them, and the message
/// of a jq compile error does not quote the expression.
fn in_where_of(err: ExecError, number: usize) -> ExecError {
    match err {
        ExecError::RuleCompile {
            rule_id,
            source:
                JqError::Compile {
                    snippet,
                    position,
                    message,
                },
        } => ExecError::RuleCompile {
            rule_id,
            source: JqError::Compile {
                snippet,
                position,
                message: format!("{message} (in `where` of except #{number})"),
            },
        },
        other => other,
    }
}

/// One top-level rule on one document: its `except` entries, and how many more
/// findings it may have. They are for the rules nested in it too.
pub(crate) struct ExceptionRun<'r> {
    rule: &'r CompiledRule,
    uses: Vec<ExceptionUse>,
    partial: bool,
    /// What counts the findings in the file, those before this document
    /// included; `None` for no limit.
    limit: Option<&'r mut FindingLimit>,
}

impl<'r> ExceptionRun<'r> {
    /// The entries of `rule` for the file at `path`; `None` is a document of
    /// no file, which no entry with a `path` matches.
    pub(crate) fn new(rule: &'r CompiledRule, path: Option<&Utf8Path>) -> Self {
        let matches = |glob: &GlobMatcher| {
            path.is_some_and(|path| glob.is_match(without_current_dir(path.as_str())))
        };
        let uses = rule
            .exceptions
            .iter()
            .map(|entry| ExceptionUse {
                path_matched: entry.path.as_ref().is_none_or(matches),
                ..ExceptionUse::default()
            })
            .collect();
        Self {
            rule,
            uses,
            partial: false,
            limit: None,
        }
    }

    /// Show no more findings than `limit` has room for.
    pub(crate) fn with_limit(mut self, limit: Option<&'r mut FindingLimit>) -> Self {
        self.limit = limit;
        self
    }

    /// Count a finding of `severity`, which no entry covers.
    pub(crate) fn count(&mut self, severity: Severity) -> Finding {
        match &mut self.limit {
            Some(limit) => limit.count(severity),
            None => Finding::Shown,
        }
    }

    /// What to report for a [`Finding::More`]: [`MORE`], of the rule, at the
    /// place of the finding it is the first to leave out.
    pub(crate) fn more_from(&self, left_out: Diagnostic) -> Diagnostic {
        Diagnostic {
            rule_id: self.rule.rule.id.clone(),
            message: MORE.to_owned(),
            ..left_out
        }
    }

    /// Note that a part of the document was not checked: a finding in it,
    /// which an entry may be there for, was not tried.
    pub(crate) fn mark_partial(&mut self) {
        self.partial = true;
    }

    /// Whether [`Self::mark_partial`] was called.
    pub(crate) fn partial(&self) -> bool {
        self.partial
    }

    /// Try every entry on a finding, and return the reason of the first that
    /// covers it. `violation` is the value `where` sees; a finding without one
    /// is covered by an entry without `where` alone. A `where` that raises
    /// does not cover the finding and goes to `raise`, once per entry.
    pub(crate) fn reason_for(
        &mut self,
        violation: Option<&dq_core::Value>,
        mut raise: impl FnMut(RuleError),
    ) -> Option<&'r str> {
        let mut reason = None;
        for (index, entry) in self.rule.exceptions.iter().enumerate() {
            let used = &mut self.uses[index];
            if !used.path_matched {
                continue;
            }
            let covers = match (&entry.where_engine, violation) {
                (None, _) => true,
                (Some(_), None) => false,
                (Some(engine), Some(violation)) => match engine.run_value(violation) {
                    Ok(out) => out.first().is_some_and(is_truthy),
                    Err(err) => {
                        if !used.raised {
                            used.raised = true;
                            let stage = RuleErrorStage::ExceptWhere { number: index + 1 };
                            raise(RuleError::new(self.rule, stage, &err));
                        }
                        false
                    }
                },
            };
            if covers {
                used.covered = true;
                reason.get_or_insert(entry.reason.as_str());
            }
        }
        reason
    }

    /// Whether the `where` of an entry raised.
    pub(crate) fn raised(&self) -> bool {
        self.uses.iter().any(|used| used.raised)
    }

    /// What became of each entry, in the order of the list.
    pub(crate) fn into_uses(self) -> Vec<ExceptionUse> {
        self.uses
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluator::{Evaluation, Evaluator, RuleReach};
    use crate::ruleset::{RuleSet, RuleSource};
    use pretty_assertions::assert_eq;

    /// A rule that reports every item of `.items`, with `entries` as `except`.
    fn evaluator(entries: &str) -> Evaluator {
        let yaml = format!(
            "{{id: t.r, description: d, severity: error, match: {{format: yaml}}, \
             check: {{jq: '.items[]', message: '{{{{.n}}}}'}}, except: {entries}}}"
        );
        let set = RuleSet::from_str(&yaml, RuleSource::Inline).expect("parse");
        Evaluator::new(vec![set]).expect("compile")
    }

    fn evaluate(evaluator: &Evaluator, path: &str, yaml: &str) -> Evaluation {
        let doc = dq_core::parse_yaml_with_spans(yaml.as_bytes()).expect("yaml");
        let input = crate::RuleInput::new(doc.as_ir());
        evaluator
            .file(Utf8Path::new(path), "yaml", false)
            .document(&input)
    }

    /// `message` of each diagnostic, and `message: reason` of each suppressed.
    fn found(evaluation: &Evaluation) -> (Vec<&str>, Vec<String>) {
        (
            evaluation
                .diagnostics
                .iter()
                .map(|d| d.message.as_str())
                .collect(),
            evaluation
                .suppressed
                .iter()
                .map(|s| format!("{}: {}", s.diagnostic.message, s.reason))
                .collect(),
        )
    }

    fn used(path_matched: bool, covered: bool, raised: bool) -> ExceptionUse {
        ExceptionUse {
            path_matched,
            covered,
            raised,
        }
    }

    const ITEMS: &str = "items: [{n: a}, {n: b}, {n: 1}]\n";

    #[test]
    fn entries_are_all_tried_and_the_first_gives_the_reason() {
        let eval = evaluator(
            "[{path: '*.yaml', where: '.n == \"a\"', reason: one}, \
              {where: '.n == \"a\"', reason: two}, {path: b.yaml, reason: three}]",
        );
        let evaluation = evaluate(&eval, "./a.yaml", ITEMS);
        assert_eq!(
            found(&evaluation),
            (vec!["b", "1"], vec!["a: one".to_owned()])
        );
        assert_eq!(
            evaluation.exceptions,
            [vec![
                used(true, true, false),
                used(true, true, false),
                used(false, false, false),
            ]]
        );
        assert_eq!(evaluation.reached, [RuleReach::Checked]);
        assert_eq!(
            eval.exceptions_before_documents(Utf8Path::new("b.yaml")),
            [vec![
                used(true, false, false),
                used(true, false, false),
                used(true, false, false),
            ]]
        );
    }

    /// The outcome is that of the entry on its own, whichever comes first, and
    /// an entry is tried on the findings after the one it raised on.
    #[test]
    fn a_where_that_raises_is_one_error_and_other_entries_still_cover() {
        let raising = "{where: '.n | ascii_downcase == \"z\"', reason: raising}";
        let other = "{where: '.n == 1', reason: other}";
        let late = "items: [{n: 1}, {n: 2}, {n: z}]\n";
        for (entries, number) in [
            (format!("[{raising}, {other}]"), 1),
            (format!("[{other}, {raising}]"), 2),
        ] {
            let evaluation = evaluate(&evaluator(&entries), "a.yaml", late);
            assert_eq!(
                found(&evaluation),
                (
                    vec!["2"],
                    vec!["1: other".to_owned(), "z: raising".to_owned()]
                ),
                "{entries}"
            );
            let stages: Vec<_> = evaluation.rule_errors.iter().map(|e| e.stage).collect();
            assert_eq!(stages, [RuleErrorStage::ExceptWhere { number }]);
            assert_eq!(evaluation.exceptions[0][number - 1], used(true, true, true));
            assert_eq!(evaluation.reached, [RuleReach::Checked]);
        }
    }

    #[test]
    fn a_rule_without_entries_has_no_uses() {
        let evaluation = evaluate(&evaluator("[]"), "a.yaml", ITEMS);
        assert_eq!(found(&evaluation), (vec!["a", "b", "1"], vec![]));
        assert_eq!(evaluation.exceptions, [vec![]]);
    }

    #[test]
    fn a_document_of_no_file_meets_no_entry_with_a_path() {
        let eval = evaluator("[{path: '**', reason: path}, {where: '.n == 1', reason: value}]");
        let doc = dq_core::parse_yaml_with_spans(ITEMS.as_bytes()).expect("yaml");
        let evaluation = eval.evaluate_case(
            Utf8Path::new("f.yaml"),
            None,
            &crate::RuleInput::new(doc.as_ir()),
            "yaml",
        );
        assert_eq!(
            found(&evaluation),
            (vec!["a", "b"], vec!["1: value".to_owned()])
        );
    }

    /// The entries of the outermost of two composite rules see the violation
    /// of the innermost rule; a text that does not parse has none, and a
    /// finding about the rule is not covered.
    #[test]
    fn a_composite_covers_nested_findings_at_any_depth_but_not_its_own() {
        let extract = |expr: &str, id: &str, nested: &str, rest: &str| {
            format!(
                "{{id: {id}, description: d, severity: error, match: {{format: yaml}}, \
                 check: {{extract: '{expr}', message: {id}, nested: {nested}}}{rest}}}"
            )
        };
        let items = r#"[.t[] | {value: ., format: "yaml", anchor: ""}]"#;
        let leaf = "{id: t.leaf, description: d, severity: error, match: {format: yaml}, \
                    check: {jq: .n, message: '{{.}}'}}";
        let inner = extract(items, "t.in", leaf, "");
        // Two texts that parse on the innermost level, and one that does not.
        let yaml = "t: [\"t: ['n: 1', 'n: 2', '[']\"]\n";
        for (expr, entry, reported, covered) in [
            (items, "{where: '. == 1', reason: r}", 2, 1),
            (items, "{where: 'true', reason: r}", 1, 2),
            (items, "{path: a.yaml, reason: r}", 0, 3),
            (".t[0]", "{path: a.yaml, reason: r}", 1, 0),
            ("[1]", "{path: a.yaml, reason: r}", 1, 0),
        ] {
            let rule = extract(expr, "t.out", &inner, &format!(", except: [{entry}]"));
            let set = RuleSet::from_str(&rule, RuleSource::Inline).expect("parse");
            let eval = Evaluator::new(vec![set]).expect("compile");
            let evaluation = evaluate(&eval, "a.yaml", yaml);
            let (left, gone) = found(&evaluation);
            assert_eq!(
                (left.len(), gone.len()),
                (reported, covered),
                "{expr} {entry}: {left:?} {gone:?}"
            );
            // The covered findings are projected and prefixed as the others.
            assert!(gone.iter().all(|m| m.starts_with("t.out: t.in: ")));
        }
    }

    /// The rule stays `Checked`, whatever became of the one item; the same
    /// item one composite rule deeper counts as well.
    #[test]
    fn a_composite_with_an_item_it_could_not_check_is_partial() {
        let leaf = "{id: t.leaf, description: d, severity: error, match: {format: yaml}, \
                    check: {jq: 'select(.bad), (if .boom then error(\"x\") else empty end)', \
                    message: m}}";
        let composite = |extract: &str, nested: &str| {
            format!(
                "{{id: t.c, description: d, severity: error, match: {{format: yaml}}, \
                 check: {{extract: '{extract}', message: m, nested: {nested}}}}}"
            )
        };
        let item = |value: &str| format!(r#"[{{value: "{value}", format: "yaml", anchor: ""}}]"#);
        use RuleReach::{Checked, ExtractFailed, Raised};
        for (extract, reach, partial) in [
            (item("bad: true"), Checked, false),
            ("[]".to_owned(), Checked, false),
            (item("k: ["), Checked, true),
            ("[1]".to_owned(), Checked, true),
            (r#"[{value: "a: 1"}]"#.to_owned(), Checked, true),
            (
                r#"[{value: "a: 1", format: "nope", anchor: ""}]"#.to_owned(),
                Checked,
                true,
            ),
            ("1".to_owned(), ExtractFailed, true),
            (item("boom: true"), Raised, true),
        ] {
            let inner = composite(&extract, leaf);
            // An inner rule without items is an item the outer one read.
            let outer_reach = if reach == ExtractFailed {
                Checked
            } else {
                reach
            };
            let outer = composite(&item("a: 1"), &inner);
            for (rule, reach) in [(inner, reach), (outer, outer_reach)] {
                let set = RuleSet::from_str(&rule, RuleSource::Inline).expect("parse");
                let eval = Evaluator::new(vec![set]).expect("compile");
                let evaluation = evaluate(&eval, "a.yaml", "a: 1\n");
                assert_eq!(
                    (evaluation.reached, evaluation.partial),
                    (vec![reach], vec![partial]),
                    "{rule}"
                );
            }
        }
    }

    #[test]
    fn a_schema_error_gives_where_the_value_at_its_place() {
        let yaml = "{id: t.r, description: d, severity: error, match: {format: yaml}, \
                    check: {schema: {properties: {a: {minimum: 5}, b: {minimum: 5}}}}, \
                    except: [{where: '. == 1', reason: r}]}";
        let set = RuleSet::from_str(yaml, RuleSource::Inline).expect("parse");
        let eval = Evaluator::new(vec![set]).expect("compile");
        let evaluation = evaluate(&eval, "a.yaml", "a: 1\nb: 2\n");
        assert_eq!(
            (evaluation.diagnostics.len(), evaluation.suppressed.len()),
            (1, 1)
        );
        assert_eq!(evaluation.suppressed[0].diagnostic.line, 1);
    }

    #[test]
    fn a_plain_path_names_one_file() {
        let entry = |path: Option<&str>| RuleException {
            path: path.map(str::to_owned),
            where_: None,
            reason: "r".to_owned(),
        };
        for path in ["a.yaml", "./jobs/a.yaml"] {
            assert!(entry(Some(path)).names_one_file(), "{path}");
        }
        for path in ["*.yaml", "a?", "[ab]", "{a,b}"] {
            assert!(!entry(Some(path)).names_one_file(), "{path}");
        }
        assert!(!entry(None).names_one_file());
    }

    #[test]
    fn a_bad_glob_and_a_bad_where_do_not_compile() {
        for (entry, kind, text) in [
            ("{path: 'a/[', reason: r}", "glob_compile", "a/["),
            (
                "{where: '.a |', reason: r}",
                "rule_compile",
                "`where` of except #2",
            ),
        ] {
            let yaml = format!(
                "{{id: t.r, description: d, severity: error, match: {{format: yaml}}, \
                 check: {{jq: '.', message: m}}, except: [{{path: a, reason: r}}, {entry}]}}"
            );
            let set = RuleSet::from_str(&yaml, RuleSource::Inline).expect("parse");
            let err = Evaluator::new(vec![set]).expect_err("must not compile");
            assert_eq!(err.kind_name(), kind);
            assert!(err.to_string().contains(text), "{err}");
        }
    }
}
