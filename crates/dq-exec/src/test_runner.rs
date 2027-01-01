//! `*.test.yml` fixture runner — `dq test`.
//!
//! [`RuleTester::run_dir`] walks a directory looking for `*.test.yml` /
//! `*.test.yaml` files, parses them as [`RuleTestFile`], and executes
//! each test case against the matching rule (a sibling `*.yml` file
//! with the same stem minus the `.test` suffix).
//! [`RuleTester::run_std`] does the same over the fixtures embedded in
//! `dq-lint` for one `@std/<namespace>` (`dq test @std/k8s`).
//!
//! A rule with no finding that a case expects is an error: nobody has seen it
//! fire, and one that never does looks the same as one that finds nothing. In a
//! directory, other YAML ([`YamlHolds`]) is passed over, but not below a
//! `.dq/rules`, where `dq lint` loads every YAML file.
//!
//! The comparison policy is described in design D10: every expected
//! violation must match at least one actual diagnostic, and every actual
//! diagnostic must be matched by some expected entry. Order does not
//! matter; flexibility comes from `message_contains` /
//! `message_equals` / `line` / `col` / `path` filters in the expected entries.
//!
//! ## How an input is read
//!
//! The runner reads a fixture's `input:` with dq's own reader for the format,
//! as `dq check` reads a file, in every format dq has, and finds the same
//! positions. A rule on text gets the `input:` as it is.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use dq_core::Format;
use serde::Deserialize;
use serde::de::{EnumAccess, IgnoredAny, MapAccess, SeqAccess, VariantAccess, Visitor};

use crate::diagnostic::Diagnostic;
use crate::error::Result;
use crate::evaluator::{Evaluation, Evaluator, RuleError};
use crate::file_globs::{compile_glob, without_current_dir};
use crate::over_files::{MissingFacts, RunOutcome, file_key};
use crate::rule::{Check, Rule, RuleMatch, format_names, present};
use crate::rule_dir::{self, WalkedFile};
use crate::ruleset::{RuleSet, RuleSource};

/// Top-level fixture file shape.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleTestFile {
    /// Test cases declared in this fixture file.
    pub tests: Vec<RuleTestCase>,
}

/// One test case within a [`RuleTestFile`].
///
/// A case has an `input`, or `files` in place of `input`, `path` and `format`.
///
/// A case that cannot test the rule is a [`TestOutcome::Error`]: it has a
/// `path` and a format no rule takes; it has neither `path` nor `files`, and a
/// rule that takes its format has a `match.glob` other than `**` or is over
/// several files; or
/// a source of a rule over several files got none of its files.
#[derive(Debug, Deserialize)]
#[serde(try_from = "RawTestCase")]
pub struct RuleTestCase {
    /// Human-readable test name — surfaces in the runner's pass/fail
    /// output.
    pub name: String,
    /// The path the case is evaluated under: `match.glob` is matched
    /// against it and diagnostics carry it. Nothing is read there. It is
    /// relative and has no `..`. `None` is the path of the fixture file,
    /// which the `path` of an `except` entry does not match.
    pub path: Option<Utf8PathBuf>,
    /// Raw input text, parsed according to `format` but for a rule on text.
    /// Empty for a case with `files`.
    pub input: String,
    /// The files of a case that has several, in place of `path`, `input` and
    /// `format`. A rule over several files reads them all; any other checks
    /// each of them on its own.
    pub files: Option<Vec<RuleTestInput>>,
    /// Optional explicit format override. When `None`, the runner uses
    /// the format the name of `path` implies ([`dq_core::detect`]), else the
    /// first format declared in the rule's `match.format` list. A rule on text
    /// needs none.
    pub format: Option<String>,
    /// What the runner expects to see — see [`ExpectedOutcome`].
    pub expected: ExpectedOutcome,
}

/// Wire-shape for [`RuleTestCase`], where an `input` that is not there and an
/// empty one differ.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTestCase {
    name: String,
    #[serde(default, deserialize_with = "path_or_empty")]
    path: Option<Utf8PathBuf>,
    #[serde(default, deserialize_with = "present")]
    input: Option<String>,
    #[serde(default, deserialize_with = "present")]
    files: Option<Vec<RuleTestInput>>,
    #[serde(default)]
    format: Option<String>,
    expected: ExpectedOutcome,
}

impl TryFrom<RawTestCase> for RuleTestCase {
    /// What the author of the fixture reads.
    type Error = String;

    fn try_from(raw: RawTestCase) -> std::result::Result<Self, String> {
        let name = &raw.name;
        if raw.files.is_some() {
            for (key, there) in [
                ("input", raw.input.is_some()),
                ("path", raw.path.is_some()),
                ("format", raw.format.is_some()),
            ] {
                if there {
                    return Err(format!(
                        "case '{name}' has `files` and `{key}`: a file of `files` has its own"
                    ));
                }
            }
        } else if raw.input.is_none() {
            return Err(format!("case '{name}' has neither `input` nor `files`"));
        }
        Ok(Self {
            name: raw.name,
            path: raw.path,
            input: raw.input.unwrap_or_default(),
            files: raw.files,
            format: raw.format,
            expected: raw.expected,
        })
    }
}

/// One of the `files` of a [`RuleTestCase`]. Its fields are as those of a case
/// with one `input`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleTestInput {
    /// The path the file is evaluated under; no two of a case name one file.
    #[serde(deserialize_with = "path_text")]
    pub path: Utf8PathBuf,
    /// Raw input text, parsed according to `format`.
    pub input: String,
    /// Optional explicit format override.
    #[serde(default)]
    pub format: Option<String>,
}

/// Read a `path:` that is there: one without a value is an empty path, which
/// the case is refused for, not a case without a path.
fn path_or_empty<'de, D>(deserializer: D) -> std::result::Result<Option<Utf8PathBuf>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    path_text(deserializer).map(Some)
}

/// Read a path; one without a value is empty.
fn path_text<'de, D>(deserializer: D) -> std::result::Result<Utf8PathBuf, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let path = Option::<Utf8PathBuf>::deserialize(deserializer)?;
    Ok(path.unwrap_or_default())
}

/// Expected diagnostics for a test case.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedOutcome {
    /// Expected violation entries. Each must match at least one actual
    /// diagnostic; every actual diagnostic must be matched by at least
    /// one expected entry.
    #[serde(default)]
    pub violations: Vec<ExpectedViolation>,
}

/// One expected violation entry.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedViolation {
    /// Required `rule_id` of the matching diagnostic.
    pub rule: String,
    /// Optional substring assertion against the diagnostic message.
    #[serde(default)]
    pub message_contains: Option<String>,
    /// Optional exact-equality assertion against the diagnostic message.
    #[serde(default)]
    pub message_equals: Option<String>,
    /// Optional line-number assertion.
    #[serde(default)]
    pub line: Option<u32>,
    /// Optional assertion on the column, in bytes from 1.
    #[serde(default)]
    pub col: Option<u32>,
    /// Optional assertion on the file the diagnostic is in.
    #[serde(default, deserialize_with = "path_or_empty")]
    pub path: Option<Utf8PathBuf>,
}

/// One test outcome, emitted by [`RuleTester::run_dir`] per test case.
#[derive(Debug, Clone)]
pub enum TestOutcome {
    /// All expected violations matched and no actual diagnostic was
    /// unmatched.
    Pass {
        /// Fixture file that produced this outcome.
        fixture: Utf8PathBuf,
        /// Test case name.
        name: String,
    },
    /// Test failed — `missing` lists expected violations that didn't
    /// match any actual diagnostic; `extra` lists actual diagnostics
    /// that weren't expected; `raised` lists the rule expressions that
    /// raised a runtime error on the input. Any one of them non-empty
    /// fails the case.
    Fail {
        /// Fixture file that produced this outcome.
        fixture: Utf8PathBuf,
        /// Test case name.
        name: String,
        /// Human-readable descriptions of expected violations that
        /// couldn't be matched against any actual diagnostic.
        missing: Vec<String>,
        /// Human-readable descriptions of actual diagnostics that
        /// weren't expected.
        extra: Vec<String>,
        /// One [`crate::RuleError`] per rule expression that raised,
        /// rendered as `rule=<id> <field>: <jq error>`. A rule that
        /// raises is a bug in the rule even when no violation is
        /// expected: `dq lint` would fail the run on such a file.
        raised: Vec<String>,
    },
    /// The runner couldn't even attempt the comparison — fixture parse
    /// error, missing rule file, unknown format, etc. — or a rule has no
    /// case that expects a finding. The `error` string carries a
    /// fixture-author-facing description.
    Error {
        /// Fixture file that produced this outcome; the rule file for a rule
        /// without such a case, and for a rule file without a fixture that
        /// does not load.
        fixture: Utf8PathBuf,
        /// Test case name, or `"<file>"` when the failure happened
        /// before per-case parsing. `None` when `error` itself names the
        /// rule it is about.
        name: Option<String>,
        /// Human-readable description of the runner-level failure.
        error: String,
    },
}

impl TestOutcome {
    /// The file the outcome is reported for.
    fn file(&self) -> &Utf8Path {
        match self {
            Self::Pass { fixture, .. }
            | Self::Fail { fixture, .. }
            | Self::Error { fixture, .. } => fixture,
        }
    }
}

/// Stateless namespace for the runner.
#[derive(Debug, Clone, Copy)]
pub struct RuleTester;

