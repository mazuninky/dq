//! `dq test` reports a rule no case expects a finding of, as an error of the
//! rule file.

mod scratch;

use pretty_assertions::assert_eq;
use scratch::{Run, Scratch};
use serde_json::Value;

/// A rule `id` that reports a YAML document with `bad`.
fn rule(id: &str) -> String {
    format!(
        "{{id: {id}, description: d, severity: error, match: {{format: yaml}}, \
         check: {{jq: 'select(.bad == true)', message: m}}}}\n"
    )
}

const CLEAN: &str =
    "  - name: clean\n    input: \"bad: false\"\n    expected:\n      violations: []\n";

/// A case on `bad: true` expecting one finding of each of `ids`.
fn fires(name: &str, ids: &[&str]) -> String {
    let expected: Vec<String> = ids.iter().map(|id| format!("{{rule: {id}}}")).collect();
    format!(
        "  - name: {name}\n    input: \"bad: true\"\n    expected:\n      violations: [{}]\n",
        expected.join(", ")
    )
}

fn tests(cases: &[&str]) -> String {
    format!("tests:\n{}", cases.concat())
}

fn unproven(file: &str, id: &str) -> String {
    format!("ERROR {file}: rule {id} has no case that expects a finding")
}

fn run_set(files: &[(&str, &str)]) -> Run {
    Scratch::new(files).run(&["test", "set"])
}

/// The exit code, the lines of stdout in any order, and the summary last.
#[track_caller]
fn reports(run: &Run, code: i32, lines: &[String], summary: [usize; 3]) {
    let [passed, failed, errored] = summary;
    let total = passed + failed + errored;
    let summary =
        format!("summary: {passed} passed, {failed} failed, {errored} errored, {total} total");
    let mut got: Vec<&str> = run.stdout.lines().collect();
    let last = got.pop().unwrap_or_default();
    got.sort_unstable();
    let mut want: Vec<&str> = lines.iter().map(String::as_str).collect();
    want.sort_unstable();
    assert_eq!(
        (got, last, run.code),
        (want, summary.as_str(), code),
        "stderr: {}",
        run.stderr
    );
}

#[test]
fn a_rule_without_a_fixture_is_an_error() {
    let run = run_set(&[("set/r.yml", &rule("t.a"))]);
    reports(&run, 4, &[unproven("set/r.yml", "t.a")], [0, 0, 1]);
}

#[test]
fn a_rule_with_a_firing_case_passes() {
    let run = run_set(&[
        ("set/r.yml", &rule("t.a")),
        ("set/r.test.yml", &tests(&[&fires("one", &["t.a"]), CLEAN])),
    ]);
    reports(
        &run,
        0,
        &[
            "ok set/r.test.yml: one".to_owned(),
            "ok set/r.test.yml: clean".to_owned(),
        ],
        [2, 0, 0],
    );
}

#[test]
fn an_empty_list_of_cases_proves_nothing() {
    let run = run_set(&[
        ("set/r.yml", &rule("t.a")),
        ("set/r.test.yml", "tests: []\n"),
    ]);
    reports(&run, 4, &[unproven("set/r.yml", "t.a")], [0, 0, 1]);
}

#[test]
fn clean_cases_alone_prove_nothing() {
    let run = run_set(&[
        ("set/r.yml", &rule("t.a")),
        ("set/r.test.yml", &tests(&[CLEAN])),
    ]);
    reports(
        &run,
        4,
        &[
            "ok set/r.test.yml: clean".to_owned(),
            unproven("set/r.yml", "t.a"),
        ],
        [1, 0, 1],
    );
}

