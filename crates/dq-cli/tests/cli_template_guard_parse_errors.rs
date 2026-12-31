//! A file that holds templates and does not parse: the parser's error when
//! the templates have nothing to do with it, the guard's refusal when they do
//! or may.

mod scratch;

use pretty_assertions::assert_eq;
use scratch::{Run, Scratch};
use serde_json::Value;

/// A template in a heredoc, and `user` twice further down.
const HCL: &str = r#"job "api" {
  template {
    data = <<EOT
port = {{ env "PORT" }}
EOT
  }
  task "t" {
    user = "a"
    user = "b"
  }
}
"#;

const HCL_TWICE: &str =
    "invalid attribute; expected unique attribute key; found redefined attribute";

/// Files whose error is not that of a template: name, text, and the line,
/// column and message of the error.
const OWN_ERRORS: [(&str, &str, u64, u64, &str); 9] = [
    ("dup.hcl", HCL, 9, 5, HCL_TWICE),
    // The error comes before the template.
    (
        "before.hcl",
        "a = 1\na = 2\nb = <<EOT\n{{ x }}\nEOT\n",
        2,
        1,
        HCL_TWICE,
    ),
    (
        "dup.yaml",
        "a: \"{{ .x }}\"\nb: 1\nb: 2\n",
        3,
        1,
        "duplicate entry with key \"b\"",
    ),
    // YAML reads the template as a mapping, and the error is another one.
    (
        "value.yaml",
        "a: {{ .x }}\nb: 1\nb: 2\n",
        3,
        1,
        "duplicate entry with key \"b\"",
    ),
    (
        "tab.yaml",
        "run: echo ${{ x }}\nb:\n\tc: 1\n",
        3,
        1,
        "found character that cannot start any token, while scanning for the next token",
    ),
    (
        "dup.toml",
        "a = \"{{ x }}\"\nb = 1\nb = 2\n",
        3,
        1,
        "duplicate key",
    ),
    (
        "value.toml",
        "a = \"{{ x }}\"\nb = \nc = 1\n",
        2,
        5,
        "string values must be quoted, expected literal string",
    ),
    (
        "value.json",
        "{\n  \"a\": \"{{ x }}\",\n  \"b\": oops\n}\n",
        3,
        8,
        "expected JSON value (object, array, scalar)",
    ),
    // No template between the tag and the one it should close.
    (
        "tag.xml",
        "<a>\n  <b>{{ x }}</b>\n  <c></d>\n</a>\n",
        3,
        6,
        "XML parse error: closing tag </d> does not match <c>",
    ),
];

/// Handlebars branches in the comments of TOML and HCL.
const BARS: &str = "# {{#if prod}}\na = 1\n# {{else}}\na = 2\n# {{/if}}\n";

