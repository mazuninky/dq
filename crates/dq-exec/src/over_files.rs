//! Rules over several files ([`Check::Collect`](crate::Check::Collect)).
//!
//! Such a rule runs in two steps. Each of its sources gathers facts from every
//! document it matches, while the document is open; `check.jq` runs once,
//! after the last file, over the facts of all of them.
//!
//! The caller drives both, beside the evaluation of the other rules:
//!
//! 1. [`Evaluator::run_facts`](crate::Evaluator::run_facts) starts a
//!    [`RunFacts`];
//! 2. for every file of the run, [`RunFacts::file`] opens a [`FileFacts`],
//!    which takes the documents of the file ([`FileFacts::add_document`]), or
//!    that it cannot be read or parsed ([`FileFacts::mark_unparsed`]), and
//!    goes back with [`RunFacts::add`];
//! 3. [`RunFacts::evaluate`] gives one [`RunEvaluation`] per rule.
//!
//! A run that is asked about some files only — the ones a commit changes —
//! says so first, with [`RunFacts::only_touched_by`], and still adds every file:
//! a rule either sees all of them or does not run. [`FileFacts::is_wanted`]
//! tells the files that have to be read.
//!
//! A [`FileFacts`] knows nothing of the other files, so files can be read in
//! any order, on several threads too. Only the facts are kept, never a
//! document.
//!
//! ## What the findings do not depend on
//!
//! The order in which the files are added, and a file named twice. A file is
//! known by its path without `.` parts and repeated separators ([`file_key`]):
//! the facts are sorted by it, globs are matched against it, and the second
//! name of a file adds nothing. A finding is reported under the name the run
//! used, the shortest when there are several.
//!
//! ## No report from a part
//!
//! When a source got no document, or a file that a source matches does not
//! parse, made the source raise or was opened and never added, `check.jq` does
//! not run and [`RunOutcome::NotRun`] says why: a name that is missing among
//! the facts may stand in the part that is.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use dq_core::Value;
use dq_transform::{JqEngine, JqError};
use indexmap::IndexMap;

use dq_core::Map;

use crate::diagnostic::Diagnostic;
use crate::error::{ExecError, Result};
use crate::evaluator::{
    CompiledCheck, CompiledRule, JqCache, RuleError, RuleErrorStage, RuleReach, compile_or_cached,
    is_truthy, pointer_position,
};
use crate::exceptions::{ExceptionRun, ExceptionUse, SuppressedFinding};
use crate::file_globs::FileGlobs;
use crate::rule::{CollectSource, RuleMatch};
use crate::rule_input::RuleInput;
use crate::template;

// ---------------------------------------------------------------------------
// Compiled
// ---------------------------------------------------------------------------

/// The check of a rule over several files, compiled.
pub(crate) struct CompiledCollect {
    sources: Vec<CompiledSource>,
    engine: Arc<JqEngine>,
    message: String,
}

/// One [`CollectSource`], compiled.
struct CompiledSource {
    name: String,
    match_: RuleMatch,
    globs: FileGlobs,
    filter: Option<Arc<JqEngine>>,
    jq: Arc<JqEngine>,
    pointer: Option<Arc<JqEngine>>,
}

impl std::fmt::Debug for CompiledCollect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sources: Vec<&str> = self.sources.iter().map(|s| s.name.as_str()).collect();
        f.debug_struct("CompiledCollect")
            .field("sources", &sources)
            .field("message", &self.message)
            .finish_non_exhaustive()
    }
}

/// Compile the `check` of the rule `rule_id` over several files.
///
/// # Errors
///
/// [`ExecError::RuleCompile`] and [`ExecError::GlobCompile`], as for an
/// ordinary rule. The former names the source, as its text does not quote the
/// expression.
pub(crate) fn compile_collect(
    rule_id: &str,
    sources: &IndexMap<String, CollectSource>,
    jq: &str,
    message: &str,
    cache: &mut JqCache,
) -> Result<CompiledCollect> {
    let sources = sources
        .iter()
        .map(|(name, source)| compile_source(rule_id, name, source, cache))
        .collect::<Result<_>>()?;
    Ok(CompiledCollect {
        sources,
        engine: compile_or_cached(cache, jq, rule_id)?,
        message: message.to_owned(),
    })
}

fn compile_source(
    rule_id: &str,
    name: &str,
    source: &CollectSource,
    cache: &mut JqCache,
) -> Result<CompiledSource> {
    let mut compile = |field: &str, expr: &str| {
        compile_or_cached(cache, expr, rule_id).map_err(|mut err| {
            if let ExecError::RuleCompile {
                source: JqError::Compile { message, .. },
                ..
            } = &mut err
            {
                message.push_str(&format!(" (in `{field}` of source '{name}')"));
            }
            err
        })
    };
    let match_ = &source.match_;
    let filter = match_.filter.as_deref();
    let pointer = source.pointer.as_deref();
    Ok(CompiledSource {
        name: name.to_owned(),
        filter: filter.map(|e| compile("match.filter", e)).transpose()?,
        jq: compile("jq", &source.jq)?,
        pointer: pointer.map(|e| compile("pointer", e)).transpose()?,
        globs: FileGlobs::compile(match_, rule_id)?,
        match_: match_.clone(),
    })
}

impl CompiledSource {
    /// How far the source gets on the file `key` before a document of it is
    /// read.
    fn reach_before_documents(&self, key: &str, format_name: &str) -> RuleReach {
        if !self.match_.takes_format(format_name) {
            RuleReach::OtherFormat
        } else if !self.globs.admit(key) {
            RuleReach::GlobMissed
        } else {
            RuleReach::NoDocument
        }
    }

    /// The values the source takes from a document, or `None` when its
    /// `match.filter` does not let the document through. `number` is the
    /// place of the source, for the stage of an error.
    fn read(
        &self,
        number: usize,
        document: &RuleInput<'_>,
    ) -> std::result::Result<Option<Vec<Value>>, (RuleErrorStage, JqError)> {
        if let Some(filter) = &self.filter {
            let out = document
                .run(filter)
                .map_err(|err| (RuleErrorStage::CollectFilter { number }, err))?;
            if !out.first().is_some_and(is_truthy) {
                return Ok(None);
            }
        }
        document
            .run(&self.jq)
            .map(Some)
            .map_err(|err| (RuleErrorStage::CollectJq { number }, err))
    }
}

// ---------------------------------------------------------------------------
// Gathering
// ---------------------------------------------------------------------------

/// A rule over several files, and its place in
/// [`Evaluator::rules`](crate::Evaluator::rules).
#[derive(Clone, Copy)]
struct CollectRule<'e> {
    index: usize,
    rule: &'e CompiledRule,
    check: &'e CompiledCollect,
}

