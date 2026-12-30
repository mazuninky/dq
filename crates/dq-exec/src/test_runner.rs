//! `*.test.yml` fixture runner — `dq test`.
//!
//! [`RuleTester::run_dir`] walks a directory looking for `*.test.yml` /
//! `*.test.yaml` files, parses them as [`RuleTestFile`], and executes
//! each test case against the matching rule (a sibling `*.yml` file
//! with the same stem minus the `.test` suffix).
//! [`RuleTester::run_std`] does the same over the fixtures embedded in
//! `dq-lint` for one `@std/<namespace>` (`dq test @std/k8s`).
//!
//! The comparison policy is described in design D10: every expected
//! violation must match at least one actual diagnostic, and every actual
//! diagnostic must be matched by some expected entry. Order does not
//! matter; flexibility comes from `message_contains` /
//! `message_equals` / `line` / `path` filters in the expected entries.
//!
//! ## Format-input parsing scope
//!
//! The runner parses a fixture's `input:` text with dq's own reader for
//! the format, as `dq check` reads a file: `yaml`, `json`, `markdown`
//! (CommonMark + GFM AST), `hcl` (so the `@std/terraform` ruleset can ship
//! with co-located fixtures) and `dockerfile`. Any other format produces a
//! [`TestOutcome::Error`] with a "format not yet supported in test runner"
//! message — that message intentionally points future authors at the
//! `dq_core::by_name` registry, since adding a format here is a one-word
//! change.

use std::collections::BTreeMap;
use std::path::Path;

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use serde::Deserialize;

use crate::diagnostic::Diagnostic;
use crate::error::Result;
use crate::evaluator::{Evaluation, Evaluator};
use crate::over_files::{MissingFacts, RunOutcome, file_key};
use crate::rule::{Check, Rule, present};
use crate::rule_dir;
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
/// rule that takes its format has a `match.glob` or is over several files; or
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
    /// Raw input text, parsed according to `format`. Empty for a case with
    /// `files`.
    pub input: String,
    /// The files of a case that has several, in place of `path`, `input` and
    /// `format`. A rule over several files reads them all; any other checks
    /// each of them on its own.
    pub files: Option<Vec<RuleTestInput>>,
    /// Optional explicit format override. When `None`, the runner uses
    /// the format the name of `path` implies ([`dq_core::detect`]), else the
    /// first format declared in the rule's `match.format` list.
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
    /// error, missing rule file, unsupported format, etc. The `error`
    /// string carries a fixture-author-facing description.
    Error {
        /// Fixture file that produced this outcome.
        fixture: Utf8PathBuf,
        /// Test case name (or `"<file>"` when the failure happened
        /// before per-case parsing).
        name: String,
        /// Human-readable description of the runner-level failure.
        error: String,
    },
}

/// Stateless namespace for the runner.
#[derive(Debug, Clone, Copy)]
pub struct RuleTester;

impl RuleTester {
    /// Walk `dir` recursively, links followed, and execute every
    /// `*.test.yml` / `*.test.yaml` fixture found (in any case).
    ///
    /// # Errors
    ///
    /// - [`crate::ExecError::Io`] when the directory walk itself fails (e.g.
    ///   the directory doesn't exist, or a link in it named as a rule or a
    ///   fixture cannot be followed; see [`rule_dir::DanglingLinks::RefuseRules`]).
    ///   Per-fixture failures are reported as [`TestOutcome::Error`] entries
    ///   — they don't bubble up.
    pub fn run_dir(dir: &Utf8Path) -> Result<Vec<TestOutcome>> {
        // A fixture that several links lead to runs once per link: the rule
        // it tests is the one beside the link.
        let mut outcomes = Vec::new();
        for file in rule_dir::files_under(dir, rule_dir::DanglingLinks::RefuseRules)? {
            if let Some(fixture) = Utf8Path::from_path(&file.path)
                && rule_dir::is_fixture_file(fixture)
            {
                outcomes.extend(run_fixture(fixture, &file.location));
            }
        }
        Ok(outcomes)
    }