#[test]
fn each_rule_of_a_file_needs_its_own_finding() {
    let list = format!("- {}- {}", rule("t.a"), rule("t.b"));
    let stream = format!("{}---\n{}", rule("t.a"), rule("t.b"));
    for rules in [list, stream] {
        // Both rules report `bad: true`, the case names both.
        let run = run_set(&[
            ("set/r.yml", &rules),
            ("set/r.test.yml", &tests(&[&fires("both", &["t.a", "t.b"])])),
        ]);
        reports(&run, 0, &["ok set/r.test.yml: both".to_owned()], [1, 0, 0]);

        // Only `t.a` is expected, so the case fails on the finding of `t.b`.
        let run = run_set(&[
            ("set/r.yml", &rules),
            ("set/r.test.yml", &tests(&[&fires("one", &["t.a"])])),
        ]);
        assert_eq!(run.code, 4, "{}", run.stderr);
        assert!(
            run.stdout.contains(&unproven("set/r.yml", "t.b")),
            "{rules}\n{}",
            run.stdout
        );
        assert!(
            !run.stdout.contains("rule t.a has no case"),
            "{}",
            run.stdout
        );
        assert!(
            run.stdout
                .ends_with("summary: 0 passed, 1 failed, 1 errored, 2 total\n"),
            "{}",
            run.stdout
        );
    }
}

#[test]
fn a_finding_of_a_rule_in_another_file_proves_nothing() {
    let run = run_set(&[
        ("set/a.yml", &rule("t.a")),
        ("set/a.test.yml", &tests(&[&fires("one", &["t.a"])])),
        ("set/b.yml", &rule("t.b")),
    ]);
    reports(
        &run,
        4,
        &[
            "ok set/a.test.yml: one".to_owned(),
            unproven("set/b.yml", "t.b"),
        ],
        [1, 0, 1],
    );
}

/// A rule that reads the items of `.docs` as YAML, `nested` on each.
fn composite(id: &str, nested: &str) -> String {
    format!(
        "{{id: {id}, description: d, severity: error, match: {{format: yaml}}, check: \
         {{extract: '[.docs[] | {{value: ., format: \"yaml\", anchor: \"/docs\"}}]', \
         nested: {}, message: outer}}}}\n",
        nested.trim_end()
    )
}

fn composite_case(doc: &str, expected: &str) -> String {
    let input =
        serde_json::to_string(&format!("docs: [{}]", serde_json::json!(doc))).expect("a string");
    format!("  - name: one\n    input: {input}\n    expected:\n      violations: [{expected}]\n")
}

#[test]
fn a_composite_rule_is_proved_by_its_nested_rule_or_a_parse_failure() {
    let outer = composite("t.outer", &rule("t.inner"));
    for (doc, expected) in [
        ("bad: true", "{rule: t.inner}"),
        ("a: [", "{rule: t.outer.parse-failed}"),
    ] {
        let case = composite_case(doc, expected);
        let run = run_set(&[("set/r.yml", &outer), ("set/r.test.yml", &tests(&[&case]))]);
        reports(&run, 0, &["ok set/r.test.yml: one".to_owned()], [1, 0, 0]);
    }

    let case = composite_case("bad: false", "");
    let run = run_set(&[("set/r.yml", &outer), ("set/r.test.yml", &tests(&[&case]))]);
    reports(
        &run,
        4,
        &[
            "ok set/r.test.yml: one".to_owned(),
            unproven("set/r.yml", "t.outer"),
        ],
        [1, 0, 1],
    );
}

#[test]
fn a_composite_rule_is_proved_by_a_rule_two_levels_down() {
    let middle = format!(
        "{{id: t.middle, description: d, severity: error, match: {{format: yaml}}, check: \
         {{extract: '[{{value: \"bad: true\", format: \"yaml\", anchor: \"\"}}]', \
         nested: {}, message: middle}}}}",
        rule("t.leaf").trim_end()
    );
    let outer = composite("t.outer", &middle);
    let case = composite_case("x: 1", "{rule: t.leaf}");
    let run = run_set(&[("set/r.yml", &outer), ("set/r.test.yml", &tests(&[&case]))]);
    reports(&run, 0, &["ok set/r.test.yml: one".to_owned()], [1, 0, 0]);
}

