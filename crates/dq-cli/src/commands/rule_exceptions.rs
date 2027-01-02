//! The `except` entries of the rules of a `lint` or `check` run: the findings
//! they cover, and the entries that cover none.
//!
//! An exception must not outlive its reason, so an entry that covers nothing
//! fails the run: it is a [`RULE_ID`] result of a structured report and a line
//! on stderr ([`UnusedExceptions`]), and the run's error is
//! [`UnusedExceptionFail`] (exit 3). Only an entry whose `path` is a plain
//! file name can be told unused from the run alone, when the rule checked all
//! of that file: another file of a glob may be missing from the run.
//! `--require-used` says that the run has all the files, and asks about every
//! entry ([`EntryTally::is_unused`]).

use camino::{Utf8Path, Utf8PathBuf};
use dq_exec::{
    Diagnostic, Evaluation, ExceptionUse, Rule, RuleException, RuleReach, RuleSource, Severity,
    SuppressedFinding,
};

use crate::commands::rule_coverage::RequireUsed;
use crate::commands::rule_file::shown_from;
use crate::error::UnusedExceptionFail;

/// The rule id an `except` entry that covers nothing is reported under.
pub(crate) const RULE_ID: &str = "lint.unused_exception";

/// What the run saw of one `except` entry. Every field only ever turns on, so
/// neither the order of the files nor a file named twice matters.
#[derive(Debug)]
struct EntryTally<'a> {
    entry: &'a RuleException,
    /// It covered a finding.
    covered: bool,
    /// Its `where` raised on a finding.
    raised: bool,
    /// The rule checked a document of a file its `path` matches.
    checked: bool,
    /// A document of a file its `path` matches was left out by `--doc N`, or
    /// checked in part: a finding there might be the one it covers.
    unseen: bool,
    /// A file its `path` matches and the rule may be about does not parse or
    /// cannot be read.
    faulty: bool,
}

impl<'a> EntryTally<'a> {
    fn new(entry: &'a RuleException) -> Self {
        Self {
            entry,
            covered: false,
            raised: false,
            checked: false,
            unseen: false,
            faulty: false,
        }
    }

    /// Add a document the rule `checked`, or checked a part of (`partial`).
    fn add_document(&mut self, checked: bool, partial: bool, on_document: ExceptionUse) {
        self.covered |= on_document.covered;
        self.raised |= on_document.raised;
        if on_document.path_matched {
            self.checked |= checked;
            self.unseen |= partial;
        }
    }

    /// Whether to report the entry as covering nothing. `required`: the run
    /// has all the files. An entry the run already fails on is not reported: a
    /// file that does not parse, or its `where`, unless `rule_errors_allowed`.
    fn is_unused(&self, required: bool, rule_errors_allowed: bool) -> bool {
        if self.covered || self.faulty || (self.raised && !rule_errors_allowed) {
            return false;
        }
        required || (self.entry.names_one_file() && self.checked && !self.unseen)
    }
}

/// The entries of one rule.
#[derive(Debug)]
struct RuleTally<'a> {
    rule: &'a Rule,
    source: RuleSource,
    /// The place of the rule among those of the run.
    index: usize,
    /// The rule checked a document.
    checked: bool,
    entries: Vec<EntryTally<'a>>,
}

/// The `except` entries of one run, by rule, in load order.
#[derive(Debug)]
pub(crate) struct ExceptionCoverage<'a> {
    /// The rules that have an entry.
    rules: Vec<RuleTally<'a>>,
    /// A rule has the key `except`, be it empty.
    declared: bool,
}

impl<'a> ExceptionCoverage<'a> {
    /// No file yet, for `rules` with the source of each.
    pub(crate) fn new(
        rules: impl Iterator<Item = &'a Rule>,
        sources: impl IntoIterator<Item = RuleSource>,
    ) -> Self {
        let mut declared = false;
        let rules = rules
            .zip(sources)
            .enumerate()
            .filter_map(|(index, (rule, source))| {
                let entries = rule.except.as_deref()?;
                declared = true;
                (!entries.is_empty()).then(|| RuleTally {
                    rule,
                    source,
                    index,
                    checked: false,
                    entries: entries.iter().map(EntryTally::new).collect(),
                })
            })
            .collect();
        Self { rules, declared }
    }

    /// Whether a rule has the key `except`, so that the run tells of the
    /// suppressed findings even when there are none.
    pub(crate) fn declared(&self) -> bool {
        self.declared
    }

