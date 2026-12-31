//! The `path` of a fixture case, and a YAML document that holds a list of
//! rules, through the public `RuleTester` and `Evaluator`.

use camino::{Utf8Path, Utf8PathBuf};
use dq_exec::{Diagnostic, Evaluator, RuleSet, RuleSource, RuleTester, TestOutcome};
use pretty_assertions::assert_eq;
use tempfile::TempDir;

/// A rule `id` on `format`, with `extra` lines in its `match`, that reports
/// a document whose `name` is empty.
fn rule(id: &str, format: &str, extra: &str) -> String {
    format!(
        "id: {id}\ndescription: d\nseverity: error\nmatch:\n  format: {format}\n{extra}\
         check:\n  jq: 'select(.name == \"\")'\n  message: m\n"
    )
}

/// `rules` as one list.
fn list(rules: &[String]) -> String {
    rules
        .iter()
        .map(|r| format!("- {}\n", r.trim_end().replace('\n', "\n  ")))
        .collect()
}

/// `rules` as a `---` stream.
fn stream(rules: &[String]) -> String {
    rules.join("---\n")
}

/// Runs `cases`, the items of a `tests:` list, against the rule file `rules`
/// and gives each outcome as one line.
fn outcomes(rules: &str, cases: &[&str]) -> Vec<String> {
    let temp = TempDir::new().expect("tempdir");
    let dir = Utf8Path::from_path(temp.path()).expect("UTF-8 temp path");
    std::fs::write(dir.join("r.yml"), rules).expect("write rules");
    let cases: String = cases.iter().map(|c| format!("  - {{ {c} }}\n")).collect();
    std::fs::write(dir.join("r.test.yml"), format!("tests:\n{cases}")).expect("write fixture");
    RuleTester::run_dir(dir)
        .expect("run")
        .into_iter()
        .map(|outcome| match outcome {
            TestOutcome::Pass { .. } => "pass".to_owned(),
            TestOutcome::Fail {
                missing,
                extra,
                raised,
                ..
            } => format!("fail: missing {missing:?} extra {extra:?} raised {raised:?}"),
            TestOutcome::Error { error, .. } => error,
        })
        .collect()
}

const EMPTY_NAME: &str = "input: 'name: \"\"'";

fn case(keys: &str, violations: &[&str]) -> String {
    let violations: Vec<String> = violations
        .iter()
        .map(|id| format!("{{ rule: {id} }}"))
        .collect();
    format!(
        "name: c, {keys}, expected: {{ violations: [{}] }}",
        violations.join(", ")
    )
}

fn run_cases(rules: &str, cases: &[String]) -> Vec<String> {
    let cases: Vec<&str> = cases.iter().map(String::as_str).collect();
    outcomes(rules, &cases)
}

fn needs_path(id: &str, glob: &str) -> String {
    format!(
        "the case needs a `path`: rule {id} has match.glob '{glob}', which would be matched \
         against the name of the fixture file"
    )
}

fn tests_nothing(format: &str, of_rules: &str) -> String {
    format!("the case tests nothing: its format is {format}, match.format is {of_rules}")
}

#[test]
fn format_of_a_case_wins_over_the_one_its_path_implies() {
    let rules = stream(&[rule("t.json", "json", ""), rule("t.yaml", "yaml", "")]);
    let got = run_cases(
        &rules,
        &[
            case(
                &format!("path: a.json, format: yaml, {EMPTY_NAME}"),
                &["t.yaml"],
            ),
            // The path alone implies the format, over the first rule's.
            case("path: a.yaml, input: '{\"name\": \"\"}'", &["t.yaml"]),
            case("path: a.json, input: '{\"name\": \"\"}'", &["t.json"]),
        ],
    );
    assert_eq!(got, ["pass", "pass", "pass"]);
}

#[test]
fn a_path_that_implies_no_format_takes_the_first_of_match_format() {
    let rules = stream(&[rule("t.json", "json", ""), rule("t.yaml", "yaml", "")]);
    let got = run_cases(
        &rules,
        &[
            case(
                "path: deploy/Thingfile, input: '{\"name\": \"\"}'",
                &["t.json"],
            ),
            case("path: a.yaml, input: '{\"name\": \"\"}'", &["t.yaml"]),
        ],
    );
    assert_eq!(got, ["pass", "pass"]);
}