/// A case that expects a finding and does not get it says so itself.
#[test]
fn a_failing_or_erroring_case_that_expects_a_finding_is_one_failure() {
    let case = "  - name: one\n    input: \"bad: false\"\n    expected:\n      \
                violations: [{rule: t.a}]\n";
    let run = run_set(&[
        ("set/r.yml", &rule("t.a")),
        ("set/r.test.yml", &tests(&[case])),
    ]);
    reports(
        &run,
        4,
        &[
            "FAIL set/r.test.yml: one".to_owned(),
            "  missing: rule=t.a".to_owned(),
        ],
        [0, 1, 0],
    );

    let case =
        "  - name: one\n    input: \"a: [\"\n    expected:\n      violations: [{rule: t.a}]\n";
    let run = run_set(&[
        ("set/r.yml", &rule("t.a")),
        ("set/r.test.yml", &tests(&[case])),
    ]);
    assert_eq!(run.code, 4, "{}", run.stderr);
    assert!(!run.stdout.contains("has no case"), "{}", run.stdout);
    assert!(
        run.stdout
            .ends_with("summary: 0 passed, 0 failed, 1 errored, 1 total\n"),
        "{}",
        run.stdout
    );
}

#[test]
fn a_rule_file_that_does_not_load_is_an_error() {
    let broken = "id: t.broken\ndescription: d\ncheck: 1\n";
    let good = tests(&[&fires("one", &["t.a"])]);
    for fixture in [None, Some(tests(&[&fires("one", &["t.broken"])]))] {
        let scratch = Scratch::new(&[
            ("set/a.yml", &rule("t.a")),
            ("set/a.test.yml", &good),
            ("set/broken.yml", broken),
        ]);
        if let Some(fixture) = &fixture {
            scratch.write("set/broken.test.yml", fixture);
        }
        let run = scratch.run(&["test", "set"]);
        assert_eq!(run.code, 4, "{fixture:?}: {}{}", run.stdout, run.stderr);
        assert!(run.stdout.contains("set/broken.yml"), "{}", run.stdout);
        // One error, however the file is reached; the rest still runs.
        assert!(
            run.stdout
                .ends_with("summary: 1 passed, 0 failed, 1 errored, 2 total\n"),
            "{fixture:?}: {}",
            run.stdout
        );
    }
}

#[test]
fn rule_files_of_nested_directories_are_looked_at() {
    let run = run_set(&[
        ("set/a.yml", &rule("t.a")),
        ("set/a.test.yml", &tests(&[&fires("one", &["t.a"])])),
        ("set/x/y/b.yml", &rule("t.b")),
        ("set/x/c.YAML", &rule("t.c")),
        ("set/x/notes.txt", "not a rule"),
    ]);
    reports(
        &run,
        4,
        &[
            "ok set/a.test.yml: one".to_owned(),
            unproven("set/x/y/b.yml", "t.b"),
            unproven("set/x/c.YAML", "t.c"),
        ],
        [1, 0, 2],
    );
}

#[test]
fn a_directory_with_neither_rules_nor_fixtures_stays_invalid_input() {
    let scratch = Scratch::new(&[("set/notes.txt", "none yet")]);
    std::fs::create_dir(scratch.path("empty")).expect("mkdir");
    for dir in ["set", "empty"] {
        let run = scratch.run(&["test", dir]);
        assert_eq!((run.code, run.stdout.as_str()), (6, ""), "{}", run.stderr);
        assert!(run.stderr.contains(dir), "{}", run.stderr);
    }
}