    /// Whether no rule has an entry: there is nothing to record.
    pub(crate) fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Add what the rules found in the text or one document of a file.
    pub(crate) fn record_document(&mut self, evaluation: &Evaluation) {
        for rule in &mut self.rules {
            let checked = evaluation.reached[rule.index] == RuleReach::Checked;
            rule.checked |= checked;
            let partial = evaluation.partial[rule.index];
            let uses = &evaluation.exceptions[rule.index];
            for (entry, on_document) in rule.entries.iter_mut().zip(uses) {
                entry.add_document(checked, partial, *on_document);
            }
        }
    }

    /// Add the run of the `index`th rule, one over several files, whose check
    /// ran to the end: `uses` is its [`dq_exec::RunEvaluation::exceptions`].
    pub(crate) fn record_run(&mut self, index: usize, uses: &[ExceptionUse]) {
        for rule in self.rules.iter_mut().filter(|rule| rule.index == index) {
            rule.checked = true;
            for (entry, in_run) in rule.entries.iter_mut().zip(uses) {
                entry.add_document(true, false, *in_run);
            }
        }
    }

    /// `--doc N` leaves out a document of a file, of which `reached` and `uses`
    /// are what the evaluator says before a document is read. A rule on text
    /// has seen all of the file.
    pub(crate) fn record_left_out(&mut self, reached: &[RuleReach], uses: &[Vec<ExceptionUse>]) {
        for rule in &mut self.rules {
            if reached[rule.index] == RuleReach::NoText {
                continue;
            }
            for (entry, on_file) in rule.entries.iter_mut().zip(&uses[rule.index]) {
                entry.unseen |= on_file.path_matched;
            }
        }
    }

    /// Add a file that does not parse or cannot be read, of which `reached` and `uses` are what
    /// the evaluator says before a document is read.
    pub(crate) fn record_fault(&mut self, reached: &[RuleReach], uses: &[Vec<ExceptionUse>]) {
        for rule in &mut self.rules {
            if reached[rule.index] != RuleReach::NoDocument {
                continue;
            }
            for (entry, on_file) in rule.entries.iter_mut().zip(&uses[rule.index]) {
                entry.faulty |= on_file.path_matched;
            }
        }
    }

    /// The entries that cover nothing; `required` are the rules whose every
    /// entry must cover something. The entries of a rule that checked nothing
    /// are left out: whatever kept the rule from checking is the reason, and
    /// reported on its own. `dir` is what the files of the rules are named
    /// from.
    pub(crate) fn unused(
        &self,
        required: RequireUsed,
        rule_errors_allowed: bool,
        dir: &Utf8Path,
    ) -> UnusedExceptions {
        let mut unused = Vec::new();
        for rule in self.rules.iter().filter(|rule| rule.checked) {
            let required = required.covers(&rule.source);
            for (index, tally) in rule.entries.iter().enumerate() {
                if tally.is_unused(required, rule_errors_allowed) {
                    unused.push(UnusedException {
                        rule_id: rule.rule.id.clone(),
                        number: index + 1,
                        entry: tally.entry.clone(),
                        file: rule.rule.file.as_ref().map(|file| shown_from(file, dir)),
                    });
                }
            }
        }
        UnusedExceptions(unused)
    }
}

/// `findings` for the `suppressed` key of a report: each as it would be under
/// `diagnostics`, and the `reason`.
pub(crate) fn suppressed_list(findings: Vec<SuppressedFinding>) -> serde_json::Value {
    findings
        .into_iter()
        .map(|finding| {
            let mut value = finding.diagnostic.to_serde_json();
            value["reason"] = finding.reason.into();
            value
        })
        .collect()
}

/// An `except` entry that covers nothing.
#[derive(Debug)]
struct UnusedException {
    rule_id: String,
    /// Its place in the list, from 1.
    number: usize,
    entry: RuleException,
    /// The file of the rule, if it is from one.
    file: Option<Utf8PathBuf>,
}

impl UnusedException {
    fn message(&self) -> String {
        let parts = [("path", &self.entry.path), ("where", &self.entry.where_)];
        let given: Vec<String> = parts
            .into_iter()
            .filter_map(|(key, text)| Some(format!("{key} '{}'", text.as_deref()?.trim())))
            .collect();
        format!(
            "except #{} of rule '{}' covers no finding: {} (reason: {})",
            self.number,
            self.rule_id,
            given.join(", "),
            self.entry.reason.trim()
        )
    }
}

/// The `except` entries that cover nothing, in load order.
#[derive(Debug, Default)]
pub(crate) struct UnusedExceptions(Vec<UnusedException>);

