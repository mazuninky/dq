//! What `lint` and `check` print on the console: a line per finding,
//! `PATH:LINE:COL: SEVERITY: MESSAGE [RULE]`, and `no findings` when there
//! is none, or `nothing checked` when no rule checked a file. A run over a repository is in `lint_repository/console.rs`.

mod scratch;

use assert_cmd::Command;
use pretty_assertions::assert_eq;
use scratch::{DEADLINE, Run, Scratch};

/// Three rules: every `errors` as an error at the start of the file, `port`
/// as a warning and `note` as an info, each at its place.
const RULES: &str = r#"
{id: t.e, description: d, severity: error, match: {format: [yaml, json]},
 check: {jq: '.errors[]?', message: '{{.}}'}, references: ['https://example.com/why']}
---
{id: t.w, description: d, severity: warn, match: {format: [yaml, json]},
 check: {jq: '.port // empty', message: 'port {{.}} is taken'}, loc: {pointer: '"/port"'}}
---
{id: t.i, description: d, severity: info, match: {format: [yaml, json]},
 check: {jq: '.note // empty', message: 'a note'}, loc: {pointer: '"/note"'}}
"#;

const ONE_ERROR: &str = "lint reported 1 error-severity diagnostic(s)\n";

/// `files`, with [`RULES`] in `r.yml`.
fn scratch(files: &[(&str, &str)]) -> Scratch {
    let scratch = Scratch::new(files);
    scratch.write("r.yml", RULES);
    scratch
}

/// stdout of `dq ARGS` with colour forced, and with none.
fn in_both_colours(scratch: &Scratch, args: &[&str]) -> (String, String) {
    let run = |variable: &str| {
        let mut cmd = Command::cargo_bin("dq").expect("dq binary built");
        cmd.env_clear();
        if let Ok(path) = std::env::var("PATH") {
            cmd.env("PATH", path);
        }
        let out = cmd
            .env("HOME", scratch.path(""))
            .env(variable, "1")
            .current_dir(scratch.path(""))
            .timeout(DEADLINE)
            .args(args)
            .output()
            .expect("run dq");
        String::from_utf8(out.stdout).expect("UTF-8 stdout")
    };
    (run("CLICOLOR_FORCE"), run("NO_COLOR"))
}

/// `text` without its colour sequences (`ESC [ … m`), and the pieces that
/// were coloured.
fn without_colour(text: &str) -> (String, Vec<String>) {
    let mut pieces = text.split("\x1b[");
    let mut plain = pieces.next().unwrap_or_default().to_owned();
    let mut coloured = Vec::new();
    for piece in pieces {
        let (codes, rest) = piece.split_once('m').expect("a colour sequence");
        assert!(
            codes.bytes().all(|b| b.is_ascii_digit() || b == b';'),
            "not a colour: {codes:?} in {text:?}"
        );
        if !matches!(codes, "" | "0") {
            coloured.push(rest.to_owned());
        }
        plain.push_str(rest);
    }
    (plain, coloured)
}

// ---------------------------------------------------------------------------
// The line
// ---------------------------------------------------------------------------

#[test]
fn a_finding_is_a_line_with_its_place_severity_message_and_rule() {
    for (name, file, stdout, code, stderr) in [
        (
            "error at the start",
            "errors: [no reason]\n",
            "a.yaml:1:1: error: no reason [t.e]\n",
            4,
            ONE_ERROR,
        ),
        (
            "warn at a place",
            "a: 1\nport: 80\n",
            "a.yaml:2:7: warn: port 80 is taken [t.w]\n",
            0,
            "",
        ),
        (
            "info at a place",
            "note: x\n",
            "a.yaml:1:7: info: a note [t.i]\n",
            0,
            "",
        ),
        // The order is the one of the rules, not of the lines.
        (
            "all three",
            "note: x\nport: 80\nerrors: [one, two]\n",
            "a.yaml:1:1: error: one [t.e]\n\
             a.yaml:1:1: error: two [t.e]\n\
             a.yaml:2:7: warn: port 80 is taken [t.w]\n\
             a.yaml:1:7: info: a note [t.i]\n",
            4,
            "lint reported 2 error-severity diagnostic(s)\n",
        ),
        ("none", "a: 1\n", "no findings\n", 0, ""),
    ] {
        let scratch = scratch(&[("a.yaml", file)]);
        let expected = Run {
            code,
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
        };
        for args in [
            &["lint", "--rules", "r.yml", "a.yaml"][..],
            &["check", "--rule", "r.yml", "a.yaml"],
            &["-F", "console", "lint", "--rules", "r.yml", "a.yaml"],
            &["-q", "lint", "--rules", "r.yml", "a.yaml"],
        ] {
            assert_eq!(scratch.run(args), expected, "{name}: {args:?}");
        }
        // stdin is the file `-`.
        for args in [
            &["--input-format", "yaml", "lint", "--rules", "r.yml", "-"][..],
            &["--input-format", "yaml", "check", "--rule", "r.yml", "-"],
        ] {
            let run = scratch.run_with_stdin(args, file);
            let stdout = stdout.replace("a.yaml:", "-:");
            assert_eq!((run.code, run.stdout), (code, stdout), "{name}: {args:?}");
        }
    }
}