#[test]
fn json_and_tap_hold_the_rule_nobody_saw_fire() {
    let scratch = Scratch::new(&[
        ("set/r.yml", &rule("t.a")),
        ("set/r.test.yml", &tests(&[CLEAN])),
    ]);
    let sentence = "rule t.a has no case that expects a finding";

    let run = scratch.run(&["-F", "json", "test", "set"]);
    assert_eq!(run.code, 4, "{}", run.stderr);
    let report: Value = serde_json::from_str(&run.stdout).expect("JSON");
    let results = report["results"].as_array().expect("results");
    assert_eq!(results.len(), 2, "{report}");
    let errors: Vec<&Value> = results.iter().filter(|r| r["outcome"] == "error").collect();
    assert_eq!(errors.len(), 1, "{report}");
    assert_eq!(errors[0]["fixture"], "set/r.yml", "{report}");
    assert!(errors[0].to_string().contains(sentence), "{report}");

    let run = scratch.run(&["-F", "tap", "test", "set"]);
    assert_eq!(run.code, 4, "{}", run.stderr);
    assert!(
        run.stdout.starts_with("TAP version 13\n1..2\n"),
        "{}",
        run.stdout
    );
    let not_ok: Vec<&str> = run
        .stdout
        .lines()
        .filter(|line| line.starts_with("not ok "))
        .collect();
    assert_eq!(not_ok.len(), 1, "{}", run.stdout);
    assert!(not_ok[0].contains("set/r.yml"), "{}", run.stdout);
    assert!(run.stdout.contains(sentence), "{}", run.stdout);
}

/// YAML that is no rule, as it has neither `check` nor `match` beside another
/// of the keys of a rule: data, a workflow, the hooks of pre-commit, lists and
/// mappings with `id`, `description` or `severity`, a scalar.
const ORDINARY: [(&str, &str); 11] = [
    ("data.yaml", "kind: Thing\n"),
    ("ci.yml", "on: [push]\njobs: {build: {runs-on: x}}\n"),
    (
        ".pre-commit-hooks.yaml",
        include_str!("../../../.pre-commit-hooks.yaml"),
    ),
    ("described.yaml", "id: 7\ndescription: d\n"),
    ("rated.yaml", "- {id: a, severity: error}\n"),
    ("items.yaml", "- {id: 1, name: a}\n- {description: b}\n"),
    ("stream.yaml", "description: a\n---\nseverity: high\n"),
    ("only-check.yaml", "check: nightly\nname: n\n"),
    ("only-match.yaml", "match: {team: a}\n"),
    (
        "typo.yaml",
        "id: t.typo\nseverity: error\nchek: {jq: ., message: m}\n",
    ),
    ("scalar.yaml", "just text\n"),
];

/// Files that cannot be read as YAML, and one whose keys are all misspelled.
const UNREADABLE: [(&str, &[u8]); 3] = [
    ("utf16.yaml", b"\xff\xfei\x00d\x00:\x00 \x00a\x00\n\x00"),
    ("latin1.yaml", b"id: t.x\ndescription: caf\xe9\n"),
    ("quote.yaml", b"id: t.x\ndescription: \"open\n"),
];

const MISSPELLED: (&str, &[u8]) = (
    "misspelled.yaml",
    b"idd: t.x\ndescripton: d\nseverty: error\nmach: {}\nchek: {}\n",
);

fn write_bytes(scratch: &Scratch, path: &str, bytes: &[u8]) {
    let path = scratch.path(path);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    std::fs::write(path, bytes).expect("write");
}

#[test]
fn every_yaml_file_below_dq_rules_has_to_load() {
    let good = tests(&[&fires("one", &["t.a"])]);
    for (name, bytes) in UNREADABLE.into_iter().chain([MISSPELLED]) {
        let scratch = Scratch::new(&[
            (".dq/rules/a.yml", &rule("t.a")),
            (".dq/rules/a.test.yml", &good),
        ]);
        write_bytes(&scratch, &format!(".dq/rules/deep/{name}"), bytes);
        for dir in [".", ".dq", ".dq/rules"] {
            let run = scratch.run(&["test", dir]);
            assert_eq!(run.code, 4, "{name} {dir}: {}{}", run.stdout, run.stderr);
            assert!(run.stdout.contains(name), "{name} {dir}: {}", run.stdout);
            assert!(
                run.stdout
                    .ends_with("summary: 1 passed, 0 failed, 1 errored, 2 total\n"),
                "{name} {dir}: {}",
                run.stdout
            );
        }
    }
}

