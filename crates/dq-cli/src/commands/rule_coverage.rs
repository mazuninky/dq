//! How many files each rule of a `lint` or `check` run checked.
//!
//! A typo in `match.glob` or `match.filter` keeps a rule off every file, and
//! "no findings" reads the same as "nothing checked". So the run counts, per
//! loaded rule, the files it checked: format, glob and filter let it through
//! and its check ran to the end, on at least one document of the file. The
//! counts go into the data formats ([`RuleCoverage::counts`]) and, at info
//! level, to stderr ([`RuleCoverage::log`]).
//!
//! A rule over several files says itself, after the last file, how many it
//! checked, or why it did not run ([`RuleCoverage::record_run`]).
//!
//! Under `--require-used` a rule that checked no file is a [`RULE_ID`] result
//! of a structured report and a line on stderr ([`UnusedRules`]), and the
//! run's error is [`UnusedRuleFail`] (exit 3).

use std::collections::BTreeMap;
use std::collections::hash_map::{Entry, HashMap};

use camino::{Utf8Path, Utf8PathBuf};
use dq_exec::{
    Check, Diagnostic, MissingFacts, Rule, RuleMatch, RuleReach, RuleSource, RunOutcome, Severity,
};
use indexmap::IndexMap;

use crate::commands::rule_file::shown_from;
use crate::error::{InvalidInput, UnusedRuleFail};

/// The rule id a rule that checked no file is reported under.
pub(crate) const RULE_ID: &str = "lint.unused_rule";

/// Which rules must check a file: what `--require-used` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequireUsed {
    /// None: the flag is not set.
    Nothing,
    /// The rules that are not of `@std`, whose namespaces always hold rules
    /// for files a repository does not have: `dq lint`.
    AllButStd,
    /// Every rule: `dq check`, where the user named it.
    All,
}

impl RequireUsed {
    /// Refuse a run none of whose rules, from `sources`, must check a file:
    /// `--require-used` would pass it whatever became of the user's rules.
    /// `own_off` says that `override` of the config took some of those out.
    ///
    /// # Errors
    ///
    /// [`InvalidInput`] (exit 6) under [`Self::AllButStd`] when every rule is
    /// of `@std`, or there is none.
    pub(crate) fn ensure_covers_any(
        self,
        sources: &[RuleSource],
        own_off: bool,
    ) -> Result<(), InvalidInput> {
        if self == Self::AllButStd && !sources.iter().any(|source| self.covers(source)) {
            return Err(InvalidInput::new(if own_off {
                "--require-used: `override` in .dq/config.yaml turns off every rule outside \
                 `@std`, so none is required to check a file"
            } else {
                "--require-used: no rule outside `@std` was loaded, so none is required to check \
                 a file; name your rules with --rules"
            }));
        }
        Ok(())
    }

    /// Whether a rule from `source` must check a file.
    pub(crate) fn covers(self, source: &RuleSource) -> bool {
        match self {
            Self::Nothing => false,
            Self::AllButStd => !matches!(source, RuleSource::Std(_)),
            Self::All => true,
        }
    }
}

/// How far each rule got on one file: the furthest over its text and its
/// documents.
#[derive(Debug)]
pub(crate) struct FileReach(Vec<RuleReach>);

impl FileReach {
    /// A file no document of which was evaluated yet, with what
    /// [`dq_exec::Evaluator::reach_before_documents`] says of it, or the
    /// evaluation of its text.
    pub(crate) fn before_documents(reached: Vec<RuleReach>) -> Self {
        Self(reached)
    }

    /// Add what the rules `reached` on one document of the file.
    pub(crate) fn add_document(&mut self, reached: Vec<RuleReach>) {
        for (furthest, reach) in self.0.iter_mut().zip(reached) {
            *furthest = (*furthest).max(reach);
        }
    }
}