#[test]
fn files_and_rules_come_in_the_order_they_are_named() {
    let scratch = scratch(&[
        ("a.yaml", "port: 1\nerrors: [x]\n"),
        ("sub/b.yaml", "errors: [y]\n"),
        ("clean.yaml", "a: 1\n"),
    ]);
    scratch.write(
        "z.yml",
        "{id: t.z, description: d, severity: info, match: {format: yaml}, \
         check: {jq: 'select(.port)', message: z}}",
    );

    let run = scratch.run(&[
        "lint",
        "--rules",
        "z.yml",
        "--rules",
        "r.yml",
        "sub/b.yaml",
        "clean.yaml",
        "a.yaml",
    ]);

    assert_eq!(
        run.stdout,
        "sub/b.yaml:1:1: error: y [t.e]\n\
         a.yaml:1:1: info: z [t.z]\n\
         a.yaml:1:1: error: x [t.e]\n\
         a.yaml:1:7: warn: port 1 is taken [t.w]\n"
    );
}

#[test]
fn strict_changes_the_exit_code_and_not_the_line() {
    let scratch = scratch(&[("a.yaml", "port: 80\n")]);
    let run = scratch.run(&["--strict", "lint", "--rules", "r.yml", "a.yaml"]);
    assert_eq!(
        run,
        Run {
            code: 1,
            stdout: "a.yaml:1:7: warn: port 80 is taken [t.w]\n".to_owned(),
            stderr: "lint reported 1 warning(s) under --strict\n".to_owned(),
        }
    );
}

