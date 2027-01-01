//! `except` in a lint rule, the findings the rule accepts, each with a reason:
//! what an entry covers, how a covered finding is reported, when an entry that
//! covers nothing fails the run, and what `dq fix` and `dq test` do with it.

mod scratch;
mod stopping;

use pretty_assertions::assert_eq;
use scratch::{Run, Scratch};
use serde_json::{Value, json};

/// Reports every container with a port below 1024; the violation value is the
/// container.
const PRIVILEGED: &str = "{jq: '.containers[]? | select(.port < 1024)', message: 'task {{.task}}'}";

const SERVER: &str = "containers:\n  - {task: server, port: 80}\n";
const WORKER: &str = "containers:\n  - {task: worker, port: 81}\n";
const BOTH: &str = "containers:\n  - {task: server, port: 80}\n  - {task: worker, port: 81}\n";
const CLEAN: &str = "containers: []\n";

/// A rule `t.r` of YAML files with `check` and the `except` entries, or
/// without the key when there are none.
fn rule_of(severity: &str, check: &str, entries: &[&str]) -> String {
    let except = if entries.is_empty() {
        String::new()
    } else {
        format!(", except: [{}]", entries.join(", "))
    };
    format!(
        "{{id: t.r, description: d, severity: {severity}, match: {{format: yaml}}, \
         check: {check}{except}}}\n"
    )
}

/// [`rule_of`] with [`PRIVILEGED`] as an error.
fn rule(entries: &[&str]) -> String {
    rule_of("error", PRIVILEGED, entries)
}

/// `files`, and `rule` in `r.yml`.
fn scratch(rule: &str, files: &[(&str, &str)]) -> Scratch {
    let scratch = Scratch::new(files);
    scratch.write("r.yml", rule);
    scratch
}

/// `FLAGS -F json lint --rules r.yml FILES`.
fn lint(scratch: &Scratch, flags: &[&str], files: &[&str]) -> Run {
    let args = [flags, &["-F", "json", "lint", "--rules", "r.yml"], files].concat();
    scratch.run(&args)
}

/// The list `key` of a `-F json` report; `None` when stdout is no report or
/// has no such key.
fn list(run: &Run, key: &str) -> Option<Vec<Value>> {
    let report: Value = serde_json::from_str(&run.stdout).ok()?;
    report.get(key)?.as_array().cloned()
}

fn text<'a>(found: &'a Value, key: &str) -> &'a str {
    found.get(key).and_then(Value::as_str).unwrap_or("-")
}

/// `rule_id path message` of every result under `diagnostics`.
fn found(run: &Run) -> Option<Vec<String>> {
    let line = |d: &Value| {
        let path = text(d, "path").replace('\\', "/");
        format!("{} {path} {}", text(d, "rule_id"), text(d, "message"))
    };
    Some(list(run, "diagnostics")?.iter().map(line).collect())
}

/// `rule_id path message | reason` of every finding under `suppressed`.
fn suppressed(run: &Run) -> Option<Vec<String>> {
    let line = |d: &Value| {
        let path = text(d, "path").replace('\\', "/");
        let (id, message) = (text(d, "rule_id"), text(d, "message"));
        format!("{id} {path} {message} | {}", text(d, "reason"))
    };
    Some(list(run, "suppressed")?.iter().map(line).collect())
}

/// The ids of the results under `diagnostics`.
fn ids(run: &Run) -> Option<Vec<String>> {
    let id = |d: &Value| text(d, "rule_id").to_owned();
    Some(list(run, "diagnostics")?.iter().map(id).collect())
}

/// The `lint.unused_exception` results.
fn unused(run: &Run) -> Vec<Value> {
    let mut all = list(run, "diagnostics").unwrap_or_default();
    all.retain(|d| d["rule_id"] == "lint.unused_exception");
    all
}

fn lines(expected: &[&str]) -> Option<Vec<String>> {
    Some(expected.iter().map(|line| (*line).to_owned()).collect())
}

/// Whether one line of `run`'s stderr holds every one of `words`.
fn stderr_line(run: &Run, words: &[&str]) -> bool {
    run.stderr
        .lines()
        .any(|line| words.iter().all(|word| line.contains(word)))
}

/// Assert that `run` reports entry `#number`, and only it, as unused, with
/// `named` (its path or `where`) and `reason` in the message.
#[track_caller]
fn assert_one_unused(run: &Run, number: usize, named: &[&str], reason: &str) {
    assert_eq!(run.code, 3, "{run:?}");
    let results = unused(run);
    assert_eq!(results.len(), 1, "{run:?}");
    assert_eq!(results[0]["severity"], "error", "{run:?}");
    let message = text(&results[0], "message");
    let number = format!("#{number}");
    for word in [&["t.r", number.as_str(), reason], named].concat() {
        assert!(message.contains(word), "no {word:?} in {message:?}");
    }
    assert!(stderr_line(run, &["t.r"]), "{run:?}");
}

// ---------------------------------------------------------------------------
// What an entry covers
// ---------------------------------------------------------------------------

#[test]
fn a_path_entry_covers_the_finding_of_its_file_and_of_no_other() {
    let files = [("a.yaml", SERVER), ("b.yaml", SERVER)];
    let plain = scratch(&rule(&[]), &files);
    let except = scratch(&rule(&["{path: a.yaml, reason: binds low}"]), &files);
    let baseline = list(&lint(&plain, &[], &["a.yaml"]), "diagnostics").expect("baseline");

    let alone = lint(&except, &[], &["a.yaml"]);
    assert_eq!((alone.code, ids(&alone)), (0, lines(&[])), "{alone:?}");
    // The finding as it was, with the reason beside its fields.
    let mut expected = baseline[0].clone();
    expected["reason"] = json!("binds low");
    assert_eq!(list(&alone, "suppressed"), Some(vec![expected]));

    let two = lint(&except, &[], &["a.yaml", "b.yaml"]);
    assert_eq!(two.code, 4, "{two:?}");
    assert_eq!(found(&two), lines(&["t.r b.yaml task server"]));
    assert_eq!(
        suppressed(&two),
        lines(&["t.r a.yaml task server | binds low"])
    );
}

#[test]
fn verbose_names_the_number_of_suppressed_findings() {
    let scratch = scratch(
        &rule(&["{path: '*.yaml', reason: binds low}"]),
        &[("a.yaml", SERVER), ("b.yaml", SERVER)],
    );
    let run = scratch.run(&["-v", "lint", "--rules", "r.yml", "a.yaml", "b.yaml"]);
    assert_eq!(run.code, 0, "{run:?}");
    let counted = run.stderr.lines().any(|line| {
        line.contains("suppressed")
            && line
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word == "2")
    });
    assert!(counted, "{run:?}");
}