/// Files the guard refuses, and the line of the template it names.
const REFUSED: [(&str, &str, u64); 28] = [
    // The template is what does not parse.
    (
        "nested.yaml",
        "spec:\n  {{- if .x }}\n  replicas: 2\n  {{- end }}\n  b: 1\n",
        2,
    ),
    (
        "whole.yaml",
        "{{- if .x }}\nkind: A\nspec:\n  a: 1\n{{- end }}\n",
        1,
    ),
    (
        "include.yaml",
        "metadata:\n  labels:\n    {{- include \"l\" . | nindent 4 }}\n  name: x\n",
        3,
    ),
    (
        "else.yaml",
        "{{ if x }}\na: 1\n{{ else }}\na: 2\n{{ end }}\n",
        1,
    ),
    // A template on a line of its own, where YAML looks for a key: both
    // readings fail on the line below it, and with the same words.
    ("between.yaml", "a: 1\n{{- if .x }}\nb: 2\n{{- end }}\n", 2),
    (
        "item.yaml",
        "a:\n  - 1\n  {{- if .x }}\n  - 2\n  {{- end }}\n",
        3,
    ),
    (
        "range.yaml",
        "a:\n{{- range .x }}\n  - b: {{ . }}\n{{- end }}\n",
        2,
    ),
    (
        "block.yaml",
        "a:\n  b: 1\n{{ toYaml .x | indent 2 }}\n  c: 2\n",
        3,
    ),
    (
        "partial.yaml",
        "kind: A\nspec: x\n{{ template \"x\" . }}\nname: b\n",
        3,
    ),
    (
        "if.hcl",
        "b {\n  {{ if x }}\n  a = 1\n  {{ else }}\n  a = 2\n  {{ end }}\n}\n",
        2,
    ),
    (
        "if.toml",
        "{{ if x }}\na = 1\n{{ else }}\na = 2\n{{ end }}\n",
        1,
    ),
    // A template that does not parse, before an error that is not its own.
    ("both.json", "{\n  \"a\": {{ x }},\n  \"b\": oops\n}\n", 2),
    // The error is about lines above, which a template may have written.
    (
        "between.xml",
        "<a>\n  <b>\n  {{ x }}\n  </c></b>\n</a>\n",
        3,
    ),
    ("fields.csv", "a,b\n{{ x }},2\n1,2,3\n", 2),
    // The template may write what the lines below it go on with.
    (
        "map.yaml",
        "apiVersion: v1\nkind: ConfigMap\ndata: {{ include \"app.data\" . | nindent 2 }}\n  # ours\n  k: v\n",
        3,
    ),
    ("list.yaml", "- {{ include \"x\" . }}\n  # c\n  b: 1\n", 1),
    (
        "map.md",
        "---\ntitle: a\ndata: {{ include \"x\" . }}\n  # ours\n  k: v\n---\n# T\n",
        3,
    ),
    (
        "list.md",
        "---\n- {{ include \"x\" . }}\n  # c\n  b: 1\n---\n# T\n",
        2,
    ),
    (
        "Dockerfile",
        "FROM x\nSHELL \\\n  {{ .shell }}\nRUN foo\n",
        3,
    ),
    ("alias.yaml", "x: {{ .a }}\ny: *a\n", 1),
    (".env", "A=\"x\n{{ .y }}\nB=1\n", 2),
    // One of two branches in comments is written. `{{#if` is no marker
    // of the guard, so it names the `{{else}}`.
    (
        "bars.yaml",
        "# {{#if prod}}\na: 1\n# {{else}}\na: 2\n# {{/if}}\n",
        3,
    ),
    ("bars.toml", BARS, 3),
    ("bars.hcl", BARS, 3),
    // The error is on the line of a template.
    ("line.hcl", "a = 1\na = \"{{ x }}\"\n", 2),
    ("line.yaml", "a: 1\na: \"{{ .x }}\"\n", 2),
    ("line.toml", "b = 1\nb = \"{{ x }}\"\n", 2),
    ("line.json", "{\n  \"a\": \"{{ x }}\" oops\n}\n", 2),
];