    /// Execute every fixture embedded for the standard rule namespace
    /// `namespace` (`"k8s"`, without the `@std/` prefix), in file-name
    /// order, against the embedded rules — what [`RuleTester::run_dir`]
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
        let mut fixtures: Vec<(&str, &str)> = dq_lint::std_test_files(namespace)
            .unwrap_or_default()
            .to_vec();
        fixtures.sort_unstable_by_key(|(name, _)| *name);
        let mut outcomes = Vec::new();
        for (name, text) in fixtures {
            let label = Utf8PathBuf::from(format!("{arg}/{name}"));
            outcomes.extend(run_std_fixture(namespace, &label, text));
        }
        Ok(outcomes)
    }
}

/// Run the fixture file at `location`, found as `fixture`, and emit one
/// [`TestOutcome`] per test case.
fn run_fixture(fixture: &Utf8Path, location: &Path) -> Vec<TestOutcome> {
    // 1. Locate the parent rule file (same stem minus `.test`).
    let Some(rule_path) = rule_dir::parent_rule_path(fixture) else {
        return file_error(
            fixture,
            format!("could not derive parent rule path from fixture: {fixture}"),
        );
    };
    let rule_location = location.with_file_name(rule_path.file_name().unwrap_or_default());
    if !rule_location.is_file() {
        return file_error(fixture, format!("rule file not found: {rule_path}"));
    }
    let fixture_yaml = match std::fs::read_to_string(location) {
        Ok(s) => s,
        Err(err) => return file_error(fixture, format!("failed to read fixture: {err}")),
    };
    run_fixture_text(fixture, &fixture_yaml, &rule_path, || {
        RuleSet::from_walked(&rule_path, &rule_location)
    })
}

/// Run one embedded `@std/<namespace>` fixture. `fixture` is the
/// `@std/<namespace>/<file>.test.yml` label outcomes carry; the rule is
/// the embedded sibling file, loaded as `RuleSource::Std` so a
/// `schema_file` resolves to the embedded sidecar, as in `dq lint`.
fn run_std_fixture(
    namespace: &'static str,
    fixture: &Utf8Path,
    fixture_yaml: &str,
) -> Vec<TestOutcome> {
    let Some(rule_path) = rule_dir::parent_rule_path(fixture) else {
        return file_error(
            fixture,
            format!("could not derive parent rule path from fixture: {fixture}"),
        );
    };
    let rule_name = rule_path.file_name().unwrap_or_default();
    let rule_text = dq_lint::std_rule_files(namespace)
        .unwrap_or_default()
        .iter()
        .find(|(name, _)| *name == rule_name)
        .map(|(_, text)| *text);
    let Some(rule_text) = rule_text else {
        return file_error(fixture, format!("rule file not found: {rule_path}"));
    };
    run_fixture_text(fixture, fixture_yaml, &rule_path, || {
        RuleSet::from_str(rule_text, RuleSource::Std(namespace))
    })
}

/// One [`TestOutcome::Error`] for a fixture that could not run at all.
fn file_error(fixture: &Utf8Path, error: String) -> Vec<TestOutcome> {
    vec![TestOutcome::Error {
        fixture: fixture.to_path_buf(),
        name: "<file>".to_owned(),
        error,
    }]
}

/// Parse `fixture_yaml`, load its rule with `load_rule` (`rule_path`
/// names it in errors) and run every case.
fn run_fixture_text(
    fixture: &Utf8Path,
    fixture_yaml: &str,
    rule_path: &Utf8Path,
    load_rule: impl FnOnce() -> Result<RuleSet>,
) -> Vec<TestOutcome> {
    // 2. Parse the fixture.
    let fixture_file: RuleTestFile = match serde_norway::from_str(fixture_yaml) {
        Ok(f) => f,
        Err(err) => return file_error(fixture, format!("fixture parse error: {err}")),
    };

    // 3. Load the rule and build a one-rule evaluator.
    let ruleset = match load_rule() {
        Ok(s) => s,
        Err(err) => return file_error(fixture, format!("rule load error: {err}")),
    };
    if ruleset.rules.is_empty() {
        return file_error(fixture, format!("rule file produced no rules: {rule_path}"));
    }
    let evaluator = match Evaluator::new(vec![ruleset.clone()]) {
        Ok(e) => e,
        Err(err) => return file_error(fixture, format!("rule compile error: {err}")),
    };
    // 4. Execute each test case.
    let mut outcomes = Vec::new();
    for case in fixture_file.tests {
        outcomes.push(run_case(fixture, &evaluator, &ruleset.rules, case));
    }
    outcomes
}

