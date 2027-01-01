//! `match.glob`, `match.not` and `match.segments`, for a jq rule, a pattern
//! rule, a source of `check.collect` and a nested rule.

mod scratch;

use pretty_assertions::assert_eq;
use scratch::{Run, Scratch};
use serde_json::Value;

const FILES: [&str; 6] = [
    "a.yaml",
    "src/a.yaml",
    "src/deep/b.yaml",
    "src/deep/gen.yaml",
    "srcx.yaml",
    "vendor/c.yaml",
];

/// The keys of `match` beside `format`, and the files of [`FILES`] the rule
/// then checks.
const GLOBS: &[(&str, &[&str])] = &[
    ("", &FILES),
    ("glob: '*.yaml'", &FILES),
    ("glob: '*.yaml', segments: false", &FILES),
    ("glob: '*.yaml', segments: true", &["a.yaml", "srcx.yaml"]),
    (
        "glob: 'src/*.yaml'",
        &["src/a.yaml", "src/deep/b.yaml", "src/deep/gen.yaml"],
    ),
    ("glob: 'src/*.yaml', segments: true", &["src/a.yaml"]),
    ("glob: 'src?a.yaml'", &["src/a.yaml"]),
    ("glob: 'src?a.yaml', segments: true", &[]),
    ("glob: '**/*.yaml', segments: true", &FILES),
    (
        "glob: 'src/**', segments: true",
        &["src/a.yaml", "src/deep/b.yaml", "src/deep/gen.yaml"],
    ),
    (
        "glob: 'src/**/b.yaml', segments: true",
        &["src/deep/b.yaml"],
    ),
    ("glob: './src/*.yaml', segments: true", &["src/a.yaml"]),
    ("glob: ['a.yaml', 'vendor/*']", &["a.yaml", "vendor/c.yaml"]),
    ("glob: ['a.yaml']", &["a.yaml"]),
    ("glob: ['a.yaml', 'a.*']", &["a.yaml"]),
    ("not: 'src/**'", &["a.yaml", "srcx.yaml", "vendor/c.yaml"]),
    ("not: ['src/**', 'vendor/**']", &["a.yaml", "srcx.yaml"]),
    (
        "glob: ['src/**', 'vendor/**'], not: ['**/gen.yaml', 'vendor/*']",
        &["src/a.yaml", "src/deep/b.yaml"],
    ),
    ("glob: 'src/**', not: '**'", &[]),
    ("not: '*.yaml'", &[]),
    (
        "not: '*.yaml', segments: true",
        &[
            "src/a.yaml",
            "src/deep/b.yaml",
            "src/deep/gen.yaml",
            "vendor/c.yaml",
        ],
    ),
    (
        "not: './vendor/*'",
        &[
            "a.yaml",
            "src/a.yaml",
            "src/deep/b.yaml",
            "src/deep/gen.yaml",
            "srcx.yaml",
        ],
    ),
];

fn jq_rule(keys: &str) -> String {
    format!(
        "{{id: t.r, description: d, severity: error, match: {{format: yaml, {keys}}}, \
         check: {{jq: 'select(.bad == true)', message: m}}}}\n"
    )
}

fn pattern_rule(keys: &str) -> String {
    format!(
        "{{id: t.r, description: d, severity: error, match: {{{keys}}}, \
         check: {{pattern: bad, message: m}}}}\n"
    )
}

fn scratch(rule: &str) -> Scratch {
    let files: Vec<(&str, &str)> = FILES.iter().map(|f| (*f, "bad: true\n")).collect();
    let scratch = Scratch::new(&files);
    scratch.write("r.yml", rule);
    scratch
}

/// `-F json lint --rules r.yml` of all of [`FILES`], spelled with `prefix`.
fn lint(scratch: &Scratch, prefix: &str) -> Run {
    let files: Vec<String> = FILES.iter().map(|f| format!("{prefix}{f}")).collect();
    let mut args = vec!["-F", "json", "lint", "--rules", "r.yml"];
    args.extend(files.iter().map(String::as_str));
    scratch.run(&args)
}

fn report(run: &Run) -> Option<Vec<Value>> {
    let report: Value = serde_json::from_str(&run.stdout).ok()?;
    report["diagnostics"].as_array().cloned()
}