impl UnusedExceptions {
    /// Whether there is no such entry.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The results they are in a structured report, one per entry: on the
    /// file of the rule, at its start.
    pub(crate) fn diagnostics(&self) -> impl Iterator<Item = Diagnostic> + '_ {
        self.0.iter().map(|unused| Diagnostic {
            rule_id: RULE_ID.to_owned(),
            severity: Severity::Error,
            message: unused.message(),
            file: unused.file.clone(),
            line: 1,
            col: 1,
            references: Vec::new(),
        })
    }

    /// Name every one on stderr, a line each. At `error` level, so `-q`
    /// shows them too.
    pub(crate) fn log(&self) {
        for unused in &self.0 {
            let entry = &unused.entry;
            tracing::error!(
                rule_id = %unused.rule_id,
                source = unused.file.as_ref().map(tracing::field::display),
                except = format_args!("#{}", unused.number),
                path = entry.path.as_deref().map(tracing::field::display),
                r#where = entry.where_.as_deref().map(str::trim).map(tracing::field::display),
                reason = %entry.reason.trim(),
                "exception covers no finding",
            );
        }
    }

    /// The run's error; `None` when there is no such entry.
    pub(crate) fn failure(&self) -> Option<UnusedExceptionFail> {
        let count = self.0.len();
        (count > 0).then_some(UnusedExceptionFail { count })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dq_exec::RuleSet;
    use pretty_assertions::assert_eq;

    /// One rule, `t.r`, with `except` as given.
    fn rules(except: &str) -> RuleSet {
        let yaml = format!(
            "{{id: t.r, description: d, severity: error, match: {{format: yaml}}, \
             check: {{jq: empty, message: m}}{except}}}"
        );
        RuleSet::from_str(&yaml, RuleSource::Local("/w/rules.yml".into())).expect("rule")
    }

    fn coverage(set: &RuleSet) -> ExceptionCoverage<'_> {
        ExceptionCoverage::new(set.rules.iter(), [set.source.clone()])
    }

    /// The numbers of the unused entries.
    fn unused(
        coverage: &ExceptionCoverage<'_>,
        required: RequireUsed,
        allowed: bool,
    ) -> Vec<usize> {
        let unused = coverage.unused(required, allowed, Utf8Path::new("/w"));
        unused.0.iter().map(|one| one.number).collect()
    }

    /// What one document gave the rule.
    fn document(reach: RuleReach, partial: bool, uses: Vec<ExceptionUse>) -> Evaluation {
        let mut evaluation = Evaluation::default();
        evaluation.reached.push(reach);
        evaluation.partial.push(partial);
        evaluation.exceptions.push(uses);
        evaluation
    }

    const MATCHED: ExceptionUse = ExceptionUse {
        path_matched: true,
        covered: false,
        raised: false,
    };
    const COVERED: ExceptionUse = ExceptionUse {
        covered: true,
        ..MATCHED
    };
    const RAISED: ExceptionUse = ExceptionUse {
        raised: true,
        ..MATCHED
    };

    const ONE_FILE: &str = ", except: [{path: a.yaml, reason: r}]";

    #[test]
    fn only_a_plain_path_is_unused_without_the_flag() {
        let set = rules(
            ", except: [{path: a.yaml, reason: r}, {path: '*.yaml', reason: r}, \
             {where: .x, reason: r}]",
        );
        let mut coverage = coverage(&set);
        coverage.record_document(&document(RuleReach::Checked, false, vec![MATCHED; 3]));
        assert_eq!(unused(&coverage, RequireUsed::Nothing, false), [1]);
        assert_eq!(unused(&coverage, RequireUsed::AllButStd, false), [1, 2, 3]);
        coverage.record_document(&document(RuleReach::Checked, false, vec![COVERED; 3]));
        assert!(unused(&coverage, RequireUsed::All, false).is_empty());
    }

    /// Whichever document comes first; one the filter kept out was seen.
    #[test]
    fn a_file_not_seen_to_the_end_leaves_the_question_to_the_flag() {
        use RuleReach::{Checked, FilteredOut, Raised};
        let set = rules(ONE_FILE);
        let whole = (Checked, false);
        for (other, told) in [
            ((FilteredOut, false), true),
            (whole, true),
            ((Raised, true), false),
            ((Checked, true), false),
        ] {
            for order in [[whole, other], [other, whole]] {
                let mut coverage = coverage(&set);
                for (reach, partial) in order {
                    coverage.record_document(&document(reach, partial, vec![MATCHED]));
                }
                let found = unused(&coverage, RequireUsed::Nothing, false);
                assert_eq!(!found.is_empty(), told, "{order:?}");
                assert_eq!(unused(&coverage, RequireUsed::All, false), [1], "{order:?}");
            }
        }

        let mut coverage = coverage(&set);
        coverage.record_document(&document(Checked, false, vec![MATCHED]));
        coverage.record_left_out(&[RuleReach::NoDocument], &[vec![MATCHED]]);
        assert!(unused(&coverage, RequireUsed::Nothing, false).is_empty());
        assert_eq!(unused(&coverage, RequireUsed::All, false), [1]);
    }

    #[test]
    fn an_entry_the_run_already_fails_on_is_not_unused_as_well() {
        let set = rules(ONE_FILE);
        let mut raised = coverage(&set);
        raised.record_document(&document(RuleReach::Checked, false, vec![RAISED]));
        assert!(unused(&raised, RequireUsed::All, false).is_empty());
        assert_eq!(unused(&raised, RequireUsed::Nothing, true), [1]);

        // A file that does not parse, which the rule is not about, then one
        // it may be about.
        let mut unparsed = coverage(&set);
        unparsed.record_document(&document(
            RuleReach::Checked,
            false,
            vec![ExceptionUse::default()],
        ));
        unparsed.record_fault(&[RuleReach::GlobMissed], &[vec![MATCHED]]);
        assert_eq!(unused(&unparsed, RequireUsed::All, false), [1]);
        unparsed.record_fault(&[RuleReach::NoDocument], &[vec![MATCHED]]);
        assert!(unused(&unparsed, RequireUsed::All, true).is_empty());

        // The rule checked nothing.
        let mut skipped = coverage(&set);
        skipped.record_document(&document(RuleReach::FilteredOut, false, vec![MATCHED]));
        assert!(unused(&skipped, RequireUsed::All, false).is_empty());
    }

    #[test]
    fn a_rule_over_several_files_has_its_entries_told_by_its_run() {
        let set = rules(ONE_FILE);
        for (use_, told) in [
            (MATCHED, true),
            (COVERED, false),
            (ExceptionUse::default(), false),
        ] {
            let mut coverage = coverage(&set);
            coverage.record_document(&document(RuleReach::OverFiles, false, vec![MATCHED]));
            assert!(unused(&coverage, RequireUsed::All, false).is_empty());
            coverage.record_run(0, &[use_]);
            let found = unused(&coverage, RequireUsed::Nothing, false);
            assert_eq!(!found.is_empty(), told, "{use_:?}");
        }
    }

    #[test]
    fn an_empty_list_is_declared_and_has_nothing_to_record() {
        for (except, declared, empty) in [
            ("", false, true),
            (", except: []", true, true),
            (ONE_FILE, true, false),
        ] {
            let set = rules(except);
            let coverage = coverage(&set);
            assert_eq!(
                (coverage.declared(), coverage.is_empty()),
                (declared, empty),
                "{except}"
            );
        }
    }

    #[test]
    fn the_result_names_the_entry_on_the_rule_source() {
        let set = rules(
            ", except: [{path: a.yaml, reason: r}, \
             {path: b.yaml, where: .x, reason: 'long gone '}]",
        );
        let mut coverage = coverage(&set);
        coverage.record_document(&document(RuleReach::Checked, false, vec![COVERED, MATCHED]));
        let unused = coverage.unused(RequireUsed::Nothing, false, Utf8Path::new("/w"));
        let results: Vec<_> = unused.diagnostics().collect();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].rule_id, "lint.unused_exception");
        assert_eq!(results[0].severity, Severity::Error);
        assert_eq!(results[0].file.as_deref(), Some(Utf8Path::new("rules.yml")));
        assert_eq!(
            results[0].message,
            "except #2 of rule 't.r' covers no finding: path 'b.yaml', where '.x' \
             (reason: long gone)"
        );
        assert_eq!(
            unused.failure().map(|fail| fail.to_string()).as_deref(),
            Some("1 exception(s) cover no finding")
        );
        assert!(UnusedExceptions::default().failure().is_none());
    }

    #[test]
    fn a_suppressed_finding_is_the_finding_and_its_reason() {
        let diagnostic = Diagnostic {
            rule_id: "t.r".to_owned(),
            severity: Severity::Warn,
            message: "m".to_owned(),
            file: Some("a.yaml".into()),
            line: 2,
            col: 3,
            references: Vec::new(),
        };
        let mut expected = diagnostic.to_serde_json();
        expected["reason"] = "r".into();
        let finding = SuppressedFinding {
            diagnostic,
            reason: "r".to_owned(),
        };
        assert_eq!(
            suppressed_list(vec![finding]),
            serde_json::json!([expected])
        );
        assert_eq!(suppressed_list(Vec::new()), serde_json::json!([]));
    }
}