#[test]
fn a_path_with_a_format_no_rule_takes_is_an_error_and_no_path_is_not() {
    let rules = rule("t.yaml", "yaml", "");
    let got = run_cases(
        &rules,
        &[
            case("path: Dockerfile, input: 'FROM a:1'", &[]),
            case("path: a.yaml, format: json, input: '{}'", &[]),
            case("format: json, input: '{\"name\": \"\"}'", &[]),
            case(EMPTY_NAME, &["t.yaml"]),
        ],
    );
    assert_eq!(
        got,
        [
            tests_nothing("dockerfile", "yaml"),
            tests_nothing("json", "yaml"),
            "pass".to_owned(),
            "pass".to_owned()
        ]
    );
}

/// Each string of `items`, reparsed as YAML.
const EXTRACT: &str = "[.items[] | {value: ., format: \"yaml\", anchor: \"\"}]";

#[test]
fn a_glob_of_a_nested_rule_needs_a_path() {
    let inner = rule("t.inner", "yaml", "  glob: 'k8s/*.yaml'\n");
    let inner: String = inner.lines().map(|l| format!("    {l}\n")).collect();
    let rules = format!(
        "id: t.outer\ndescription: d\nseverity: error\nmatch:\n  format: yaml\ncheck:\n  \
         extract: '{EXTRACT}'\n  message: outer\n  nested:\n{inner}"
    );
    let input = r#"input: 'items: ["name: \"\""]'"#;
    let got = run_cases(
        &rules,
        &[
            case(input, &[]),
            case(&format!("path: k8s/a.yaml, {input}"), &["t.inner"]),
            case(&format!("path: other/a.yaml, {input}"), &[]),
        ],
    );
    assert_eq!(
        got,
        [
            needs_path("t.inner", "k8s/*.yaml"),
            "pass".to_owned(),
            "pass".to_owned()
        ]
    );
}

#[test]
fn a_case_needs_a_path_only_when_a_globbed_rule_takes_its_format() {
    let rules = list(&[
        rule("t.plain", "json", ""),
        rule("t.globbed", "yaml", "  glob: 'k8s/*.yaml'\n"),
    ]);
    let got = run_cases(
        &rules,
        &[
            case(&format!("format: yaml, {EMPTY_NAME}"), &[]),
            case("format: json, input: '{\"name\": \"\"}'", &["t.plain"]),
            case(&format!("path: k8s/a.yaml, {EMPTY_NAME}"), &["t.globbed"]),
        ],
    );
    assert_eq!(
        got,
        [
            needs_path("t.globbed", "k8s/*.yaml"),
            "pass".to_owned(),
            "pass".to_owned()
        ]
    );
}

fn load(yaml: &str) -> RuleSet {
    RuleSet::from_str(yaml, RuleSource::Inline).expect("rules load")
}

fn findings(set: RuleSet, input: &serde_json::Value) -> Vec<Diagnostic> {
    let ir = dq_core::OwnedIr::new(
        dq_core::Value::from_serde_json(input),
        dq_core::ProvenanceMap::new(),
        dq_core::FormatTag::Yaml,
    );
    Evaluator::new(vec![set])
        .expect("evaluator builds")
        .evaluate_file(&Utf8PathBuf::from("a.yaml"), &ir.to_borrowed(), "yaml")
}

fn shown(diagnostics: &[Diagnostic]) -> Vec<String> {
    diagnostics
        .iter()
        .map(|d| d.to_serde_json().to_string())
        .collect()
}

#[test]
fn a_list_a_stream_and_a_mix_give_the_same_rules_and_findings() {
    // Out of alphabetical order, so that the order is that of the file.
    let [c, a, b] = ["t.c", "t.a", "t.b"].map(|id| rule(id, "yaml", ""));
    let input = serde_json::json!({ "name": "" });
    let as_stream = stream(&[c.clone(), a.clone(), b.clone()]);
    let expected = shown(&findings(load(&as_stream), &input));
    assert_eq!(expected.len(), 3, "{expected:?}");

    for yaml in [
        as_stream,
        list(&[c.clone(), a.clone(), b.clone()]),
        stream(&[list(&[c.clone(), a.clone()]), b.clone()]),
        stream(&[c.clone(), list(&[a.clone(), b.clone()])]),
        stream(&[list(&[c]), list(&[a]), list(&[b])]),
    ] {
        let ids: Vec<String> = load(&yaml).rules.iter().map(|r| r.id.clone()).collect();
        assert_eq!(ids, ["t.c", "t.a", "t.b"], "{yaml}");
        assert_eq!(shown(&findings(load(&yaml), &input)), expected, "{yaml}");
    }
}