impl RuleTester {
    /// Walk `dir` recursively, links followed, and execute every
    /// `*.test.yml` / `*.test.yaml` fixture found (in any case). Every rule
    /// of a rule file there that no case expects a finding of is a
    /// [`TestOutcome::Error`], and so is a rule file that does not load. Any
    /// other YAML without a fixture is passed over, and counted in the log:
    /// with a warning when it cannot be read as YAML, since a rule may be in
    /// it. Below a `.dq/rules` every YAML file is a rule file. The outcomes are
    /// in the order of the names of the files.
    ///
    /// # Errors
    ///
    /// - [`crate::ExecError::Io`] when the directory walk itself fails (e.g.
    ///   the directory doesn't exist, or a link in it named as a rule or a
    ///   fixture cannot be followed; see [`rule_dir::DanglingLinks::RefuseRules`]).
    ///   Per-fixture failures are reported as [`TestOutcome::Error`] entries
    ///   — they don't bubble up.
    pub fn run_dir(dir: &Utf8Path) -> Result<Vec<TestOutcome>> {
        let files = rule_dir::files_under(dir, rule_dir::DanglingLinks::RefuseRules)?;
        // A fixture that several links lead to runs once per link: the rule
        // it tests is the one beside the link. A rule file is one file under
        // all its links, so what they test of it counts together.
        let mut outcomes = Vec::new();
        let mut unseen: UnseenRules<PathBuf> = UnseenRules::default();
        for file in &files {
            if let Some(fixture) = Utf8Path::from_path(&file.path)
                && rule_dir::is_fixture_file(fixture)
            {
                let mut run = run_fixture(fixture, &file.location);
                outcomes.append(&mut run.outcomes);
                if let Some(rule_file) = run.rule_file {
                    unseen.record(rule_file, run.unseen);
                }
            }
        }
        let of_lint = files_of_lint(dir, &files)?;
        let mut checked = HashSet::new();
        let mut without_rule = 0_usize;
        let mut unreadable = 0_usize;
        for file in &files {
            let Some(path) = Utf8Path::from_path(&file.path) else {
                continue;
            };
            if !rule_dir::is_rule_file(path) {
                continue;
            }
            let real = file.real()?;
            if !checked.insert(real.clone()) {
                continue;
            }
            // A file the system does not let us read may be a rule: loading it
            // says why.
            if !unseen.has_fixture(&real)
                && !of_lint.contains(&real)
                && let Ok(text) = std::fs::read(&file.location)
            {
                match YamlHolds::of(&text) {
                    YamlHolds::ARule => {}
                    YamlHolds::NoRule => {
                        without_rule += 1;
                        continue;
                    }
                    YamlHolds::Unreadable(why) => {
                        unreadable += 1;
                        let path = dq_core::one_line(path.as_str());
                        tracing::info!("passed over {path}: {why}");
                        continue;
                    }
                }
            }
            outcomes
                .extend(unseen.outcomes(&real, path, || RuleSet::from_file(path, &file.location)));
        }
        if without_rule > 0 {
            tracing::info!("passed over {without_rule} YAML file(s) that hold no rule");
        }
        if unreadable > 0 {
            tracing::warn!(
                "passed over {unreadable} file(s) that cannot be read as YAML; -v names them"
            );
        }
        outcomes.sort_by(|a, b| a.file().cmp(b.file()));
        Ok(outcomes)
    }

    /// Execute every fixture embedded for the standard rule namespace
    /// `namespace` (`"k8s"`, without the `@std/` prefix), in file-name
    /// order, against the embedded rules, and check that a case expects a
    /// finding of each of these — what [`RuleTester::run_dir`]
    /// does on `crates/dq-lint/rules/<namespace>/`, without the source
    /// tree. Outcomes name a fixture `@std/<namespace>/<file>.test.yml`.
    ///
    /// # Errors
    ///
    /// - [`crate::ExecError::UnknownRule`] (id `@std/<namespace>`, with typo
    ///   suggestions) when `dq-lint` has no such namespace.
    pub fn run_std(namespace: &str) -> Result<Vec<TestOutcome>> {
        let arg = format!("@std/{namespace}");
        let Some(namespace) = dq_lint::list_std_rulesets()
            .iter()
            .copied()
            .find(|ns| *ns == namespace)
        else {
            return Err(crate::loader::unknown_rule(&arg));
        };
        let mut outcomes = Vec::new();
        let mut unseen: UnseenRules<Utf8PathBuf> = UnseenRules::default();
        for (name, text) in dq_lint::std_test_files(namespace).unwrap_or_default() {
            let label = Utf8PathBuf::from(format!("{arg}/{name}"));
            let mut run = run_std_fixture(namespace, &label, text);
            outcomes.append(&mut run.outcomes);
            if let Some(rule_file) = run.rule_file {
                unseen.record(rule_file, run.unseen);
            }
        }
        for (name, text) in dq_lint::std_rule_files(namespace).unwrap_or_default() {
            let label = Utf8PathBuf::from(format!("{arg}/{name}"));
            outcomes.extend(unseen.outcomes(&label, &label, || {
                RuleSet::from_str(text, RuleSource::Std(namespace))
            }));
        }
        outcomes.sort_by(|a, b| a.file().cmp(b.file()));
        Ok(outcomes)
    }
}

/// The rule files among `files`, found under `dir`, that `dq lint` loads in the
/// project they belong to, by where they really are: those below a `.dq/rules`.
fn files_of_lint(dir: &Utf8Path, files: &[WalkedFile]) -> Result<HashSet<PathBuf>> {
    let is_below = |path: &Path| {
        let parts: Vec<_> = path.components().map(Component::as_os_str).collect();
        parts.windows(2).any(|two| two == [".dq", "rules"])
    };
    // A walk names a directory once, so what a link in `.dq/rules` leads to may
    // have another name in `files`. What there is to warn about has been said.
    let project = dir.join(".dq").join("rules");
    let linked = if project.is_dir() {
        tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
            rule_dir::files_under(&project, rule_dir::DanglingLinks::RefuseRules)
        })?
    } else {
        Vec::new()
    };
    let below = files
        .iter()
        .filter(|file| is_below(&file.path) || is_below(&file.location));
    below
        .chain(&linked)
        .filter(|file| Utf8Path::from_path(&file.path).is_some_and(rule_dir::is_rule_file))
        .map(WalkedFile::real)
        .collect()
}

/// What came of one fixture. `K` tells a rule file from every other.
struct FixtureRun<K> {
    outcomes: Vec<TestOutcome>,
    /// The rule file it tests, when there is one.
    rule_file: Option<K>,
    /// The rules with no finding that a case expects. Empty when the fixture
    /// could not run: that is reported, and what its cases expect is not known.
    unseen: Vec<InFile>,
}

impl<K> FixtureRun<K> {
    /// The run of `fixture` over `rule_file` that gave `ran`, as
    /// [`run_fixture_text`] does.
    fn new(fixture: &Utf8Path, rule_file: Option<K>, ran: RanCases) -> Self {
        let (outcomes, unseen) =
            ran.unwrap_or_else(|error| (file_error(fixture, error), Vec::new()));
        Self {
            outcomes,
            rule_file,
            unseen,
        }
    }
}

/// The outcomes of the cases of a fixture and the rules with no finding that one
/// of them expects, or why no case ran.
type RanCases = std::result::Result<(Vec<TestOutcome>, Vec<InFile>), String>;

/// A rule by its place in its file, where several may share an id.
#[derive(PartialEq, Eq)]
struct InFile {
    index: usize,
    id: String,
}

impl InFile {
    fn all_of(rules: Vec<Rule>) -> impl Iterator<Item = Self> {
        let rules = rules.into_iter().enumerate();
        rules.map(|(index, rule)| Self { index, id: rule.id })
    }
}

/// The rules with no finding that a case expects, by the rule file, over the
/// fixtures of each.
struct UnseenRules<K>(HashMap<K, Vec<InFile>>);

impl<K> Default for UnseenRules<K> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<K: std::hash::Hash + Eq> UnseenRules<K> {
    /// Add a fixture of `rule_file` that leaves the rules `unseen`.
    fn record(&mut self, rule_file: K, unseen: Vec<InFile>) {
        self.0
            .entry(rule_file)
            .and_modify(|before| before.retain(|rule| unseen.contains(rule)))
            .or_insert(unseen);
    }

    /// Whether a fixture of `rule_file` has been recorded.
    fn has_fixture(&self, rule_file: &K) -> bool {
        self.0.contains_key(rule_file)
    }

    /// One [`TestOutcome::Error`] on `path` per rule of `rule_file` nobody saw
    /// fire. `load` reads the file when no fixture has; one that does not load
    /// is the error then.
    fn outcomes(
        &self,
        rule_file: &K,
        path: &Utf8Path,
        load: impl FnOnce() -> Result<RuleSet>,
    ) -> Vec<TestOutcome> {
        let loaded: Vec<InFile>;
        let unseen = match self.0.get(rule_file) {
            Some(unseen) => unseen,
            None => match load() {
                Ok(set) => {
                    loaded = InFile::all_of(set.rules).collect();
                    &loaded
                }
                Err(err) => return file_error(path, format!("rule load error: {err}")),
            },
        };
        let error = |rule: &InFile| TestOutcome::Error {
            fixture: path.to_path_buf(),
            name: None,
            error: format!("rule {} has no case that expects a finding", rule.id),
        };
        unseen.iter().map(error).collect()
    }
}

/// What the text of a YAML file holds.
#[derive(Debug, PartialEq, Eq)]
enum YamlHolds {
    /// A rule, right or wrong: a document, or an item of a list that is one, is
    /// a mapping with `check` or `match` and one more of the keys every rule
    /// has. Many other files have an `id` and a `description`.
    ARule,
    NoRule,
    /// Nobody can tell: it is not UTF-8, or does not parse and no rule comes
    /// before that. Says what is wrong.
    Unreadable(String),
}

