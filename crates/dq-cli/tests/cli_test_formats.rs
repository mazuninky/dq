//! `dq test` reads a case's input in every format dq reads, taken from
//! `format` or implied by `path`.

mod scratch;

use pretty_assertions::assert_eq;
use scratch::{Run, Scratch};

/// The formats of the registry.
const FORMATS: [&str; 14] = [
    "yaml",
    "json",
    "markdown",
    "hcl",
    "dockerfile",
    "toml",
    "ini",
    "dotenv",
    "csv",
    "tsv",
    "jsonl",
    "xml",
    "frontmatter",
    "ignore-list",
];

/// An input that holds the string `bad` and one that does not, in `format`.
struct Sample {
    format: &'static str,
    /// A path that implies the format; `None` where no name does.
    path: Option<&'static str>,
    firing: &'static str,
    clean: &'static str,
}

const fn sample(
    format: &'static str,
    path: Option<&'static str>,
    firing: &'static str,
    clean: &'static str,
) -> Sample {
    Sample {
        format,
        path,
        firing,
        clean,
    }
}

fn samples() -> Vec<Sample> {
    vec![
        sample("yaml", Some("ci.yaml"), "a: bad\n", "a: good\n"),
        sample(
            "json",
            Some("package.json"),
            r#"{"a": "bad"}"#,
            r#"{"a": "good"}"#,
        ),
        sample("markdown", Some("README.md"), "# bad\n", "# good\n"),
        sample("hcl", Some("main.tf"), "a = \"bad\"\n", "a = \"good\"\n"),
        sample(
            "dockerfile",
            Some("Dockerfile"),
            "FROM bad\n",
            "FROM good\n",
        ),
        sample(
            "toml",
            Some("Cargo.toml"),
            "[package]\nname = \"bad\"\n",
            "[package]\nname = \"good\"\n",
        ),
        sample(
            "ini",
            Some("tox.ini"),
            "[tox]\nenv = bad\n",
            "[tox]\nenv = good\n",
        ),
        // In a `.properties` file `\` at the end of a line continues it; an
        // INI file does not, so only the reader of `.properties` fires.
        sample(
            "ini",
            Some("app.properties"),
            "name=ba\\\nd\n",
            "name=good\n",
        ),
        sample("dotenv", Some(".env.local"), "A=bad\n", "A=good\n"),
        sample("csv", Some("data.csv"), "a,b\n1,bad\n", "a,b\n1,good\n"),
        sample("tsv", Some("data.tsv"), "a\tb\n1\tbad\n", "a\tb\n1\tgood\n"),
        sample(
            "jsonl",
            Some("log.jsonl"),
            "{\"a\": \"good\"}\n{\"a\": \"bad\"}\n",
            "{\"a\": \"good\"}\n",
        ),
        sample(
            "xml",
            Some("pom.xml"),
            "<r><a>bad</a></r>",
            "<r><a>good</a></r>",
        ),
        sample(
            "frontmatter",
            None,
            "---\ntitle: bad\n---\nbody\n",
            "---\ntitle: good\n---\nbad\n",
        ),
        sample(
            "ignore-list",
            Some(".gitignore"),
            "target\nbad\n",
            "target\ngood\n",
        ),
    ]
}

/// A rule that reports a document holding the string `bad` anywhere.
fn rule(id: &str, formats: &str) -> String {
    format!(
        "{{id: {id}, description: d, severity: error, match: {{format: {formats}}}, \
         check: {{jq: 'select([.. | strings] | any(contains(\"bad\")))', message: m}}}}\n"
    )
}

/// A JSON string is a YAML one.
fn quoted(text: &str) -> String {
    serde_json::to_string(text).expect("a string")
}

/// A case of `input` with `keys` beside it, expecting `violations` entries of
/// the rule `id`.
fn case(name: &str, keys: &str, input: &str, id: &str, violations: usize) -> String {
    let expected = vec![format!("{{rule: {id}}}"); violations].join(", ");
    format!(
        "  - name: {name}\n{keys}    input: {}\n    expected:\n      violations: [{expected}]\n",
        quoted(input)
    )
}

fn run_set(files: &[(&str, &str)]) -> Run {
    Scratch::new(files).run(&["test", "set"])
}

fn all_pass(run: &Run, names: &[String]) {
    let mut expected: String = names
        .iter()
        .map(|name| format!("ok set/r.test.yml: {name}\n"))
        .collect();
    let total = names.len();
    expected.push_str(&format!(
        "summary: {total} passed, 0 failed, 0 errored, {total} total\n"
    ));
    assert_eq!(
        (run.stdout.as_str(), run.code),
        (expected.as_str(), 0),
        "{}",
        run.stderr
    );
}