/// Execute one [`RuleTestCase`] against `evaluator`, which `rules` compiled
/// into.
fn run_case(
    fixture: &Utf8Path,
    evaluator: &Evaluator,
    rules: &[Rule],
    case: RuleTestCase,
) -> TestOutcome {
    let found =
        case_files(&case, rules).and_then(|files| evaluate_files(fixture, evaluator, &files));
    match found {
        Ok(actual) => compare(
            fixture.to_path_buf(),
            case.name,
            &case.expected.violations,
            &actual,
            case.files.is_some(),
        ),
        Err(error) => TestOutcome::Error {
            fixture: fixture.to_path_buf(),
            name: case.name,
            error,
        },
    }
}

/// One input of a case.
struct CaseFile<'a> {
    /// `None` is the path of the fixture file.
    path: Option<&'a Utf8Path>,
    format: String,
    input: &'a str,
    /// A rule takes the format. The input is not read otherwise: only a rule
    /// over several files has such a file, which it can but name.
    taken: bool,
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
) -> std::result::Result<Evaluation, String> {
    let mut all = Evaluation::default();
    let mut facts = evaluator.run_facts();
    for file in files {
        let mut gathered = facts.file(file.path.unwrap_or(fixture), &file.format);
        // Not every reader keeps the text, which says what lines there are.
        gathered.set_text(file.input.as_bytes());
        if file.taken {
            let doc = parse_input(file.input, &file.format).map_err(|err| match file.path {
                Some(path) if files.len() > 1 => format!("{path}: {err}"),
                _ => err,
            })?;
            // The document as the format's reader produced it, positions
            // included: where the reader records them (Dockerfile), a
            // `loc.pointer` resolves to the `line:col` `dq lint` reports, so a
            // fixture's `line:` holds; elsewhere (the span-less YAML and JSON
            // readers) it falls through to `(1, 1)`.
            // A case without a `path` runs under the fixture's, which the
            // `path` of an `except` entry is not about.
            let mut one = match file.path {
                Some(path) => evaluator.evaluate(path, &doc.as_ir(), &file.format),
                None => evaluator.evaluate_unnamed(fixture, &doc.as_ir(), &file.format),
            };
            all.diagnostics.append(&mut one.diagnostics);
            all.rule_errors.append(&mut one.rule_errors);
            all.rule_errors
                .append(&mut gathered.add_document(&doc.as_ir()));
        }
        facts.add(gathered);
    }
    for mut over_files in facts.evaluate() {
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
        all.diagnostics.append(&mut over_files.diagnostics);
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
    case: &'a RuleTestCase,
    rules: &[Rule],
) -> std::result::Result<Vec<CaseFile<'a>>, String> {
    let Some(files) = &case.files else {
        let path = case.path.as_deref();
        let format = input_format(path, case.format.as_deref(), rules)?;
        // Before the input is read, so a case no rule can apply to does not
        // fail on a reader that no rule asked for.
        check_case_tests_rules(path, &format, rules)?;
        return Ok(vec![CaseFile {
            path,
            format,
            input: &case.input,
            taken: true,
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
            check_case_tests_rules(Some(path), &format, rules)
                .map_err(|err| format!("{path}: {err}"))?;
        }
        inputs.push(CaseFile {
            path: Some(path),
            taken: rules.iter().any(|rule| takes(rule, &format)),
            format,
            input: &file.input,
        });
    }
    Ok(inputs)
}

/// The format to read an input at `path` in, `format` being the one it is
/// given.
///
/// # Errors
///
/// Those of [`check_case_path`].
fn input_format(
    path: Option<&Utf8Path>,
    format: Option<&str>,
    rules: &[Rule],
) -> std::result::Result<String, String> {
    if let Some(path) = path {
        check_case_path(path)?;
    }
    let implied = path.and_then(dq_core::detect);
    Ok(match (format, implied) {
        (Some(format), _) => format.to_owned(),
        (None, Some(implied)) => implied.name().to_owned(),
        (None, None) => rules
            .first()
            .and_then(|rule| rule.match_.format.first())
            .cloned()
            .unwrap_or_else(|| "yaml".to_owned()),
    })
}

/// Whether `rule`, or a source of it, reads files of the format `format`.
fn takes(rule: &Rule, format: &str) -> bool {
    rule.match_.takes_format(format)
}

fn is_over_files(rule: &Rule) -> bool {
    matches!(rule.check, Check::Collect { .. })
}

/// Refuse an input at `path`, read as `format`, that cannot test `rules`: it
/// has a path and no rule takes the format, or it has none and a rule that
/// takes the format has a `match.glob` to match one against, or is over
/// several files.
///
/// Without a path the format is one of the first rule or one the case
/// names; naming one no rule takes is how a fixture shows that
/// `match.format` leaves such a file alone, glob or not: the format is
/// matched before the glob.
fn check_case_tests_rules(
    path: Option<&Utf8Path>,
    format: &str,
    rules: &[Rule],
) -> std::result::Result<(), String> {
    if path.is_some() {
        if rules.iter().any(|rule| takes(rule, format)) {
            return Ok(());
        }
        let mut names: Vec<&str> = Vec::new();
        for name in rules.iter().flat_map(|rule| &rule.match_.format) {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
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
    let mut taking = rules.iter().filter(|rule| takes(rule, format));
    match taking.find_map(glob_of) {
        Some((id, glob)) => Err(format!(
            "the case needs a `path`: rule {id} has match.glob '{glob}', which would be matched \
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

/// The id and the `match.glob` of `rule`, or of the first rule `nested:` in
/// it that has one: a nested rule is matched against the same path.
fn glob_of(rule: &Rule) -> Option<(&str, &str)> {
    match (&rule.match_.glob, &rule.check) {
        (Some(glob), _) => Some((&rule.id, glob)),
        (None, Check::Composite { nested, .. }) => glob_of(nested),
        (None, _) => None,
    }
}

/// Parse a fixture's `input:` text under `format` with dq's own reader
/// for it ([`dq_core::by_name`]), so a fixture's input is the value
/// `dq check` sees in a file: a YAML `.nan` is a number, not `null`, and
/// `18446744073709551617` keeps its digits. `markdown` gives the AST
/// (CommonMark and GFM) the `@std/markdown` rules check; `hcl` and
/// `dockerfile` give their parsers' shapes, a Dockerfile with the
/// positions its instructions start at. A YAML stream of more than one
/// document, and a format the runner does not read, yield an
/// `Err(message)` for the caller to surface as a [`TestOutcome::Error`].
fn parse_input(input: &str, format: &str) -> std::result::Result<dq_core::Document, String> {
    const SUPPORTED: [&str; 5] = ["yaml", "json", "markdown", "hcl", "dockerfile"];
    if !SUPPORTED.contains(&format) {
        return Err(format!(
            "format not yet supported in test runner: {format} (supported: yaml, json, markdown, hcl, dockerfile; add it to SUPPORTED in test_runner::parse_input if dq_core::by_name reads it)",
        ));
    }
    let parser =
        dq_core::by_name(format).ok_or_else(|| format!("{format} format not registered"))?;
    let doc = parser.parse(input.as_bytes()).map_err(|err| {
        let place = err
            .place()
            .map(|(line, col)| format!(" (line {line}, column {col})"))
            .unwrap_or_default();
        format!("{format} parse error: {err}{place}")
    })?;
    if let Some(documents) = doc.values() {
        return Err(format!(
            "{format} parse error: a fixture input holds one document, this one holds {}",
            documents.len()
        ));
    }
    Ok(doc)
}

/// Compare what a case expects with what the rules found. The report names the
/// file of a finding when the case has `several_files`.
fn compare(
    fixture: Utf8PathBuf,
    name: String,
    expected: &[ExpectedViolation],
    evaluation: &Evaluation,
    several_files: bool,
) -> TestOutcome {
    let actual = &evaluation.diagnostics;
    let mut actual_matched = vec![false; actual.len()];
    let mut missing: Vec<String> = Vec::new();
    for exp in expected {
        let mut found = false;
        for (idx, diag) in actual.iter().enumerate() {
            if actual_matched[idx] {
                continue;
            }
            if matches_expected(exp, diag) {
                actual_matched[idx] = true;
                found = true;
                break;
            }
        }
        if !found {
            missing.push(describe_expected(exp));
        }
    }
    let extra: Vec<String> = actual
        .iter()
        .enumerate()
        .filter(|(i, _)| !actual_matched[*i])
        .map(|(_, d)| describe_actual(d, several_files))
        .collect();

    let raised: Vec<String> = evaluation
        .rule_errors
        .iter()
        .map(ToString::to_string)
        .collect();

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
    if let Some(path) = &exp.path {
        parts.push(format!("path={path}"));
    }
    parts.join(" ")
}

fn describe_actual(diag: &Diagnostic, with_path: bool) -> String {
    let path = match &diag.file {
        Some(path) if with_path => format!(" path={path}"),
        _ => String::new(),
    };
    format!(
        "rule={} message={:?} line={}{path}",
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
        assert_eq!(outcomes.len(), 1);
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
        let doc = parse_input("FROM alpine\nRUN [\"sh\"]\n", "dockerfile").expect("parse");
        let value = doc.value();
        assert_eq!(
            value.to_serde_json(),
            serde_json::json!([
                {"instruction": "FROM", "arguments": "alpine", "line": 1},
                {"instruction": "RUN", "arguments": ["sh"], "line": 2},
            ])
        );
        let err = parse_input("FOO x\n", "dockerfile").expect_err("unknown instruction");
        assert!(err.contains("dockerfile parse error"), "got: {err}");
        assert!(err.ends_with(" (line 1, column 1)"), "got: {err}");
        let err = parse_input("a: 1\nя: @\n", "yaml").expect_err("no token");
        assert_eq!(
            err,
            "yaml parse error: parse error: found character that cannot start any token, while \
             scanning for the next token (line 2, column 5)"
        );
    }

    #[test]
    fn unsupported_format_in_test_case_yields_error_outcome() {
        let (_t, dir) = tempdir_utf8();
        // Use a format that the test runner does NOT have a parse arm for.
        // M11 Phase 5 wired up `hcl`; pick something we have not extended
        // yet so the negative path stays exercised.
        let fixture = r#"
tests:
  - name: unsupported format
    format: ini
    input: ""
    expected:
      violations: []
"#;
        write_rule_and_fixture(&dir, RULE_NAME_NOT_EMPTY, fixture);

        let outcomes = RuleTester::run_dir(&dir).expect("run");
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0] {
            TestOutcome::Error { error, .. } => {
                assert!(
                    error.contains("not yet supported"),
                    "expected unsupported-format message, got: {error}",
                );
            }
            other => panic!("expected Error outcome, got {other:?}"),
        }
    }

    #[test]
    fn yaml_and_json_inputs_read_as_check_reads_them() {
        let doc = parse_input("x: .nan\ny: 18446744073709551617\n", "yaml").expect("yaml");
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
        let doc = parse_input(r#"{"y": 18446744073709551617}"#, "json").expect("json");
        assert!(matches!(doc.value(), dq_core::Value::Map(map)
            if map.get("y") == Some(&dq_core::Value::BigInt("18446744073709551617".into()))));
        let err = parse_input("a: 1\n---\nb: 2\n", "yaml").expect_err("stream");
        assert!(
            err.contains("holds one document, this one holds 2"),
            "{err}"
        );
        let err = parse_input("a: [", "yaml").expect_err("broken");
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
    /// each outcome as `pass`, `fail` or the error text.
    fn outcomes_of(rule: &str, cases: &str) -> Vec<String> {
        let (_t, dir) = tempdir_utf8();
        write_rule_and_fixture(&dir, rule, &format!("tests:\n{cases}"));
        RuleTester::run_dir(&dir)
            .expect("run")
            .into_iter()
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
        assert_eq!(outcomes.len(), 1);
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