impl YamlHolds {
    fn of(text: &[u8]) -> Self {
        let text = match std::str::from_utf8(text) {
            Ok(text) => text,
            Err(err) => return Self::Unreadable(format!("it is not UTF-8: {err}")),
        };
        for document in serde_norway::Deserializer::from_str(text) {
            match Shape::deserialize(document) {
                Ok(Shape::Rule | Shape::List { with_rule: true }) => return Self::ARule,
                Ok(Shape::List { with_rule: false } | Shape::Other) => {}
                Err(err) => return Self::Unreadable(err.to_string()),
            }
        }
        Self::NoRule
    }
}

/// What a YAML node is, as far as [`YamlHolds`] asks. Reads any node, a
/// mapping with a key twice too: only the syntax can be an error.
enum Shape {
    Rule,
    List { with_rule: bool },
    Other,
}

impl<'de> Deserialize<'de> for Shape {
    fn deserialize<D: serde::Deserializer<'de>>(node: D) -> std::result::Result<Self, D::Error> {
        node.deserialize_any(ShapeVisitor)
    }
}

struct ShapeVisitor;

impl<'de> Visitor<'de> for ShapeVisitor {
    type Value = Shape;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any YAML")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Shape, A::Error> {
        const RULE_KEYS: [&str; 5] = ["check", "match", "id", "description", "severity"];
        let mut found: HashSet<&str> = HashSet::new();
        while let Some((key, IgnoredAny)) = map.next_entry::<serde_norway::Value, _>()? {
            found.extend(
                RULE_KEYS
                    .into_iter()
                    .filter(|name| key.as_str() == Some(name)),
            );
        }
        let is_rule = found.len() >= 2 && (found.contains("check") || found.contains("match"));
        Ok(if is_rule { Shape::Rule } else { Shape::Other })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> std::result::Result<Shape, A::Error> {
        let mut with_rule = false;
        while let Some(item) = items.next_element()? {
            with_rule |= matches!(item, Shape::Rule);
        }
        Ok(Shape::List { with_rule })
    }

    /// A node with a tag: what the tag is on.
    fn visit_enum<A: EnumAccess<'de>>(self, tagged: A) -> std::result::Result<Shape, A::Error> {
        let (IgnoredAny, node) = tagged.variant()?;
        node.newtype_variant()
    }

    fn visit_unit<E>(self) -> std::result::Result<Shape, E> {
        Ok(Shape::Other)
    }

    /// A document of nothing.
    fn visit_none<E>(self) -> std::result::Result<Shape, E> {
        Ok(Shape::Other)
    }

    fn visit_bool<E>(self, _: bool) -> std::result::Result<Shape, E> {
        Ok(Shape::Other)
    }

    fn visit_i64<E>(self, _: i64) -> std::result::Result<Shape, E> {
        Ok(Shape::Other)
    }

    fn visit_u64<E>(self, _: u64) -> std::result::Result<Shape, E> {
        Ok(Shape::Other)
    }

    fn visit_i128<E>(self, _: i128) -> std::result::Result<Shape, E> {
        Ok(Shape::Other)
    }

    fn visit_u128<E>(self, _: u128) -> std::result::Result<Shape, E> {
        Ok(Shape::Other)
    }

    fn visit_f64<E>(self, _: f64) -> std::result::Result<Shape, E> {
        Ok(Shape::Other)
    }

    fn visit_str<E>(self, _: &str) -> std::result::Result<Shape, E> {
        Ok(Shape::Other)
    }
}

/// Run the fixture file at `location`, found as `fixture`, and emit one
/// [`TestOutcome`] per test case.
fn run_fixture(fixture: &Utf8Path, location: &Path) -> FixtureRun<PathBuf> {
    // 1. Locate the parent rule file (same stem minus `.test`).
    let not_run = |rule_file, error| FixtureRun::new(fixture, rule_file, Err(error));
    let Some(rule_path) = rule_dir::parent_rule_path(fixture) else {
        let error = format!("could not derive parent rule path from fixture: {fixture}");
        return not_run(None, error);
    };
    let rule_location = location.with_file_name(rule_path.file_name().unwrap_or_default());
    if !rule_location.is_file() {
        return not_run(None, format!("rule file not found: {rule_path}"));
    }
    // As `WalkedFile::real` names it.
    let rule_file = std::fs::canonicalize(&rule_location).ok();
    let fixture_yaml = match std::fs::read_to_string(location) {
        Ok(s) => s,
        Err(err) => return not_run(rule_file, format!("failed to read fixture: {err}")),
    };
    let ran = run_fixture_text(fixture, &fixture_yaml, &rule_path, || {
        RuleSet::from_file(&rule_path, &rule_location)
    });
    FixtureRun::new(fixture, rule_file, ran)
}

/// Run one embedded `@std/<namespace>` fixture. `fixture` is the
/// `@std/<namespace>/<file>.test.yml` label outcomes carry; the rule is
/// the embedded sibling file, loaded as `RuleSource::Std` so a
/// `schema_file` resolves to the embedded sidecar, as in `dq lint`.
fn run_std_fixture(
    namespace: &'static str,
    fixture: &Utf8Path,
    fixture_yaml: &str,
) -> FixtureRun<Utf8PathBuf> {
    let not_run = |rule_file, error| FixtureRun::new(fixture, rule_file, Err(error));
    let Some(rule_path) = rule_dir::parent_rule_path(fixture) else {
        let error = format!("could not derive parent rule path from fixture: {fixture}");
        return not_run(None, error);
    };
    let rule_name = rule_path.file_name().unwrap_or_default();
    let rule_text = dq_lint::std_rule_files(namespace)
        .unwrap_or_default()
        .iter()
        .find(|(name, _)| *name == rule_name)
        .map(|(_, text)| *text);
    let Some(rule_text) = rule_text else {
        return not_run(None, format!("rule file not found: {rule_path}"));
    };
    let ran = run_fixture_text(fixture, fixture_yaml, &rule_path, || {
        RuleSet::from_str(rule_text, RuleSource::Std(namespace))
    });
    FixtureRun::new(fixture, Some(rule_path), ran)
}

/// One [`TestOutcome::Error`] for a file that could not be used at all.
fn file_error(file: &Utf8Path, error: String) -> Vec<TestOutcome> {
    vec![TestOutcome::Error {
        fixture: file.to_path_buf(),
        name: Some("<file>".to_owned()),
        error,
    }]
}

/// Parse `fixture_yaml`, load its rule with `load_rule` (`rule_path`
/// names it in errors) and run every case. Returns the outcomes, and the rules
/// with no finding that a case expects.
///
/// # Errors
///
/// What is wrong with the fixture or the rule file, so that no case ran.
fn run_fixture_text(
    fixture: &Utf8Path,
    fixture_yaml: &str,
    rule_path: &Utf8Path,
    load_rule: impl FnOnce() -> Result<RuleSet>,
) -> RanCases {
    // 2. Parse the fixture.
    let fixture_file: RuleTestFile = serde_norway::from_str(fixture_yaml)
        .map_err(|err| format!("fixture parse error: {err}"))?;

    // 3. Load the rule and build a one-rule evaluator.
    let ruleset = load_rule().map_err(|err| format!("rule load error: {err}"))?;
    if ruleset.rules.is_empty() {
        return Err(format!("rule file produced no rules: {rule_path}"));
    }
    let evaluator = Evaluator::new(vec![ruleset.clone()])
        .map_err(|err| format!("rule compile error: {err}"))?;
    // 4. Execute each test case.
    let mut seen = vec![false; ruleset.rules.len()];
    let mut outcomes = Vec::new();
    for case in fixture_file.tests {
        outcomes.push(run_case(
            fixture,
            &evaluator,
            &ruleset.rules,
            case,
            &mut seen,
        ));
    }
    let rules = InFile::all_of(ruleset.rules).zip(seen);
    let unseen = rules.filter_map(|(rule, seen)| (!seen).then_some(rule));
    Ok((outcomes, unseen.collect()))
}

/// Execute one [`RuleTestCase`] against `evaluator`, which `rules` compiled
/// into, and note in `seen`, one for each of them, which had a finding that the
/// case expects.
///
/// An expected finding that is missing, or of a case that does not run, counts
/// for every rule that could report it: the case says itself that it failed.
fn run_case(
    fixture: &Utf8Path,
    evaluator: &Evaluator,
    rules: &[Rule],
    case: RuleTestCase,
    seen: &mut [bool],
) -> TestOutcome {
    let mut see_all_of = |expected: &ExpectedViolation| {
        for (rule, seen) in rules.iter().zip(&mut *seen) {
            *seen |= rule.id == expected.rule || rule.reports_as(&expected.rule);
        }
    };
    let expected = &case.expected.violations;
    let found = case_files(fixture, &case, rules)
        .and_then(|files| evaluate_files(fixture, evaluator, &files));
    let found = match found {
        Ok(found) => found,
        Err(error) => {
            expected.iter().for_each(see_all_of);
            return TestOutcome::Error {
                fixture: fixture.to_path_buf(),
                name: Some(case.name),
                error,
            };
        }
    };
    let matched = match_expected(expected, &found.diagnostics);
    for (expected, matched) in expected.iter().zip(&matched) {
        if matched.is_none() {
            see_all_of(expected);
        }
    }
    for index in matched.iter().flatten() {
        seen[found.diagnostics[*index].0] = true;
    }
    compare(
        fixture.to_path_buf(),
        case.name,
        expected,
        &matched,
        &found,
        case.files.is_some(),
    )
}

/// What the rules found in the files of a case.
#[derive(Default)]
struct Found {
    /// Each with the place of its rule among those of the evaluator.
    diagnostics: Vec<(usize, Diagnostic)>,
    rule_errors: Vec<RuleError>,
}

impl Found {
    /// Add what one evaluation found.
    fn add(&mut self, mut one: Evaluation) {
        let rules = one.found.iter().enumerate();
        let rules = rules.flat_map(|(rule, found)| std::iter::repeat_n(rule, *found));
        self.diagnostics.extend(rules.zip(one.diagnostics));
        self.rule_errors.append(&mut one.rule_errors);
    }
}