#[test]
fn unreadable_files_elsewhere_are_passed_over_with_one_warning() {
    let scratch = Scratch::new(&[
        ("set/a.yml", &rule("t.a")),
        ("set/a.test.yml", &tests(&[&fires("one", &["t.a"])])),
    ]);
    for (name, bytes) in UNREADABLE.into_iter().chain([MISSPELLED]) {
        write_bytes(&scratch, &format!("set/{name}"), bytes);
    }

    let run = scratch.run(&["test", "set"]);
    reports(&run, 0, &["ok set/a.test.yml: one".to_owned()], [1, 0, 0]);
    let warnings: Vec<&str> = run.stderr.lines().collect();
    assert_eq!(warnings.len(), 1, "{}", run.stderr);
    assert!(warnings[0].starts_with("WARN "), "{}", run.stderr);
    assert!(
        warnings[0]
            .split_whitespace()
            .any(|word| word == UNREADABLE.len().to_string()),
        "{}",
        run.stderr
    );

    let verbose = scratch.run(&["-v", "test", "set"]);
    assert_eq!(verbose.code, 0, "{}", verbose.stderr);
    for (name, _) in UNREADABLE {
        assert!(verbose.stderr.contains(name), "{name}: {}", verbose.stderr);
    }

    // The exit code is that of the rest.
    scratch.write("set/b.yml", &rule("t.b"));
    let run = scratch.run(&["test", "set"]);
    reports(
        &run,
        4,
        &[
            "ok set/a.test.yml: one".to_owned(),
            unproven("set/b.yml", "t.b"),
        ],
        [1, 0, 1],
    );
}

/// A rule `id` on documents of `format` that reports one with `key: true`.
fn keyed(id: &str, format: &str, key: &str) -> String {
    format!(
        "{{id: {id}, description: d, severity: error, match: {{format: {format}}}, \
         check: {{jq: 'select(.{key} == true)', message: m}}}}\n"
    )
}

/// A case on `input` of `format` that expects one finding of `t.a`.
fn case_of(name: &str, format: &str, input: &str) -> String {
    format!(
        "  - name: {name}\n    format: {format}\n    input: '{input}'\n    expected:\n      \
         violations: [{{rule: t.a}}]\n"
    )
}

#[test]
fn rules_of_one_id_need_a_finding_each() {
    let composite = format!(
        "{{id: t.outer, description: d, severity: error, match: {{format: yaml}}, check: \
         {{extract: '[select(.embedded != null) | {{value: .embedded, format: \"yaml\", \
         anchor: \"\"}}]', nested: {}, message: outer}}}}\n",
        keyed("t.a", "yaml", "bad").trim_end()
    );
    for (rules, unfired, first, second) in [
        (
            format!(
                "- {}- {}",
                keyed("t.a", "yaml", "bad"),
                keyed("t.a", "yaml", "worse")
            ),
            "t.a",
            case_of("first", "yaml", "bad: true"),
            case_of("second", "yaml", "worse: true"),
        ),
        (
            format!(
                "- {}- {}",
                keyed("t.a", "yaml", "bad"),
                keyed("t.a", "json", "bad")
            ),
            "t.a",
            case_of("first", "yaml", "bad: true"),
            case_of("second", "json", "{\"bad\": true}"),
        ),
        (
            format!("- {}- {composite}", keyed("t.a", "yaml", "bad")),
            "t.outer",
            case_of("first", "yaml", "bad: true"),
            case_of("second", "yaml", "embedded: \"bad: true\""),
        ),
    ] {
        let run = run_set(&[("set/r.yml", &rules), ("set/r.test.yml", &tests(&[&first]))]);
        reports(
            &run,
            4,
            &[
                "ok set/r.test.yml: first".to_owned(),
                unproven("set/r.yml", unfired),
            ],
            [1, 0, 1],
        );

        let run = run_set(&[
            ("set/r.yml", &rules),
            ("set/r.test.yml", &tests(&[&first, &second])),
        ]);
        reports(
            &run,
            0,
            &[
                "ok set/r.test.yml: first".to_owned(),
                "ok set/r.test.yml: second".to_owned(),
            ],
            [2, 0, 0],
        );
    }
}

