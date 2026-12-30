//! The `path` of a fixture case against `match.glob`, and a rule file that
//! holds a list of rules, as the commands see them.

mod scratch;

use pretty_assertions::assert_eq;
use scratch::{Run, Scratch};

/// A rule `id` that reports every `kind: Thing` and can fix it, with `extra`
/// lines in its `match`.
fn rule(id: &str, extra: &str) -> String {
    format!(
        "id: {id}\ndescription: about {id}\nseverity: error\nmatch:\n  format: yaml\n{extra}\
         check:\n  jq: 'select(.kind == \"Thing\")'\n  message: is a thing\n\
         fix:\n  ops: 'if .fixed then [] else [{{\"op\":\"add\",\"path\":\"/fixed\",\"value\":true}}] end'\n"
    )
}

/// `rules` as one list.
fn list(rules: &[String]) -> String {
    rules
        .iter()
        .map(|r| format!("- {}\n", r.trim_end().replace('\n', "\n  ")))
        .collect()
}

const THING: &str = "kind: Thing\n";

/// The `(rule_id, path)` pairs of the JSON report of `run`.
fn reported(run: &Run) -> Vec<(String, String)> {
    let report: serde_json::Value = serde_json::from_str(&run.stdout)
        .unwrap_or_else(|err| panic!("no JSON report ({err}): {run:?}"));
    report["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|d| {
            let text = |key: &str| d[key].as_str().expect("a string").to_owned();
            (text("rule_id"), text("path"))
        })
        .collect()
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

// ---------------------------------------------------------------------------
// `path` of a fixture case
// ---------------------------------------------------------------------------

#[test]
fn test_evaluates_each_case_at_its_path_and_refuses_one_without() {
    let cases = "tests:\n\
        - { name: inside, path: k8s/a.yaml, input: 'kind: Thing', expected: { violations: [{ rule: t.glob }] } }\n\
        - { name: outside, path: other/a.yaml, input: 'kind: Thing', expected: { violations: [] } }\n";
    let pathless = "- { name: pathless, input: 'kind: Thing', expected: { violations: [] } }\n";
    let scratch = Scratch::new(&[
        ("set/r.yml", &rule("t.glob", "  glob: 'k8s/*.yaml'\n")),
        ("set/r.test.yml", cases),
    ]);

    let run = scratch.run(&["test", "set"]);
    assert_eq!(
        (run.code, run.stdout.as_str()),
        (
            0,
            "ok set/r.test.yml: inside\nok set/r.test.yml: outside\n\
             summary: 2 passed, 0 failed, 0 errored, 2 total\n"
        ),
        "{run:?}"
    );

    scratch.write("set/r.test.yml", &format!("{cases}{pathless}"));
    let run = scratch.run(&["test", "set"]);
    assert_eq!(
        (run.code, run.stdout.as_str()),
        (
            4,
            "ok set/r.test.yml: inside\nok set/r.test.yml: outside\n\
             ERROR set/r.test.yml: pathless (the case needs a `path`: rule t.glob has match.glob \
             'k8s/*.yaml', which would be matched against the name of the fixture file)\n\
             summary: 2 passed, 0 failed, 1 errored, 3 total\n"
        ),
        "{run:?}"
    );
}

#[test]
fn test_does_not_read_a_file_that_is_at_the_path_of_a_case() {
    let cases = "tests:\n\
        - { name: the input, path: k8s/a.yaml, input: 'kind: Thing', expected: { violations: [{ rule: t.any }] } }\n";
    let scratch = Scratch::new(&[
        ("set/r.yml", &rule("t.any", "")),
        ("set/r.test.yml", cases),
        ("k8s/a.yaml", "kind: Other\n"),
        ("set/k8s/a.yaml", "kind: Other\n"),
    ]);
    let run = scratch.run(&["test", "set"]);
    assert_eq!(run.code, 0, "{run:?}");
}