#[test]
fn a_path_is_a_glob_and_a_leading_dot_slash_of_either_side_does_not_count() {
    let files = [("jobs/a.yaml", SERVER), ("other/a.yaml", SERVER)];
    for (entry, arg) in [
        ("jobs/*.yaml", "jobs/a.yaml"),
        ("jobs/*.yaml", "./jobs/a.yaml"),
        ("jobs/a.yaml", "./jobs/a.yaml"),
        ("./jobs/a.yaml", "jobs/a.yaml"),
        ("./jobs/*.yaml", "./jobs/a.yaml"),
    ] {
        let entry = format!("{{path: '{entry}', reason: r}}");
        let scratch = scratch(&rule(&[&entry]), &files);
        let run = lint(&scratch, &[], &[arg, "other/a.yaml"]);
        assert_eq!(run.code, 4, "{entry} {arg} {run:?}");
        assert_eq!(
            found(&run),
            lines(&["t.r other/a.yaml task server"]),
            "{entry} {arg}"
        );
        assert_eq!(
            list(&run, "suppressed").map(|all| all.len()),
            Some(1),
            "{entry} {arg} {run:?}"
        );
    }
}

#[test]
fn where_sees_the_violation_value_and_holds_with_the_path() {
    let files = [("a.yaml", BOTH), ("b.yaml", BOTH)];
    let server = "where: '.task == \"server\"'";
    for (entry, covered) in [
        (
            server.to_owned(),
            &["t.r a.yaml task server", "t.r b.yaml task server"][..],
        ),
        (
            format!("path: a.yaml, {server}"),
            &["t.r a.yaml task server"],
        ),
    ] {
        let entry = format!("{{{entry}, reason: r}}");
        let scratch = scratch(&rule(&[&entry]), &files);
        let run = lint(&scratch, &[], &["a.yaml", "b.yaml"]);
        assert_eq!(run.code, 4, "{entry} {run:?}");
        let expected: Vec<String> = covered.iter().map(|one| format!("{one} | r")).collect();
        assert_eq!(suppressed(&run), Some(expected), "{entry}");
        assert_eq!(
            found(&run).map(|all| all.len()),
            Some(4 - covered.len()),
            "{entry}"
        );
    }
}

#[test]
fn where_holds_on_any_first_output_but_false_and_null() {
    for (jq, covers) in [
        (".port", true),
        ("0", true),
        ("\"\"", true),
        ("true, false", true),
        (".task == \"nope\"", false),
        (".missing", false),
        ("empty", false),
        ("false, true", false),
    ] {
        let entry = format!("{{where: '{jq}', reason: r}}");
        let scratch = scratch(&rule(&[&entry]), &[("a.yaml", SERVER)]);
        let run = lint(&scratch, &[], &["a.yaml"]);
        let code = if covers { 0 } else { 4 };
        assert_eq!(run.code, code, "{jq} {run:?}");
        assert_eq!(
            (
                found(&run).map(|a| a.len()),
                suppressed(&run).map(|a| a.len())
            ),
            (Some(usize::from(!covers)), Some(usize::from(covers))),
            "{jq} {run:?}"
        );
    }
}

#[test]
fn every_entry_is_tried_and_the_first_that_covers_gives_the_reason() {
    let by_path = "{path: a.yaml, reason: by path}";
    let by_value = "{where: '.port == 80', reason: by value}";
    for (entries, reason) in [
        ([by_path, by_value], "by path"),
        ([by_value, by_path], "by value"),
    ] {
        let scratch = scratch(&rule(&entries), &[("a.yaml", SERVER)]);
        // Under `--require-used` an entry that covers nothing fails the run.
        let run = lint(&scratch, &[], &["--require-used", "a.yaml"]);
        assert_eq!(run.code, 0, "{entries:?} {run:?}");
        assert_eq!(ids(&run), lines(&[]), "{entries:?}");
        assert_eq!(
            suppressed(&run),
            Some(vec![format!("t.r a.yaml task server | {reason}")])
        );
    }
}

#[test]
fn a_where_that_raises_is_a_rule_error_and_the_finding_stays() {
    let files = [("a.yaml", BOTH), ("b.yaml", SERVER)];
    // `.task` is a string, so indexing it raises.
    let scratch = scratch(&rule(&["{where: '.task.x', reason: r}"]), &files);

    let run = lint(&scratch, &[], &["a.yaml", "b.yaml"]);
    assert_eq!(run.code, 3, "{run:?}");
    let mut all = found(&run).unwrap_or_default();
    let errors: Vec<_> = all
        .iter()
        .filter(|line| line.starts_with("lint.rule_error "))
        .collect();
    // One per entry and document, not one per finding.
    assert_eq!(errors.len(), 2, "{run:?}");
    assert!(errors.iter().all(|line| line.contains("t.r")), "{run:?}");
    all.retain(|line| line.starts_with("t.r "));
    all.sort();
    assert_eq!(
        Some(all),
        lines(&[
            "t.r a.yaml task server",
            "t.r a.yaml task worker",
            "t.r b.yaml task server",
        ])
    );
    assert_eq!(suppressed(&run), lines(&[]), "{run:?}");

    let allowed = lint(&scratch, &[], &["--allow-rule-errors", "a.yaml"]);
    assert_eq!(allowed.code, 4, "{allowed:?}");
    let reported = found(&allowed).unwrap_or_default();
    for task in ["server", "worker"] {
        let line = format!("t.r a.yaml task {task}");
        assert!(reported.contains(&line), "{allowed:?}");
    }
    assert!(stderr_line(&allowed, &["t.r"]), "{allowed:?}");
}

/// An entry whose `where` raised is not called unused, unless the raise is let
/// pass.
#[test]
fn an_entry_that_raised_is_unused_only_when_rule_errors_are_allowed() {
    let entry = "{path: a.yaml, where: '.task.x', reason: raises here}";
    let scratch = scratch(&rule(&[entry]), &[("a.yaml", SERVER)]);

    let run = lint(&scratch, &[], &["--require-used", "a.yaml"]);
    assert_eq!(run.code, 3, "{run:?}");
    let mut all = ids(&run).unwrap_or_default();
    all.sort();
    assert_eq!(Some(all), lines(&["lint.rule_error", "t.r"]), "{run:?}");

    let allowed = lint(&scratch, &[], &["--allow-rule-errors", "a.yaml"]);
    assert_one_unused(&allowed, 1, &["a.yaml", ".task.x"], "raises here");
}