/// The files of one rule, by how far it got on them.
#[derive(Debug)]
struct Tally<'a> {
    rule: &'a Rule,
    source: RuleSource,
    files: BTreeMap<RuleReach, usize>,
    /// A file that does not parse or cannot be read passed the rule's format
    /// and glob: whether the rule checks it is not known, and the run fails on
    /// the file.
    faulty: bool,
    /// What became of a rule over several files, once the last file is read.
    /// Its `files` say nothing of it.
    over_files: Option<RunOutcome>,
}

impl Tally<'_> {
    /// Add a file the rule got as far on as `reach`.
    fn count(&mut self, reach: RuleReach) {
        *self.files.entry(reach).or_default() += 1;
    }

    /// Take back a file counted at `reach`; no entry is left at zero, as the
    /// last entry is how far the rule got.
    fn uncount(&mut self, reach: RuleReach) {
        if let Some(files) = self.files.get_mut(&reach) {
            *files -= 1;
            if *files == 0 {
                self.files.remove(&reach);
            }
        }
    }

    /// How many files the rule checked.
    fn checked(&self) -> usize {
        match &self.over_files {
            Some(RunOutcome::Checked { files }) => *files,
            Some(RunOutcome::Raised | RunOutcome::NotRun(_)) => 0,
            None => self.files.get(&RuleReach::Checked).copied().unwrap_or(0),
        }
    }

    /// Why the source `name` of a rule over several files got no document:
    /// `reach` is the gate that closed last, on `count` files.
    fn source_reason(&self, name: &str, reach: RuleReach, count: usize) -> Option<String> {
        let Check::Collect { sources, .. } = &self.rule.check else {
            return None;
        };
        let reason = gate_reason(&sources.get(name)?.match_, reach, count)?;
        Some(format!("source '{name}': {reason}"))
    }

    /// The sources of a rule over several files that got no document, and
    /// why; empty when each has one, or the rule is of another kind.
    fn sources_without_file(&self) -> Vec<String> {
        let Some(RunOutcome::NotRun(missing)) = &self.over_files else {
            return Vec::new();
        };
        let reasons = missing.iter().filter_map(|missing| match missing {
            MissingFacts::NoFile {
                source,
                reach,
                files,
            } => self.source_reason(source, *reach, *files),
            _ => None,
        });
        reasons.collect()
    }

    /// The files that kept a rule over several files from running, each once,
    /// with what is wrong with it. A file a source raised on is left out
    /// unless `rule_errors_allowed`: the error line of the run names it. One
    /// that does not parse or cannot be read is left out unless the run has
    /// `several` files: the error of a lone file says it all.
    fn files_not_gathered(
        &self,
        rule_errors_allowed: bool,
        several: bool,
    ) -> IndexMap<&Utf8Path, &'static str> {
        let mut files = IndexMap::new();
        if let Some(RunOutcome::NotRun(missing)) = &self.over_files {
            for missing in missing {
                let (file, wrong) = match missing {
                    MissingFacts::NoFile { .. } => continue,
                    MissingFacts::Unparsed { file, .. } if several => (file, "does not parse"),
                    MissingFacts::Unread { file, .. } if several => (file, "cannot be read"),
                    MissingFacts::Unparsed { .. } | MissingFacts::Unread { .. } => continue,
                    MissingFacts::Raised { file, .. } if rule_errors_allowed => {
                        (file, "made it raise")
                    }
                    MissingFacts::Raised { .. } => continue,
                    MissingFacts::NotAdded { file, .. } => (file, "was not read"),
                };
                files.entry(file.as_path()).or_insert(wrong);
            }
        }
        files
    }

    /// Whether the rule looked at a file to the end, be it to find that what
    /// its `extract` gave does not parse.
    fn looked(&self) -> bool {
        self.checked() > 0 || self.files.contains_key(&RuleReach::ExtractFailed)
    }

    /// [`Self::unused_reason`] for a rule over several files with `outcome`.
    fn run_unused_reason(&self, outcome: &RunOutcome, rule_errors_allowed: bool) -> Option<String> {
        let missing = match outcome {
            RunOutcome::Checked { .. } => return None,
            RunOutcome::Raised => {
                return rule_errors_allowed.then(|| "its check.jq raised".to_owned());
            }
            RunOutcome::NotRun(missing) => missing,
        };
        let mut reasons = self.sources_without_file();
        for missing in missing {
            reasons.extend(match missing {
                MissingFacts::Raised { source, file } if rule_errors_allowed => {
                    Some(format!("source '{source}': it raised on '{file}'"))
                }
                MissingFacts::NotAdded { source, file } => {
                    Some(format!("source '{source}': '{file}' was not read"))
                }
                MissingFacts::Raised { .. }
                | MissingFacts::Unparsed { .. }
                | MissingFacts::Unread { .. }
                | MissingFacts::NoFile { .. } => None,
            });
        }
        (!reasons.is_empty()).then(|| reasons.join("; "))
    }

    /// Why the rule checked no file, or `None` when it did check one or the
    /// run already fails on the reason: a file that does not parse, a rule
    /// error (unless `rule_errors_allowed`), a composite's own finding.
    fn unused_reason(&self, rule_errors_allowed: bool) -> Option<String> {
        if let Some(outcome) = &self.over_files {
            return self.run_unused_reason(outcome, rule_errors_allowed);
        }
        if self.faulty {
            return None;
        }
        // The greatest reach is the gate that closed last.
        let (reach, count) = self.files.last_key_value()?;
        if *reach == RuleReach::Raised && rule_errors_allowed {
            return Some(format!("it raised on all {count} file(s) it ran on"));
        }
        gate_reason(&self.rule.match_, *reach, *count)
    }
}

