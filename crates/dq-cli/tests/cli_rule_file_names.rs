//! An error of a rule names the file the rule is in: one that does not load
//! or compile, and one the report places at the rule. The rules of a
//! repository's config are in `lint_repository/rule_files.rs`.

mod scratch;

use pretty_assertions::assert_eq;
use scratch::{Run, Scratch};
use serde_json::Value;

const FINE: &str = "{id: t.ok, description: d, severity: error, match: {format: yaml}, \
                    check: {jq: empty, message: m}}\n";

const FIXTURE: &str = "tests:\n  - {name: n, input: 'n: 1', expected: {violations: []}}\n";

/// A rule `t.bad` of yaml files with `check` and `more` keys.
fn rule(more: &str, check: &str) -> String {
    format!(
        "{{id: t.bad, description: d, severity: error, match: {{format: yaml}}, \
         check: {check}{more}}}\n"
    )
}

/// How far a rule comes before its error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fails {
    Loading,
    Compiling,
}

/// What is wrong with a rule, the rule, the text of its error — `#1` stands
/// for the number of the rule in its file — and the exit code.
fn broken() -> Vec<(&'static str, String, &'static str, i32, Fails)> {
    use Fails::{Compiling, Loading};
    let jq = "{jq: empty, message: m}";
    vec![
        (
            "an unknown field",
            rule(", zz: 1", jq),
            "rule #1 failed to parse: ",
            3,
            Loading,
        ),
        (
            "no rule at all",
            "just text\n".to_owned(),
            "rule #1 failed to parse: ",
            3,
            Loading,
        ),
        (
            "an empty check",
            rule("", "{}"),
            "rule t.bad check is empty (",
            3,
            Loading,
        ),
        (
            "an unknown format",
            rule("", jq).replace("format: yaml", "format: ymal"),
            "rule t.bad has unknown format 'ymal' in match.format (",
            3,
            Loading,
        ),
        (
            "an exception without a reason",
            rule(", except: [{path: a.yaml}]", jq),
            "rule t.bad: except #1 needs a `reason`",
            3,
            Loading,
        ),
        (
            "no source to collect from",
            "{id: t.bad, description: d, severity: error, \
             check: {collect: {}, jq: empty, message: m}}\n"
                .to_owned(),
            "rule t.bad: check.collect names no source",
            3,
            Loading,
        ),
        (
            "a jq that does not compile",
            rule("", "{jq: '.a.[', message: m}"),
            "rule t.bad failed to compile: jq compile error at byte offset 4: ",
            3,
            Compiling,
        ),
        (
            "a jq of a source that does not compile",
            "{id: t.bad, description: d, severity: error, check: {collect: \
             {s: {match: {format: yaml}, jq: '.a.['}}, jq: empty, message: m}}\n"
                .to_owned(),
            "rule t.bad failed to compile: ",
            3,
            Compiling,
        ),
        (
            "a glob that does not compile",
            rule("", jq).replace("format: yaml", "format: yaml, glob: '[z'"),
            "rule t.bad has invalid glob pattern: error parsing glob '[z': ",
            3,
            Compiling,
        ),
        (
            "a path of an exception that does not compile",
            rule(", except: [{path: '[z', reason: r}]", jq),
            "rule t.bad has invalid glob pattern: error parsing glob '[z': ",
            3,
            Compiling,
        ),
        (
            "a schema that does not compile",
            rule("", "{schema: {type: 5}}"),
            "rule t.bad schema failed to compile: ",
            3,
            Compiling,
        ),
        (
            "a schema file outside the directory of the rule",
            rule("", "{schema_file: /s.json}"),
            "rule t.bad schema_file path is absolute: /s.json",
            3,
            Compiling,
        ),
        (
            "a schema file that is not there",
            rule("", "{schema_file: nope.json}"),
            "io error reading ",
            5,
            Compiling,
        ),
    ]
}

/// `run` failed with `code` on the one line that starts with `file` and then
/// `text`.
#[track_caller]
fn assert_names(run: &Run, code: i32, file: &str, text: &str, why: &str) {
    assert_eq!(
        (run.code, run.stdout.as_str()),
        (code, ""),
        "{why}: {run:?}"
    );
    assert!(
        run.stderr.starts_with(&format!("{file}: {text}")),
        "{why}: expected {file}: {text}\ngot {}",
        run.stderr
    );
    assert_eq!(run.stderr.matches(file).count(), 1, "{why}: {}", run.stderr);
}

// ---------------------------------------------------------------------------
// Errors that end the run
// ---------------------------------------------------------------------------