#[test]
fn a_schema_check_gives_where_the_value_at_the_place_of_the_error() {
    let check = "{schema: {type: object, properties: {port: {type: integer, minimum: 1024}, \
                 uid: {type: integer, minimum: 1}}}}";
    let files = [("a.yaml", "port: 80\nuid: 0\n")];
    let plain = scratch(&rule_of("error", check, &[]), &files);
    let baseline = found(&lint(&plain, &[], &["a.yaml"])).expect("baseline");
    assert_eq!(baseline.len(), 2, "{baseline:?}");

    let entry = "{where: '. == 80', reason: r}";
    let scratch = scratch(&rule_of("error", check, &[entry]), &files);
    let run = lint(&scratch, &[], &["a.yaml"]);
    assert_eq!(run.code, 4, "{run:?}");
    let (port, uid): (Vec<String>, Vec<String>) =
        baseline.into_iter().partition(|line| line.contains("port"));
    assert_eq!(found(&run), Some(uid));
    let port: Vec<String> = port.iter().map(|line| format!("{line} | r")).collect();
    assert_eq!(suppressed(&run), Some(port));
}

/// A composite rule over the YAML texts under `data`, whose nested rule
/// reports a text that is `bad`.
fn composite(extract: &str, entries: &[&str]) -> String {
    let check = format!(
        "{{extract: '{extract}', nested: {{id: t.n, description: d, severity: error, \
         match: {{format: yaml}}, check: {{jq: 'select(.bad)', message: '{{{{.name}}}}'}}}}, \
         message: outer}}"
    );
    rule_of("error", &check, entries)
}

const EXTRACT: &str =
    r#"[.data | to_entries[] | {value: .value, format: "yaml", anchor: ("/data/" + .key)}]"#;

const EMBEDDED: &str = "data:\n  a: \"name: x\\nbad: true\\n\"\n  \
                        b: \"name: y\\nbad: true\\n\"\n  c: \"k: [\\n\"\n";

#[test]
fn a_composite_rule_gives_where_the_violation_of_its_nested_rule() {
    let files = [("a.yaml", EMBEDDED)];
    let plain = scratch(&composite(EXTRACT, &[]), &files);
    let baseline = found(&lint(&plain, &[], &["a.yaml"])).expect("baseline");
    assert_eq!(baseline.len(), 3, "{baseline:?}");
    let parse = |line: &String| line.starts_with("t.r.parse-failed ");
    let of_x = |line: &String| line.ends_with(": x");

    // `where` covers a nested violation, and not the text that does not
    // parse, which has no value.
    for (entry, covered) in [
        (
            "{where: '.name == \"x\"', reason: r}",
            &of_x as &dyn Fn(&String) -> bool,
        ),
        ("{where: 'true', reason: r}", &|line: &String| !parse(line)),
        ("{path: a.yaml, reason: r}", &|_: &String| true),
    ] {
        let scratch = scratch(&composite(EXTRACT, &[entry]), &files);
        let run = lint(&scratch, &[], &["a.yaml"]);
        let (gone, kept): (Vec<String>, Vec<String>) =
            baseline.iter().cloned().partition(|line| covered(line));
        assert!(!gone.is_empty(), "{entry} {baseline:?}");
        let code = if kept.is_empty() { 0 } else { 4 };
        assert_eq!(run.code, code, "{entry} {run:?}");
        assert_eq!(found(&run), Some(kept), "{entry}");
        let gone: Vec<String> = gone.iter().map(|line| format!("{line} | r")).collect();
        assert_eq!(suppressed(&run), Some(gone), "{entry}");
    }
}

#[test]
fn a_composite_finding_about_the_rule_is_never_covered() {
    let entry = "{path: a.yaml, reason: r}";
    let scratch = scratch(&composite(".data", &[entry]), &[("a.yaml", EMBEDDED)]);
    let run = lint(&scratch, &[], &["a.yaml"]);
    assert_eq!(suppressed(&run), lines(&[]), "{run:?}");
    let all = ids(&run).unwrap_or_default();
    assert!(
        all.contains(&"t.r.composite-extract-not-array".to_owned()),
        "{run:?}"
    );
    assert_eq!(run.code, 4, "{run:?}");
}

#[test]
fn a_covered_warning_does_not_fail_strict() {
    let entry = "{path: a.yaml, reason: r}";
    let scratch = scratch(
        &rule_of("warn", PRIVILEGED, &[entry]),
        &[("a.yaml", SERVER), ("b.yaml", SERVER)],
    );
    let covered = lint(&scratch, &["--strict"], &["a.yaml"]);
    assert_eq!(covered.code, 0, "{covered:?}");
    assert_eq!(suppressed(&covered), lines(&["t.r a.yaml task server | r"]));
    let other = lint(&scratch, &["--strict"], &["b.yaml"]);
    assert_eq!(other.code, 1, "{other:?}");
    assert_eq!(suppressed(&other), lines(&[]), "{other:?}");
}

#[test]
fn a_document_of_a_stream_is_covered_on_its_own() {
    let stream = format!("{SERVER}---\n{WORKER}");
    let entry = "{path: s.yaml, where: '.task == \"server\"', reason: r}";
    let scratch = scratch(&rule(&[entry]), &[("s.yaml", &stream)]);
    let run = lint(&scratch, &[], &["s.yaml"]);
    assert_eq!(run.code, 4, "{run:?}");
    assert_eq!(found(&run), lines(&["t.r s.yaml task worker"]));
    assert_eq!(suppressed(&run), lines(&["t.r s.yaml task server | r"]));
}

#[test]
fn check_applies_except_of_a_rule_file_and_of_an_inline_rule() {
    let covering = "{path: a.yaml, reason: binds low}";
    let dead = "{path: b.yaml, reason: long gone}";
    let text = rule(&[covering, dead]);
    let scratch = scratch(&text, &[("a.yaml", SERVER), ("b.yaml", CLEAN)]);
    for (flag, rule, source) in [
        ("--rule", "r.yml", "r.yml"),
        ("--inline", text.trim_end(), "-"),
    ] {
        let check = |files: &[&str]| {
            let args = [&["-F", "json", "check", flag, rule], files].concat();
            scratch.run(&args)
        };
        let covered = check(&["a.yaml"]);
        assert_eq!(covered.code, 0, "{flag} {covered:?}");
        assert_eq!(
            suppressed(&covered),
            lines(&["t.r a.yaml task server | binds low"]),
            "{flag}"
        );

        let run = check(&["a.yaml", "b.yaml"]);
        assert_one_unused(&run, 2, &["b.yaml"], "long gone");
        assert_eq!(text_of_path(&unused(&run)[0]), source, "{flag}");
    }
}

fn text_of_path(found: &Value) -> String {
    text(found, "path").replace('\\', "/")
}

// ---------------------------------------------------------------------------
// Entries that cover nothing
// ---------------------------------------------------------------------------