#[test]
fn an_alias_reaches_an_anchor_in_an_earlier_item_of_its_list() {
    let yaml = "- id: t.first\n  description: d\n  severity: error\n  match: &m { format: yaml }\n  \
                check: &c { jq: 'select(.name == \"\")', message: shared }\n\
                - id: t.second\n  description: d\n  severity: error\n  match: *m\n  check: *c\n";
    let got: Vec<(String, String)> = findings(load(yaml), &serde_json::json!({ "name": "" }))
        .into_iter()
        .map(|d| (d.rule_id, d.message))
        .collect();
    assert_eq!(
        got,
        [
            ("t.first".to_owned(), "shared".to_owned()),
            ("t.second".to_owned(), "shared".to_owned())
        ]
    );
}

#[test]
fn a_nested_schema_in_a_list_keeps_the_literals_of_its_numbers() {
    // `const` is past what an `f64` tells apart from the input below it.
    let composite = "id: t.big\ndescription: d\nseverity: error\nmatch: { format: yaml }\n\
                     check:\n  extract: '{EXTRACT}'\n  message: outer\n  nested:\n    id: t.inner\n    \
                     description: d\n    severity: error\n    match: { format: yaml }\n    check:\n      \
                     schema:\n        properties:\n          n: { const: 18446744073709551617 }\n"
        .replace("{EXTRACT}", EXTRACT);
    let cases = [
        r#"name: off by one, input: 'items: ["n: 18446744073709551616"]', expected: { violations: [{ rule: t.inner, message_contains: '18446744073709551617' }] }"#,
        r#"name: equal, input: 'items: ["n: 18446744073709551617"]', expected: {}"#,
    ];
    for rules in [
        composite.clone(),
        list(&[rule("t.other", "yaml", ""), composite.clone()]),
        stream(&[rule("t.other", "yaml", ""), list(&[composite])]),
    ] {
        let mut cases = cases.to_vec();
        if rules.contains("t.other") {
            cases.push(
                r#"name: other, input: '{name: "", items: []}', expected: { violations: [{ rule: t.other }] }"#,
            );
        }
        assert_eq!(
            outcomes(&rules, &cases),
            vec!["pass"; cases.len()],
            "{rules}"
        );
    }
}

#[test]
fn a_glob_needs_no_path_in_a_format_no_rule_takes() {
    let globbed = |id: &str| rule(id, "yaml", "  glob: 'k8s/*.yaml'\n");
    let inner: String = globbed("t.inner")
        .lines()
        .map(|l| format!("    {l}\n"))
        .collect();
    let nested = format!(
        "id: t.outer\ndescription: d\nseverity: error\nmatch:\n  format: yaml\ncheck:\n  \
         extract: '{EXTRACT}'\n  message: outer\n  nested:\n{inner}"
    );
    let foreign = case("format: json, input: '{}'", &[]);
    let fires = |ids: &[&str]| case(&format!("path: k8s/a.yaml, {EMPTY_NAME}"), ids);
    let item_fires = case(
        "path: k8s/a.yaml, input: 'items: [\"name: \\\"\\\"\"]'",
        &["t.inner"],
    );
    let got: Vec<(&str, Vec<String>)> = [
        ("one globbed rule", globbed("t.one"), fires(&["t.one"])),
        (
            "two globbed rules",
            list(&[globbed("t.one"), globbed("t.two")]),
            fires(&["t.one", "t.two"]),
        ),
        ("a nested glob", nested, item_fires),
    ]
    .into_iter()
    .map(|(what, rules, fires)| (what, run_cases(&rules, &[foreign.clone(), fires])))
    .collect();
    let pass = || vec!["pass".to_owned(), "pass".to_owned()];
    assert_eq!(
        got,
        [
            ("one globbed rule", pass()),
            ("two globbed rules", pass()),
            ("a nested glob", pass())
        ]
    );
}

#[test]
fn a_format_no_rule_takes_is_refused_before_the_input_of_a_path_is_read() {
    let rules = rule("t.yaml", "yaml", "");
    let got = run_cases(
        &rules,
        &[
            case("path: Dockerfile, input: 'kind: Pod'", &[]),
            case("path: a.toml, input: 'a = 1'", &[]),
            case("path: a.yaml, input: '{\"name\": \"\"}'", &["t.yaml"]),
        ],
    );
    assert_eq!(
        got,
        [
            tests_nothing("dockerfile", "yaml"),
            tests_nothing("toml", "yaml"),
            "pass".to_owned()
        ]
    );
}

#[test]
fn a_broken_input_in_a_format_a_rule_takes_reports_its_parse_error() {
    let rules = rule("t.json", "json", "");
    let got = run_cases(
        &rules,
        &[
            case("path: a.json, input: '{'", &[]),
            case("path: b.json, input: '{\"name\": \"\"}'", &["t.json"]),
        ],
    );
    assert!(
        got.len() == 2 && got[0].starts_with("json parse error: ") && got[1] == "pass",
        "{got:?}"
    );
}