/// What to say of `match_`, a gate of which closed on `count` files; `None`
/// when `reach` is past them.
fn gate_reason(match_: &RuleMatch, reach: RuleReach, count: usize) -> Option<String> {
    // A rule on text may be for files of any format.
    let files = if match_.format.is_empty() {
        format!("{count} file(s)")
    } else {
        format!("{count} file(s) of its format")
    };
    Some(match reach {
        RuleReach::OtherFormat => format!(
            "none of the {count} file(s) is of its format ({})",
            match_.format.join(", ")
        ),
        RuleReach::GlobMissed => {
            let glob = match_.glob.join("', '");
            let not = match_.not.join("', '");
            match (match_.glob.is_empty(), match_.not.is_empty()) {
                (_, true) => format!("match.glob '{glob}' matched none of the {files}"),
                (true, false) => format!("match.not '{not}' left out all of the {files}"),
                (false, false) => format!(
                    "match.glob '{glob}' and match.not '{not}' let none of the {files} through"
                ),
            }
        }
        RuleReach::NoDocument => {
            format!("the {count} file(s) of its format and glob hold no document to check")
        }
        RuleReach::NoText => {
            format!("the {count} file(s) it is for are binary, which a pattern passes over")
        }
        RuleReach::FilteredOut => {
            format!("match.filter let none of {count} file(s) through")
        }
        RuleReach::OverFiles
        | RuleReach::Raised
        | RuleReach::ExtractFailed
        | RuleReach::Checked => return None,
    })
}

/// The count of one run, a line per loaded rule, in load order.
#[derive(Debug)]
pub(crate) struct RuleCoverage<'a> {
    rules: Vec<Tally<'a>>,
    /// The files counted, without a leading `./`: one named twice (`a.yaml`,
    /// `./a.yaml`) is linted twice and is one file. `match.glob` sees the
    /// path as named, so a rule may get further under one name.
    files: HashMap<Utf8PathBuf, FileReach>,
}