/// One input of a case.
struct CaseFile<'a> {
    /// `None` is the path of the fixture file.
    path: Option<&'a Utf8Path>,
    /// `None` is a file of no format dq knows, which only a rule on text
    /// looks at.
    format: Option<&'static dyn Format>,
    input: &'a str,
    /// A rule on documents takes the format. The input is not parsed
    /// otherwise: a rule on text has no need of it, and one over several files
    /// can but name such a file.
    parsed: bool,
}

/// What every rule finds in `files`, the ordinary ones file by file.
///
/// # Errors
///
/// An input that does not parse, and a rule over several files a source of
/// which got none of them.
fn evaluate_files(
    fixture: &Utf8Path,
    evaluator: &Evaluator,
    files: &[CaseFile<'_>],
) -> std::result::Result<Found, String> {
    let mut all = Found::default();
    let mut facts = evaluator.run_facts();
    for file in files {
        let format_name = file.format.map_or("", Format::name);
        let mut gathered = facts.file(file.path.unwrap_or(fixture), format_name);
        // Not every reader keeps the text, which says what lines there are.
        gathered.set_text(file.input.as_bytes());
        // A case without a `path` runs under the fixture's, which the `path` of
        // an `except` entry is not about.
        let path = file.path.unwrap_or(fixture);
        all.add(evaluator.evaluate_text(
            Evaluation::default(),
            path,
            file.path,
            file.input.as_bytes(),
            format_name,
        ));
        if let Some(format) = file.format.filter(|_| file.parsed) {
            let doc = parse_input(file.input, format).map_err(|err| match file.path {
                Some(path) if files.len() > 1 => format!("{path}: {err}"),
                _ => err,
            })?;
            let mut raised = gathered.add_document(&doc.as_ir());
            all.add(match file.path {
                Some(path) => evaluator.evaluate(path, &doc.as_ir(), format_name),
                None => evaluator.evaluate_unnamed(fixture, &doc.as_ir(), format_name),
            });
            all.rule_errors.append(&mut raised);
        }
        facts.add(gathered);
    }
    for over_files in facts.evaluate() {
        if let RunOutcome::NotRun(missing) = &over_files.outcome {
            for missing in missing {
                if let MissingFacts::NoFile { source, .. } = missing {
                    let id = evaluator.rules().nth(over_files.rule).map(|rule| &rule.id);
                    return Err(format!(
                        "the case tests nothing: source '{source}' of rule {} got none of its \
                         files",
                        id.map_or("-", String::as_str)
                    ));
                }
            }
        }
        let diagnostics = over_files.diagnostics.into_iter();
        all.diagnostics
            .extend(diagnostics.map(|diagnostic| (over_files.rule, diagnostic)));
        let errors = over_files.rule_errors.into_iter();
        all.rule_errors.extend(errors.map(|raised| raised.error));
    }
    Ok(all)
}

/// The inputs of `case`, each with the format to read it in.
///
/// # Errors
///
/// Empty `files`; a path that cannot be one, or is there twice; and a case
/// that cannot test `rules` ([`check_case_tests_rules`]).
fn case_files<'a>(
    fixture: &Utf8Path,
    case: &'a RuleTestCase,
    rules: &[Rule],
) -> std::result::Result<Vec<CaseFile<'a>>, String> {
    let takes = |format: Option<&'static dyn Format>| {
        let name = format.map_or("", Format::name);
        let mut on_documents = rules.iter().filter(|rule| !is_on_text(rule));
        on_documents.any(|rule| rule.match_.takes_format(name))
    };
    let Some(files) = &case.files else {
        let path = case.path.as_deref();
        let format = input_format(path, case.format.as_deref(), rules)?;
        // Before the input is read, so a case no rule can apply to does not
        // fail on a reader that no rule asked for.
        check_case_tests_rules(fixture, path, format, rules)?;
        return Ok(vec![CaseFile {
            path,
            format,
            input: &case.input,
            // A case that names a format no rule takes holds text of it all
            // the same.
            parsed: takes(format) || !rules.iter().any(is_on_text),
        }]);
    };
    if files.is_empty() {
        return Err("`files` of the case holds no file".to_owned());
    }
    let several = rules.iter().any(is_over_files);
    let mut known: BTreeMap<String, &Utf8Path> = BTreeMap::new();
    let mut inputs = Vec::new();
    for file in files {
        let path = file.path.as_path();
        let format = input_format(Some(path), file.format.as_deref(), rules)?;
        if let Some(first) = known.insert(file_key(path), path) {
            return Err(format!(
                "two of `files` are one file: '{first}' and '{path}'"
            ));
        }
        // A rule over several files may name a file it does not read.
        if !several {
            check_case_tests_rules(fixture, Some(path), format, rules)
                .map_err(|err| format!("{path}: {err}"))?;
        }
        inputs.push(CaseFile {
            path: Some(path),
            parsed: takes(format),
            format,
            input: &file.input,
        });
    }
    Ok(inputs)
}

/// The format to read an input at `path` in, `name` being the one it is given.
/// As on the command line, the format of a `.properties` file goes by the name
/// of INI, given or not. `None` when neither says and there is no rule on
/// documents to take it from: the case is about text.
///
/// # Errors
///
/// Those of [`check_case_path`], and a name that is of no format.
fn input_format(
    path: Option<&Utf8Path>,
    name: Option<&str>,
    rules: &[Rule],
) -> std::result::Result<Option<&'static dyn Format>, String> {
    if let Some(path) = path {
        check_case_path(path)?;
    }
    let implied = path.and_then(dq_core::detect);
    let name = match (name, implied) {
        (Some(name), _) => name,
        (None, Some(implied)) => return Ok(Some(implied)),
        (None, None) => {
            // A rule on text that narrows to a format does not take a file of
            // none, so its format must not stand in for that of a `path`.
            let mut rules = rules
                .iter()
                .filter(|rule| path.is_none() || !is_on_text(rule));
            let Some(name) = rules.find_map(|rule| rule.match_.format.first()) else {
                return Ok(None);
            };
            name.as_str()
        }
    };
    implied
        .filter(|format| format.name() == name)
        .or_else(|| dq_core::by_name(name))
        .map(Some)
        .ok_or_else(|| {
            format!(
                "unknown format '{name}' (formats: {})",
                format_names().join(", ")
            )
        })
}

fn is_over_files(rule: &Rule) -> bool {
    matches!(rule.check, Check::Collect { .. })
}

fn is_on_text(rule: &Rule) -> bool {
    matches!(rule.check, Check::Pattern { .. })
}

/// Refuse an input at `path`, read as `format`, that cannot test `rules`: it
/// has a path and no rule takes the format, or it has none and a rule that
/// takes the format has a `match.glob` to match one against, or a `match.not`
/// that leaves out `fixture`, whose path the case then has, or is over several
/// files.
///
/// Without a path the format is one of the first rule or one the case
/// names; naming one no rule takes is how a fixture shows that
/// `match.format` leaves such a file alone, glob or not: the format is
/// matched before the glob.
fn check_case_tests_rules(
    fixture: &Utf8Path,
    path: Option<&Utf8Path>,
    format: Option<&'static dyn Format>,
    rules: &[Rule],
) -> std::result::Result<(), String> {
    let format = format.map_or("", Format::name);
    if path.is_some() {
        if rules.iter().any(|rule| rule.match_.takes_format(format)) {
            return Ok(());
        }
        let mut names: Vec<&str> = Vec::new();
        for name in rules.iter().flat_map(|rule| &rule.match_.format) {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
        let format = if format.is_empty() { "unknown" } else { format };
        return Err(format!(
            "the case tests nothing: its format is {format}, match.format is {}",
            names.join(", ")
        ));
    }
    if let Some(rule) = rules.iter().find(|rule| is_over_files(rule)) {
        return Err(format!(
            "the case needs `files` or a `path`: rule {} compares files by their names",
            rule.id
        ));
    }
    let mut taking = rules.iter().filter(|rule| rule.match_.takes_format(format));
    match taking.find_map(|rule| glob_of(rule, fixture)) {
        Some((id, key, glob)) => Err(format!(
            "the case needs a `path`: rule {id} has {key} '{glob}', which would be matched \
             against the name of the fixture file"
        )),
        None => Ok(()),
    }
}

/// Refuse a case `path` that is empty, absolute or has a `..`.
fn check_case_path(path: &Utf8Path) -> std::result::Result<(), String> {
    let problem = if path.as_str().is_empty() {
        "is empty"
    } else if path
        .components()
        .any(|part| matches!(part, Utf8Component::RootDir | Utf8Component::Prefix(_)))
    {
        "is absolute"
    } else if path
        .components()
        .any(|part| part == Utf8Component::ParentDir)
    {
        "has a '..'"
    } else if path.file_name().is_none() {
        "names no file"
    } else {
        return Ok(());
    };
    Err(format!(
        "path '{path}' {problem}: the path of a case is relative, without '..'"
    ))
}

/// The id of `rule`, and its key and globs that need the path of a file, or
/// those of the first rule `nested:` in it that has such: a nested rule is
/// matched against the same path. A `match.glob` needs one unless it takes
/// every file, and a `match.not` if it leaves out `fixture`.
fn glob_of<'r>(rule: &'r Rule, fixture: &Utf8Path) -> Option<(&'r str, &'static str, String)> {
    let RuleMatch {
        glob,
        not,
        segments,
        ..
    } = &rule.match_;
    if !glob.is_empty() && !glob.iter().any(|glob| glob == "**") {
        return Some((&rule.id, "match.glob", glob.join("', '")));
    }
    let leaves_out = |glob: &&String| {
        compile_glob(glob, *segments, &rule.id)
            .is_ok_and(|glob| glob.is_match(without_current_dir(fixture.as_str())))
    };
    if let Some(glob) = not.iter().find(leaves_out) {
        return Some((&rule.id, "match.not", glob.clone()));
    }
    match &rule.check {
        Check::Composite { nested, .. } => glob_of(nested, fixture),
        _ => None,
    }
}