/// The paths with a result, without a leading `./`, sorted; `None` for no
/// report.
fn paths(run: &Run) -> Option<Vec<String>> {
    let mut paths: Vec<String> = report(run)?
        .iter()
        .map(|d| {
            let path = d["path"].as_str().unwrap_or("-");
            path.strip_prefix("./").unwrap_or(path).to_owned()
        })
        .collect();
    paths.sort();
    Some(paths)
}

fn table(rule: fn(&str) -> String, prefix: &str) {
    let mut wrong = Vec::new();
    for (keys, expected) in GLOBS {
        let run = lint(&scratch(&rule(keys)), prefix);
        let expected: Vec<String> = expected.iter().map(|p| (*p).to_owned()).collect();
        let code = if expected.is_empty() { 0 } else { 4 };
        if run.code != code || paths(&run).as_ref() != Some(&expected) {
            wrong.push(format!(
                "{{{keys}}}: expected {code} {expected:?}, got {} {:?}\n{}",
                run.code,
                paths(&run),
                run.stderr
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_globs_of_a_jq_rule() {
    table(jq_rule, "");
}

#[test]
fn the_globs_of_a_pattern_rule() {
    table(pattern_rule, "");
}

#[test]
fn a_leading_dot_of_the_file_does_not_count() {
    table(jq_rule, "./");
    table(pattern_rule, "./");
}

/// Keys of `match` that make the rule wrong, and a word of the error.
const BROKEN: &[(&str, &str)] = &[
    ("glob: []", "glob"),
    ("not: []", "not"),
    ("glob: 'a['", "a["),
    ("glob: ['a.yaml', 'a[']", "a["),
    ("not: 'a['", "a["),
    ("not: ['a.yaml', 'a[']", "a["),
    ("glob: ['a.yaml', null]", "glob"),
    ("not: ['a.yaml', null]", "not"),
    ("not: {a: 1}", "not"),
    ("segments: 'yes'", "segments"),
    ("glob: 1.10", "quotes"),
    ("nope: 'a'", "nope"),
];

#[test]
fn a_wrong_glob_is_exit_3_with_the_file_and_the_rule() {
    let mut wrong = Vec::new();
    for rule in [jq_rule as fn(&str) -> String, pattern_rule] {
        for (keys, word) in BROKEN {
            let run = lint(&scratch(&rule(keys)), "");
            let all = format!("{}\n{}", run.stdout, run.stderr);
            let named = ["t.r", "r.yml", word].iter().all(|w| all.contains(w));
            if run.code != 3 || !named {
                wrong.push(format!("{{{keys}}}: exit {}\n{all}", run.code));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// No file has the empty name: the entry takes nothing, or the rule is
/// refused. It never takes everything.
#[test]
fn an_empty_string_is_no_wildcard() {
    for (keys, expected) in [("glob: ''", &[][..]), ("glob: ['', 'a.yaml']", &["a.yaml"])] {
        for rule in [jq_rule as fn(&str) -> String, pattern_rule] {
            let run = lint(&scratch(&rule(keys)), "");
            if run.code == 3 {
                continue;
            }
            let expected: Vec<String> = expected.iter().map(|p| (*p).to_owned()).collect();
            assert_eq!(paths(&run), Some(expected), "{keys}: {}", run.stderr);
        }
    }
}

// ---------------------------------------------------------------------------
// Sources of `collect`, and nested rules
// ---------------------------------------------------------------------------

/// `n` of each file a source of `collect` with `keys` reads, one finding each.
fn gathered(keys: &str) -> (i32, Vec<String>) {
    let rule = format!(
        "id: t.c\ndescription: d\nseverity: error\ncheck:\n  collect:\n    \
         s: {{match: {{format: yaml, {keys}}}, jq: '.n'}}\n  jq: '.s[]'\n  \
         message: '{{{{ .value }}}}'\n"
    );
    let scratch = Scratch::new(&[]);
    scratch.write("r.yml", &rule);
    for file in FILES {
        scratch.write(file, &format!("n: {file}\n"));
    }
    let run = lint(&scratch, "");
    let mut found: Vec<String> = report(&run)
        .unwrap_or_else(|| panic!("exit {}: {}{}", run.code, run.stdout, run.stderr))
        .iter()
        .map(|d| d["message"].as_str().unwrap_or("-").to_owned())
        .collect();
    found.sort();
    (run.code, found)
}

#[test]
fn the_globs_of_a_source_of_collect() {
    for (keys, expected) in [
        (
            "glob: ['a.yaml', 'vendor/*']",
            &["a.yaml", "vendor/c.yaml"][..],
        ),
        ("not: ['src/**', 'vendor/**']", &["a.yaml", "srcx.yaml"]),
        ("glob: '*.yaml', segments: true", &["a.yaml", "srcx.yaml"]),
        (
            "glob: 'src/**', not: '*/deep/*', segments: true",
            &["src/a.yaml"],
        ),
    ] {
        let expected: Vec<String> = expected.iter().map(|p| (*p).to_owned()).collect();
        assert_eq!(gathered(keys), (4, expected), "{keys}");
    }
}

/// The Markdown files with a result of a rule nested with `keys`, over a
/// `bad: true` code block in each of `a.md`, `docs/b.md` and `docs/deep/c.md`.
fn nested(keys: &str) -> (i32, Option<Vec<String>>, String) {
    let rule = format!(
        r#"id: t.n
description: d
severity: error
match: {{format: markdown}}
check:
  extract: |
    [paths(objects | select(.type == "code_block" and .lang == "yaml")) as $p |
     getpath($p) as $node |
     {{value: $node.value, format: "yaml", anchor: (($p + ["value"]) | map("/" + tostring) | add)}}]
  nested:
    id: t.n.inner
    description: d
    severity: error
    match: {{format: yaml, {keys}}}
    check: {{jq: 'select(.bad == true)', message: inner}}
  message: outer
"#
    );
    let files = ["a.md", "docs/b.md", "docs/deep/c.md"];
    let scratch = Scratch::new(&files.map(|f| (f, "```yaml\nbad: true\n```\n")));
    scratch.write("r.yml", &rule);
    let args = [&["-F", "json", "lint", "--rules", "r.yml"][..], &files].concat();
    let run = scratch.run(&args);
    (run.code, paths(&run), run.stderr)
}

#[test]
fn the_globs_of_a_nested_rule_are_of_the_outer_file() {
    for (keys, expected) in [
        (
            "glob: ['a.md', 'docs/deep/*']",
            &["a.md", "docs/deep/c.md"][..],
        ),
        ("not: 'docs/**'", &["a.md"]),
        ("glob: 'docs/*.md', segments: true", &["docs/b.md"]),
    ] {
        let (code, found, stderr) = nested(keys);
        let expected: Vec<String> = expected.iter().map(|p| (*p).to_owned()).collect();
        assert_eq!((code, found), (4, Some(expected)), "{keys}: {stderr}");
    }
}

#[test]
fn dq_test_and_dq_check_know_not_and_segments() {
    let rule = "{id: t.r, description: d, severity: error, \
                match: {format: yaml, glob: ['src/*', 'x/*'], not: 'x/*', segments: true}, \
                check: {jq: 'select(.bad == true)', message: m}}\n";
    let cases = "tests:\n\
        - {name: in, path: src/a.yaml, input: 'bad: true', expected: {violations: [{rule: t.r}]}}\n\
        - {name: deep, path: src/d/a.yaml, input: 'bad: true', expected: {violations: []}}\n\
        - {name: not, path: x/a.yaml, input: 'bad: true', expected: {violations: []}}\n";
    let scratch = Scratch::new(&[("set/r.yml", rule), ("set/r.test.yml", cases)]);

    let run = scratch.run(&["test", "set"]);
    assert_eq!(run.code, 0, "{}\n{}", run.stdout, run.stderr);

    for (file, code) in [("src/a.yaml", 4), ("src/d/a.yaml", 0), ("x/a.yaml", 0)] {
        scratch.write(file, "bad: true\n");
        let run = scratch.run(&["check", "--rule", "set/r.yml", file]);
        assert_eq!(run.code, code, "{file}: {}\n{}", run.stdout, run.stderr);
    }
}