impl<'a> RuleCoverage<'a> {
    /// No file yet, for `rules` with the source of each.
    pub(crate) fn new(
        rules: impl Iterator<Item = &'a Rule>,
        sources: impl IntoIterator<Item = RuleSource>,
    ) -> Self {
        let rules = rules
            .zip(sources)
            .map(|(rule, source)| Tally {
                rule,
                source,
                files: BTreeMap::new(),
                faulty: false,
                over_files: None,
            })
            .collect();
        Self {
            rules,
            files: HashMap::new(),
        }
    }

    /// Count `file`, which the rules got as far on as `reach` says: the
    /// furthest over the names it is recorded under.
    pub(crate) fn record(&mut self, file: &Utf8Path, reach: FileReach) {
        let file = file.strip_prefix(".").unwrap_or(file);
        match self.files.entry(file.to_owned()) {
            Entry::Vacant(entry) => {
                for (tally, reach) in self.rules.iter_mut().zip(&reach.0) {
                    tally.count(*reach);
                }
                entry.insert(reach);
            }
            Entry::Occupied(mut entry) => {
                let counted = &mut entry.get_mut().0;
                for ((tally, counted), reach) in self.rules.iter_mut().zip(counted).zip(reach.0) {
                    if reach > *counted {
                        tally.uncount(*counted);
                        tally.count(reach);
                        *counted = reach;
                    }
                }
            }
        }
    }

    /// Count a symbolic link of a repository, each of which is listed
    /// once: to a rule on text it is a file, and to any other nothing.
    pub(crate) fn record_link(&mut self, reach: &FileReach) {
        for (tally, reach) in self.rules.iter_mut().zip(&reach.0) {
            if matches!(tally.rule.check, Check::Pattern { .. }) {
                tally.count(*reach);
            }
        }
    }

    /// Count `file`, which does not parse or cannot be read: `reach` is what
    /// format and glob say of it.
    pub(crate) fn record_fault(&mut self, file: &Utf8Path, reach: FileReach) {
        for (tally, reach) in self.rules.iter_mut().zip(&reach.0) {
            tally.faulty |= *reach == RuleReach::NoDocument;
        }
        self.record(file, reach);
    }

    /// Add the `outcome` of the rule over several files that is the
    /// `rule`th of the run.
    pub(crate) fn record_run(&mut self, rule: usize, outcome: RunOutcome) {
        self.rules[rule].over_files = Some(outcome);
    }

    /// The file of the `rule`th rule of the run, as it is named from `dir`
    /// ([`shown_from`]). `None` for an inline or an `@std` rule.
    pub(crate) fn rule_file(&self, rule: usize, dir: &Utf8Path) -> Option<Utf8PathBuf> {
        let file = self.rules[rule].rule.file.as_ref();
        file.map(|file| shown_from(file, dir))
    }

    /// Whether no rule looked at a file to the end. One whose `extract` gave
    /// what does not parse did, and says so in a finding. Rules of `@std` count
    /// only where there is no other: some of them take any YAML file, which says
    /// nothing of the rules the repository has of its own.
    pub(crate) fn is_nothing_checked(&self) -> bool {
        let is_own = |tally: &&Tally<'_>| RequireUsed::AllButStd.covers(&tally.source);
        let has_own = self.rules.iter().any(|tally| is_own(&tally));
        let mut asked = self.rules.iter().filter(|tally| !has_own || is_own(tally));
        asked.all(|tally| !tally.looked())
    }

    /// Whether no rule at all looked at a file to the end, those of `@std`
    /// counted as any other.
    pub(crate) fn is_no_rule_run(&self) -> bool {
        self.rules.iter().all(|tally| !tally.looked())
    }

    /// `[{ "id", "files" }]`: the files each rule checked.
    pub(crate) fn counts(&self) -> serde_json::Value {
        self.rules
            .iter()
            .map(|tally| serde_json::json!({ "id": tally.rule.id, "files": tally.checked() }))
            .collect()
    }