/// Parse a fixture's `input:` text with `format`, dq's own reader, so a
/// fixture's input is the value `dq check` sees in a file: a YAML `.nan` is a
/// number, not `null`, and `18446744073709551617` keeps its digits. YAML and
/// JSON go through the readers that keep positions, as in `dq lint`, so the
/// `line` and `col` of a case are those of the report. A YAML
/// stream of more than one document yields an `Err(message)` for the caller to
/// surface as a [`TestOutcome::Error`].
fn parse_input(input: &str, format: &dyn Format) -> std::result::Result<dq_core::Document, String> {
    let name = format.name();
    let input = input.as_bytes();
    let doc = match name {
        "yaml" => dq_core::parse_yaml_stream_with_spans(input),
        "json" => dq_core::parse_json_with_spans(input),
        _ => format.parse(input),
    };
    let doc = doc.map_err(|err| {
        let place = err
            .place()
            .map(|(line, col)| format!(" (line {line}, column {col})"))
            .unwrap_or_default();
        format!("{name} parse error: {err}{place}")
    })?;
    if let Some(documents) = doc.values() {
        return Err(format!(
            "{name} parse error: a fixture input holds one document, this one holds {}",
            documents.len()
        ));
    }
    Ok(doc)
}

/// For each of `expected`, the place in `actual` of the finding it is met by:
/// the first that no other before it has.
fn match_expected(
    expected: &[ExpectedViolation],
    actual: &[(usize, Diagnostic)],
) -> Vec<Option<usize>> {
    let mut taken = vec![false; actual.len()];
    let mut find = |expected: &ExpectedViolation| {
        let mut free = actual
            .iter()
            .enumerate()
            .filter(|(index, _)| !taken[*index]);
        let (index, _) = free.find(|(_, (_, found))| matches_expected(expected, found))?;
        taken[index] = true;
        Some(index)
    };
    expected.iter().map(&mut find).collect()
}

/// Compare what a case expects with what the rules found, `matched` by
/// [`match_expected`]. The report names the file of a finding when the case has
/// `several_files`, and its column when the case expects one of any.
fn compare(
    fixture: Utf8PathBuf,
    name: String,
    expected: &[ExpectedViolation],
    matched: &[Option<usize>],
    found: &Found,
    several_files: bool,
) -> TestOutcome {
    let missing: Vec<String> = expected
        .iter()
        .zip(matched)
        .filter(|(_, matched)| matched.is_none())
        .map(|(expected, _)| describe_expected(expected))
        .collect();
    let with_col = expected.iter().any(|expected| expected.col.is_some());
    let extra: Vec<String> = found
        .diagnostics
        .iter()
        .enumerate()
        .filter(|(index, _)| !matched.contains(&Some(*index)))
        .map(|(_, (_, diagnostic))| describe_actual(diagnostic, with_col, several_files))
        .collect();

    let raised: Vec<String> = found.rule_errors.iter().map(ToString::to_string).collect();

    if missing.is_empty() && extra.is_empty() && raised.is_empty() {
        TestOutcome::Pass { fixture, name }
    } else {
        TestOutcome::Fail {
            fixture,
            name,
            missing,
            extra,
            raised,
        }
    }
}

/// Predicate: does `diag` satisfy every constraint in `exp`?
fn matches_expected(exp: &ExpectedViolation, diag: &Diagnostic) -> bool {
    if exp.rule != diag.rule_id {
        return false;
    }
    if let Some(needle) = exp.message_contains.as_deref()
        && !diag.message.contains(needle)
    {
        return false;
    }
    if let Some(want) = exp.message_equals.as_deref()
        && diag.message != want
    {
        return false;
    }
    if let Some(line) = exp.line
        && diag.line != line
    {
        return false;
    }
    if let Some(col) = exp.col
        && diag.col != col
    {
        return false;
    }
    if let Some(path) = exp.path.as_deref()
        && diag.file.as_deref().map(file_key) != Some(file_key(path))
    {
        return false;
    }
    true
}

fn describe_expected(exp: &ExpectedViolation) -> String {
    let mut parts = vec![format!("rule={}", exp.rule)];
    if let Some(s) = exp.message_contains.as_deref() {
        parts.push(format!("message_contains={s:?}"));
    }
    if let Some(s) = exp.message_equals.as_deref() {
        parts.push(format!("message_equals={s:?}"));
    }
    if let Some(l) = exp.line {
        parts.push(format!("line={l}"));
    }
    if let Some(col) = exp.col {
        parts.push(format!("col={col}"));
    }
    if let Some(path) = &exp.path {
        parts.push(format!("path={path}"));
    }
    parts.join(" ")
}