/// The facts of a run for the rules over several files: see the
/// [module docs](self) for how to fill it.
#[must_use = "the rules over several files report nothing until `evaluate` is called"]
pub struct RunFacts<'e> {
    rules: Arc<[CollectRule<'e>]>,
    /// The files of the run by [`file_key`].
    files: BTreeMap<String, RunFile>,
    /// The rules [`Self::only_touched_by`] left out.
    untouched: Vec<RunEvaluation>,
}

/// One file of the run.
struct RunFile {
    /// The name it is reported under.
    name: Utf8PathBuf,
    /// How many lines it has; `None` when its text is not known.
    lines: Option<u32>,
    /// What it gave, by rule and source.
    gathered: Vec<Vec<SourceFacts>>,
    /// [`RunFacts::add`] had it; until then `gathered` says that it is missing.
    added: bool,
}

impl RunFile {
    /// Take `name`, another one the run has for the file, if it is shorter.
    fn offer_name(&mut self, name: &Utf8Path) {
        let rank = |name: &Utf8Path| (name.as_str().len(), name.to_owned());
        if rank(name) < rank(&self.name) {
            self.name = name.to_owned();
        }
    }
}

/// What one source got from one file.
struct SourceFacts {
    /// The furthest it got on a document.
    reach: RuleReach,
    /// Why facts of the file are missing.
    failure: Option<Failure>,
    facts: Vec<Fact>,
}

#[derive(Clone, Copy)]
enum Failure {
    NotAdded,
    Unparsed,
    Unread,
    Raised,
}

/// A value a source took from a document, and where it stands.
struct Fact {
    line: u32,
    col: u32,
    /// How many bytes the line has; `None` when the text is not known.
    width: Option<u32>,
    value: Value,
}

impl<'e> RunFacts<'e> {
    /// No file yet, for those of `rules` that are over several files.
    pub(crate) fn new(rules: &'e [Arc<CompiledRule>]) -> Self {
        let rules = rules
            .iter()
            .enumerate()
            .filter_map(|(index, rule)| match &rule.check {
                CompiledCheck::Collect(check) => Some(CollectRule { index, rule, check }),
                _ => None,
            })
            .collect();
        Self {
            rules,
            files: BTreeMap::new(),
            untouched: Vec::new(),
        }
    }

    /// Run only the rules one of `files` — paths with their format names — may
    /// change the answer of: format and glob of a source let it through. Such
    /// a rule is given all the files of the run all the same. `files` need not
    /// be among them: a file that is gone is what a name may dangle from.
    ///
    /// Any other rule is [`RunOutcome::NotRun`], with what kept its sources off
    /// `files`. To be called before the first [`Self::file`].
    pub fn only_touched_by<'p>(
        mut self,
        files: impl IntoIterator<Item = (&'p Utf8Path, &'p str)>,
    ) -> Self {
        // For each rule and source, how far it gets on how many files.
        let mut reached: Vec<Vec<BTreeMap<RuleReach, usize>>> = self
            .rules
            .iter()
            .map(|rule| vec![BTreeMap::new(); rule.check.sources.len()])
            .collect();
        for (path, format_name) in files {
            let key = file_key(path);
            for (rule, reached) in self.rules.iter().zip(&mut reached) {
                for (source, reached) in rule.check.sources.iter().zip(reached) {
                    let reach = source.reach_before_documents(&key, format_name);
                    *reached.entry(reach).or_default() += 1;
                }
            }
        }
        let mut touched = Vec::new();
        for (rule, reached) in self.rules.iter().zip(&reached) {
            if reached
                .iter()
                .any(|source| source.contains_key(&RuleReach::NoDocument))
            {
                touched.push(*rule);
                continue;
            }
            let sources = rule.check.sources.iter().zip(reached);
            let missing = sources
                .map(|(source, reached)| no_file(&source.name, reached))
                .collect();
            self.untouched.push(rule.not_run(missing));
        }
        self.rules = touched.into();
        self
    }

    /// Whether there is no rule over several files, so that nothing needs to
    /// be gathered.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.rules.is_empty()
    }

    /// Open the file at `path`, read as `format_name`, to gather its facts.
    /// Hand it back with [`Self::add`], also when it has no document to add,
    /// and after [`FileFacts::mark_unparsed`] when it does not parse or
    /// [`FileFacts::mark_unread`] when it cannot be read. The run
    /// knows of the file from here on: one that never comes back keeps every
    /// rule with a source that matches it from running
    /// ([`MissingFacts::NotAdded`]).
    pub fn file(&mut self, path: &Utf8Path, format_name: &str) -> FileFacts<'e> {
        let key = file_key(path);
        let gather = |failure: Option<Failure>| -> Vec<Vec<SourceFacts>> {
            let of_source = |source: &CompiledSource| {
                let reach = source.reach_before_documents(&key, format_name);
                SourceFacts {
                    reach,
                    failure: failure.filter(|_| reach >= RuleReach::NoDocument),
                    facts: Vec::new(),
                }
            };
            let rules = self.rules.iter();
            rules
                .map(|rule| rule.check.sources.iter().map(of_source).collect())
                .collect()
        };
        let gathered = gather(None);
        if !self.rules.is_empty() {
            let missing = gather(Some(Failure::NotAdded));
            self.files
                .entry(key.clone())
                .and_modify(|known| known.offer_name(path))
                .or_insert_with(|| RunFile {
                    name: path.to_owned(),
                    lines: None,
                    gathered: missing,
                    added: false,
                });
        }
        FileFacts {
            rules: Arc::clone(&self.rules),
            key,
            line_widths: Vec::new(),
            gathered,
        }
    }

    /// Add `file` to the run. One that is there already, under this name or
    /// another, gives nothing more.
    pub fn add(&mut self, file: FileFacts<'e>) {
        // `file` opened it, so it is there; there is none without a rule.
        if let Some(known) = self.files.get_mut(&file.key)
            && !known.added
        {
            known.added = true;
            known.gathered = file.gathered;
            let lines = file.line_widths.len();
            known.lines = (lines > 0).then(|| to_u32(lines));
        }
    }

    /// Run the check of every rule over several files on what was gathered,
    /// in the order of [`Evaluator::rules`](crate::Evaluator::rules). Nothing
    /// is logged.
    #[must_use]
    pub fn evaluate(self) -> Vec<RunEvaluation> {
        let mut files: Vec<(String, RunFile)> = self.files.into_iter().collect();
        let mut evaluations = self.untouched;
        evaluations.extend(
            self.rules
                .iter()
                .enumerate()
                .map(|(slot, rule)| rule.evaluate(slot, &mut files)),
        );
        evaluations.sort_by_key(|evaluation| evaluation.rule);
        evaluations
    }
}

/// The facts of one file, taken document by document. [`RunFacts::file`]
/// makes it and [`RunFacts::add`] takes it.
#[must_use = "the file is part of the run once `RunFacts::add` has it"]
pub struct FileFacts<'e> {
    rules: Arc<[CollectRule<'e>]>,
    key: String,
    /// The bytes of each line, once the text is known.
    line_widths: Vec<u32>,
    gathered: Vec<Vec<SourceFacts>>,
}