#[test]
fn ordinary_yaml_beside_the_rules_is_passed_over() {
    let scratch = Scratch::new(&ORDINARY);
    scratch.write(".dq/rules/r.yml", &rule("t.a"));
    scratch.write(".dq/rules/r.test.yml", &tests(&[&fires("one", &["t.a"])]));
    scratch.write(
        ".dq/config.yaml",
        "rules: [.dq/rules]\nignore: [\"x/**\"]\n",
    );
    for (dir, fixture) in [
        (".", "./.dq/rules/r.test.yml"),
        (".dq", ".dq/rules/r.test.yml"),
    ] {
        let run = scratch.run(&["test", dir]);
        reports(&run, 0, &[format!("ok {fixture}: one")], [1, 0, 0]);
        assert_eq!(run.stderr, "", "{dir}");
    }
}

#[test]
fn a_directory_of_ordinary_yaml_alone_is_invalid_input() {
    let scratch = Scratch::new(&ORDINARY);
    let run = scratch.run(&["test", "."]);
    assert_eq!((run.code, run.stdout.as_str()), (6, ""), "{}", run.stderr);
}

/// `check` or `match` and one more key of a rule make a rule file, which has to
/// load.
#[test]
fn a_file_with_check_or_match_and_another_key_has_to_load() {
    let good = tests(&[&fires("one", &["t.a"])]);
    for text in [
        "id: t.typo\nseverity: error\nmatch: {format: yaml}\nchek: {jq: ., message: m}\n",
        "- {id: t.typo, sevrity: error, check: {jq: ., message: m}}\n",
        "match: {format: yaml}\ncheck: {jq: ., message: m}\n",
    ] {
        let run = run_set(&[
            ("set/a.yml", &rule("t.a")),
            ("set/a.test.yml", &good),
            ("set/typo.yml", text),
        ]);
        assert_eq!(run.code, 4, "{text}\n{}{}", run.stdout, run.stderr);
        assert!(
            run.stdout.contains("set/typo.yml"),
            "{text}\n{}",
            run.stdout
        );
        assert!(
            run.stdout
                .ends_with("summary: 1 passed, 0 failed, 1 errored, 2 total\n"),
            "{text}\n{}",
            run.stdout
        );
    }
}

#[test]
fn a_file_that_does_not_parse_is_an_error_only_beside_a_fixture() {
    let good = tests(&[&fires("one", &["t.a"])]);
    let broken = "id: t.b\nseverity: [\n";
    let scratch = Scratch::new(&[
        ("set/a.yml", &rule("t.a")),
        ("set/a.test.yml", &good),
        ("set/b.yml", broken),
    ]);
    let run = scratch.run(&["test", "set"]);
    reports(&run, 0, &["ok set/a.test.yml: one".to_owned()], [1, 0, 0]);

    scratch.write("set/b.test.yml", &tests(&[&fires("one", &["t.b"])]));
    let run = scratch.run(&["test", "set"]);
    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("set/b.yml"), "{}", run.stdout);
    assert!(
        run.stdout
            .ends_with("summary: 1 passed, 0 failed, 1 errored, 2 total\n"),
        "{}",
        run.stdout
    );
}

#[test]
fn verbose_counts_the_yaml_files_that_hold_no_rule() {
    let scratch = Scratch::new(&ORDINARY);
    scratch.write("set/r.yml", &rule("t.a"));
    scratch.write("set/r.test.yml", &tests(&[&fires("one", &["t.a"])]));

    let run = scratch.run(&["-v", "test", "."]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let count = format!(
        "passed over {} YAML file(s) that hold no rule",
        ORDINARY.len()
    );
    assert!(run.stderr.contains(&count), "{}", run.stderr);

    let run = scratch.run(&["-v", "test", "set"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(!run.stderr.contains("passed over"), "{}", run.stderr);
}