fn describe_actual(diag: &Diagnostic, with_col: bool, with_path: bool) -> String {
    let col = if with_col {
        format!(" col={}", diag.col)
    } else {
        String::new()
    };
    let path = match &diag.file {
        Some(path) if with_path => format!(" path={path}"),
        _ => String::new(),
    };
    format!(
        "rule={} message={:?} line={}{col}{path}",
        diag.rule_id, diag.message, diag.line
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ExecError;
    use crate::rule_dir::parent_rule_path;
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    fn tempdir_utf8() -> (TempDir, Utf8PathBuf) {
        let temp = TempDir::new().expect("tempdir");
        let path = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 temp path");
        (temp, path)
    }

    fn format_of(name: &str) -> &'static dyn Format {
        dq_core::by_name(name).expect(name)
    }

    /// A minimal rule that flags any object with `name == ""`.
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

    fn write_rule_and_fixture(
        dir: &Utf8Path,
        rule_yaml: &str,
        fixture_yaml: &str,
    ) -> (Utf8PathBuf, Utf8PathBuf) {
        let rule_path = dir.join("name-not-empty.yml");
        let fixture_path = dir.join("name-not-empty.test.yml");
        std::fs::write(&rule_path, rule_yaml).expect("write rule");
        std::fs::write(&fixture_path, fixture_yaml).expect("write fixture");
        (rule_path, fixture_path)
    }

    #[test]
    fn passing_test_case_yields_pass_outcome() {
        let (_t, dir) = tempdir_utf8();
        let fixture = r#"
tests:
  - name: empty name fires the rule
    input: |
      name: ""
    expected:
      violations:
        - rule: test.name-not-empty
"#;
        write_rule_and_fixture(&dir, RULE_NAME_NOT_EMPTY, fixture);

        let outcomes = RuleTester::run_dir(&dir).expect("run");
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0] {
            TestOutcome::Pass { name, .. } => {
                assert_eq!(name, "empty name fires the rule");
            }
            other => panic!("expected Pass, got {other:?}"),
        }
    }

    /// The outcomes of `cases`, flow style, on `rule`.
    fn run_cases(rule: &str, cases: &str) -> Vec<TestOutcome> {
        let (_t, dir) = tempdir_utf8();
        write_rule_and_fixture(&dir, rule, &format!("tests: [{cases}]"));
        RuleTester::run_dir(&dir).expect("run")
    }

    #[test]
    fn a_rule_on_text_gets_the_input_as_it_is() {
        let rule = "{id: t.p, description: d, severity: error, \
                     match: {glob: ['**'], not: 'docs/*', segments: true}, \
                     check: {pattern: 'x+', message: '{{ .match }}'}}";
        let found =
            |col: u32| format!("expected: {{violations: [{{rule: t.p, line: 2, col: {col}}}]}}");
        let cases = [
            format!("{{name: no path, input: \"[\\n xx\", {}}}", found(2)),
            format!(
                "{{name: swift, path: a.swift, input: \"[\\n xx\", {}}}",
                found(2)
            ),
            "{name: left out, path: docs/a, input: x, expected: {violations: []}}".to_owned(),
            format!(
                "{{name: column, path: a.yaml, input: \"\\n xx\", {}}}",
                found(1)
            ),
        ];
        let outcomes = run_cases(rule, &cases.join(", "));
        let passed = |outcome| matches!(outcome, &TestOutcome::Pass { .. });
        assert!(outcomes[..3].iter().all(passed), "{outcomes:?}");
        match &outcomes[3] {
            TestOutcome::Fail { missing, extra, .. } => {
                assert!(missing[0].contains("line=2 col=1"), "{missing:?}");
                assert!(extra[0].contains("line=2 col=2"), "{extra:?}");
            }
            other => panic!("expected Fail, got {other:?}"),
        }
    }

    /// As `dq lint` does, the runner knows where a YAML or JSON value is.
    #[test]
    fn a_finding_in_a_document_has_its_place() {
        let rule = "{id: t.j, description: d, severity: error, match: {format: [yaml, json]}, \
                     check: {jq: .a, message: m}, loc: {pointer: '\"/a\"'}}";
        let expected = "expected: {violations: [{rule: t.j, line: 2, col: 4}]}";
        let cases = format!("{{name: yaml, input: \"b: 1\\na: 1\", {expected}}}");
        let outcomes = run_cases(rule, &cases);
        assert!(
            matches!(outcomes[..], [TestOutcome::Pass { .. }]),
            "{outcomes:?}"
        );
    }

    #[test]
    fn failing_test_case_lists_missing_and_extra() {
        let (_t, dir) = tempdir_utf8();
        // The fixture expects a violation but the input doesn't trigger
        // one — so the expected entry ends up in `missing` and the
        // actual list is empty (no `extra`).
        let fixture = r#"
tests:
  - name: rule should fire but doesn't
    input: |
      name: "ok"
    expected:
      violations:
        - rule: test.name-not-empty
"#;
        write_rule_and_fixture(&dir, RULE_NAME_NOT_EMPTY, fixture);

        let outcomes = RuleTester::run_dir(&dir).expect("run");
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0] {
            TestOutcome::Fail { missing, extra, .. } => {
                assert_eq!(missing.len(), 1);
                assert!(missing[0].contains("test.name-not-empty"));
                assert!(extra.is_empty());
            }
            other => panic!("expected Fail, got {other:?}"),
        }
    }

    #[test]
    fn unexpected_actual_violation_is_reported_as_extra() {
        let (_t, dir) = tempdir_utf8();
        // Fixture expects no violations but the input triggers one.
        let fixture = r#"
tests:
  - name: rule fires when it should not
    input: |
      name: ""
    expected:
      violations: []
"#;
        write_rule_and_fixture(&dir, RULE_NAME_NOT_EMPTY, fixture);

        let outcomes = RuleTester::run_dir(&dir).expect("run");
        assert_eq!(outcomes.len(), 2, "the second: no case expects a finding");
        match &outcomes[0] {
            TestOutcome::Fail { missing, extra, .. } => {
                assert!(missing.is_empty());
                assert_eq!(extra.len(), 1);
                assert!(extra[0].contains("test.name-not-empty"));
            }
            other => panic!("expected Fail, got {other:?}"),
        }
    }

    #[test]
    fn message_contains_matcher_filters_violations() {
        let (_t, dir) = tempdir_utf8();
        let fixture = r#"
tests:
  - name: matches via substring
    input: |
      name: ""
    expected:
      violations:
        - rule: test.name-not-empty
          message_contains: "empty"
"#;
        write_rule_and_fixture(&dir, RULE_NAME_NOT_EMPTY, fixture);

        let outcomes = RuleTester::run_dir(&dir).expect("run");
        assert!(matches!(outcomes[0], TestOutcome::Pass { .. }));
    }

    #[test]
    fn message_contains_with_wrong_substring_fails() {
        let (_t, dir) = tempdir_utf8();
        let fixture = r#"
tests:
  - name: substring no match
    input: |
      name: ""
    expected:
      violations:
        - rule: test.name-not-empty
          message_contains: "this-is-not-in-the-message"
"#;
        write_rule_and_fixture(&dir, RULE_NAME_NOT_EMPTY, fixture);

        let outcomes = RuleTester::run_dir(&dir).expect("run");
        match &outcomes[0] {
            TestOutcome::Fail { missing, extra, .. } => {
                assert_eq!(missing.len(), 1);
                // The actual diagnostic remains unmatched → extra list.
                assert_eq!(extra.len(), 1);
            }
            other => panic!("expected Fail, got {other:?}"),
        }
    }

    #[test]
    fn missing_rule_file_yields_error_outcome() {
        let (_t, dir) = tempdir_utf8();
        let fixture = r#"
tests:
  - name: orphan
    input: ""
    expected:
      violations: []
"#;
        // Note: no parent rule file written.
        std::fs::write(dir.join("orphan.test.yml"), fixture).expect("write fixture");

        let outcomes = RuleTester::run_dir(&dir).expect("run");
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0] {
            TestOutcome::Error { error, .. } => {
                assert!(
                    error.contains("rule file not found"),
                    "expected 'rule file not found' in: {error}",
                );
            }
            other => panic!("expected Error outcome, got {other:?}"),
        }
    }

    #[test]
    fn dockerfile_input_goes_through_the_dockerfile_parser() {
        let doc =
            parse_input("FROM alpine\nRUN [\"sh\"]\n", format_of("dockerfile")).expect("parse");
        let value = doc.value();
        assert_eq!(
            value.to_serde_json(),
            serde_json::json!([
                {"instruction": "FROM", "arguments": "alpine", "line": 1},
                {"instruction": "RUN", "arguments": ["sh"], "line": 2},
            ])
        );
        let err = parse_input("FOO x\n", format_of("dockerfile")).expect_err("unknown instruction");
        assert!(err.contains("dockerfile parse error"), "got: {err}");
        assert!(err.ends_with(" (line 1, column 1)"), "got: {err}");
        let err = parse_input("a: 1\nя: @\n", format_of("yaml")).expect_err("no token");
        assert_eq!(
            err,
            "yaml parse error: parse error: found character that cannot start any token, while \
             scanning for the next token (line 2, column 5)"
        );
    }

    #[test]
    fn a_case_is_read_in_every_format_there_is() {
        for (keys, input) in [
            ("format: toml", "a = 1"),
            ("path: x/Cargo.toml", "a = 1"),
            ("format: ini", "a = 1"),
            ("format: dotenv", "a=1"),
            ("path: .env.local", "a=1"),
            ("format: xml", "<a/>"),
            ("format: csv", "a,b"),
            ("format: ignore-list", "a"),
        ] {
            let rule = RULE_NAME_NOT_EMPTY
                .replace(
                    "format: yaml",
                    "format: [yaml, toml, ini, dotenv, xml, csv, ignore-list]",
                )
                .replace("select(.name == \"\") | .", "select(. != null) | \"x\"");
            let case = format!(
                "  - {{ name: c, {keys}, input: '{input}', \
                 expected: {{ violations: [{{ rule: test.name-not-empty }}] }} }}\n"
            );
            assert_eq!(outcomes_of(&rule, &case), ["pass"], "{keys}");
        }
    }

    /// Both readers go by the name `ini`; only that of `.properties` reads `\t`
    /// as a tab.
    #[test]
    fn a_properties_file_is_known_by_its_path() {
        let rule = RULE_NAME_NOT_EMPTY
            .replace("format: yaml", "format: ini")
            .replace(".name == \"\"", ".[\"\"].a == \"x\\ty\"");
        let cases: String = [
            "path: a.properties",
            "path: a.properties, format: ini",
            "path: a.ini",
            "format: ini",
        ]
        .map(|keys| {
            format!(
                "  - {{ name: c, {keys}, input: 'a=x\\ty', \
                 expected: {{ violations: [{{ rule: test.name-not-empty }}] }} }}\n"
            )
        })
        .concat();
        assert_eq!(outcomes_of(&rule, &cases), ["pass", "pass", "fail", "fail"]);
    }

    #[test]
    fn a_format_nobody_has_is_an_error_that_names_the_others() {
        for keys in ["format: tml", "format: tml, path: a.yaml"] {
            let case = format!("  - {{ name: c, {keys}, input: '', expected: {{}} }}\n");
            let outcomes = outcomes_of(RULE_NAME_NOT_EMPTY, &case);
            assert_eq!(outcomes.len(), 1);
            let error = &outcomes[0];
            assert!(
                error.starts_with("unknown format 'tml' (formats: "),
                "{error}"
            );
            for name in format_names() {
                assert!(error.contains(name), "no {name}: {error}");
            }
        }
    }

    /// Every outcome of `files`, `(name, text)`, as `file: name: error`.
    fn errors_in(files: &[(&str, &str)]) -> Vec<String> {
        let (_t, dir) = tempdir_utf8();
        for (name, text) in files {
            std::fs::write(dir.join(name), text).expect("write");
        }
        let outcomes = RuleTester::run_dir(&dir).expect("run").into_iter();
        let errors = outcomes.filter_map(|outcome| match outcome {
            TestOutcome::Error {
                fixture,
                name,
                error,
            } => {
                let file = fixture.strip_prefix(&dir).expect("below the directory");
                Some(format!("{file}: {name:?}: {error}").replace(dir.as_str(), "DIR"))
            }
            _ => None,
        });
        errors.collect()
    }

    fn rule_named(id: &str) -> String {
        RULE_NAME_NOT_EMPTY.replace("test.name-not-empty", id)
    }

    fn case_expecting(id: &str) -> String {
        format!(
            "tests: [{{ name: c, input: '{{}}', expected: {{ violations: [{{ rule: {id} }}] }} }}]"
        )
    }

    #[test]
    fn a_rule_no_case_expects_a_finding_of_is_an_error() {
        let several = format!("{}---{}", rule_named("a.one"), rule_named("a.two"));
        let clean = "tests: [{ name: c, input: '{}', expected: {} }]";
        assert_eq!(
            errors_in(&[
                ("a.yml", &several),
                ("a.test.yml", &case_expecting("a.two")),
                ("b.yml", &rule_named("b.none")),
                ("c.yml", &rule_named("c.empty")),
                ("c.test.yml", "tests: []"),
                ("d.yml", &rule_named("d.clean")),
                ("d.test.yml", clean),
                // It fails, and says so itself.
                ("e.yml", &rule_named("e.fails")),
                ("e.test.yml", &case_expecting("e.fails")),
                // The id is that of a rule in another file.
                ("f.yml", &rule_named("f.other")),
                ("f.test.yml", &case_expecting("b.none")),
            ]),
            [
                "a.yml: None: rule a.one has no case that expects a finding",
                "b.yml: None: rule b.none has no case that expects a finding",
                "c.yml: None: rule c.empty has no case that expects a finding",
                "d.yml: None: rule d.clean has no case that expects a finding",
                "f.yml: None: rule f.other has no case that expects a finding",
            ]
        );
    }

    #[test]
    fn a_file_that_cannot_be_used_is_one_error() {
        let errors = errors_in(&[
            // The fixture says what is wrong, and nobody knows what it expects.
            ("a.yml", &rule_named("a.a")),
            ("a.test.yml", "tests: ["),
            ("b.yml", "id: b.b"),
            ("b.test.yml", &case_expecting("b.b")),
            ("c.yml", "{id: c.c, check: {}}"),
            // A fixture belongs to it, so it is no other YAML.
            ("d.yml", "# later"),
            ("d.test.yml", &case_expecting("d.d")),
        ]);
        for (error, start) in errors.iter().zip([
            "a.test.yml: Some(\"<file>\"): fixture parse error: ",
            "b.test.yml: Some(\"<file>\"): rule load error: DIR",
            "c.yml: Some(\"<file>\"): rule load error: DIR",
            "d.test.yml: Some(\"<file>\"): rule load error: DIR",
        ]) {
            assert!(error.starts_with(start), "no {start:?}: {error}");
        }
        assert_eq!(errors.len(), 4, "{errors:?}");
    }

    #[test]
    fn yaml_with_a_check_or_a_match_and_one_more_key_holds_a_rule() {
        for text in [
            "{id: a, check: {}}",
            "{description: d, match: {}}",
            "{match: {}, check: {}}",
            "[1, {severity: x, match: a}]",
            "a: 1\n---\n- {id: a, check: 1}",
            "{id: a, id: b, check: 1}",
            "!rule {id: a, check: 1}",
            // The rule comes before what is wrong.
            "{id: a, check: 1}\n---\n[",
        ] {
            assert_eq!(YamlHolds::of(text.as_bytes()), YamlHolds::ARule, "{text}");
        }
        for text in [
            "id: a",
            "check: a",
            "{check: a, check: b}",
            "{id: a, description: d, severity: error}",
            "a: {id: a, check: 1}",
            "[[{id: a, check: 1}]]",
            "{1: a, [b]: c, id: a}",
            "[1, -1, 1.5, true, ~, a, !t x, 18446744073709551616, 0x1, .inf]",
            "",
            "# nothing",
            "~",
            "---\n",
            "a: 1\n---\n",
        ] {
            assert_eq!(YamlHolds::of(text.as_bytes()), YamlHolds::NoRule, "{text}");
        }
        for text in [
            &b"[\n---\n{id: a, check: 1}"[..],
            b"{id: a, check: 1",
            b"{{ if .Values.a }}\nb: 1\n{{ end }}",
            b"{id: a, check: \xff}",
            b"\xff\xfei\0d\0",
        ] {
            let holds = YamlHolds::of(text);
            assert!(matches!(holds, YamlHolds::Unreadable(_)), "{holds:?}");
        }
    }

    #[test]
    fn yaml_that_holds_no_rule_is_passed_over() {
        let errors = errors_in(&[
            ("compose.yml", "services: {a: {image: b}}"),
            (
                "hooks.yaml",
                "- {id: a, description: d, entry: e, language: system}",
            ),
            ("template.yaml", "{{ if .Values.a }}"),
            ("a.yml", &rule_named("a.a")),
        ]);
        assert_eq!(
            errors,
            ["a.yml: None: rule a.a has no case that expects a finding"]
        );
    }

    #[test]
    fn every_yaml_file_below_the_rules_of_a_project_has_to_load() {
        let (_t, dir) = tempdir_utf8();
        let rules = dir.join("sub").join(".dq").join("rules");
        std::fs::create_dir_all(&rules).expect("directory");
        std::fs::write(dir.join("out.yml"), b"id: \xff").expect("write");
        std::fs::write(rules.join("latin.yml"), b"id: \xff").expect("write");
        std::fs::write(rules.join("quote.yml"), "id: 'a").expect("write");
        std::fs::write(rules.join("typo.yml"), "{idd: a, chek: {}}").expect("write");
        for from in [&dir, &rules] {
            let outcomes = RuleTester::run_dir(from).expect("run");
            let files: Vec<_> = outcomes.iter().map(|o| o.file().file_name()).collect();
            let expected = ["latin.yml", "quote.yml", "typo.yml"].map(Some);
            assert_eq!(files, expected, "{from}: {outcomes:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn what_a_link_in_the_rules_of_a_project_leads_to_has_to_load() {
        let (_t, dir) = tempdir_utf8();
        std::fs::create_dir_all(dir.join(".dq/rules")).expect("directory");
        std::fs::create_dir(dir.join("shared")).expect("directory");
        std::fs::write(dir.join("shared/typo.yml"), "{idd: a, chek: {}}").expect("write");
        assert_eq!(RuleTester::run_dir(&dir).expect("run").len(), 0);
        std::os::unix::fs::symlink(dir.join("shared"), dir.join(".dq/rules/shared")).expect("link");
        assert_eq!(RuleTester::run_dir(&dir).expect("run").len(), 1);
    }

    #[test]
    fn rules_that_share_an_id_are_seen_each_by_its_own_finding() {
        let of =
            |format: &str| rule_named("a.a").replace("format: yaml", &format!("format: {format}"));
        let both = format!("{}---{}", of("yaml"), of("json"));
        let fires = |format: &str| {
            format!(
                "{{ name: c, format: {format}, input: '{{\"name\": \"\"}}', \
                 expected: {{ violations: [{{ rule: a.a }}] }} }}"
            )
        };
        let run = |cases: &str| {
            let fixture = format!("tests: [{cases}]");
            errors_in(&[("a.yml", &both), ("a.test.yml", &fixture)])
        };
        assert_eq!(
            run(&fires("yaml")),
            ["a.yml: None: rule a.a has no case that expects a finding"]
        );
        let cases = format!("{}, {}", fires("yaml"), fires("json"));
        assert_eq!(run(&cases), [""; 0]);
    }

    #[test]
    fn a_rule_is_not_seen_by_a_nested_one_with_its_id() {
        let rules = "
id: a.outer
description: d
severity: error
match: {format: yaml}
check:
  extract: '[{value: .a, format: \"json\", anchor: \"\"}]'
  message: m
  nested: {id: a.leaf, description: d, severity: error, match: {format: json}, check: {jq: '.[]', message: m}}
---
id: a.leaf
description: d
severity: error
match: {format: yaml}
check: {jq: 'select(.never)', message: m}
";
        let case = "tests: [{ name: c, input: 'a: \"[1]\"', \
                    expected: { violations: [{ rule: a.leaf }] } }]";
        assert_eq!(
            errors_in(&[("a.yml", rules), ("a.test.yml", case)]),
            ["a.yml: None: rule a.leaf has no case that expects a finding"]
        );
    }

    #[test]
    fn a_composite_is_seen_by_the_ids_its_findings_have() {
        let composite = "
id: a.outer
description: d
severity: error
match: {format: yaml}
check:
  extract: .
  message: m
  nested: {id: a.leaf, description: d, severity: error, match: {format: json}, check: {jq: ., message: m}}
";
        for (id, seen) in [
            ("a.leaf", true),
            ("a.outer.parse-failed", true),
            ("a.leaf.parse-failed", false),
            ("a.other", false),
        ] {
            let errors = errors_in(&[("a.yml", composite), ("a.test.yml", &case_expecting(id))]);
            assert_eq!(errors.is_empty(), seen, "{id}: {errors:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_cases_of_every_link_to_a_rule_file_count_together() {
        let (_t, dir) = tempdir_utf8();
        write_rule_and_fixture(
            &dir,
            &format!("{}---{}", rule_named("a.one"), rule_named("a.two")),
            &case_expecting("a.one"),
        );
        for (link, id) in [("x", Some("a.two")), ("y", None)] {
            std::fs::create_dir(dir.join(link)).expect("directory");
            std::os::unix::fs::symlink(
                dir.join("name-not-empty.yml"),
                dir.join(link).join("r.yml"),
            )
            .expect("link");
            if let Some(id) = id {
                std::fs::write(dir.join(link).join("r.test.yml"), case_expecting(id))
                    .expect("fixture");
            }
        }
        let outcomes = RuleTester::run_dir(&dir).expect("run");
        assert_eq!(outcomes.len(), 2, "{outcomes:?}");
        assert!(
            outcomes
                .iter()
                .all(|o| matches!(o, TestOutcome::Fail { .. }))
        );
    }

    #[test]
    fn yaml_and_json_inputs_read_as_check_reads_them() {
        let doc =
            parse_input("x: .nan\ny: 18446744073709551617\n", format_of("yaml")).expect("yaml");
        let value = doc.value();
        let dq_core::Value::Map(map) = value else {
            panic!("expected a map: {value:?}");
        };
        let x = map.get("x").and_then(dq_core::Value::non_finite_float);
        assert!(x.is_some_and(f64::is_nan), "{value:?}");
        assert_eq!(
            map.get("y"),
            Some(&dq_core::Value::BigInt("18446744073709551617".into()))
        );
        let doc = parse_input(r#"{"y": 18446744073709551617}"#, format_of("json")).expect("json");
        assert!(matches!(doc.value(), dq_core::Value::Map(map)
            if map.get("y") == Some(&dq_core::Value::BigInt("18446744073709551617".into()))));
        let err = parse_input("a: 1\n---\nb: 2\n", format_of("yaml")).expect_err("stream");
        assert!(
            err.contains("holds one document, this one holds 2"),
            "{err}"
        );
        let err = parse_input("a: [", format_of("yaml")).expect_err("broken");
        assert!(err.starts_with("yaml parse error: "), "{err}");
    }

    #[test]
    fn json_input_is_parsed_when_format_is_json() {
        let (_t, dir) = tempdir_utf8();
        let rule_yaml = r#"
id: test.name-not-empty
description: name must not be empty
severity: error
match:
  format: [yaml, json]
check:
  jq: 'select(.name == "") | .'
  message: 'name is empty'
"#;
        let fixture = r#"
tests:
  - name: json input fires
    format: json
    input: |
      {"name": ""}
    expected:
      violations:
        - rule: test.name-not-empty
"#;
        write_rule_and_fixture(&dir, rule_yaml, fixture);

        let outcomes = RuleTester::run_dir(&dir).expect("run");
        assert_eq!(outcomes.len(), 1);
        assert!(matches!(outcomes[0], TestOutcome::Pass { .. }));
    }

    /// Runs `cases`, the items of a `tests:` list, against `rule` and gives
    /// the outcome of each as `pass`, `fail` or the error text; not whether
    /// one expects a finding.
    fn outcomes_of(rule: &str, cases: &str) -> Vec<String> {
        let (_t, dir) = tempdir_utf8();
        write_rule_and_fixture(&dir, rule, &format!("tests:\n{cases}"));
        RuleTester::run_dir(&dir)
            .expect("run")
            .into_iter()
            .filter(|outcome| !matches!(outcome, TestOutcome::Error { name: None, .. }))
            .map(|outcome| match outcome {
                TestOutcome::Pass { .. } => "pass".to_owned(),
                TestOutcome::Fail { .. } => "fail".to_owned(),
                TestOutcome::Error { error, .. } => error,
            })
            .collect()
    }

    #[test]
    fn a_glob_is_tested_by_the_path_of_a_case() {
        let rule = RULE_NAME_NOT_EMPTY.replace(
            "format: yaml",
            "format: [json, yaml]\n  glob: 'k8s/**/*.yaml'",
        );
        let fires = "expected: { violations: [{ rule: test.name-not-empty }] }";
        let outcomes = outcomes_of(
            &rule,
            &format!(
                "  - {{ name: in, path: k8s/a/b.yaml, input: 'name: \"\"', {fires} }}\n  \
                 - {{ name: dot, path: ./k8s/b.yaml, input: 'name: \"\"', {fires} }}\n  \
                 - {{ name: out, path: other/b.yaml, input: 'name: \"\"', expected: {{}} }}\n  \
                 - {{ name: none, input: '{{}}', expected: {{}} }}\n"
            ),
        );
        assert_eq!(
            outcomes,
            [
                "pass",
                "pass",
                "pass",
                "the case needs a `path`: rule test.name-not-empty has match.glob \
                 'k8s/**/*.yaml', which would be matched against the name of the fixture file"
            ]
        );
    }

    #[test]
    fn a_case_with_a_bad_path_or_a_format_of_no_rule_is_an_error() {
        let case =
            |keys: &str| format!("  - {{ name: c, input: '{{}}', expected: {{}}, {keys} }}\n");
        let cases: String = [
            "path: ''",
            "path: ",
            "path: /etc/a.yaml",
            "path: a/../../b.yaml",
            "path: ./",
            "path: a.json",
            "format: json, path: a.yaml",
            "path: name.unknown",
            "format: json",
        ]
        .map(case)
        .concat();
        let rest = "the path of a case is relative, without '..'";
        assert_eq!(
            outcomes_of(RULE_NAME_NOT_EMPTY, &cases),
            [
                format!("path '' is empty: {rest}"),
                format!("path '' is empty: {rest}"),
                format!("path '/etc/a.yaml' is absolute: {rest}"),
                format!("path 'a/../../b.yaml' has a '..': {rest}"),
                format!("path './' names no file: {rest}"),
                "the case tests nothing: its format is json, match.format is yaml".to_owned(),
                "the case tests nothing: its format is json, match.format is yaml".to_owned(),
                "pass".to_owned(),
                "pass".to_owned(),
            ]
        );
    }

    /// Every `used` that is not among the `named`.
    const RULE_OVER_FILES: &str = r#"
id: t.over
description: d
severity: error
check:
  collect:
    named: {match: {format: yaml}, jq: '.names[]?'}
    used: {match: {format: json, glob: 'x/*'}, jq: .use, pointer: '"/use"'}
  jq: '[.named[].value] as $names | .used[] | select(.value as $v | $names | index([$v]) | not)'
  message: 'no {{ .value }}'
"#;

    #[test]
    fn a_rule_over_several_files_reads_all_the_files_of_a_case() {
        let files = "files: [{path: a.yaml, input: 'names: [n]'}, \
                     {path: x/b.json, input: \"{\\n\\\"use\\\": \\\"m\\\"}\"}, \
                     {path: c.toml, input: '= not read'}]";
        let at = |place: &str| {
            format!(
                "  - {{name: c, {files}, expected: {{violations: [{{rule: t.over{place}}}]}}}}\n"
            )
        };
        let one = "{path: x/b.json, input: '{\"use\": 1}'}";
        let cases = [
            at(", path: ./x/b.json, message_equals: no m"),
            at(", path: a.yaml"),
            format!("  - {{name: c, files: [{one}], expected: {{}}}}\n"),
            "  - {name: c, path: a.yaml, input: '{}', expected: {}}\n".to_owned(),
            "  - {name: c, input: '{}', expected: {}}\n".to_owned(),
        ];
        let missing = |source: &str| {
            format!(
                "the case tests nothing: source '{source}' of rule t.over got none of its files"
            )
        };
        assert_eq!(
            outcomes_of(RULE_OVER_FILES, &cases.concat()),
            [
                "pass".to_owned(),
                "fail".to_owned(),
                missing("named"),
                missing("used"),
                "the case needs `files` or a `path`: rule t.over compares files by their names"
                    .to_owned(),
            ]
        );
    }

    #[test]
    fn an_ordinary_rule_checks_each_of_the_files_of_a_case() {
        let case = |files: &str, expected: &str| {
            format!("  - {{name: c, files: [{files}], expected: {{violations: [{expected}]}}}}\n")
        };
        let bad = |path: &str| format!("{{path: {path}, input: 'name: \"\"'}}");
        let found = "{rule: test.name-not-empty, path: b.yaml}";
        let cases = [
            case(
                &format!("{{path: a.yaml, input: '{{}}'}}, {}", bad("b.yaml")),
                found,
            ),
            case(&format!("{}, {}", bad("a.yaml"), bad("b.yaml")), found),
            case(&format!("{}, {}", bad("a.yaml"), bad("./a.yaml")), ""),
            case(&format!("{}, {}", bad("a.yaml"), bad("b.json")), ""),
            case("", ""),
            case(
                "{path: a.yaml, input: '['}, {path: b.yaml, input: '{}'}",
                "",
            ),
        ];
        let outcomes = outcomes_of(RULE_NAME_NOT_EMPTY, &cases.concat());
        assert_eq!(outcomes[..2], ["pass", "fail"]);
        for (outcome, needle) in outcomes[2..].iter().zip([
            "'a.yaml' and './a.yaml'",
            "b.json: the case tests nothing",
            "holds no file",
            "a.yaml: ",
        ]) {
            assert!(outcome.contains(needle), "no {needle:?}: {outcome}");
        }
        assert_eq!(outcomes.len(), 6);
    }

    #[test]
    fn a_case_has_either_an_input_or_files() {
        for (keys, needle) in [
            ("", "case 'c' has neither `input` nor `files`"),
            ("files: [], input: a", "case 'c' has `files` and `input`"),
            ("files: [], path: a", "case 'c' has `files` and `path`"),
            (
                "files: [], format: yaml",
                "case 'c' has `files` and `format`",
            ),
        ] {
            let case = format!("  - {{name: c, expected: {{}}, {keys}}}\n");
            let outcomes = outcomes_of(RULE_NAME_NOT_EMPTY, &case);
            assert_eq!(outcomes.len(), 1);
            assert!(outcomes[0].contains(needle), "{keys}: {outcomes:?}");
        }
    }

    #[test]
    fn parent_rule_path_strips_test_suffixes() {
        assert_eq!(
            parent_rule_path(Utf8Path::new("/d/foo.test.yml")),
            Some(Utf8PathBuf::from("/d/foo.yml"))
        );
        assert_eq!(
            parent_rule_path(Utf8Path::new("/d/foo.test.yaml")),
            Some(Utf8PathBuf::from("/d/foo.yaml"))
        );
        assert_eq!(parent_rule_path(Utf8Path::new("/d/foo.yml")), None);
    }

    /// A rule that raises on a case's input fails the case even when the
    /// case expects no violation, naming the rule, the field and the jq
    /// error. Before, the runner counted the raised rule as zero
    /// violations and passed the case.
    #[test]
    fn rule_that_raises_fails_the_case() {
        let (_t, dir) = tempdir_utf8();
        let rule = r#"
id: test.spec-template
description: indexes spec as an object
severity: error
match:
  format: yaml
check:
  jq: '.spec.template | select(. == null)'
  message: no template
"#;
        let fixture = r#"
tests:
  - name: wrong-type spec
    input: |
      spec: x
    expected:
      violations: []
"#;
        write_rule_and_fixture(&dir, rule, fixture);

        let outcomes = RuleTester::run_dir(&dir).expect("run");
        assert_eq!(outcomes.len(), 2, "the second: no case expects a finding");
        match &outcomes[0] {
            TestOutcome::Fail {
                name,
                missing,
                extra,
                raised,
                ..
            } => {
                assert_eq!(name, "wrong-type spec");
                assert!(missing.is_empty() && extra.is_empty());
                assert_eq!(
                    raised,
                    &vec![
                        "rule=test.spec-template check.jq: jq runtime error: cannot index \"x\" with \"template\""
                            .to_owned()
                    ]
                );
            }
            other => panic!("expected Fail, got {other:?}"),
        }
    }

    #[test]
    fn run_std_runs_the_embedded_fixtures_of_a_namespace() {
        let outcomes = RuleTester::run_std("npm").expect("known namespace");
        assert!(!outcomes.is_empty());
        for outcome in &outcomes {
            match outcome {
                TestOutcome::Pass { fixture, .. } => {
                    assert!(fixture.as_str().starts_with("@std/npm/"), "{fixture}");
                }
                other => panic!("expected Pass, got {other:?}"),
            }
        }
    }

    #[test]
    fn run_std_rejects_an_unknown_namespace_with_suggestions() {
        match RuleTester::run_std("k8z") {
            Err(ExecError::UnknownRule { id, did_you_mean }) => {
                assert_eq!(id, "@std/k8z");
                assert_eq!(did_you_mean, vec!["@std/k8s".to_owned()]);
            }
            other => panic!("expected UnknownRule, got {other:?}"),
        }
    }
}