impl FileFacts<'_> {
    /// Whether format and glob of a source let the file through, so that its
    /// documents are needed.
    #[must_use]
    pub fn is_wanted(&self) -> bool {
        let mut sources = self.gathered.iter().flatten();
        sources.any(|source| source.reach >= RuleReach::NoDocument)
    }

    /// Gather the facts of the next document of the file.
    ///
    /// The expressions that raised come back; their rules do not run, also
    /// when the caller goes on without them.
    #[must_use = "a rule that raised does not run, and the run must not pass"]
    pub fn add_document(&mut self, input: &RuleInput<'_>) -> Vec<RuleError> {
        let ir = input.ir();
        self.set_text(ir.bytes());
        let mut errors = Vec::new();
        for (rule, gathered) in self.rules.iter().zip(&mut self.gathered) {
            let id = &rule.rule.rule.id;
            let sources = rule.check.sources.iter().zip(gathered).enumerate();
            for (index, (source, gathered)) in sources {
                if gathered.reach < RuleReach::NoDocument {
                    continue;
                }
                let reach = match source.read(index + 1, input) {
                    Ok(Some(values)) => {
                        gathered.facts.extend(values.into_iter().map(|value| {
                            let (line, col) = source
                                .pointer
                                .as_ref()
                                .and_then(|engine| {
                                    pointer_position(engine, id, "collect.pointer", ir, &value)
                                })
                                .unwrap_or_else(|| ir.origin_line_col());
                            Fact {
                                line,
                                col,
                                width: width_of(&self.line_widths, line),
                                value,
                            }
                        }));
                        RuleReach::Checked
                    }
                    Ok(None) => RuleReach::FilteredOut,
                    Err((stage, err)) => {
                        gathered.failure = Some(Failure::Raised);
                        errors.push(RuleError {
                            rule_id: id.clone(),
                            stage,
                            error: format!("source '{}': {err}", source.name),
                        });
                        RuleReach::Raised
                    }
                };
                gathered.reach = gathered.reach.max(reach);
            }
        }
        errors
    }

    /// Say that the file does not parse: a rule with a source whose format and
    /// glob let the file through does not run.
    pub fn mark_unparsed(&mut self) {
        self.fail(Failure::Unparsed);
    }

    /// [`Self::mark_unparsed`] for a file that cannot be read at all.
    pub fn mark_unread(&mut self) {
        self.fail(Failure::Unread);
    }

    fn fail(&mut self, failure: Failure) {
        for gathered in self.gathered.iter_mut().flatten() {
            if gathered.reach >= RuleReach::NoDocument {
                gathered.failure = Some(failure);
            }
        }
    }

    /// Measure the lines of the file, whose text is `bytes`; the first text
    /// that is not empty counts. [`Self::add_document`] does it for a document
    /// that has its bytes.
    pub(crate) fn set_text(&mut self, bytes: &[u8]) {
        if self.rules.is_empty() || bytes.is_empty() || !self.line_widths.is_empty() {
            return;
        }
        let lines = bytes.split(|&b| b == b'\n');
        self.line_widths = lines.map(|line| to_u32(line.len())).collect();
    }
}

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The width of the line `line`, counted from 1, when the text is known.
fn width_of(line_widths: &[u32], line: u32) -> Option<u32> {
    let index = usize::try_from(line).ok()?.checked_sub(1)?;
    line_widths.get(index).copied()
}

/// What a file is known by: `path` without `.` parts and repeated separators,
/// with `/` between its parts on every platform. A `..` stays, as what it
/// leads to depends on the links on the way.
pub(crate) fn file_key(path: &Utf8Path) -> String {
    let mut key = String::with_capacity(path.as_str().len());
    let mut separate = false;
    for part in path.components() {
        match part {
            Utf8Component::CurDir => {}
            Utf8Component::RootDir => {
                key.push('/');
                separate = false;
            }
            Utf8Component::Prefix(prefix) => key.push_str(prefix.as_str()),
            Utf8Component::ParentDir | Utf8Component::Normal(_) => {
                if separate {
                    key.push('/');
                }
                key.push_str(part.as_str());
                separate = true;
            }
        }
    }
    key
}

// ---------------------------------------------------------------------------
// The check
// ---------------------------------------------------------------------------

/// What became of one rule over several files.
#[derive(Debug, Clone)]
pub struct RunEvaluation {
    /// The place of the rule in [`Evaluator::rules`](crate::Evaluator::rules).
    pub rule: usize,
    /// One per violation no `except` entry covers, in the order of the
    /// `check.jq` output. The file of each is one of the run.
    pub diagnostics: Vec<Diagnostic>,
    /// One per violation an `except` entry covers, in the same order.
    pub suppressed: Vec<SuppressedFinding>,
    /// What became of each `except` entry, in the order of
    /// [`Rule::except`](crate::Rule::except). `path_matched` is over the
    /// files that gave a document to a source: the others may well have what
    /// an entry is there for.
    pub exceptions: Vec<ExceptionUse>,
    /// `check.jq`, when it raised or gave a violation at no place of a file
    /// of the run, and each `except` entry that raised on a finding. What
    /// raised while the facts were gathered is not repeated:
    /// [`FileFacts::add_document`] gave it.
    pub rule_errors: Vec<RunError>,
    /// Whether the check ran.
    pub outcome: RunOutcome,
}

/// A [`RuleError`] of a rule over several files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunError {
    /// The file of the finding an `except` entry raised on; `None` for
    /// `check.jq`, which is about no one file.
    pub file: Option<Utf8PathBuf>,
    /// What raised.
    pub error: RuleError,
}

/// Whether the check of a rule over several files ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// It ran to the end, whatever it found.
    Checked {
        /// How many files gave a document to at least one source.
        files: usize,
    },
    /// `check.jq` failed, as [`RunEvaluation::rule_errors`] says. There are no
    /// findings.
    Raised,
    /// It did not run, for these reasons: at least one, in the order of the
    /// sources, then of the files. There are no findings.
    NotRun(Vec<MissingFacts>),
}