    /// Name the files each rule checked on stderr, a line per rule at info
    /// level (`-v`).
    pub(crate) fn log(&self) {
        for tally in &self.rules {
            tracing::info!(
                rule_id = %tally.rule.id,
                files = tally.checked(),
                "files checked by rule",
            );
        }
    }

    /// Say on stderr why each rule over several files that did not run did
    /// not. That no file is there for a source may well be right: a line at
    /// info level (`-v`). A file the rule needed and did not get may hide a
    /// finding: a line each at warn level, but for one the run reports as an
    /// error.
    pub(crate) fn log_not_run(&self, rule_errors_allowed: bool) {
        for tally in &self.rules {
            let rule_id = &tally.rule.id;
            let reasons = tally.sources_without_file();
            if !reasons.is_empty() {
                tracing::info!(rule_id = %rule_id, reason = %reasons.join("; "), "rule did not run");
            }
            for (file, wrong) in tally.files_not_gathered(rule_errors_allowed, self.files.len() > 1)
            {
                tracing::warn!(
                    rule_id = %rule_id,
                    file = %file,
                    "rule over several files did not run: a file it needs {wrong}",
                );
            }
        }
    }

    /// The rules `required` covers that checked no file, but for the ones
    /// the run already fails on ([`Tally::unused_reason`]). `dir` is what
    /// the files of the rules are named from.
    pub(crate) fn unused(
        &self,
        required: RequireUsed,
        rule_errors_allowed: bool,
        dir: &Utf8Path,
    ) -> UnusedRules {
        let rules = self
            .rules
            .iter()
            .filter(|tally| required.covers(&tally.source))
            .filter_map(|tally| {
                Some(UnusedRule {
                    id: tally.rule.id.clone(),
                    reason: tally.unused_reason(rule_errors_allowed)?,
                    file: tally.rule.file.as_ref().map(|file| shown_from(file, dir)),
                })
            })
            .collect();
        UnusedRules(rules)
    }
}

/// A rule that had to check a file and checked none.
#[derive(Debug)]
struct UnusedRule {
    id: String,
    reason: String,
    /// The file of the rule, if it is from one.
    file: Option<Utf8PathBuf>,
}

/// The rules that had to check a file and checked none, in load order.
#[derive(Debug, Default)]
pub(crate) struct UnusedRules(Vec<UnusedRule>);

