//! `dq test` on fixture cases that hold several files (`files:`), for rules
//! over several files and for ordinary ones.

mod over_files;
mod scratch;

use over_files::{DANGLING, DANGLING_MESSAGE, over, plain, report, text};
use pretty_assertions::assert_eq;
use scratch::Scratch;
use serde_json::Value;

/// The one outcome of `dq test` on `rule` with the case `case`, the keys of
/// a test beside its name: `(exit code, outcome, the whole result)`.
fn fixture(rule: &str, case: &str) -> (i32, String, Value) {
    let tests = format!("tests:\n  - name: one\n{case}");
    let scratch = Scratch::new(&[("set/r.yml", rule), ("set/r.test.yml", &tests)]);
    let run = scratch.run(&["-F", "json", "test", "set"]);
    let result = report(&run)["results"][0].clone();
    (run.code, text(&result["outcome"]), result)
}

/// Jobs in YAML and the route in HCL, where a fixture knows the lines.
fn fixture_rule() -> String {
    over(
        "t.cross",
        "error",
        &[
            (
                "declared",
                r#"match: {format: yaml, glob: "jobs/*"}, jq: '.jobs[]'"#,
            ),
            (
                "wanted",
                r#"match: {format: hcl}, jq: '{job: .route}', pointer: '"/route"'"#,
            ),
        ],
        DANGLING,
        DANGLING_MESSAGE,
    )
}

const JOBS_FILE: &str = "      - {path: jobs/a.yaml, input: \"jobs: [build]\\n\"}\n";

fn files() -> String {
    format!(
        "    files:\n{JOBS_FILE}      \
         - {{path: route.hcl, input: \"a = 1\\nroute = \\\"deploy\\\"\\n\"}}\n"
    )
}

fn expected(entry: &str) -> String {
    format!("    expected:\n      violations: [{entry}]\n")
}

#[test]
fn a_case_takes_files_and_checks_the_path_and_line() {
    let entry =
        |path: &str| format!("{{rule: t.cross, path: {path}, line: 2, message_contains: deploy}}");
    let case = |path: &str| format!("{}{}", files(), expected(&entry(path)));

    let (code, outcome, result) = fixture(&fixture_rule(), &case("route.hcl"));
    assert_eq!((code, outcome.as_str()), (0, "pass"), "{result}");

    let (code, outcome, result) = fixture(&fixture_rule(), &case("jobs/a.yaml"));
    assert_eq!((code, outcome.as_str()), (4, "fail"), "{result}");
}

#[test]
fn a_case_with_files_that_cannot_be_is_an_error() {
    let violations = expected("");
    for (case, needles) in [
        (
            format!("{}    input: \"a: 1\"\n{violations}", files()),
            &["files", "input"][..],
        ),
        (
            format!(
                "    files:\n{JOBS_FILE}      \
                 - {{path: route.hcl, input: \"a = 1\"}}\n      \
                 - {{path: route.hcl, input: \"a = 2\"}}\n{violations}"
            ),
            &["route.hcl"],
        ),
        // No file for `declared`: the case tests nothing.
        (
            format!(
                "    files:\n      - {{path: route.hcl, input: \"route = \\\"x\\\"\"}}\n\
                 {violations}"
            ),
            &["declared"],
        ),
    ] {
        let (code, outcome, result) = fixture(&fixture_rule(), &case);
        assert_eq!((code, outcome.as_str()), (4, "error"), "{case} {result}");
        let error = text(&result["error"]);
        assert!(!error.contains("unknown field `files`"), "{case} {error}");
        assert!(!error.contains("rule load error"), "{case} {error}");
        for needle in needles {
            assert!(error.contains(needle), "{case}, no {needle:?}: {error}");
        }
    }
}

#[test]
fn a_case_with_files_checks_each_of_them_with_an_ordinary_rule() {
    let rule = plain("t.plain", "error", "select(.bad)");
    let case = "    files:\n      \
         - {path: a.yaml, input: \"bad: true\"}\n      \
         - {path: b.yaml, input: \"bad: false\"}\n      \
         - {path: c.yaml, input: \"bad: true\"}\n";
    let case = |entries: &str| format!("{case}{}", expected(entries));

    let both = "{rule: t.plain, path: a.yaml}, {rule: t.plain, path: c.yaml}";
    let (code, outcome, result) = fixture(&rule, &case(both));
    assert_eq!((code, outcome.as_str()), (0, "pass"), "{result}");

    let wrong = "{rule: t.plain, path: a.yaml}, {rule: t.plain, path: b.yaml}";
    let (code, outcome, result) = fixture(&rule, &case(wrong));
    assert_eq!((code, outcome.as_str()), (4, "fail"), "{result}");
}

/// A rule over several files needs a case that expects its finding as any
/// rule does.
#[test]
fn a_rule_over_several_files_nobody_saw_fire_is_an_error() {
    let unproven = "ERROR set/r.yml: rule t.cross has no case that expects a finding\n";
    let scratch = Scratch::new(&[("set/r.yml", &fixture_rule())]);
    let run = scratch.run(&["test", "set"]);
    assert_eq!(
        (run.code, run.stdout.as_str()),
        (
            4,
            &*format!("{unproven}summary: 0 passed, 0 failed, 1 errored, 1 total\n")
        )
    );

    let entry = "{rule: t.cross, path: route.hcl}";
    let case = format!("tests:\n  - name: one\n{}{}", files(), expected(entry));
    scratch.write("set/r.test.yml", &case);
    let run = scratch.run(&["test", "set"]);
    assert_eq!(
        (run.code, run.stdout.as_str()),
        (
            0,
            "ok set/r.test.yml: one\nsummary: 1 passed, 0 failed, 0 errored, 1 total\n"
        )
    );
}