/// Why facts of a source are missing, so that its rule does not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissingFacts {
    /// The source got no document of any file.
    NoFile {
        /// The name of the source.
        source: String,
        /// The gate that closed last: the furthest the source got on a file,
        /// one of [`RuleReach::OtherFormat`] (also when the run has no file),
        /// [`RuleReach::GlobMissed`], [`RuleReach::NoDocument`] and
        /// [`RuleReach::FilteredOut`].
        reach: RuleReach,
        /// How many files it closed on.
        files: usize,
    },
    /// A file that the format and the glob of the source let through does not
    /// parse.
    Unparsed {
        /// The name of the source.
        source: String,
        /// The file, as the run named it.
        file: Utf8PathBuf,
    },
    /// A file that the format and the glob of the source let through cannot be
    /// read.
    Unread {
        /// The name of the source.
        source: String,
        /// The file, as the run named it.
        file: Utf8PathBuf,
    },
    /// A file that the format and the glob of the source let through was
    /// opened with [`RunFacts::file`] and never given to [`RunFacts::add`].
    NotAdded {
        /// The name of the source.
        source: String,
        /// The file, as the run named it.
        file: Utf8PathBuf,
    },
    /// The source raised on a document of a file.
    Raised {
        /// The name of the source.
        source: String,
        /// The file, as the run named it.
        file: Utf8PathBuf,
    },
}

/// The lines of a rule's facts and their known widths, by the place of the file in
/// the run and the line.
type FactLines = HashMap<(usize, u32), u32>;

/// [`MissingFacts::NoFile`] for the source `name`, which got as far as
/// `reached` says on how many files.
fn no_file(name: &str, reached: &BTreeMap<RuleReach, usize>) -> MissingFacts {
    let furthest = reached.last_key_value();
    let (&reach, &files) = furthest.unwrap_or((&RuleReach::OtherFormat, &0));
    MissingFacts::NoFile {
        source: name.to_owned(),
        reach,
        files,
    }
}

impl CollectRule<'_> {
    /// What to say of the rule when it did not run, as facts are `missing`.
    fn not_run(&self, missing: Vec<MissingFacts>) -> RunEvaluation {
        RunEvaluation {
            rule: self.index,
            diagnostics: Vec::new(),
            suppressed: Vec::new(),
            exceptions: self.unmatched_exceptions(),
            rule_errors: Vec::new(),
            outcome: RunOutcome::NotRun(missing),
        }
    }

    /// The `except` entries, of which no file is known yet.
    fn unmatched_exceptions(&self) -> Vec<ExceptionUse> {
        let mut uses = ExceptionRun::new(self.rule, None).into_uses();
        for one in &mut uses {
            one.path_matched = false;
        }
        uses
    }

    /// Check what `files`, sorted by their keys, gave the rule at `slot`
    /// among the rules over several files. The facts are moved out.
    fn evaluate(&self, slot: usize, files: &mut [(String, RunFile)]) -> RunEvaluation {
        let mut evaluation = RunEvaluation {
            rule: self.index,
            diagnostics: Vec::new(),
            suppressed: Vec::new(),
            exceptions: Vec::new(),
            rule_errors: Vec::new(),
            outcome: RunOutcome::Raised,
        };
        // An entry sees the file of a finding, so there is a run of the
        // entries per file.
        let mut exceptions: BTreeMap<usize, ExceptionRun<'_>> = BTreeMap::new();
        let mut checked = HashSet::new();
        for (at, (key, file)) in files.iter().enumerate() {
            let mut sources = file.gathered[slot].iter();
            if sources.any(|source| source.reach == RuleReach::Checked) {
                checked.insert(at);
                if !self.rule.exceptions.is_empty() {
                    let run = ExceptionRun::new(self.rule, Some(Utf8Path::new(key)));
                    exceptions.insert(at, run);
                }
            }
        }

        let missing = self.missing_facts(slot, files);
        if !missing.is_empty() {
            evaluation.outcome = RunOutcome::NotRun(missing);
        } else {
            let (input, lines) = self.input(slot, files);
            match self.violations(&input, files, &lines) {
                Ok(violations) => {
                    evaluation.outcome = RunOutcome::Checked {
                        files: checked.len(),
                    };
                    for (at, line, col, violation) in &violations {
                        let (key, file) = &files[*at];
                        let run = exceptions.entry(*at).or_insert_with(|| {
                            ExceptionRun::new(self.rule, Some(Utf8Path::new(key)))
                        });
                        let diagnostic = self.diagnostic(file, *line, *col, violation);
                        self.record(&mut evaluation, diagnostic, violation, run);
                    }
                }
                Err(error) => evaluation.rule_errors.push(RunError {
                    file: None,
                    error: RuleError {
                        rule_id: self.rule.rule.id.clone(),
                        stage: RuleErrorStage::CollectedCheck,
                        error,
                    },
                }),
            }
        }

        evaluation.exceptions = self.unmatched_exceptions();
        for (at, run) in exceptions {
            for (all, one) in evaluation.exceptions.iter_mut().zip(run.into_uses()) {
                all.path_matched |= one.path_matched && checked.contains(&at);
                all.covered |= one.covered;
                all.raised |= one.raised;
            }
        }
        evaluation
    }

    /// Why the rule cannot run on what `files` gave it; empty when it can.
    fn missing_facts(&self, slot: usize, files: &[(String, RunFile)]) -> Vec<MissingFacts> {
        let mut missing = Vec::new();
        for (index, source) in self.check.sources.iter().enumerate() {
            let source = &source.name;
            let before = missing.len();
            let mut reached: BTreeMap<RuleReach, usize> = BTreeMap::new();
            for (_, file) in files {
                let gathered = &file.gathered[slot][index];
                *reached.entry(gathered.reach).or_default() += 1;
                let (source, file) = (source.clone(), file.name.clone());
                missing.extend(gathered.failure.map(|failure| match failure {
                    Failure::NotAdded => MissingFacts::NotAdded { source, file },
                    Failure::Unparsed => MissingFacts::Unparsed { source, file },
                    Failure::Unread => MissingFacts::Unread { source, file },
                    Failure::Raised => MissingFacts::Raised { source, file },
                }));
            }
            // A source that has a failure may get a document once it is gone.
            if missing.len() == before && !reached.contains_key(&RuleReach::Checked) {
                missing.push(no_file(source, &reached));
            }
        }
        missing
    }

    /// The input of `check.jq`: for each source the array of its facts.
    fn input(&self, slot: usize, files: &mut [(String, RunFile)]) -> (Value, FactLines) {
        let mut lines = FactLines::new();
        let mut input = Map::new();
        for (index, source) in self.check.sources.iter().enumerate() {
            let mut items = Vec::new();
            for (at, (key, file)) in files.iter_mut().enumerate() {
                for fact in std::mem::take(&mut file.gathered[slot][index].facts) {
                    if let Some(width) = fact.width {
                        lines.insert((at, fact.line), width);
                    }
                    items.push(Value::Map(Map::from([
                        ("file".to_owned(), Value::String(key.clone())),
                        ("dir".to_owned(), Value::String(dir_of(key).to_owned())),
                        ("line".to_owned(), Value::Int(fact.line.into())),
                        ("col".to_owned(), Value::Int(fact.col.into())),
                        ("value".to_owned(), fact.value),
                    ])));
                }
            }
            input.insert(source.name.clone(), Value::Array(items));
        }
        (Value::Map(input), lines)
    }

    /// Run `check.jq` over `input`: every violation with the place of its file
    /// in `files`, its line and its column.
    ///
    /// # Errors
    ///
    /// The text of the rule error when the expression raises, or for the first
    /// violation that is at no place of a file of the run. No violation is
    /// left then: which of them the author meant is not known.
    fn violations(
        &self,
        input: &Value,
        files: &[(String, RunFile)],
        lines: &FactLines,
    ) -> std::result::Result<Vec<(usize, u32, u32, Value)>, String> {
        let out = self
            .check
            .engine
            .run_value(input)
            .map_err(|err| err.to_string())?;
        out.into_iter()
            .map(|violation| {
                let (at, line, col) = place_of(&violation, files, lines)?;
                Ok((at, line, col, violation))
            })
            .collect()
    }

    fn diagnostic(&self, file: &RunFile, line: u32, col: u32, violation: &Value) -> Diagnostic {
        let rule = &self.rule.rule;
        Diagnostic {
            rule_id: rule.id.clone(),
            severity: rule.severity,
            message: template::render(&self.check.message, violation),
            file: Some(file.name.clone()),
            line,
            col,
            references: rule.references.clone(),
        }
    }

    /// Add a finding to `evaluation`, among those the `exceptions` cover or
    /// not.
    fn record(
        &self,
        evaluation: &mut RunEvaluation,
        diagnostic: Diagnostic,
        violation: &Value,
        exceptions: &mut ExceptionRun<'_>,
    ) {
        let errors = &mut evaluation.rule_errors;
        let reason = exceptions.reason_for(Some(violation), |error| {
            errors.push(RunError {
                file: diagnostic.file.clone(),
                error,
            });
        });
        match reason {
            Some(reason) => evaluation.suppressed.push(SuppressedFinding {
                diagnostic,
                reason: reason.to_owned(),
            }),
            None => evaluation.diagnostics.push(diagnostic),
        }
    }
}