#[test]
fn an_unused_entry_of_a_plain_file_name_fails_the_run_without_a_flag() {
    let by_path = "{path: a.yaml, reason: long gone}";
    let by_both = "{path: a.yaml, where: '.task == \"gone\"', reason: long gone}";
    for (entry, named) in [
        (by_path, &["a.yaml"][..]),
        (by_both, &["a.yaml", ".task == \"gone\""]),
    ] {
        // `by_path` is unused on a clean file, `by_both` beside a finding.
        let content = if entry == by_path { CLEAN } else { SERVER };
        let scratch = scratch(&rule(&[entry]), &[("a.yaml", content)]);
        let run = lint(&scratch, &[], &["a.yaml"]);
        assert_one_unused(&run, 1, named, "long gone");
        // On the rule source, as a rule that checked no file is.
        assert_eq!(text_of_path(&unused(&run)[0]), "r.yml");

        let quiet = lint(&scratch, &["-q"], &["a.yaml"]);
        assert_eq!(quiet.code, 3, "{quiet:?}");
        assert!(stderr_line(&quiet, &["t.r"]), "{quiet:?}");

        let console = scratch.run(&["lint", "--rules", "r.yml", "a.yaml"]);
        assert_eq!(console.code, 3, "{console:?}");
        assert!(stderr_line(&console, &["t.r"]), "{console:?}");
    }
}

#[test]
fn an_entry_that_may_belong_to_what_the_run_did_not_see_needs_require_used() {
    let stream = format!("{CLEAN}---\n{SERVER}");
    let files = [("a.yaml", CLEAN), ("s.yaml", stream.as_str())];
    for (entry, args) in [
        (
            "path: '*.yaml', where: '.task == \"gone\"'",
            &["a.yaml"][..],
        ),
        ("where: '.task == \"gone\"'", &["a.yaml"]),
        ("path: absent.yaml", &["a.yaml"]),
        ("path: s.yaml", &["--doc", "0", "s.yaml"]),
    ] {
        let entry = format!("{{{entry}, reason: long gone}}");
        let scratch = scratch(&rule(&[&entry]), &files);
        let run = lint(&scratch, &[], args);
        assert_eq!(run.code, 0, "{entry} {run:?}");
        assert_eq!(
            (ids(&run), suppressed(&run)),
            (lines(&[]), lines(&[])),
            "{entry} {run:?}"
        );

        let required = lint(&scratch, &[], &[&["--require-used"], args].concat());
        assert_one_unused(&required, 1, &[], "long gone");
    }
}

#[test]
fn a_document_that_raised_leaves_the_question_to_require_used() {
    let check = "{jq: 'if .boom then error(\"boom\") else empty end', message: m}";
    let entry = "{path: s.yaml, reason: long gone}";
    let scratch = scratch(
        &rule_of("error", check, &[entry]),
        &[("s.yaml", "boom: true\n---\nboom: false\n")],
    );
    let run = lint(&scratch, &[], &["s.yaml"]);
    assert_eq!(run.code, 3, "{run:?}");
    assert_eq!(ids(&run), lines(&["lint.rule_error"]), "{run:?}");
    assert_eq!(suppressed(&run), lines(&[]), "{run:?}");

    let required = lint(&scratch, &[], &["--require-used", "s.yaml"]);
    assert_one_unused(&required, 1, &["s.yaml"], "long gone");
    let all = ids(&required).unwrap_or_default();
    assert!(all.contains(&"lint.rule_error".to_owned()), "{required:?}");
}

#[test]
fn a_file_that_does_not_parse_is_the_only_result_of_its_entry() {
    let files = [("a.yaml", CLEAN), ("broken.yaml", "a: [\n")];
    let args = ["broken.yaml", "a.yaml"];
    let plain = scratch(&rule(&[]), &files);
    let baseline = lint(&plain, &[], &args);
    for path in ["broken.yaml", "b*.yaml"] {
        let entry = format!("{{path: '{path}', reason: r}}");
        let scratch = scratch(&rule(&[&entry]), &files);
        for flags in [&[][..], &["--require-used"]] {
            let run = lint(&scratch, &[], &[flags, &args].concat());
            assert_eq!(run.code, baseline.code, "{path} {flags:?} {run:?}");
            assert_eq!(ids(&run), ids(&baseline), "{path} {flags:?}");
            assert_eq!(suppressed(&run), lines(&[]), "{path} {flags:?}");
        }
    }
}

#[test]
fn a_rule_that_checked_no_file_is_one_result_and_comes_before_its_entries() {
    let entry = "{path: a.yaml, reason: long gone}";
    let never = "{id: t.never, description: d, severity: error, \
                 match: {format: yaml, glob: 'job/*.yaml'}, check: {jq: empty, message: m}, \
                 except: [{path: a.yaml, reason: r}]}\n";
    let scratch = scratch(&rule(&[entry]), &[("a.yaml", CLEAN)]);
    scratch.write("never.yml", never);

    let alone = scratch.run(&[
        "-F",
        "json",
        "lint",
        "--rules",
        "never.yml",
        "--require-used",
        "a.yaml",
    ]);
    assert_eq!(alone.code, 3, "{alone:?}");
    assert_eq!(ids(&alone), lines(&["lint.unused_rule"]), "{alone:?}");
    assert_eq!(suppressed(&alone), lines(&[]), "{alone:?}");

    // Without the flag the entry of a rule that checked nothing is not asked
    // about.
    let unasked = scratch.run(&["-F", "json", "lint", "--rules", "never.yml", "a.yaml"]);
    assert_eq!(unasked.code, 0, "{unasked:?}");
    assert_eq!(
        (ids(&unasked), suppressed(&unasked)),
        (lines(&[]), lines(&[]))
    );

    let both = lint(
        &scratch,
        &[],
        &["--rules", "never.yml", "--require-used", "a.yaml"],
    );
    assert_one_unused(&both, 1, &["a.yaml"], "long gone");
    let mut all = ids(&both).unwrap_or_default();
    all.sort();
    assert_eq!(
        Some(all),
        lines(&["lint.unused_exception", "lint.unused_rule"])
    );
    // The run's error is that of the unused rule.
    let last = both.stderr.lines().last().unwrap_or_default();
    assert!(last.contains("checked no file"), "{both:?}");
}

// ---------------------------------------------------------------------------
// Output formats
// ---------------------------------------------------------------------------

/// `FLAGS -F FORMAT lint --rules r.yml FILES`.
fn lint_as(scratch: &Scratch, format: &str, files: &[&str]) -> Run {
    scratch.run(&[&["-F", format, "lint", "--rules", "r.yml"], files].concat())
}

/// A `yaml`, `toml`, `json` or `jsonl` report as JSON.
fn decode(format: &str, stdout: &str) -> Value {
    if matches!(format, "json" | "jsonl") {
        return serde_json::from_str(stdout).unwrap_or(Value::Null);
    }
    let parser = dq_core::by_name(format).expect("parser");
    parser
        .parse(stdout.as_bytes())
        .map_or(Value::Null, |doc| doc.as_ir().value().to_serde_json())
}