impl UnusedRules {
    /// Whether every rule that had to checked a file.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The results they are in a structured report, one per rule: on the
    /// file of the rule, at its start.
    pub(crate) fn diagnostics(&self) -> impl Iterator<Item = Diagnostic> + '_ {
        self.0.iter().map(|unused| Diagnostic {
            rule_id: RULE_ID.to_owned(),
            severity: Severity::Error,
            message: format!("rule '{}' checked no file: {}", unused.id, unused.reason),
            file: unused.file.clone(),
            line: 1,
            col: 1,
            span: None,
            references: Vec::new(),
            fix: None,
        })
    }

    /// Name every one on stderr, a line each. At `error` level, so `-q`
    /// shows them too.
    pub(crate) fn log(&self) {
        for unused in &self.0 {
            tracing::error!(
                rule_id = %unused.id,
                source = unused.file.as_ref().map(tracing::field::display),
                reason = %unused.reason,
                "rule checked no file",
            );
        }
    }

    /// The run's error; `None` when there is no such rule.
    pub(crate) fn failure(&self) -> Option<UnusedRuleFail> {
        let count = self.0.len();
        (count > 0).then_some(UnusedRuleFail { count })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dq_exec::RuleSet;

    /// One rule, `t.r`, of yaml files `jobs/*.yaml` that have a `kind`.
    fn rules() -> RuleSet {
        let yaml = "{id: t.r, description: d, severity: error, \
                    match: {format: yaml, glob: 'jobs/*.yaml', filter: .kind}, \
                    check: {jq: empty, message: m}}";
        RuleSet::from_str(yaml, RuleSource::Local("/w/rules.yml".into())).expect("rule")
    }

    /// The coverage of `set` after a file per element of `files`, each with
    /// the reach of the rule on every document.
    fn covered<'a>(set: &'a RuleSet, files: &[&[RuleReach]]) -> RuleCoverage<'a> {
        let mut coverage = RuleCoverage::new(set.rules.iter(), [set.source.clone()]);
        for (index, documents) in files.iter().enumerate() {
            let mut reach = FileReach::before_documents(vec![documents[0]]);
            for document in &documents[1..] {
                reach.add_document(vec![*document]);
            }
            coverage.record(Utf8Path::new(&format!("{index}.yaml")), reach);
        }
        coverage
    }

    /// The message of the one unused rule, or `None`.
    fn message(coverage: &RuleCoverage<'_>, allowed: bool) -> Option<String> {
        let unused = coverage.unused(RequireUsed::AllButStd, allowed, Utf8Path::new("/w"));
        unused.diagnostics().next().map(|found| found.message)
    }

    #[test]
    fn a_stream_is_one_file_checked_when_one_document_is() {
        use RuleReach::{Checked, FilteredOut, Raised};
        let set = rules();
        let coverage = covered(
            &set,
            &[
                &[Checked, FilteredOut, Checked],
                &[Raised, Checked],
                &[FilteredOut],
            ],
        );
        assert_eq!(
            coverage.counts(),
            serde_json::json!([{ "id": "t.r", "files": 2 }])
        );
        assert_eq!(message(&coverage, false), None);
    }

    #[test]
    fn a_file_named_twice_is_counted_once_where_the_rule_got_furthest() {
        use RuleReach::{Checked, GlobMissed};
        let set = rules();
        for reached in [[Checked, GlobMissed], [GlobMissed, Checked]] {
            let mut coverage = covered(&set, &[]);
            for (name, reach) in ["jobs/./0.yaml", "./jobs/0.yaml"].into_iter().zip(reached) {
                let reach = FileReach::before_documents(vec![reach]);
                coverage.record(Utf8Path::new(name), reach);
            }
            assert_eq!(coverage.counts()[0]["files"], 1);
            assert_eq!(coverage.rules[0].files, BTreeMap::from([(Checked, 1)]));
        }
    }

    #[test]
    fn the_message_names_the_gate_that_closed_last() {
        use RuleReach::{FilteredOut, GlobMissed, NoDocument, OtherFormat, Raised};
        let set = rules();
        let cases: [(&[&[RuleReach]], &str); 5] = [
            (
                &[&[OtherFormat], &[OtherFormat]],
                "none of the 2 file(s) is of its format (yaml)",
            ),
            (
                &[&[GlobMissed], &[OtherFormat]],
                "match.glob 'jobs/*.yaml' matched none of the 1 file(s) of its format",
            ),
            (
                &[&[NoDocument]],
                "the 1 file(s) of its format and glob hold no document to check",
            ),
            (
                &[&[FilteredOut], &[GlobMissed], &[FilteredOut]],
                "match.filter let none of 2 file(s) through",
            ),
            (
                &[&[Raised], &[FilteredOut]],
                "it raised on all 1 file(s) it ran on",
            ),
        ];
        for (files, reason) in cases {
            assert_eq!(
                message(&covered(&set, files), true),
                Some(format!("rule 't.r' checked no file: {reason}"))
            );
        }
    }

    #[test]
    fn the_message_of_a_rule_on_text_names_the_globs_it_has() {
        use RuleReach::{GlobMissed, NoText};
        let message_of = |match_: &str, reach: RuleReach| {
            let yaml = format!(
                "{{id: t.r, description: d, severity: error, match: {{{match_}}}, \
                 check: {{pattern: x, message: m}}}}"
            );
            let set = RuleSet::from_str(&yaml, RuleSource::Inline).expect("rule");
            message(&covered(&set, &[&[reach]]), false)
        };
        let yaml = "format: yaml, glob: a";
        for (match_, reach, reason) in [
            (
                "glob: [a, b]",
                GlobMissed,
                "match.glob 'a', 'b' matched none of the 1 file(s)",
            ),
            (
                yaml,
                GlobMissed,
                "match.glob 'a' matched none of the 1 file(s) of its format",
            ),
            (
                "not: a",
                GlobMissed,
                "match.not 'a' left out all of the 1 file(s)",
            ),
            (
                "glob: a, not: [b, c]",
                GlobMissed,
                "match.glob 'a' and match.not 'b', 'c' let none of the 1 file(s) through",
            ),
            (
                yaml,
                NoText,
                "the 1 file(s) it is for are binary, which a pattern passes over",
            ),
        ] {
            let expected = format!("rule 't.r' checked no file: {reason}");
            assert_eq!(message_of(match_, reach), Some(expected), "{match_}");
        }
    }

    #[test]
    fn a_link_counts_for_a_rule_on_text_alone() {
        let yaml = "id: t.data\ndescription: d\nseverity: error\nmatch: {format: yaml}\n\
                    check: {jq: empty, message: m}\n---\n\
                    id: t.text\ndescription: d\nseverity: error\n\
                    check: {pattern: x, message: m}\n";
        let set = RuleSet::from_str(yaml, RuleSource::Inline).expect("rules");
        let sources = [RuleSource::Inline, RuleSource::Inline];
        let mut coverage = RuleCoverage::new(set.rules.iter(), sources);
        let reach = vec![RuleReach::OtherFormat, RuleReach::Checked];
        coverage.record_link(&FileReach::before_documents(reach));

        assert!(coverage.rules[0].files.is_empty());
        assert_eq!(coverage.rules[1].checked(), 1);
    }

    #[test]
    fn a_rule_the_run_already_fails_on_is_not_unused_as_well() {
        let set = rules();
        assert_eq!(
            message(&covered(&set, &[&[RuleReach::Raised]]), false),
            None
        );
        let extract = covered(&set, &[&[RuleReach::ExtractFailed]]);
        assert_eq!(message(&extract, true), None);

        // A file that does not parse, which the rule may be about.
        let mut coverage = covered(&set, &[&[RuleReach::GlobMissed]]);
        let missed = FileReach::before_documents(vec![RuleReach::GlobMissed]);
        coverage.record_fault(Utf8Path::new("other.yaml"), missed);
        assert!(message(&coverage, false).is_some());
        let matched = FileReach::before_documents(vec![RuleReach::NoDocument]);
        coverage.record_fault(Utf8Path::new("jobs/a.yaml"), matched);
        assert_eq!(message(&coverage, false), None);
    }

    /// The rule `t.r` over several files, whose sources `a` and `b` read yaml
    /// files, `b` those of `jobs/`.
    fn rule_over_files() -> RuleSet {
        let yaml = "{id: t.r, description: d, severity: error, check: {collect: \
                    {a: {match: {format: yaml}, jq: .}, \
                    b: {match: {format: yaml, glob: 'jobs/*'}, jq: .}}, jq: empty, message: m}}";
        RuleSet::from_str(yaml, RuleSource::Local("/w/rules.yml".into())).expect("rule")
    }

    #[test]
    fn a_rule_over_several_files_says_itself_what_it_checked() {
        let set = rule_over_files();
        let no_file = MissingFacts::NoFile {
            source: "b".to_owned(),
            reach: RuleReach::GlobMissed,
            files: 12,
        };
        let (source, file) = ("a".to_owned(), Utf8PathBuf::from("x.yaml"));
        let unparsed = MissingFacts::Unparsed {
            source: source.clone(),
            file: file.clone(),
        };
        let raised = MissingFacts::Raised { source, file };
        let glob = "source 'b': match.glob 'jobs/*' matched none of the 12 file(s) of its format";
        let not_run = |missing: &[&MissingFacts]| {
            RunOutcome::NotRun(missing.iter().map(|one| (*one).clone()).collect())
        };
        // The files checked, then the reason without and with
        // `--allow-rule-errors`.
        for (outcome, files, reason, allowed) in [
            (RunOutcome::Checked { files: 3 }, 3, None, None),
            (RunOutcome::Raised, 0, None, Some("its check.jq raised")),
            (not_run(&[&no_file]), 0, Some(glob), Some(glob)),
            (not_run(&[&unparsed]), 0, None, None),
            (not_run(&[&unparsed, &no_file]), 0, Some(glob), Some(glob)),
            (
                not_run(&[&raised]),
                0,
                None,
                Some("source 'a': it raised on 'x.yaml'"),
            ),
        ] {
            let mut coverage = covered(&set, &[&[RuleReach::OverFiles]]);
            coverage.record_run(0, outcome.clone());
            assert_eq!(coverage.counts()[0]["files"], files, "{outcome:?}");
            for (reason, flag) in [(reason, false), (allowed, true)] {
                let expected = reason.map(|why| format!("rule 't.r' checked no file: {why}"));
                assert_eq!(message(&coverage, flag), expected, "{outcome:?} {flag}");
            }
        }
    }

    #[test]
    fn only_check_requires_a_std_rule() {
        let (std, local) = (RuleSource::Std("k8s"), RuleSource::Inline);
        let covers = |required: RequireUsed| (required.covers(&std), required.covers(&local));
        assert_eq!(covers(RequireUsed::Nothing), (false, false));
        assert_eq!(covers(RequireUsed::AllButStd), (false, true));
        assert_eq!(covers(RequireUsed::All), (true, true));
    }

    #[test]
    fn a_lint_run_without_a_rule_to_require_is_refused() {
        let std = RuleSource::Std("k8s");
        let refused = |required: RequireUsed, sources: &[RuleSource]| {
            required.ensure_covers_any(sources, false).is_err()
        };
        assert!(refused(RequireUsed::AllButStd, &[]));
        assert!(refused(RequireUsed::AllButStd, std::slice::from_ref(&std)));
        let both = [std.clone(), RuleSource::Inline];
        assert!(!refused(RequireUsed::AllButStd, &both));
        assert!(!refused(RequireUsed::All, std::slice::from_ref(&std)));
        assert!(!refused(RequireUsed::Nothing, &[std]));
    }

    #[test]
    fn the_result_is_on_the_rule_file_and_an_inline_rule_has_none() {
        let mut set = rules();
        let found = |set: &RuleSet| {
            covered(set, &[&[RuleReach::FilteredOut]])
                .unused(RequireUsed::All, false, Utf8Path::new("/w"))
                .diagnostics()
                .next()
                .expect("a result")
        };
        let result = found(&set);
        assert_eq!(result.rule_id, "lint.unused_rule");
        assert_eq!(result.severity, Severity::Error);
        assert_eq!(result.file.as_deref(), Some(Utf8Path::new("rules.yml")));
        // The set may be a directory: the file is the rule's own.
        set.source = RuleSource::Local("/w".into());
        assert_eq!(
            found(&set).file.as_deref(),
            Some(Utf8Path::new("rules.yml"))
        );
        set.rules[0].file = None;
        assert_eq!(found(&set).file, None);
    }

    #[test]
    fn the_failure_counts_the_rules() {
        assert!(UnusedRules::default().failure().is_none());
        let set = rules();
        let unused = covered(&set, &[&[RuleReach::GlobMissed]]).unused(
            RequireUsed::All,
            false,
            Utf8Path::new("/w"),
        );
        assert_eq!(
            unused.failure().map(|fail| fail.to_string()).as_deref(),
            Some("1 rule(s) checked no file (--require-used)")
        );
    }
}