/// The one result of `run`, a `-F json` report.
fn result(run: &Run) -> Value {
    let report: Value = serde_json::from_str(&run.stdout).unwrap_or_default();
    let results = report["diagnostics"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(results.len(), 1, "{run:?}");
    results[0].clone()
}

#[test]
fn an_error_the_templates_do_not_cause_is_the_parsers_own_in_lint() {
    for (name, text, line, col, message) in OWN_ERRORS {
        let scratch = Scratch::new(&[(name, text)]);
        let run = scratch.run(&["-F", "json", "lint", name]);
        assert_eq!(run.code, 3, "{name}: {run:?}");
        let found = result(&run);
        assert_eq!(
            (
                found["rule_id"].as_str(),
                found["path"].as_str(),
                found["line"].as_u64(),
                found["col"].as_u64(),
                found["message"].as_str(),
            ),
            (
                Some("lint.parse"),
                Some(name),
                Some(line),
                Some(col),
                Some(message)
            )
        );
        let console = scratch.run(&["lint", name]);
        assert_eq!((console.code, console.stdout.as_str()), (3, ""), "{name}");
        assert!(
            console.stderr.starts_with(&format!(
                "parse error in {name}: {message}\n  --> {name}:{line}:{col}\n"
            )),
            "{name}: {}",
            console.stderr
        );
    }
}

/// The same error as for the file read without a guard, by every command
/// that reads a file, and nothing is written.
#[test]
fn every_command_returns_the_error_it_has_without_a_guard() {
    for (name, text, ..) in OWN_ERRORS {
        let scratch = Scratch::new(&[(name, text)]);
        for (args, code) in [
            (&["get", name, "/a"][..], 3),
            (&["set", name, "/a", "1"], 3),
            (&["-i", "set", name, "/a", "1"], 3),
            (&["del", name, "/a"], 3),
            (&["paths", name], 3),
            (&["-F", "json", "convert", name], 3),
            (&["lint", name], 3),
            // As for any other file that is not valid.
            (&["validate", name], 4),
            (&["-F", "json", "validate", name], 4),
        ] {
            let run = scratch.run(args);
            let unguarded = scratch.run(&[&["--allow-templates"], args].concat());
            assert_eq!(run, unguarded, "{args:?}");
            assert_eq!(run.code, code, "{args:?}: {run:?}");
            assert!(!run.stderr.contains("template"), "{args:?}: {run:?}");
        }
        let kept = std::fs::read_to_string(scratch.path(name)).expect("read");
        assert_eq!(kept, text, "{name}");
    }
}

/// `dq jq` takes no option of the guard, so it is compared with the same file
/// without a template.
#[test]
fn jq_returns_the_error_too() {
    let scratch = Scratch::new(&[
        ("t.yaml", "a: \"{{ .x }}\"\nb: 1\nb: 2\n"),
        ("plain/t.yaml", "a: \"x\"\nb: 1\nb: 2\n"),
        ("helm.yaml", "a: {{ .x }}\n"),
    ]);
    // Without `--no-color`, which is no option of jq.
    let jq = |file: &str| {
        let out = assert_cmd::Command::cargo_bin("dq")
            .expect("dq binary built")
            .env("HOME", scratch.path(""))
            .env_remove("CLICOLOR_FORCE")
            .current_dir(scratch.path(""))
            .timeout(scratch::DEADLINE)
            .args(["jq", ".", file])
            .output()
            .expect("run dq");
        let stderr = String::from_utf8(out.stderr).expect("UTF-8 stderr");
        (out.status.code(), stderr.replace("plain/", ""))
    };
    let (code, stderr) = jq("t.yaml");
    assert!(
        stderr.contains("duplicate entry with key \"b\" at line 3, column 1"),
        "{stderr}"
    );
    assert_eq!((code, stderr), jq("plain/t.yaml"));

    let (code, stderr) = jq("helm.yaml");
    assert_eq!(code, Some(5));
    assert!(stderr.contains("template syntax (line 1)"), "{stderr}");
}

#[test]
fn an_error_a_template_causes_or_may_cause_stays_the_guards_refusal() {
    let mut wrong = Vec::new();
    for (name, text, line) in REFUSED {
        let scratch = Scratch::new(&[(name, text)]);
        let run = scratch.run(&["-F", "json", "lint", name]);
        let found = result(&run);
        let got = (
            run.code,
            found["rule_id"].as_str().unwrap_or("-").to_owned(),
            found["line"].as_u64(),
        );
        if got != (3, "lint.templated_file".to_owned(), Some(line)) {
            wrong.push(format!("{name}: {got:?} {}", found["message"]));
            continue;
        }
        for args in [
            &["get", name, "/a"][..],
            &["set", name, "/a", "1"],
            &["validate", name],
        ] {
            let run = scratch.run(args);
            assert_eq!((run.code, run.stdout.as_str()), (3, ""), "{args:?}");
            assert!(
                run.stderr
                    .starts_with(&format!("file contains Go template syntax (line {line}): "))
                    && run.stderr.contains("hint: use --allow-templates"),
                "{args:?}: {}",
                run.stderr
            );
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// About 1 MB on one line. A read whose time grows with the square of the
/// templates takes half a minute at the least; one that does not, a second.
#[test]
fn many_templates_on_a_line_are_read_in_time() {
    let pairs: Vec<String> = (0..40_000)
        .map(|n| format!(r#""k{n}": "{{{{ .v{n} }}}}""#))
        .collect();
    let text = format!("{{{}, \"z\": oops}}", pairs.join(","));
    let scratch = Scratch::new(&[("big.json", &text)]);
    let out = assert_cmd::Command::cargo_bin("dq")
        .expect("dq binary built")
        .env("HOME", scratch.path(""))
        .current_dir(scratch.path(""))
        .timeout(std::time::Duration::from_secs(10))
        .args(["-F", "json", "lint", "big.json"])
        .output()
        .expect("run dq");
    assert_eq!(out.status.code(), Some(3), "killed when there is no code");
    // The error is on the line of the templates.
    let report: Value = serde_json::from_slice(&out.stdout).expect("a report");
    assert_eq!(report["diagnostics"][0]["rule_id"], "lint.templated_file");
}