#[test]
fn every_data_format_lists_the_suppressed_findings() {
    let files = [("a.yaml", SERVER), ("b.yaml", SERVER)];
    let with = |entry: &str| scratch(&rule(&[entry]), &files);
    let covered = with("{path: a.yaml, reason: binds low}");
    let nothing = with("{path: 'z/*', reason: binds low}");
    let plain = scratch(&rule(&[]), &files);
    let args = ["a.yaml", "b.yaml"];
    for format in ["json", "yaml", "toml", "toon", "jsonl"] {
        let run = lint_as(&covered, format, &args);
        let empty = lint_as(&nothing, format, &args);
        let without = lint_as(&plain, format, &args);
        assert_eq!((run.code, empty.code, without.code), (4, 4, 4), "{format}");
        assert!(!without.stdout.contains("suppressed"), "{format}");
        if format == "toon" {
            let header = run.stdout.lines().any(|l| l.starts_with("suppressed[1]"));
            assert!(header && run.stdout.contains("binds low"), "{run:?}");
            let lists = empty.stdout.lines().any(|l| l == "suppressed: []");
            assert!(lists, "{empty:?}");
            continue;
        }
        let report = decode(format, &run.stdout);
        let list = report["suppressed"].as_array();
        assert_eq!(list.map(Vec::len), Some(1), "{format} {run:?}");
        let one = &report["suppressed"][0];
        assert_eq!(text(one, "reason"), "binds low", "{format}");
        assert_eq!(text(one, "path"), "a.yaml", "{format}");
        assert_eq!(
            report["diagnostics"].as_array().map(Vec::len),
            Some(1),
            "{format}"
        );
        assert_eq!(
            decode(format, &empty.stdout)["suppressed"],
            json!([]),
            "{format} {empty:?}"
        );
    }
}