/// The directory of the file `key`, `.` for a bare name.
fn dir_of(key: &str) -> &str {
    match Utf8Path::new(key).parent() {
        Some(dir) if !dir.as_str().is_empty() => dir.as_str(),
        _ => ".",
    }
}

/// Where `violation` stands: the place of its file in `files`, its line and
/// its column.
///
/// Only the width of a line that holds a fact is known, as `lines` has no
/// other: elsewhere the violation stands at column 1, whatever its `col`. A
/// file whose text is not known takes any line.
///
/// # Errors
///
/// The text of the rule error for a violation that is no object, names no file
/// of the run, or a place that is known not to be in it.
fn place_of(
    violation: &Value,
    files: &[(String, RunFile)],
    lines: &FactLines,
) -> std::result::Result<(usize, u32, u32), String> {
    let Value::Map(fields) = violation else {
        return Err(format!(
            "a violation is {}, not an object with the `file` it is in",
            violation.type_name()
        ));
    };
    let name = match fields.get("file") {
        Some(Value::String(name)) => name,
        _ => return Err("a violation has no `file`: pass on that of an item".to_owned()),
    };
    let key = file_key(Utf8Path::new(name));
    let Ok(at) = files.binary_search_by(|(file, _)| file.as_str().cmp(&key)) else {
        return Err(format!(
            "a violation names '{name}', which is no file of this run"
        ));
    };
    let number = |field: &str| match fields.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Int(n)) if *n >= 1 => Ok(Some(u32::try_from(*n).unwrap_or(u32::MAX))),
        Some(_) => Err(format!(
            "the `{field}` of a violation in '{name}' is no number from 1"
        )),
    };
    let Some(line) = number("line")? else {
        return Ok((at, 1, 1));
    };
    let col = number("col")?.unwrap_or(1);
    let width = lines.get(&(at, line)).copied();
    let past_file = files[at].1.lines.is_some_and(|lines| line > lines);
    if past_file || width.is_some_and(|width| col > width.saturating_add(1)) {
        return Err(format!(
            "a violation stands at {line}:{col} of '{name}', which has no such place"
        ));
    }
    Ok((at, line, if width.is_some() { col } else { 1 }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluator::Evaluator;
    use crate::ruleset::{RuleSet, RuleSource};
    use pretty_assertions::assert_eq;

    /// A rule with `sources`, the inside of a flow mapping, and further keys
    /// `rest`.
    fn evaluator(sources: &str, jq: &str, rest: &str) -> Evaluator {
        let yaml = format!(
            "id: t.r\ndescription: d\nseverity: error\ncheck:\n  collect: {{{sources}}}\n  \
             jq: |\n    {jq}\n  message: '{{{{ .value }}}}'\n{rest}"
        );
        let set = RuleSet::from_str(&yaml, RuleSource::Inline).expect("parse");
        Evaluator::new(vec![set]).expect("compile")
    }

    /// Give `files`, YAML texts by name, to `facts`. Returns what raised.
    fn add(facts: &mut RunFacts<'_>, files: &[(&str, &str)]) -> Vec<RuleError> {
        let mut errors = Vec::new();
        for (path, text) in files {
            let mut file = facts.file(Utf8Path::new(path), "yaml");
            match dq_core::parse_yaml_stream_with_spans(text.as_bytes()) {
                Ok(doc) => match doc.stream_documents() {
                    Some(parts) => {
                        for part in parts {
                            errors.extend(file.add_document(&RuleInput::new(part.as_ir())));
                        }
                    }
                    None => errors.extend(file.add_document(&RuleInput::new(doc.as_ir()))),
                },
                Err(_) => file.mark_unparsed(),
            }
            facts.add(file);
        }
        errors
    }

    /// The evaluation of the one rule of `evaluator` on `files`.
    fn run(evaluator: &Evaluator, files: &[(&str, &str)]) -> (RunEvaluation, Vec<RuleError>) {
        let mut facts = evaluator.run_facts();
        let errors = add(&mut facts, files);
        let mut evaluations = facts.evaluate();
        assert_eq!(evaluations.len(), 1);
        (evaluations.remove(0), errors)
    }

    /// `file:line:col message` of each diagnostic.
    fn found(evaluation: &RunEvaluation) -> Vec<String> {
        let place = |d: &Diagnostic| {
            let file = d.file.as_deref().unwrap_or(Utf8Path::new("-"));
            format!("{file}:{}:{} {}", d.line, d.col, d.message)
        };
        evaluation.diagnostics.iter().map(place).collect()
    }

    const NAMES: &str = "all: {match: {format: yaml}, \
                         jq: '.names | to_entries[] | {i: .key, name: .value}', \
                         pointer: '\"/names/\\(.i)\"'}";
    const EACH: &str = "all: {match: {format: yaml}, jq: .n, pointer: '\"/n\"'}";

    /// Which files of `a/x.yaml` and `b/x.yaml`, given to a rule with a source
    /// for each, are wanted once only `touched` change; and what became of it.
    fn touched_by(touched: &[(&str, &str)]) -> (Vec<bool>, RunOutcome) {
        let sources = "a: {match: {format: yaml, glob: 'a/*'}, jq: .n}, \
                       b: {match: {format: yaml, glob: 'b/*'}, jq: .n}";
        let evaluator = evaluator(sources, ".a[]", "");
        let touched = touched
            .iter()
            .map(|(path, format)| (Utf8Path::new(path), *format));
        let mut facts = evaluator.run_facts().only_touched_by(touched);
        let files = [("a/x.yaml", "n: 1\n"), ("b/x.yaml", "n: 1\n")];
        let wanted = files.map(|(path, _)| facts.file(path.into(), "yaml").is_wanted());
        add(&mut facts, &files);
        let mut evaluations = facts.evaluate();
        assert_eq!(evaluations.len(), 1);
        (wanted.to_vec(), evaluations.remove(0).outcome)
    }

    #[test]
    fn a_rule_a_changed_file_is_of_a_source_of_gathers_from_all_files() {
        // The file that changed is gone.
        let (wanted, outcome) = touched_by(&[("c.yaml", "yaml"), ("b/gone.yaml", "yaml")]);
        assert_eq!(wanted, [true, true]);
        assert_eq!(outcome, RunOutcome::Checked { files: 2 });
    }

    #[test]
    fn a_rule_no_changed_file_is_of_a_source_of_does_not_run_and_wants_no_file() {
        let not_run = |a: (RuleReach, usize), b: (RuleReach, usize)| {
            let missing = [("a", a), ("b", b)].map(|(source, (reach, files))| {
                let source = source.to_owned();
                MissingFacts::NoFile {
                    source,
                    reach,
                    files,
                }
            });
            RunOutcome::NotRun(missing.to_vec())
        };
        let other = (RuleReach::OtherFormat, 0);
        assert_eq!(touched_by(&[]), (vec![false, false], not_run(other, other)));

        let missed = (RuleReach::GlobMissed, 1);
        assert_eq!(
            touched_by(&[("c.yaml", "yaml"), ("a/x.json", "json")]),
            (vec![false, false], not_run(missed, missed))
        );
    }

    #[test]
    fn findings_depend_on_neither_the_order_of_files_nor_their_names() {
        // Every later file that has a name an earlier one took.
        let evaluator = evaluator(
            NAMES,
            "[.all[]] | group_by(.value.name)[] | .[1:][]",
            "references: [r]\n",
        );
        let files = [
            ("a.yaml", "names: [x, y]\n"),
            ("x//b.yaml", "names:\n  - y\n  - z\n"),
            ("./c.yaml", "names:\n  - z\n  - x\n"),
        ];
        let expected = ["./c.yaml:3:5", "x//b.yaml:2:5", "x//b.yaml:3:5"];
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let mut named: Vec<_> = order.iter().map(|&i| files[i]).collect();
            for _ in 0..2 {
                let (evaluation, _) = run(&evaluator, &named);
                let found = found(&evaluation);
                let mut places: Vec<_> = found.iter().filter_map(|f| f.split(' ').next()).collect();
                places.sort_unstable();
                assert_eq!(places, expected, "{named:?}");
                assert_eq!(evaluation.outcome, RunOutcome::Checked { files: 3 });
                // Once more with other names of the same files, first and last.
                named.insert(0, ("././a.yaml", files[0].1));
                named.push((".//x/./b.yaml", files[1].1));
            }
        }
    }

    #[test]
    fn a_file_is_reported_under_its_shortest_name_whichever_came_first() {
        let evaluator = evaluator(EACH, ".all[]", "");
        for names in [["./a.yaml", "a.yaml"], ["a.yaml", "./a.yaml"]] {
            let (evaluation, _) = run(&evaluator, &names.map(|name| (name, "n: 1\n")));
            assert_eq!(found(&evaluation), ["a.yaml:1:4 1"]);
        }
    }

    #[test]
    fn an_item_says_where_its_fact_stands() {
        let evaluator = evaluator(
            "all: {match: {format: yaml, glob: './x/*', filter: .n}, jq: .n}",
            ".all[] | .value = \"\\(.file) \\(.dir) \\(.line):\\(.col) \\(.value)\"",
            "",
        );
        let files = [
            ("./x/a.yaml", "n: 1\n---\nm: 1\n---\nn: 2\n"),
            ("b.yaml", "n: 3\n"),
        ];
        let (evaluation, _) = run(&evaluator, &files);
        assert_eq!(
            found(&evaluation),
            [
                "./x/a.yaml:1:1 x/a.yaml x 1:1 1",
                "./x/a.yaml:5:1 x/a.yaml x 5:1 2",
            ]
        );
        assert_eq!(evaluation.outcome, RunOutcome::Checked { files: 1 });
    }

    #[test]
    fn a_number_reaches_the_check_as_a_number() {
        let evaluator = evaluator(
            EACH,
            ".all[] | .value |= \"\\(type) \\(isnan) \\(isinfinite) \\(tojson)\"",
            "",
        );
        let files = [
            ("a.yaml", "n: .nan\n"),
            ("b.yaml", "n: -.inf\n"),
            ("c.yaml", "n: 18446744073709551616\n"),
        ];
        let found = found(&run(&evaluator, &files).0);
        for (found, start) in found.iter().zip([
            "a.yaml:1:4 number true",
            "b.yaml:1:4 number false true",
            "c.yaml:1:4 number false false 18446744073709551616",
        ]) {
            assert!(found.starts_with(start), "{found}");
        }
        assert_eq!(found.len(), 3);
    }

    #[test]
    fn a_source_without_a_file_names_the_gate_that_closed_last() {
        let files = [("a.yaml", "n: 1\n"), ("b.yaml", "n: 1\n")];
        for (match_, reach, count) in [
            ("format: json", RuleReach::OtherFormat, 2),
            ("format: yaml, glob: 'x/*'", RuleReach::GlobMissed, 2),
            (
                "format: yaml, glob: a*, filter: .x",
                RuleReach::FilteredOut,
                1,
            ),
        ] {
            let sources = format!("{EACH}, none: {{match: {{{match_}}}, jq: .}}");
            let (evaluation, _) = run(&evaluator(&sources, ".all[]", ""), &files);
            assert_eq!(found(&evaluation), Vec::<String>::new());
            let missing = MissingFacts::NoFile {
                source: "none".to_owned(),
                reach,
                files: count,
            };
            assert_eq!(evaluation.outcome, RunOutcome::NotRun(vec![missing]));
        }
        let (evaluation, _) = run(&evaluator(EACH, ".all[]", ""), &[]);
        let missing = MissingFacts::NoFile {
            source: "all".to_owned(),
            reach: RuleReach::OtherFormat,
            files: 0,
        };
        assert_eq!(evaluation.outcome, RunOutcome::NotRun(vec![missing]));
    }

    #[test]
    fn a_file_that_does_not_parse_or_raises_keeps_the_rule_from_running() {
        let sources = "all: {match: {format: yaml, glob: 'x/*', filter: .n.a}, jq: .n.a.b}";
        let evaluator = evaluator(sources, ".all[]", "");
        let good = ("x/good.yaml", "n: {a: {b: 1}}\n");
        let missing = |file: &str| (("all".to_owned()), Utf8PathBuf::from(file));

        let (evaluation, errors) = run(&evaluator, &[good, ("./x/bad.yaml", "n: [\n")]);
        let (source, file) = missing("./x/bad.yaml");
        let reason = MissingFacts::Unparsed { source, file };
        assert_eq!(evaluation.outcome, RunOutcome::NotRun(vec![reason]));
        assert_eq!((found(&evaluation).len(), errors.len()), (0, 0));

        for (text, stage) in [
            ("n: 1\n", RuleErrorStage::CollectFilter { number: 1 }),
            // The second document of a file whose first is fine.
            (
                "n: {a: {b: 1}}\n---\nn: {a: 1}\n",
                RuleErrorStage::CollectJq { number: 1 },
            ),
        ] {
            let (evaluation, errors) = run(&evaluator, &[("x/bad.yaml", text), good]);
            let (source, file) = missing("x/bad.yaml");
            let reason = MissingFacts::Raised { source, file };
            assert_eq!(evaluation.outcome, RunOutcome::NotRun(vec![reason]));
            assert_eq!(found(&evaluation), Vec::<String>::new());
            let stages: Vec<_> = errors.iter().map(|e| e.stage).collect();
            assert_eq!(stages, [stage]);
            assert!(errors[0].error.contains("source 'all'"), "{errors:?}");
        }

        // Neither says anything of a file the glob leaves out.
        let others = [good, ("bad.yaml", "n: [\n"), ("raises.yaml", "n: 1\n")];
        let (evaluation, errors) = run(&evaluator, &others);
        assert_eq!((found(&evaluation).len(), errors.len()), (1, 0));
    }

    #[test]
    fn a_file_that_cannot_be_read_keeps_the_rule_from_running_and_says_so() {
        let sources = "all: {match: {format: yaml, glob: 'x/*'}, jq: .n}";
        let evaluator = evaluator(sources, ".all[]", "");
        let mut facts = evaluator.run_facts();
        for path in ["x/locked.yaml", "locked.yaml"] {
            let mut file = facts.file(Utf8Path::new(path), "yaml");
            file.mark_unread();
            facts.add(file);
        }
        let outcome = facts.evaluate().remove(0).outcome;
        let reason = MissingFacts::Unread {
            source: "all".to_owned(),
            file: Utf8PathBuf::from("x/locked.yaml"),
        };
        assert_eq!(outcome, RunOutcome::NotRun(vec![reason]));
    }

    #[test]
    fn a_violation_stands_at_a_place_of_a_file_of_the_run() {
        // The fact is on line 2, which has 6 bytes.
        let files = [("a.yaml", "# c\nn: abc\n# d"), ("b.yaml", "n: 1\n")];
        let at = |violation: &str| run(&evaluator(EACH, violation, ""), &files).0;
        for (violation, place) in [
            ("{file: \"a.yaml\"}", "a.yaml:1:1"),
            ("{file: \"./a.yaml\", line: null, col: 9}", "a.yaml:1:1"),
            ("{file: \"a.yaml\", line: 3}", "a.yaml:3:1"),
            ("{file: \"a.yaml\", line: 2, col: 7}", "a.yaml:2:7"),
            // No fact on the line, so its width is not known.
            ("{file: \"a.yaml\", line: 3, col: 2}", "a.yaml:3:1"),
            (".all[0] | .line += 1 | del(.value)", "a.yaml:3:1"),
        ] {
            let expected = format!("{place} <missing>");
            assert_eq!(found(&at(violation)), [expected], "{violation}");
        }
        for (violation, needle) in [
            ("1", "a violation is"),
            ("{line: 1}", "no `file`"),
            ("{file: null}", "no `file`"),
            (
                "{file: \"c.yaml\"}",
                "'c.yaml', which is no file of this run",
            ),
            ("{file: \"a.yaml\", line: 0}", "`line`"),
            ("{file: \"a.yaml\", line: 1, col: \"1\"}", "`col`"),
            ("{file: \"a.yaml\", line: 4}", "4:1 of 'a.yaml'"),
            ("{file: \"a.yaml\", line: 2, col: 8}", "2:8 of 'a.yaml'"),
            // The good violation before it is not reported either.
            (".all[0], {}", "no `file`"),
            ("error(\"boom\")", "boom"),
        ] {
            let evaluation = at(violation);
            assert_eq!(found(&evaluation), Vec::<String>::new(), "{violation}");
            assert_eq!(evaluation.outcome, RunOutcome::Raised, "{violation}");
            let errors = &evaluation.rule_errors;
            assert_eq!(errors.len(), 1, "{violation}");
            assert_eq!(errors[0].file, None);
            assert_eq!(errors[0].error.stage, RuleErrorStage::CollectedCheck);
            let error = &errors[0].error.error;
            assert!(error.contains(needle), "{violation} {error}");
        }
    }

    #[test]
    fn an_exception_sees_the_file_and_the_value_of_a_finding() {
        let rest = "except:\n\
                    - {path: a.yaml, reason: path}\n\
                    - {path: x/*, reason: unused}\n\
                    - {where: '.value.k == 1', reason: value}\n";
        let evaluator = evaluator(EACH, ".all[]", rest);
        let files = [
            ("./a.yaml", "n: 1"),
            ("b.yaml", "n: 2"),
            ("c.yaml", "n: {k: 1}"),
        ];
        let (evaluation, _) = run(&evaluator, &files);
        assert_eq!(found(&evaluation), ["b.yaml:1:4 2"]);
        let reasons: Vec<_> = evaluation.suppressed.iter().map(|s| &s.reason).collect();
        assert_eq!(reasons, ["path", "value"]);
        // The `where` was not asked about `./a.yaml`, which the first covers.
        let raised = |file: &str| (Some(file.into()), RuleErrorStage::ExceptWhere { number: 3 });
        let errors = evaluation.rule_errors.into_iter();
        let errors: Vec<_> = errors.map(|e| (e.file, e.error.stage)).collect();
        assert_eq!(errors, [raised("./a.yaml"), raised("b.yaml")]);
        let used = |path_matched, covered, raised| ExceptionUse {
            path_matched,
            covered,
            raised,
        };
        assert_eq!(
            evaluation.exceptions,
            [
                used(true, true, false),
                used(false, false, false),
                used(true, true, true)
            ]
        );
        assert_eq!(evaluation.outcome, RunOutcome::Checked { files: 3 });
    }

    #[test]
    fn an_exception_for_a_file_that_gave_no_document_has_not_seen_it() {
        let sources = "all: {match: {format: yaml, glob: 'x/*'}, jq: .n}";
        let rest = "except: [{path: b.yaml, where: .no, reason: r}]\n";
        let evaluator = evaluator(sources, "{file: \"b.yaml\"}", rest);
        let (evaluation, _) = run(&evaluator, &[("x/a.yaml", "n: 1"), ("b.yaml", "n: 1")]);
        assert_eq!(evaluation.diagnostics.len(), 1);
        assert_eq!(evaluation.exceptions, [ExceptionUse::default()]);
    }

    #[test]
    fn a_file_opened_and_not_added_keeps_the_rule_from_running() {
        let sources = "all: {match: {format: yaml, glob: 'x/*'}, jq: .n}";
        let evaluator = evaluator(sources, ".all[]", "");
        let good = ("x/good.yaml", "n: 1\n");
        let open = |facts: &mut RunFacts<'_>, path: &str| {
            drop(facts.file(Utf8Path::new(path), "yaml"));
        };
        for first in [true, false] {
            let mut facts = evaluator.run_facts();
            if first {
                open(&mut facts, "./x/lost.yaml");
            }
            add(&mut facts, &[good]);
            open(&mut facts, "x/lost.yaml");
            let evaluation = facts.evaluate().remove(0);
            let missing = MissingFacts::NotAdded {
                source: "all".to_owned(),
                file: "x/lost.yaml".into(),
            };
            assert_eq!(evaluation.outcome, RunOutcome::NotRun(vec![missing]));
            assert_eq!(found(&evaluation), Vec::<String>::new());
        }

        // One no source matches, one that is there under another name, and one
        // that comes back later.
        let mut facts = evaluator.run_facts();
        open(&mut facts, "lost.yaml");
        open(&mut facts, "./x/good.yaml");
        add(&mut facts, &[good]);
        open(&mut facts, "x//good.yaml");
        let evaluation = facts.evaluate().remove(0);
        assert_eq!(evaluation.outcome, RunOutcome::Checked { files: 1 });
        assert_eq!(found(&evaluation), ["x/good.yaml:1:1 1"]);
    }

    #[test]
    fn a_line_of_a_file_without_text_cannot_be_refused() {
        let sources = "all: {match: {format: ignore-list}, jq: '.[]'}";
        let evaluator = evaluator(sources, ".all[0] | .line = 7 | .col = 3", "");
        let format = dq_core::by_name("ignore-list").expect("format");
        let doc = format.parse(b"a\nb\n").expect("ignore list");
        assert!(doc.as_ir().bytes().is_empty(), "the reader keeps the text");
        let mut facts = evaluator.run_facts();
        let mut file = facts.file(Utf8Path::new(".gitignore"), "ignore-list");
        assert_eq!(file.add_document(&RuleInput::new(doc.as_ir())), []);
        facts.add(file);
        assert_eq!(found(&facts.evaluate()[0]), [".gitignore:7:1 a"]);
    }

    #[test]
    fn the_calls_for_one_document_leave_the_rule_out() {
        let evaluator = evaluator(EACH, ".all[]", "except: [{path: a.yaml, reason: r}]\n");
        let doc = dq_core::parse_yaml_with_spans(b"n: 1\n").expect("yaml");
        let path = Utf8Path::new("a.yaml");
        let evaluation = evaluator.evaluate(path, &doc.as_ir(), "yaml");
        assert_eq!(evaluation.diagnostics.len(), 0);
        assert_eq!(evaluation.reached, [RuleReach::OverFiles]);
        assert_eq!(evaluation.exceptions.len(), 1);
        let before = evaluator.reach_before_documents(path, "yaml");
        assert_eq!(before, [RuleReach::OverFiles]);
    }

    #[test]
    fn an_evaluation_names_its_rule_among_all() {
        let ordinary = "id: t.o\ndescription: d\nseverity: warn\nmatch: {format: yaml}\n\
                        check: {jq: empty, message: m}\n";
        let set = RuleSet::from_str(ordinary, RuleSource::Inline).expect("parse");
        let alone = Evaluator::new(vec![set.clone()]).expect("compile");
        let mut idle = alone.run_facts();
        assert!(idle.is_idle());
        assert_eq!(add(&mut idle, &[("a.yaml", "n: 1\n")]), []);
        assert_eq!(idle.evaluate().len(), 0);

        let over = "id: t.r\ndescription: d\nseverity: error\ncheck: {collect: {all: {match: \
                    {format: yaml}, jq: .n}}, jq: '.all[]', message: m}\n";
        let over = RuleSet::from_str(over, RuleSource::Inline).expect("parse");
        let evaluator = Evaluator::new(vec![set, over]).expect("compile");
        let (evaluation, _) = run(&evaluator, &[("a.yaml", "n: 1\n")]);
        assert_eq!((evaluation.rule, evaluation.diagnostics.len()), (1, 1));
    }

    #[test]
    fn facts_can_be_gathered_on_another_thread() {
        fn sent<T: Send>(value: T) -> T {
            value
        }
        let evaluator = evaluator(EACH, ".all[]", "");
        let mut facts = sent(evaluator.run_facts());
        let file = sent(facts.file(Utf8Path::new("a.yaml"), "yaml"));
        facts.add(file);
    }

    #[test]
    fn a_key_has_no_current_directory_and_single_separators() {
        for (path, key, dir) in [
            ("a.yaml", "a.yaml", "."),
            ("./a.yaml", "a.yaml", "."),
            ("x//./a.yaml", "x/a.yaml", "x"),
            ("../x/a.yaml", "../x/a.yaml", "../x"),
            ("/a.yaml", "/a.yaml", "/"),
            ("/x/y/a.yaml", "/x/y/a.yaml", "/x/y"),
            ("-", "-", "."),
        ] {
            assert_eq!(file_key(Utf8Path::new(path)), key);
            assert_eq!(dir_of(key), dir, "{path}");
        }
    }

    #[test]
    fn a_bad_expression_is_named_by_its_source() {
        for (source, needle) in [
            ("jq: '.a |'", "`jq` of source 's'"),
            ("jq: ., pointer: '.a |'", "`pointer` of source 's'"),
        ] {
            let yaml = format!(
                "{{id: t.r, description: d, severity: error, check: {{collect: {{s: {{match: \
                 {{format: yaml}}, {source}}}}}, jq: ., message: m}}}}"
            );
            let set = RuleSet::from_str(&yaml, RuleSource::Inline).expect("parse");
            let err = Evaluator::new(vec![set]).expect_err("must not compile");
            assert_eq!(err.kind_name(), "rule_compile");
            assert!(err.to_string().contains(needle), "{err}");
        }
    }
}