#[test]
fn an_error_of_a_rule_starts_with_its_file() {
    for (why, bad, text, code, _) in broken() {
        let scratch = Scratch::new(&[
            ("a.yaml", "n: 1\n"),
            ("b.yml", &bad),
            ("rules/a.yml", FINE),
            ("rules/deep/b.yml", &bad),
            ("rules/z.yml", FINE),
            ("project/a.yaml", "n: 1\n"),
        ]);
        for (args, file) in [
            (&["lint", "--rules", "b.yml", "a.yaml"][..], "b.yml"),
            (&["check", "--rule", "b.yml", "a.yaml"], "b.yml"),
            (&["fix", "--rules", "b.yml", "a.yaml"], "b.yml"),
            (&["lint", "--rules", "rules", "a.yaml"], "rules/deep/b.yml"),
            (&["check", "--rule", "rules", "a.yaml"], "rules/deep/b.yml"),
            (&["fix", "--rules", "rules", "a.yaml"], "rules/deep/b.yml"),
            // The rules before it are fine, and are of another source.
            (
                &[
                    "lint",
                    "--rules",
                    "rules/a.yml",
                    "--rules",
                    "b.yml",
                    "a.yaml",
                ],
                "b.yml",
            ),
        ] {
            let run = scratch.run(args);
            assert_names(&run, code, file, text, &format!("{why}: {args:?}"));
        }
        // Rules found without being named.
        scratch.write(".dq/rules/own/b.yml", &bad);
        for command in ["lint", "fix"] {
            let run = scratch.run(&[command, "a.yaml"]);
            assert_names(&run, code, ".dq/rules/own/b.yml", text, why);
        }
    }
}

#[test]
fn the_second_rule_of_a_file_is_counted_in_its_file() {
    for (why, bad, text, code, _) in broken() {
        let scratch = Scratch::new(&[
            ("a.yaml", "n: 1\n"),
            ("rules/a.yml", FINE),
            ("rules/stream.yml", &format!("{FINE}---\n{bad}")),
            ("list.yml", &format!("- {FINE}- {bad}")),
        ]);
        let text = text.replace("#1 failed", "#2 failed");
        for (source, file) in [
            ("rules/stream.yml", "rules/stream.yml"),
            ("rules", "rules/stream.yml"),
            ("list.yml", "list.yml"),
        ] {
            let run = scratch.run(&["lint", "--rules", source, "a.yaml"]);
            assert_names(&run, code, file, &text, &format!("{why}: {source}"));
        }
    }
}

/// `dq test` has a result for the fixture of the rule.
#[test]
fn dq_test_names_the_file_of_the_rule() {
    for (why, bad, text, _, fails) in broken() {
        let scratch = Scratch::new(&[("set/deep/b.yml", &bad), ("set/deep/b.test.yml", FIXTURE)]);
        let what = match fails {
            Fails::Loading => "load",
            Fails::Compiling => "compile",
        };
        let run = scratch.run(&["test", "set"]);
        assert_eq!(run.code, 4, "{why}: {run:?}");
        assert!(
            run.stdout.starts_with(&format!(
                "ERROR set/deep/b.test.yml: <file> (rule {what} error: set/deep/b.yml: {text}"
            )),
            "{why}: {}",
            run.stdout
        );
    }
}

/// `dq rules add DIR` loads the rules it copies, and compiles none.
#[test]
fn rules_add_names_the_file_that_does_not_load() {
    for (why, bad, text, code, fails) in broken() {
        let scratch = Scratch::new(&[("set/a.yml", FINE), ("set/deep/b.yml", &bad)]);
        let run = scratch.run(&["rules", "add", "set"]);
        // A schema is taken along, so it has to be where the rule can read
        // it; nothing else is compiled.
        if fails == Fails::Compiling && !why.starts_with("a schema file ") {
            assert_eq!(run.code, 0, "{why}: {run:?}");
            continue;
        }
        assert_names(&run, code, "set/deep/b.yml", text, why);
        assert!(!scratch.path(".dq/rules/set").exists(), "{why}");
    }
}

/// A path that would break the line or reach the terminal does not.
#[cfg(unix)]
#[test]
fn the_name_of_a_rule_file_stays_on_the_line() {
    let scratch = Scratch::new(&[
        ("a.yaml", "n: 1\n"),
        (
            "rules/x\n\u{1b}[31m.yml",
            &rule(", zz: 1", "{jq: ., message: m}"),
        ),
    ]);
    let run = scratch.run(&["lint", "--rules", "rules", "a.yaml"]);
    assert_eq!(run.code, 3);
    assert!(
        run.stderr
            .starts_with("rules/x\\x0a\\x1b[31m.yml: rule #1 failed to parse: "),
        "{:?}",
        run.stderr
    );
    assert!(!run.stderr.contains('\u{1b}'), "{:?}", run.stderr);
}

/// An inline rule has no file, and its errors are as they were.
#[test]
fn an_inline_rule_names_no_file() {
    let scratch = Scratch::new(&[("a.yaml", "n: 1\n")]);
    for (why, bad, text, code, _) in broken() {
        if code == 5 {
            // A rule that is in no directory has no schema file beside it.
            continue;
        }
        let run = scratch.run(&["check", "--inline", &bad, "a.yaml"]);
        let prefix = if text.starts_with("rule #1") {
            "rule parse error: "
        } else {
            ""
        };
        assert_eq!((run.code, run.stdout.as_str()), (3, ""), "{why}: {run:?}");
        assert!(
            run.stderr.starts_with(&format!("{prefix}{text}")),
            "{why}: {}",
            run.stderr
        );
    }
}