#[test]
fn sarif_gives_every_result_suppressions_when_a_rule_has_except() {
    let files = [("a.yaml", SERVER), ("b.yaml", SERVER)];
    let entry = "{path: a.yaml, reason: binds low}";
    let covered = scratch(&rule(&[entry]), &files);
    let plain = scratch(&rule(&[]), &files);
    let results = |run: &Run| -> Vec<Value> {
        let log: Value = serde_json::from_str(&run.stdout).unwrap_or(Value::Null);
        let mut all = log["runs"][0]["results"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        all.sort_by_key(|result| {
            result["locations"][0]["physicalLocation"]["artifactLocation"]["uri"].to_string()
        });
        all
    };
    let args = ["a.yaml", "b.yaml"];
    let nothing = scratch(&rule(&["{path: 'z/*', reason: r}"]), &files);
    let mut expected = results(&lint_as(&plain, "sarif", &args));
    assert_eq!(expected.len(), 2);
    // Without `except` no result has the property.
    assert!(expected.iter().all(|r| r.get("suppressions").is_none()));
    // With it every result has it: SARIF 2.1.0, 3.27.23, all results or none.
    for result in &mut expected {
        result["suppressions"] = json!([]);
    }
    let empty = lint_as(&nothing, "sarif", &args);
    assert_eq!(empty.code, 4, "{empty:?}");
    assert_eq!(results(&empty), expected);

    let run = lint_as(&covered, "sarif", &args);
    expected[0]["suppressions"] = json!([{"kind": "external", "justification": "binds low"}]);
    assert_eq!(run.code, 4, "{run:?}");
    assert_eq!(results(&run), expected);
}

#[test]
fn junit_tap_and_the_console_do_not_mention_a_covered_finding() {
    let files = [("a.yaml", SERVER), ("b.yaml", WORKER)];
    let entry = "{path: a.yaml, reason: binds low}";
    let covered = scratch(&rule(&[entry]), &files);
    let plain = scratch(&rule(&[]), &files);
    for format in ["junit", "tap", "console"] {
        let run = lint_as(&covered, format, &["a.yaml", "b.yaml"]);
        let other = lint_as(&plain, format, &["b.yaml"]);
        assert_eq!(run.code, 4, "{format} {run:?}");
        assert_eq!(run.stdout, other.stdout, "{format}");
    }
}

// ---------------------------------------------------------------------------
// Invalid rules
// ---------------------------------------------------------------------------

#[test]
fn an_invalid_exception_is_refused_with_the_problem_named() {
    let nested = composite(EXTRACT, &[]).replace(
        "message: '{{.name}}'}}",
        "message: '{{.name}}'}, except: [{path: a.yaml, reason: r}]}",
    );
    assert!(nested.contains("except"), "{nested}");
    let invalid = |entry: &str| rule(&[entry]);
    for (rule, words) in [
        (invalid("{reason: r}"), &["path", "where"][..]),
        (invalid("{path: a.yaml}"), &["reason"]),
        (invalid("{path: a.yaml, reason: '  '}"), &["reason"]),
        // A null is no text, not the text `~` or `null`.
        (invalid("{path: a.yaml, reason: ~}"), &["reason"]),
        (invalid("{path: a.yaml, reason: null}"), &["reason"]),
        (invalid("{path: a.yaml, reason: r, wherre: x}"), &["wherre"]),
        (invalid("{path: 'a/[', reason: r}"), &["a/["]),
        (invalid("{where: '.a |', reason: r}"), &["where"]),
        (nested, &["except", "nested"]),
    ] {
        // Every entry that names `a.yaml` covers its finding, so a rule that
        // loads exits 0 and not 3 on an unused entry.
        let scratch = scratch(&rule, &[("a.yaml", SERVER)]);
        let run = lint(&scratch, &[], &["a.yaml"]);
        assert_eq!(run.code, 3, "{rule} {run:?}");
        // Not the refusal of the key as a whole.
        assert!(
            !run.stderr.contains("unknown field `except`"),
            "{rule} {run:?}"
        );
        for word in words {
            assert!(run.stderr.contains(word), "{word:?} {rule} {run:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// `dq fix`
// ---------------------------------------------------------------------------

/// A rule that reports a document until it has `fixed: true`, with `fix`;
/// `a.yaml` and a document named `keep` are accepted as they are.
fn fixable(fix: &str) -> String {
    let check = format!("{{jq: 'select(.fixed != true)', message: m}}, fix: {{{fix}}}");
    rule_of(
        "error",
        &check,
        &[
            "{path: a.yaml, reason: r}",
            "{where: '.name == \"keep\"', reason: r}",
        ],
    )
}

const OPS: &str =
    r#"ops: 'if .fixed == true then [] else [{"op":"add","path":"/fixed","value":true}] end'"#;
const JQ: &str = "jq: '.fixed = true'";

fn read(scratch: &Scratch, file: &str) -> String {
    std::fs::read_to_string(scratch.path(file)).expect("read")
}

#[test]
fn fix_leaves_a_document_with_a_covered_finding_and_says_so() {
    const A: &str = "# hand written\nname: a\n";
    let stream = "name: keep\n---\nname: other\n";
    for fix in [OPS, JQ] {
        let files = [("a.yaml", A), ("b.yaml", "name: b\n"), ("s.yaml", stream)];
        let scratch = scratch(&fixable(fix), &files);

        for mode in ["--check", "--diff"] {
            let run = scratch.run(&[mode, "fix", "--rules", "r.yml", "a.yaml"]);
            assert_eq!(
                (run.code, run.stdout.as_str()),
                (0, ""),
                "{fix} {mode} {run:?}"
            );
            assert!(
                stderr_line(&run, &["t.r", "a.yaml", "except"]),
                "{fix} {mode} {run:?}"
            );
        }

        let run = scratch.run(&[
            "-i", "fix", "--rules", "r.yml", "a.yaml", "b.yaml", "s.yaml",
        ]);
        assert_eq!(run.code, 0, "{fix} {run:?}");
        assert_eq!(read(&scratch, "a.yaml"), A, "{fix}");
        assert!(read(&scratch, "b.yaml").contains("fixed: true"), "{fix}");
        let written = read(&scratch, "s.yaml");
        let (kept, other) = written.split_once("---").expect("two documents");
        assert!(!kept.contains("fixed"), "{fix} {written:?}");
        assert!(other.contains("fixed: true"), "{fix} {written:?}");
        for file in ["a.yaml", "s.yaml"] {
            assert!(
                stderr_line(&run, &["t.r", file, "except"]),
                "{fix} {file} {run:?}"
            );
        }
        assert!(!stderr_line(&run, &["b.yaml", "except"]), "{fix} {run:?}");
    }
}

/// The fix is written for the whole document: one covered finding holds it
/// back for the others, and only for its own rule.
#[test]
fn one_covered_finding_holds_back_the_fix_of_its_rule_alone() {
    let check = format!("{PRIVILEGED}, fix: {{jq: '.containers = []'}}");
    let entry = "{where: '.task == \"server\"', reason: r}";
    let other = "{id: t.other, description: d, severity: error, match: {format: yaml}, \
                 check: {jq: 'select(.fixed != true)', message: m}, \
                 fix: {jq: '.fixed = true'}}\n";
    let scratch = scratch(&rule_of("error", &check, &[entry]), &[("a.yaml", BOTH)]);
    scratch.write("other.yml", other);
    let run = scratch.run(&[
        "-i",
        "fix",
        "--rules",
        "r.yml",
        "--rules",
        "other.yml",
        "a.yaml",
    ]);
    assert_eq!(run.code, 0, "{run:?}");
    let written = read(&scratch, "a.yaml");
    assert!(
        written.contains("server") && written.contains("worker"),
        "{written:?}"
    );
    assert!(written.contains("fixed: true"), "{written:?}");
}

#[test]
fn fix_does_not_touch_a_document_whose_where_raised() {
    let check = format!("{{jq: 'select(.fixed != true)', message: m}}, fix: {{{JQ}}}");
    let entry = "{where: '.name.x', reason: r}";
    let scratch = scratch(
        &rule_of("error", &check, &[entry]),
        &[("a.yaml", "name: a\n")],
    );
    let run = scratch.run(&["-i", "fix", "--rules", "r.yml", "a.yaml"]);
    assert_eq!(run.code, 3, "{run:?}");
    assert!(
        stderr_line(&run, &["fix was not applied", "t.r"]),
        "{run:?}"
    );
    assert_eq!(
        run.stderr.matches("fix was not applied").count(),
        1,
        "{run:?}"
    );
    for untrue in ["did not run", "exception was not applied"] {
        assert!(!run.stderr.contains(untrue), "{untrue:?} {run:?}");
    }
    assert_eq!(read(&scratch, "a.yaml"), "name: a\n");

    // Letting the raise pass does not let the fix through.
    let allowed = scratch.run(&[
        "-i",
        "fix",
        "--rules",
        "r.yml",
        "--allow-rule-errors",
        "a.yaml",
    ]);
    assert_eq!(allowed.code, 0, "{allowed:?}");
    assert!(stderr_line(&allowed, &["t.r"]), "{allowed:?}");
    assert_eq!(read(&scratch, "a.yaml"), "name: a\n");
}

// ---------------------------------------------------------------------------
// `dq test`
// ---------------------------------------------------------------------------

/// One case of a fixture: a server on port 80, under `path` when given.
fn case(name: &str, path: Option<&str>, violates: bool) -> String {
    let path = path.map_or(String::new(), |path| format!("path: {path}, "));
    let violations = if violates { "{rule: t.r}" } else { "" };
    format!(
        "  - {{name: {name}, {path}input: \"containers: [{{task: server, port: 80}}]\", \
         expected: {{violations: [{violations}]}}}}\n"
    )
}

#[test]
fn test_applies_except_to_the_path_of_a_case() {
    let entries = [
        "{path: jobs/a.yaml, reason: r}",
        // Would take in the fixture file itself, under which a case without
        // a `path` runs.
        "{path: '**', where: '.task == \"nobody\"', reason: unused}",
        "{path: never.yaml, reason: unused}",
    ];
    let cases = [
        case("accepted", Some("jobs/a.yaml"), false),
        case("elsewhere", Some("jobs/b.yaml"), true),
        case("nameless", None, true),
    ]
    .concat();
    let all_paths = [
        "{path: '**', reason: r}".to_owned(),
        "{path: never.yaml, reason: unused}".to_owned(),
    ];
    let everywhere = [
        case("accepted", Some("jobs/a.yaml"), false),
        case("nameless", None, true),
    ]
    .concat();
    for (entries, cases) in [
        (entries.map(str::to_owned).to_vec(), cases),
        (all_paths.to_vec(), everywhere),
    ] {
        let entries: Vec<&str> = entries.iter().map(String::as_str).collect();
        let scratch = Scratch::new(&[
            ("rules/r.yml", &rule(&entries)),
            ("rules/r.test.yml", &format!("tests:\n{cases}")),
        ]);
        let run = scratch.run(&["test", "rules"]);
        assert_eq!(run.code, 0, "{entries:?} {run:?}");
    }
}

// ---------------------------------------------------------------------------
// Parts of a file that were not read
// ---------------------------------------------------------------------------

/// An entry of `e.yaml` that only a nested violation could use: beside a part
/// of the file that was not read, only `--require-used` calls it unused.
#[track_caller]
fn assert_unused_only_when_required(rule: &str, content: &str, finding: &str) {
    let scratch = scratch(rule, &[("e.yaml", content)]);
    let run = lint(&scratch, &[], &["e.yaml"]);
    let results = ids(&run).unwrap_or_default();
    assert!(
        results.len() == 1 && results[0].ends_with(finding),
        "the entry may belong to the part that was not read: {results:?} {run:?}"
    );
    assert_eq!(run.code, 4, "{run:?}");

    let required = lint(&scratch, &[], &["--require-used", "e.yaml"]);
    assert_one_unused(&required, 1, &["e.yaml"], "long gone");
    let all = ids(&required).unwrap_or_default();
    assert!(all.iter().any(|id| id.ends_with(finding)), "{required:?}");
}

const BESIDE: &str = "{path: e.yaml, where: '.name == \"x\"', reason: long gone}";

#[test]
fn an_embedded_text_that_does_not_parse_leaves_its_entry_to_require_used() {
    let content = "data:\n  a: \"bad: false\\n\"\n  c: \"k: [\\n\"\n";
    assert_unused_only_when_required(&composite(EXTRACT, &[BESIDE]), content, ".parse-failed");
}

#[test]
fn a_nested_extract_without_an_array_leaves_its_entry_to_require_used() {
    let inner = "{id: t.n, description: d, severity: error, match: {format: yaml}, \
                 check: {jq: 'select(.bad)', message: m}}";
    let middle = format!(
        "{{id: t.mid, description: d, severity: error, match: {{format: yaml}}, \
         check: {{extract: '.data', nested: {inner}, message: mid}}}}"
    );
    let check = format!("{{extract: '{EXTRACT}', nested: {middle}, message: outer}}");
    let rule = rule_of("error", &check, &[BESIDE]);
    let content = "data:\n  a: \"data: 1\\n\"\n";
    assert_unused_only_when_required(&rule, content, ".composite-extract-not-array");
}

/// The pair of the two above: with every text read, a plain path asks.
#[test]
fn an_entry_of_a_composite_that_read_everything_is_unused_without_a_flag() {
    let scratch = scratch(
        &composite(EXTRACT, &[BESIDE]),
        &[("e.yaml", "data:\n  a: \"bad: false\\n\"\n")],
    );
    let run = lint(&scratch, &[], &["e.yaml"]);
    assert_one_unused(&run, 1, &["e.yaml"], "long gone");
}

// ---------------------------------------------------------------------------
// Further edges
// ---------------------------------------------------------------------------

#[test]
fn sarif_of_lint_and_check_holds_an_unused_entry_as_a_result() {
    let entry = "{path: a.yaml, reason: long gone}";
    let scratch = scratch(&rule(&[entry]), &[("a.yaml", CLEAN)]);
    for command in [["lint", "--rules"], ["check", "--rule"]] {
        let args = [&["-F", "sarif"][..], &command, &["r.yml", "a.yaml"]].concat();
        let run = scratch.run(&args);
        assert_eq!(run.code, 3, "{command:?} {run:?}");
        let log: Value = serde_json::from_str(&run.stdout).unwrap_or(Value::Null);
        let results: Vec<(&str, &str)> = log["runs"][0]["results"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|result| (text(result, "ruleId"), text(result, "level")))
            .collect();
        assert_eq!(
            results,
            [("lint.unused_exception", "error")],
            "{command:?} {run:?}"
        );
        assert_eq!(
            log["runs"][0]["results"][0]["suppressions"],
            json!([]),
            "{command:?}"
        );
    }
}

#[test]
fn a_file_under_two_spellings_uses_its_entry_or_reports_it_once() {
    let entry = "{path: a.yaml, reason: long gone}";
    for files in [["a.yaml", "./a.yaml"], ["./a.yaml", "a.yaml"]] {
        let used = scratch(&rule(&[entry]), &[("a.yaml", SERVER)]);
        let run = lint(&used, &[], &[&["--require-used"][..], &files].concat());
        assert_eq!(run.code, 0, "{files:?} {run:?}");
        assert_eq!(ids(&run), lines(&[]), "{files:?} {run:?}");
        assert!(
            suppressed(&run).is_some_and(|all| !all.is_empty()),
            "{files:?} {run:?}"
        );

        let dead = scratch(&rule(&[entry]), &[("a.yaml", CLEAN)]);
        assert_one_unused(&lint(&dead, &[], &files), 1, &["a.yaml"], "long gone");
    }
}

#[test]
fn doc_zero_of_a_file_with_one_document_has_seen_all_of_it() {
    let entry = "{path: a.yaml, reason: long gone}";
    let scratch = scratch(&rule(&[entry]), &[("a.yaml", CLEAN)]);
    let run = lint(&scratch, &[], &["--doc", "0", "a.yaml"]);
    assert_one_unused(&run, 1, &["a.yaml"], "long gone");
}

#[test]
fn a_schema_error_found_twice_is_suppressed_once() {
    let check = "{schema: {type: object, \
                 allOf: [{required: [name]}, {required: [name]}]}}";
    let entry = "{path: a.yaml, reason: r}";
    let scratch = scratch(
        &rule_of("error", check, &[entry]),
        &[("a.yaml", "port: 1\n")],
    );
    let run = lint(&scratch, &[], &["a.yaml"]);
    assert_eq!(run.code, 0, "{run:?}");
    assert_eq!(ids(&run), lines(&[]), "{run:?}");
    assert_eq!(
        list(&run, "suppressed").map(|all| all.len()),
        Some(1),
        "{run:?}"
    );
}

/// `where` of the second rule sees the document as the first one's fix left
/// it.
#[test]
fn fix_asks_where_about_the_document_the_fixes_before_have_made() {
    let first = "{id: t.first, description: d, severity: error, match: {format: yaml}, \
                 check: {jq: 'select(.stage != 1)', message: m}, fix: {jq: '.stage = 1'}}\n";
    let check = "{jq: 'select(.second != true)', message: m}, fix: {jq: '.second = true'}";
    let entry = "{where: '.stage == 1', reason: r}";
    let scratch = scratch(
        &rule_of("error", check, &[entry]),
        &[("a.yaml", "name: a\n")],
    );
    scratch.write("first.yml", first);
    let run = scratch.run(&[
        "-i",
        "fix",
        "--rules",
        "first.yml",
        "--rules",
        "r.yml",
        "a.yaml",
    ]);
    assert_eq!(run.code, 0, "{run:?}");
    let written = read(&scratch, "a.yaml");
    assert!(written.contains("stage: 1"), "{written:?}");
    assert!(!written.contains("second"), "{written:?}");
    assert!(stderr_line(&run, &["t.r", "a.yaml", "except"]), "{run:?}");
}

#[test]
fn verbose_says_zero_when_nothing_is_covered() {
    let entry = "{path: 'z/*', reason: r}";
    let scratch = scratch(&rule(&[entry]), &[("a.yaml", SERVER)]);
    let run = scratch.run(&["-v", "lint", "--rules", "r.yml", "a.yaml"]);
    assert_eq!(run.code, 4, "{run:?}");
    let counted = run.stderr.lines().any(|line| {
        line.contains("suppressed")
            && line
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| word == "0")
    });
    assert!(counted, "{run:?}");
}

#[test]
fn an_empty_except_is_a_rule_without_exceptions_and_an_empty_list() {
    let rule = format!(
        "{{id: t.r, description: d, severity: error, match: {{format: yaml}}, \
         check: {PRIVILEGED}, except: []}}\n"
    );
    let scratch = scratch(&rule, &[("a.yaml", SERVER)]);
    let run = lint(&scratch, &[], &["a.yaml"]);
    assert_eq!(run.code, 4, "{run:?}");
    assert_eq!(found(&run), lines(&["t.r a.yaml task server"]));
    assert_eq!(suppressed(&run), lines(&[]), "{run:?}");
}

#[test]
fn a_finding_one_entry_covers_is_suppressed_though_another_raised() {
    // `.task` is a string, so indexing it raises.
    let raises = "{where: '.task.x', reason: raises}";
    let covers = "{where: '.port == 80', reason: covers}";
    for entries in [[raises, covers], [covers, raises]] {
        let scratch = scratch(&rule(&entries), &[("a.yaml", SERVER)]);
        let run = lint(&scratch, &[], &["a.yaml"]);
        assert_eq!(run.code, 3, "{entries:?} {run:?}");
        assert_eq!(ids(&run), lines(&["lint.rule_error"]), "{entries:?}");
        assert_eq!(
            suppressed(&run),
            lines(&["t.r a.yaml task server | covers"]),
            "{entries:?}"
        );
        let allowed = lint(&scratch, &[], &["--allow-rule-errors", "a.yaml"]);
        assert_eq!(allowed.code, 0, "{entries:?} {allowed:?}");
    }
}

#[test]
fn a_malformed_extract_item_leaves_its_entry_to_require_used() {
    let extract = r#"[{format: "yaml", anchor: "/data"}]"#;
    let rule = composite(extract, &[BESIDE]);
    assert_unused_only_when_required(&rule, "data: {}\n", ".composite-extract-malformed");
}

#[test]
fn an_extract_item_of_an_unknown_format_leaves_its_entry_to_require_used() {
    let extract = r#"[{value: "a: 1", format: "nope", anchor: "/data"}]"#;
    let rule = composite(extract, &[BESIDE]);
    assert_unused_only_when_required(&rule, "data: {}\n", ".composite-extract-unknown-format");
}

/// An entry that covers one finding and raises on another was applied: what
/// is said is that `where` raised on a finding.
#[test]
fn a_where_that_covers_one_finding_and_raises_on_another_says_it_raised() {
    let check = "{jq: '.v[]', message: '{{.n}}'}";
    let entry = "{where: '.n | ascii_downcase == \"z\"', reason: r}";
    let scratch = scratch(
        &rule_of("error", check, &[entry]),
        &[("a.yaml", "v: [{n: z}, {n: 1}]\n")],
    );
    for command in [["lint", "--rules"], ["check", "--rule"]] {
        for format in ["json", "sarif"] {
            let args = [&["-F", format][..], &command, &["r.yml", "a.yaml"]].concat();
            let run = scratch.run(&args);
            assert_eq!(run.code, 3, "{args:?} {run:?}");
            for said in [&run.stdout, &run.stderr] {
                assert!(said.contains("raised on a finding"), "{args:?} {run:?}");
                for untrue in ["was not applied", "did not run"] {
                    assert!(!said.contains(untrue), "{untrue:?} {args:?} {run:?}");
                }
            }
            if format == "json" {
                assert_eq!(suppressed(&run), lines(&["t.r a.yaml z | r"]), "{args:?}");
                let mut all = ids(&run).unwrap_or_default();
                all.sort();
                assert_eq!(Some(all), lines(&["lint.rule_error", "t.r"]), "{args:?}");
                let kept = found(&run).unwrap_or_default();
                assert!(kept.contains(&"t.r a.yaml 1".to_owned()), "{run:?}");
            }
        }
    }
}

#[test]
fn a_run_that_stopped_names_the_rule_error_and_calls_no_entry_unused() {
    let entries = [
        "{where: '.task.x', reason: raises}",
        "{path: a.yaml, where: '.task == \"gone\"', reason: long gone}",
    ];
    let scratch = scratch(&rule(&entries), &[("a.yaml", SERVER), ("z.yaml", CLEAN)]);
    stopping::stage(&scratch.path(""));
    stopping::lose(&scratch.path(""), "z.yaml");
    let run = lint(&scratch, &[], &["--staged", "a.yaml", "z.yaml"]);
    assert_eq!((run.code, run.stdout.as_str()), (6, ""), "{run:?}");
    assert!(run.stderr.contains("z.yaml"), "{run:?}");
    assert!(
        stderr_line(&run, &["rule_id=t.r", "except.where"]),
        "{run:?}"
    );
    // The file that was not reached might have held what the entry covers.
    assert!(!run.stderr.contains("covers no finding"), "{run:?}");
}

/// An entry with an ESC sequence and a newline in each of its texts.
#[test]
fn the_texts_of_an_unused_entry_are_escaped_on_stderr() {
    let entry =
        r#"{path: "p\u001b[31m\nz]", where: ".w ==\n\"\u001b[31m\"", reason: "r\u001b[31m\nz"}"#;
    let scratch = scratch(&rule(&[entry]), &[("a.yaml", CLEAN)]);
    for flags in [&[][..], &["-F", "json"]] {
        let args = [
            flags,
            &["lint", "--require-used", "--rules", "r.yml", "a.yaml"],
        ]
        .concat();
        let run = scratch.run(&args);
        assert_eq!(run.code, 3, "{run:?}");
        assert!(!run.stderr.contains('\u{1b}'), "{run:?}");
        // One line holds all three, so no newline of theirs started another.
        let shown = [
            r"path=p\x1b[31m\x0az]",
            r#"where=.w ==\x0a"\x1b[31m""#,
            r"reason=r\x1b[31m\x0az",
        ];
        assert!(stderr_line(&run, &shown), "{run:?}");
    }

    let run = lint(&scratch, &[], &["--require-used", "a.yaml"]);
    assert!(!run.stdout.contains('\u{1b}'), "{run:?}");
    assert!(run.stdout.contains(r"p\u001b[31m\nz]"), "{run:?}");
    let results = unused(&run);
    let message = results.first().map_or("-", |found| text(found, "message"));
    for raw in ["p\u{1b}[31m\nz]", ".w ==\n\"\u{1b}[31m\"", "r\u{1b}[31m\nz"] {
        assert!(message.contains(raw), "{raw:?} {run:?}");
    }
}