#[test]
fn lint_check_and_fix_agree_on_a_path_with_and_without_a_leading_dot_slash() {
    for glob in ["k8s/*.yaml", "./k8s/**"] {
        let scratch = Scratch::new(&[
            ("r.yml", &rule("t.glob", &format!("  glob: '{glob}'\n"))),
            ("k8s/a.yaml", THING),
            ("other/a.yaml", THING),
        ]);
        for (path, inside) in [
            ("k8s/a.yaml", true),
            ("./k8s/a.yaml", true),
            ("other/a.yaml", false),
            ("./other/a.yaml", false),
        ] {
            let what = format!("{glob} {path}");
            let (code, expected) = if inside {
                (4, pairs(&[("t.glob", path)]))
            } else {
                (0, Vec::new())
            };
            for command in [["lint", "--rules"], ["check", "--rule"]] {
                let run = scratch.run(&["-F", "json", command[0], command[1], "r.yml", path]);
                assert_eq!(run.code, code, "{what} {command:?} {run:?}");
                assert_eq!(reported(&run), expected, "{what} {command:?}");
            }
            let run = scratch.run(&["fix", "--check", "--rules", "r.yml", path]);
            assert_eq!(run.code, i32::from(inside), "{what} {run:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// A list of rules in one document
// ---------------------------------------------------------------------------

#[test]
fn every_command_sees_each_rule_of_a_list() {
    let both = list(&[rule("t.one", ""), rule("t.two", "")]);
    let scratch = Scratch::new(&[("two.yml", &both), ("thing.yaml", THING)]);
    let found = pairs(&[("t.one", "thing.yaml"), ("t.two", "thing.yaml")]);

    let run = scratch.run(&["-F", "json", "lint", "--rules", "two.yml", "thing.yaml"]);
    assert_eq!((run.code, reported(&run)), (4, found.clone()), "{run:?}");

    let run = scratch.run(&["rules", "add", "two.yml"]);
    assert_eq!(run.code, 0, "{run:?}");

    let run = scratch.run(&["-F", "json", "rules", "list"]);
    assert_eq!(run.code, 0, "{run:?}");
    let rows: serde_json::Value = serde_json::from_str(&run.stdout).expect("JSON stdout");
    let local: Vec<&str> = rows
        .as_array()
        .expect("rows")
        .iter()
        .filter(|row| row["namespace"].is_null())
        .map(|row| row["id"].as_str().expect("id"))
        .collect();
    assert_eq!(local, ["t.one", "t.two"]);

    for id in ["t.one", "t.two"] {
        let run = scratch.run(&["explain", id]);
        assert_eq!(run.code, 0, "{run:?}");
        assert!(run.stdout.contains(&format!("about {id}")), "{run:?}");
    }

    // Without `--rules`: the added list is found.
    let run = scratch.run(&["-F", "json", "lint", "thing.yaml"]);
    assert_eq!((run.code, reported(&run)), (4, found), "{run:?}");
}

#[test]
fn an_empty_list_and_a_broken_rule_of_a_list_are_refused_by_place() {
    let good = rule("t.good", "");
    let one = list(std::slice::from_ref(&good));
    for (name, text, place, why) in [
        (
            "empty",
            "[]\n".to_owned(),
            "rule #1 ",
            "the list holds no rule",
        ),
        (
            "empty-later",
            format!("{good}---\n[]\n"),
            "rule #2 ",
            "the list holds no rule",
        ),
        ("broken", format!("{one}- bogus: 1\n"), "rule #2 ", "bogus"),
        (
            "broken-later",
            format!("{good}---\n{one}- bogus: 1\n"),
            "rule #3 ",
            "bogus",
        ),
    ] {
        let file = format!("{name}.yml");
        let added = format!("set/{file}");
        let scratch = Scratch::new(&[(&file, &text), (&added, &text), ("thing.yaml", THING)]);
        for args in [
            &["lint", "--rules", &file, "thing.yaml"] as &[&str],
            &["check", "--rule", &file, "thing.yaml"],
            &["fix", "--check", "--rules", &file, "thing.yaml"],
            &["rules", "add", "set"],
        ] {
            let run = scratch.run(args);
            assert_eq!((run.code, run.stdout.as_str()), (3, ""), "{args:?} {run:?}");
            assert!(run.stderr.contains(place), "{args:?} {run:?}");
            assert!(run.stderr.contains(why), "{args:?} {run:?}");
        }
        assert!(!scratch.path(".dq").exists(), "{name}");
    }
}