/// What is wrong with the argument, not with a rule in it, is as it was.
#[test]
fn an_unknown_source_names_no_rule_file() {
    let scratch = Scratch::new(&[("a.yaml", "n: 1\n")]);
    for (source, stderr) in [
        ("@std/k8z", "unknown rule @std/k8z"),
        ("nope.yml", "unknown rule nope.yml"),
    ] {
        let run = scratch.run(&["lint", "--rules", source, "a.yaml"]);
        assert_eq!(run.code, 6, "{source}");
        assert!(run.stderr.starts_with(stderr), "{source}: {}", run.stderr);
    }
}

// ---------------------------------------------------------------------------
// Results placed at a rule
// ---------------------------------------------------------------------------

/// A rule of toml files, one with an exception that covers nothing, and one
/// over several files that raises, each in a file of its own.
fn placed() -> Scratch {
    Scratch::new(&[
        ("a.yaml", "n: 1\n"),
        ("rules/a.yml", FINE),
        (
            "rules/deep/unused.yml",
            &format!(
                "{FINE}---\n{{id: t.unused, description: d, severity: error, \
                 match: {{format: toml}}, check: {{jq: empty, message: m}}}}\n"
            ),
        ),
        (
            "rules/except.yml",
            &rule(
                ", except: [{path: a.yaml, reason: gone}]",
                "{jq: empty, message: m}",
            ),
        ),
        (
            "rules/over.yml",
            "{id: t.over, description: d, severity: error, check: {collect: \
             {s: {match: {format: yaml}, jq: .n}}, jq: 'error(\"boom\")', message: m}}\n",
        ),
    ])
}

/// The rule file each kind of result is at.
const PLACES: [(&str, &str, &str); 3] = [
    ("lint.rule_error", "rules/over.yml", "rule did not run"),
    (
        "lint.unused_rule",
        "rules/deep/unused.yml",
        "rule checked no file",
    ),
    (
        "lint.unused_exception",
        "rules/except.yml",
        "exception covers no finding",
    ),
];

#[test]
fn a_result_about_a_rule_is_at_its_file_not_at_the_directory() {
    let scratch = placed();
    let named = ["--rules", "rules"];
    let one_by_one = [
        "--rules",
        "rules/over.yml",
        "--rules",
        "rules/deep/unused.yml",
        "--rules",
        "rules/except.yml",
    ];
    for rules in [&named[..], &one_by_one] {
        let args = [
            &["-F", "json", "lint", "--require-used"],
            rules,
            &["a.yaml"],
        ]
        .concat();
        let run = scratch.run(&args);
        assert_eq!(run.code, 3, "{run:?}");
        let report: Value = serde_json::from_str(&run.stdout).expect("a report");
        let found: Vec<_> = report["diagnostics"]
            .as_array()
            .expect("diagnostics")
            .iter()
            .map(|d| {
                (
                    d["rule_id"].as_str().unwrap_or("-"),
                    d["path"].as_str().unwrap_or("-"),
                    d["line"].as_u64(),
                    d["col"].as_u64(),
                )
            })
            .collect();
        let expected = PLACES.map(|(id, file, _)| (id, file, Some(1), Some(1)));
        assert_eq!(found, expected, "{rules:?}");
        for (_, file, text) in PLACES {
            let line = run.stderr.lines().find(|line| line.contains(text));
            assert!(
                line.is_some_and(|line| line.contains(&format!(" source={file} "))),
                "{file}: {}",
                run.stderr
            );
        }
    }
}

#[test]
fn the_rules_found_without_being_named_are_at_their_file_too() {
    let scratch = placed();
    std::fs::create_dir(scratch.path(".dq")).expect("mkdir");
    std::fs::rename(scratch.path("rules"), scratch.path(".dq/rules")).expect("rename");
    let run = scratch.run(&["-F", "json", "lint", "--require-used", "a.yaml"]);
    let report: Value = serde_json::from_str(&run.stdout).expect("a report");
    for (id, file, _) in PLACES {
        let results = report["diagnostics"].as_array().expect("diagnostics");
        let at: Vec<_> = results.iter().filter(|d| d["rule_id"] == id).collect();
        assert_eq!(at.len(), 1, "{id}: {run:?}");
        assert_eq!(at[0]["path"], format!(".dq/{file}"), "{id}");
    }
}

/// An inline rule has no file to be at. (No rule of `@std` has to be used.)
#[test]
fn a_result_about_a_rule_without_a_file_has_no_path() {
    let scratch = Scratch::new(&[("a.toml", "n = 1\n")]);
    let inline = rule("", "{jq: empty, message: m}");
    let run = scratch.run(&[
        "-F",
        "json",
        "check",
        "--require-used",
        "--inline",
        &inline,
        "a.toml",
    ]);
    assert_eq!(run.code, 3, "{run:?}");
    let report: Value = serde_json::from_str(&run.stdout).expect("a report");
    let result = &report["diagnostics"][0];
    assert_eq!(result["rule_id"], "lint.unused_rule");
    assert!(result["path"].is_null(), "{result}");
    assert!(!run.stderr.contains("source="), "{}", run.stderr);
}