/// A message is what the file and the rule make it: it cannot end the line,
/// start another one, or reach the terminal.
#[test]
fn a_message_stays_on_its_line_whatever_it_holds() {
    let scratch = scratch(&[]);
    for (json, printed) in [
        (
            r"a\nb.yaml:1:1: error: forged",
            r"a\x0ab.yaml:1:1: error: forged",
        ),
        (r"a\r\nb", r"a\x0d\x0ab"),
        (r"a\tb", r"a\x09b"),
        (r"\u001b[31mred", r"\x1b[31mred"),
        (r"\u009b31mred", r"\x9b31mred"),
        (r"a\u0085b\u007f", r"a\x85b\x7f"),
        (r"a\u202eb\u2066c", r"a\u202eb\u2066c"),
        (r"a\u061cb", r"a\u061cb"),
        (r"a\u2028b\u2029c", r"a\u2028b\u2029c"),
        ("界 é 🦀", "界 é 🦀"),
        // What flow YAML would have quoted is as the rule wrote it.
        (r#"it's {a: [1]} #, \"x\""#, r#"it's {a: [1]} #, "x""#),
    ] {
        scratch.write("a.json", &format!(r#"{{"errors": ["{json}"]}}"#));
        let run = scratch.run(&["lint", "--rules", "r.yml", "a.json"]);
        assert_eq!(
            run,
            Run {
                code: 4,
                stdout: format!("a.json:1:1: error: {printed} [t.e]\n"),
                stderr: ONE_ERROR.to_owned(),
            },
            "{json}"
        );
    }
}

/// The id of a rule is text of the user too.
#[test]
fn a_rule_id_stays_on_the_line() {
    let scratch = Scratch::new(&[
        ("a.yaml", "a: 1\n"),
        (
            "r.yml",
            r#"{id: "t.\n\e[31m", description: d, severity: error, match: {format: yaml}, check: {jq: ., message: m}}"#,
        ),
    ]);
    let run = scratch.run(&["lint", "--rules", "r.yml", "a.yaml"]);
    assert_eq!(run.stdout, "a.yaml:1:1: error: m [t.\\x0a\\x1b[31m]\n");
}

#[test]
fn a_path_with_a_blank_or_a_quote_is_as_it_is() {
    let names = ["with blank.yaml", "it's.yaml", "ü 界.yaml", "#x, {y}.yaml"];
    let scratch = scratch(&[]);
    for name in names {
        scratch.write(name, "errors: [m]\n");
        let run = scratch.run(&["lint", "--rules", "r.yml", name]);
        assert_eq!(run.stdout, format!("{name}:1:1: error: m [t.e]\n"));
    }
}

/// Windows has no such file names.
#[cfg(unix)]
#[test]
fn a_path_with_a_control_character_stays_on_its_line() {
    let scratch = scratch(&[]);
    for (name, printed) in [
        ("line\nbreak.yaml", r"line\x0abreak.yaml"),
        ("tab\there.yaml", r"tab\x09here.yaml"),
        ("\u{1b}[31m.yaml", r"\x1b[31m.yaml"),
        ("a\u{202e}b.yaml", r"a\u202eb.yaml"),
        ("a\u{61c}b.yaml", r"a\u061cb.yaml"),
    ] {
        scratch.write(name, "errors: [m]\n");
        let run = scratch.run(&["lint", "--rules", "r.yml", name]);
        assert_eq!(run.stdout, format!("{printed}:1:1: error: m [t.e]\n"));
    }
}

// ---------------------------------------------------------------------------
// Rules of other kinds
// ---------------------------------------------------------------------------

#[test]
fn a_composite_rule_has_a_line_per_finding_and_per_text_that_does_not_parse() {
    let scratch = Scratch::new(&[
        (
            "r.yml",
            r#"
id: t.outer
description: d
severity: error
match: {format: yaml}
check:
  extract: '[.items[] | {value: .config, format: "json", anchor: "/items/\(.n)/config"}]'
  nested: {id: t.inner, description: d, severity: warn, match: {format: json},
           check: {jq: 'select(.debug) | {pointer: "/debug"}', message: debug is on}}
  message: cfg
"#,
        ),
        (
            "d.yaml",
            "items:\n  - {n: 0, config: '{\"debug\": true}'}\n  - {n: 1, config: '{\"debug\": '}\n",
        ),
    ]);
    let args = ["lint", "--rules", "r.yml", "d.yaml"];
    let run = scratch.run(&args);
    let lines: Vec<&str> = run.stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{run:?}");
    assert_eq!(lines[0], "d.yaml:2:20: warn: cfg: debug is on [t.inner]");
    assert!(
        lines[1].starts_with("d.yaml:3:")
            && lines[1].contains(": error: cfg: json parse failed: ")
            && lines[1].ends_with(" [t.outer.parse-failed]"),
        "{run:?}"
    );
    assert_eq!(run.code, 4);
}

#[test]
fn a_rule_over_several_files_has_its_lines_after_all_the_others() {
    let scratch = scratch(&[
        ("a.yaml", "names: [a]\n"),
        ("b.yaml", "errors: [m]\nnames: [a]\n"),
        (
            "over.yml",
            r#"
id: t.cross
description: d
severity: error
check:
  collect:
    all: {match: {format: yaml}, jq: '.names // [] | to_entries[] | {i: .key, name: .value}', pointer: '"/names/\(.i)"'}
  jq: '[.all[]] | group_by(.value.name)[] | select(length > 1) | .[1]'
  message: "'{{ .value.name }}' is taken"
"#,
        ),
    ]);
    let args = [
        "lint", "--rules", "over.yml", "--rules", "r.yml", "a.yaml", "b.yaml",
    ];
    assert_eq!(
        scratch.run(&args).stdout,
        "b.yaml:1:1: error: m [t.e]\nb.yaml:2:9: error: 'a' is taken [t.cross]\n"
    );
}

// ---------------------------------------------------------------------------
// Without a finding
// ---------------------------------------------------------------------------

/// `no findings` says that a rule looked at a file and found none.
#[test]
fn a_run_whose_rules_checked_no_file_says_nothing_checked() {
    let scratch = scratch(&[("a.toml", "a = 1\n"), ("a.yaml", "a: 1\n")]);
    for (name, extra) in [
        (
            "filter.yml",
            "match: {format: yaml, filter: .kind}, check: {jq: ., message: m}",
        ),
        (
            "glob.yml",
            "match: {format: yaml, glob: 'b/*'}, check: {jq: ., message: m}",
        ),
        (
            "raises.yml",
            "match: {format: yaml}, check: {jq: 'error(\"x\")', message: m}",
        ),
    ] {
        let rule = format!("{{id: t.x, description: d, severity: error, {extra}}}\n");
        scratch.write(name, &rule);
    }
    for (args, stdout) in [
        // A rule of another format.
        (&["r.yml", "a.toml"][..], "nothing checked\n"),
        (&["filter.yml", "a.yaml"], "nothing checked\n"),
        (&["glob.yml", "a.yaml"], "nothing checked\n"),
        (
            &["raises.yml", "a.yaml", "--allow-rule-errors"],
            "nothing checked\n",
        ),
        // One of the files is for the rule.
        (&["r.yml", "a.toml", "a.yaml"], "no findings\n"),
    ] {
        for command in [&["lint", "--rules"][..], &["check", "--rule"]] {
            let args = [command, args].concat();
            let run = scratch.run(&args);
            assert_eq!(
                (run.code, run.stdout.as_str()),
                (0, stdout),
                "{args:?}: {}",
                run.stderr
            );
        }
    }
    // One of the rules is for the file.
    let run = scratch.run(&[
        "lint",
        "--rules",
        "filter.yml",
        "--rules",
        "r.yml",
        "a.yaml",
    ]);
    assert_eq!((run.code, run.stdout.as_str()), (0, "no findings\n"));
}

/// The files and rules of the runs that fail though no finding says why.
fn failing() -> Scratch {
    scratch(&[
        ("a.yaml", "a: 1\n"),
        ("found.yaml", "errors: [m]\n"),
        ("broken.yaml", "a: [1,\n"),
        ("helm.yaml", "a: {{ .Values.a }}\n"),
        (
            "raises.yml",
            "{id: t.r, description: d, severity: error, match: {format: yaml}, \
             check: {jq: 'error(\"boom\")', message: m}}",
        ),
        (
            "unused.yml",
            "{id: t.u, description: d, severity: error, match: {format: toml}, \
             check: {jq: ., message: m}}",
        ),
        (
            "except.yml",
            "{id: t.x, description: d, severity: error, match: {format: yaml}, \
             check: {jq: empty, message: m}, except: [{path: a.yaml, reason: gone}]}",
        ),
    ])
}

/// The options of each run of [`failing`], and a word of its stderr.
const FAILING: [(&[&str], &str); 5] = [
    (&["broken.yaml", "a.yaml"], "parse error in broken.yaml"),
    (&["helm.yaml", "a.yaml"], "template syntax"),
    (&["--rules", "raises.yml", "a.yaml"], "boom"),
    (
        &["--rules", "unused.yml", "--require-used", "a.yaml"],
        "t.u",
    ),
    (&["--rules", "except.yml", "a.yaml"], "t.x"),
];

#[test]
fn a_run_that_fails_for_another_reason_does_not_say_no_findings() {
    let scratch = failing();
    for (args, word) in FAILING {
        for flags in [&[][..], &["-q"], &["--strict"]] {
            let args = [flags, &["lint", "--rules", "r.yml"], args].concat();
            let run = scratch.run(&args);
            assert_eq!((run.code, run.stdout.as_str()), (3, ""), "{args:?}");
            assert!(run.stderr.contains(word), "{args:?}: {}", run.stderr);
        }
    }
}

#[test]
fn a_run_that_fails_for_another_reason_still_prints_its_findings_and_only_them() {
    let scratch = failing();
    for (args, word) in FAILING {
        let args = [&["lint", "--rules", "r.yml"], args, &["found.yaml"]].concat();
        let run = scratch.run(&args);
        assert_eq!(
            (run.code, run.stdout.as_str()),
            (3, "found.yaml:1:1: error: m [t.e]\n"),
            "{args:?}"
        );
        assert!(run.stderr.contains(word), "{args:?}: {}", run.stderr);
    }
}

// ---------------------------------------------------------------------------
// Colour
// ---------------------------------------------------------------------------

#[test]
fn colour_is_on_the_severity_alone() {
    let scratch = scratch(&[
        (
            "a.yaml",
            "note: x\nport: 80\nerrors: [\"error: \\e[31mred\\e[0m\\nwarn\"]\n",
        ),
        ("clean.yaml", "a: 1\n"),
    ]);
    for (file, severities) in [
        ("a.yaml", &["error", "warn", "info"][..]),
        ("clean.yaml", &[]),
    ] {
        for command in [
            &["lint", "--rules", "r.yml"][..],
            &["check", "--rule", "r.yml"],
        ] {
            let args = [command, &[file]].concat();
            let (forced, plain) = in_both_colours(&scratch, &args);
            assert!(!plain.contains('\x1b'), "{args:?}: {plain:?}");
            assert!(!plain.is_empty(), "{args:?}");
            let (text, coloured) = without_colour(&forced);
            assert_eq!(text, plain, "{args:?}");
            assert_eq!(coloured, severities, "{args:?}: {forced:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// What does not change
// ---------------------------------------------------------------------------

/// The key `diagnostics` of a document says nothing of findings.
#[test]
fn a_document_with_diagnostics_prints_as_any_other() {
    const FLOW: &str = "{path: a.yaml, line: 1, col: 2, message: m, severity: error, \
                        rule_id: t.r, references: []}";
    let list = format!("diagnostics: [{FLOW}]\n");
    let scratch = Scratch::new(&[("d.yaml", &list), ("none.yaml", "diagnostics: []\n")]);
    for (args, stdout) in [
        (&["get", "d.yaml", ""][..], list.clone()),
        (&["get", "d.yaml", "/diagnostics"], format!("{FLOW}\n")),
        (
            &["query", ".", "d.yaml"],
            format!("{{diagnostics: [{FLOW}]}}\n"),
        ),
        (&["convert", "d.yaml"], list.clone()),
        (&["get", "none.yaml", ""], "diagnostics: []\n".to_owned()),
    ] {
        let run = scratch.run(args);
        let expected = Run {
            code: 0,
            stdout,
            stderr: String::new(),
        };
        assert_eq!(run, expected, "{args:?}");
    }
}

/// U+061C orders the text around it, as the other direction marks do.
#[test]
fn an_arabic_letter_mark_in_a_value_is_escaped_as_the_other_marks_are() {
    let text = r#"a: "x\u061cy\u202ez"
b: ["x\u061cy\u202ez"]
"#;
    let scratch = Scratch::new(&[("a.yaml", text)]);
    for (pointer, stdout) in [
        ("", "a: x\\u061cy\\u202ez\nb: [\"x\\u061cy\\u202ez\"]\n"),
        ("/b", "x\\u061cy\\u202ez\n"),
        // A string alone, to a pipe, is for a program.
        ("/a", "x\u{61c}y\u{202e}z\n"),
    ] {
        let run = scratch.run(&["get", "a.yaml", pointer]);
        assert_eq!((run.code, run.stdout.as_str()), (0, stdout), "{pointer:?}");
    }
}

/// The formats for programs hold what the console leaves out, and none of
/// its words.
#[test]
fn the_data_formats_are_as_before() {
    let scratch = scratch(&[
        ("a.yaml", "port: 80\nerrors: [\"a\\nb\"]\n"),
        ("c.yaml", "a: 1\n"),
        ("d.toml", "a = 1\n"),
    ]);
    let lint = |format: &str, file: &str| {
        let run = scratch.run(&["-F", format, "lint", "--rules", "r.yml", file]);
        run.stdout
    };
    let rules = r#""rules":[{"id":"t.e","files":1},{"id":"t.w","files":1},{"id":"t.i","files":1}]"#;
    assert_eq!(
        lint("jsonl", "a.yaml"),
        format!(
            r#"{{"diagnostics":[{{"path":"a.yaml","line":1,"col":1,"message":"a\nb","severity":"error","rule_id":"t.e","references":["https://example.com/why"]}},{{"path":"a.yaml","line":1,"col":7,"message":"port 80 is taken","severity":"warn","rule_id":"t.w","references":[]}}],{rules}}}"#
        ) + "\n"
    );
    assert_eq!(
        lint("jsonl", "c.yaml"),
        format!("{{\"diagnostics\":[],{rules}}}\n")
    );
    assert!(lint("yaml", "c.yaml").starts_with("diagnostics: []\nrules:\n"));
    for format in ["json", "yaml", "toml", "toon", "sarif", "junit", "tap"] {
        let clean = lint(format, "c.yaml");
        assert!(!clean.contains("no findings"), "{format}: {clean}");
        // Of a run in which no rule checked a file.
        let nothing = lint(format, "d.toml");
        assert!(!nothing.contains("nothing checked"), "{format}: {nothing}");
        assert!(!clean.is_empty(), "{format}");
    }
}