/// One rule and a firing and a clean case for each sample, the format of the
/// case given by `keys`.
fn table(by_path: bool) {
    let mut failures = Vec::new();
    for s in samples() {
        let (keys, formats) = match (by_path, s.path) {
            // `yaml` first: a path that implies nothing would be read as YAML.
            (true, Some(path)) => (
                format!("    path: {path}\n"),
                format!("[yaml, {}]", s.format),
            ),
            (true, None) => continue,
            // No name stands for the reader of `.properties`, a path does.
            (false, Some("app.properties")) => continue,
            (false, _) => (
                format!("    format: {}\n", s.format),
                format!("[{}]", s.format),
            ),
        };
        let tests = format!(
            "tests:\n{}{}",
            case("fires", &keys, s.firing, "t.r", 1),
            case("clean", &keys, s.clean, "t.r", 0),
        );
        let run = run_set(&[
            ("set/r.yml", &rule("t.r", &formats)),
            ("set/r.test.yml", &tests),
        ]);
        let expected = "ok set/r.test.yml: fires\nok set/r.test.yml: clean\n\
                        summary: 2 passed, 0 failed, 0 errored, 2 total\n";
        if (run.stdout.as_str(), run.code) != (expected, 0) {
            failures.push(format!(
                "{} {:?}: exit {}\n{}{}",
                s.format, s.path, run.code, run.stdout, run.stderr
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_table_holds_every_format() {
    for format in FORMATS {
        assert!(samples().iter().any(|s| s.format == format), "{format}");
    }
}

#[test]
fn a_case_takes_every_format_by_name() {
    table(false);
}

#[test]
fn a_case_takes_every_format_its_path_implies() {
    table(true);
}

#[test]
fn files_of_a_case_may_be_of_two_formats() {
    let files = |toml: &str, ini: &str| {
        format!(
            "    files:\n      - {{path: Cargo.toml, input: {}}}\n      \
             - {{path: tox.ini, input: {}}}\n",
            quoted(toml),
            quoted(ini)
        )
    };
    let tests = format!(
        "tests:\n  - name: both\n{}    expected:\n      violations: \
         [{{rule: t.r, path: Cargo.toml}}, {{rule: t.r, path: tox.ini}}]\n  \
         - name: none\n{}    expected:\n      violations: []\n",
        files("a = \"bad\"\n", "[s]\na = bad\n"),
        files("a = \"good\"\n", "[s]\na = good\n"),
    );
    let run = run_set(&[
        ("set/r.yml", &rule("t.r", "[toml, ini]")),
        ("set/r.test.yml", &tests),
    ]);
    all_pass(&run, &["both".to_owned(), "none".to_owned()]);
}

/// The reader of TOML gives positions, so a case may hold a `line`.
#[test]
fn a_toml_case_holds_the_line() {
    let rule = "{id: t.r, description: d, severity: error, match: {format: toml}, \
                check: {jq: 'select(.package.name == \"bad\")', message: m}, \
                loc: {pointer: '\"/package/name\"'}}\n";
    let tests = |line: u32| {
        format!(
            "tests:\n  - name: at\n    path: Cargo.toml\n    input: \
             \"# c\\n[package]\\nname = \\\"bad\\\"\\n\"\n    expected:\n      \
             violations: [{{rule: t.r, line: {line}}}]\n"
        )
    };

    let run = run_set(&[("set/r.yml", rule), ("set/r.test.yml", &tests(3))]);
    all_pass(&run, &["at".to_owned()]);

    let run = run_set(&[("set/r.yml", rule), ("set/r.test.yml", &tests(1))]);
    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains("missing: rule=t.r line=1\n"),
        "{}",
        run.stdout
    );
}

#[test]
fn an_unknown_format_names_those_there_are() {
    let tests = format!(
        "tests:\n{}{}{}",
        case("typo", "    format: ymal\n", "a: bad\n", "t.r", 1),
        case(
            "typo-at-a-path",
            "    path: a.yaml\n    format: ymal\n",
            "a: bad\n",
            "t.r",
            1
        ),
        case("fires", "    format: yaml\n", "a: bad\n", "t.r", 1),
    );
    let run = run_set(&[
        ("set/r.yml", &rule("t.r", "yaml")),
        ("set/r.test.yml", &tests),
    ]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    for name in ["typo", "typo-at-a-path"] {
        let start = format!("ERROR set/r.test.yml: {name} (");
        let line = run
            .stdout
            .lines()
            .find(|line| line.starts_with(&start))
            .unwrap_or_else(|| panic!("{}", run.stdout));
        assert!(line.contains("ymal"), "{line}");
        let words: Vec<&str> = line
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .collect();
        for format in FORMATS {
            assert!(words.contains(&format), "{format} is not named: {line}");
        }
    }
    assert!(
        run.stdout.contains("ok set/r.test.yml: fires\n"),
        "{}",
        run.stdout
    );
}

#[test]
fn an_input_that_does_not_parse_is_an_error_of_the_case() {
    let broken = [
        ("toml", "a = \n"),
        ("ini", "[x\n"),
        ("dotenv", "A=\"x\n"),
        ("csv", "a,b\n1\n"),
        ("tsv", "a\tb\n1\n"),
        ("jsonl", "{\"a\": 1}\n{\n"),
        ("xml", "<a>\n"),
        ("frontmatter", "---\na: [\n---\n"),
    ];
    let mut failures = Vec::new();
    for (format, input) in broken {
        let keys = format!("    format: {format}\n");
        let tests = format!("tests:\n{}", case("broken", &keys, input, "t.r", 1));
        let run = run_set(&[
            ("set/r.yml", &rule("t.r", format)),
            ("set/r.test.yml", &tests),
        ]);
        let start = format!("ERROR set/r.test.yml: broken ({format} parse error: ");
        if run.code != 4
            || !run.stdout.starts_with(&start)
            || !run
                .stdout
                .ends_with("summary: 0 passed, 0 failed, 1 errored, 1 total\n")
        {
            failures.push(format!("{format}: exit {}\n{}", run.code, run.stdout));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
