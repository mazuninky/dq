//! A line of an INI or `.properties` file that has neither `=` nor `:` is a
//! parse error at that line, with every command. It used to be joined with
//! the lines below it, up to the next delimiter, into one key: a section
//! header there was lost, and the command went on, exit 0.
//!
//! In an INI file, not in `.properties`, a line deeper than its key is no such
//! line: it continues the value.

use std::path::Path;

use assert_cmd::Command;
use pretty_assertions::assert_eq;

/// Line 2 has no delimiter; the header below it was read into its key.
const INI: &str = "x=1\nflag\n[a]\nk=1\n";
const AT_LINE_2: &str = "the line has neither `=` nor `:`
  --> conf.ini:2:1
   |
 2 | flag
   | ^~~~
";

/// Run `dq --no-color ARGS` in `dir`; the exit code, stdout and stderr.
fn run(dir: &Path, args: &[&str]) -> (i32, String, String) {
    run_on(dir, args, "")
}

/// [`run`] with `stdin` to read.
fn run_on(dir: &Path, args: &[&str], stdin: &str) -> (i32, String, String) {
    let mut cmd = Command::cargo_bin("dq").expect("dq binary built");
    cmd.env_clear();
    if let Ok(p) = std::env::var("PATH") {
        cmd.env("PATH", p);
    }
    let out = cmd
        .env("HOME", "/tmp")
        .current_dir(dir)
        .arg("--no-color")
        .args(args)
        .write_stdin(stdin)
        .output()
        .expect("run dq");
    (
        out.status.code().expect("exit code"),
        String::from_utf8(out.stdout).expect("UTF-8 stdout"),
        String::from_utf8(out.stderr).expect("UTF-8 stderr"),
    )
}

/// A directory holding `text` as `name`.
fn dir_with(name: &str, text: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(name), text).expect("seed");
    dir
}

#[test]
fn get_and_validate_show_the_line_without_a_delimiter() {
    let dir = dir_with("conf.ini", INI);
    let error = format!("parse error in conf.ini: {AT_LINE_2}");
    for (args, code) in [
        (&["get", "conf.ini", ""][..], 3),
        (&["get", "conf.ini", "/a/k"], 3),
        (&["validate", "conf.ini"], 4),
    ] {
        assert_eq!(
            run(dir.path(), args),
            (code, String::new(), error.clone()),
            "{args:?}"
        );
    }
}

/// Was: the file was written back with the joined key and no section `a`.
#[test]
fn set_leaves_a_file_with_a_line_without_a_delimiter_as_it_is() {
    let dir = dir_with("conf.ini", INI);
    let (code, stdout, stderr) = run(dir.path(), &["-i", "set", "conf.ini", "/b/z", "2"]);
    let left = std::fs::read_to_string(dir.path().join("conf.ini")).expect("read back");
    assert_eq!(left, INI, "exit {code}: {stdout}{stderr}");
    assert_eq!((code, stdout.as_str()), (3, ""), "{stderr}");
    assert!(stderr.contains(AT_LINE_2), "{stderr}");
}

#[test]
fn lint_reports_the_line_without_a_delimiter_as_lint_parse() {
    let dir = dir_with("conf.ini", INI);
    let (code, stdout, stderr) = run(dir.path(), &["-F", "json", "lint", "conf.ini"]);
    let report: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {stdout}{stderr}"));
    assert_eq!(
        report["diagnostics"],
        serde_json::json!([{
            "path": "conf.ini",
            "line": 2,
            "col": 1,
            "message": "the line has neither `=` nor `:`",
            "severity": "error",
            "rule_id": "lint.parse",
            "references": [],
        }]),
        "{stderr}"
    );
    assert_eq!(code, 3, "{stderr}");
}

/// `.properties` allows a blank for a delimiter and `!` for a comment; dq
/// reads neither, and says so.
#[test]
fn a_properties_line_without_a_delimiter_is_an_error() {
    for (text, shown) in [
        ("d 3\ne=1\n", " 1 | d 3\n"),
        ("! note\nk=1\n", " 1 | ! note\n"),
    ] {
        let dir = dir_with("app.properties", text);
        let (code, stdout, stderr) = run(dir.path(), &["get", "app.properties", ""]);
        assert_eq!((code, stdout.as_str()), (3, ""), "{text:?}: {stderr}");
        assert!(stderr.contains("neither `=` nor `:`"), "{text:?}: {stderr}");
        assert!(
            stderr.contains("  --> app.properties:1:1\n") && stderr.contains(shown),
            "{text:?}: {stderr}"
        );
    }
}

/// The allowed neighbours: an empty value, one with a `\` at its end, which
/// continues only a `.properties` value, comments.
#[test]
fn a_file_whose_every_line_has_a_delimiter_is_edited_in_place() {
    for (name, below, shown) in [
        (
            "app.properties",
            "b",
            ": {e: '', c: '', v: ab}\na: {q: m n, k: '1'}\n",
        ),
        (
            "conf.ini",
            "w=b",
            ": {e: '', c: '', v: a\\, w: b}\na: {q: m n, k: '1'}\n",
        ),
    ] {
        let text = format!("; note\ne=\nc:\nv=a\\\n{below}\n\n# x\n[a]\nq=\"m n\"\n");
        let dir = dir_with(name, &text);
        assert_eq!(
            run(dir.path(), &["validate", name]),
            (0, String::new(), String::new())
        );
        let (code, stdout, stderr) = run(dir.path(), &["-i", "set", name, "/a/k", "1"]);
        assert_eq!((code, stdout.as_str()), (0, ""), "{stderr}");
        let (code, stdout, stderr) = run(dir.path(), &["get", name, ""]);
        assert_eq!(
            (code, stdout.as_str(), stderr.as_str()),
            (0, shown, ""),
            "{name}"
        );
    }
}

/// A section header is closed on its line. Was: `[a`, `b]` gave the section
/// `"a\nb"`, exit 0.
#[test]
fn a_section_header_that_is_not_closed_on_its_line_is_an_error() {
    let dir = dir_with("conf.ini", "[a\nb]\nk=1\n");
    assert_eq!(
        run(dir.path(), &["get", "conf.ini", ""]),
        (
            3,
            String::new(),
            "parse error in conf.ini: the section header is not closed
  --> conf.ini:1:1
   |
 1 | [a
   | ^~
"
            .to_owned()
        )
    );
}

/// `dq get` and `dq validate` read what `tox.ini` and `setup.cfg` hold.
#[test]
fn a_deeper_ini_line_is_read_as_part_of_the_value() {
    let text = "[testenv]\ndeps =\n    pytest\n    # note\n    coverage>=7\ncommands = a\n  b=c\n";
    for name in ["tox.ini", "setup.cfg"] {
        let dir = dir_with(name, text);
        assert_eq!(
            run(dir.path(), &["validate", name]),
            (0, String::new(), String::new())
        );
        let (code, stdout, stderr) = run(dir.path(), &["-F", "json", "get", name, "/testenv"]);
        assert_eq!((code, stderr.as_str()), (0, ""), "{name}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stdout).expect("JSON"),
            serde_json::json!({"deps": "\npytest\ncoverage>=7", "commands": "a\nb=c"}),
            "{name}"
        );
    }
}

/// The same lines in a `.properties` file: a key of its own, or an error.
#[test]
fn a_deeper_properties_line_does_not_continue_the_value() {
    let dir = dir_with("app.properties", "a=1\n  b=2\n");
    let (code, stdout, stderr) = run(dir.path(), &["-F", "json", "get", "app.properties", ""]);
    assert_eq!((code, stderr.as_str()), (0, ""));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stdout).expect("JSON"),
        serde_json::json!({"": {"a": "1", "b": "2"}})
    );
    let dir = dir_with("app.properties", "a=1\n  flag\n");
    let (code, stdout, stderr) = run(dir.path(), &["get", "app.properties", ""]);
    assert_eq!((code, stdout.as_str()), (3, ""), "{stderr}");
    assert!(stderr.contains("  --> app.properties:2:3\n"), "{stderr}");
}

/// A `.properties` file is one with its format named, too: `ini` is the name
/// of both.
#[test]
fn a_properties_file_named_ini_is_read_as_a_properties_file() {
    let dir = dir_with("app.properties", "a=1\n  b=2\n");
    for args in [
        &["-F", "json", "get", "app.properties", ""][..],
        &[
            "-F",
            "json",
            "--input-format",
            "ini",
            "get",
            "app.properties",
            "",
        ],
    ] {
        let (code, stdout, stderr) = run(dir.path(), args);
        assert_eq!((code, stderr.as_str()), (0, ""), "{args:?}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stdout).expect("JSON"),
            serde_json::json!({"": {"a": "1", "b": "2"}}),
            "{args:?}"
        );
    }
}

/// Stdin and a file of an unknown extension, named `ini`, are INI files.
#[test]
fn another_input_named_ini_is_read_as_an_ini_file() {
    let text = "a=1\n  b=2\n";
    let dir = dir_with("settings.conf", text);
    for file in ["settings.conf", "-"] {
        let args = ["-F", "json", "--input-format", "ini", "get", file, ""];
        let (code, stdout, stderr) = run_on(dir.path(), &args, text);
        assert_eq!((code, stderr.as_str()), (0, ""), "{file}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stdout).expect("JSON"),
            serde_json::json!({"": {"a": "1\nb=2"}}),
            "{file}"
        );
    }
}

/// The messages `dq lint` with `rule` and `args` reports, and its exit code.
fn lint_messages(dir: &Path, rule: &str, args: &[&str]) -> (i32, Vec<String>) {
    std::fs::write(dir.join("rule.yml"), rule).expect("seed");
    let mut argv = vec!["-F", "json", "lint", "--rules", "rule.yml"];
    argv.extend_from_slice(args);
    let (code, stdout, stderr) = run(dir, &argv);
    let report: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {stdout}{stderr}"));
    let messages = report["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|d| d["message"].as_str().expect("a message").to_owned())
        .collect();
    (code, messages)
}

/// A rule sees the keys of a `.properties` file, its format named or not, and
/// the lines of an INI value.
#[test]
fn a_rule_on_a_deeper_line_sees_what_the_format_of_the_file_makes_of_it() {
    let rule = "id: t.b\ndescription: b\nseverity: error\nmatch:\n  format: ini\n\
                check:\n  jq: '.s | to_entries[]'\n  message: '{{ .key }}'\n";
    let text = "[s]\na=1\n  b=2\n";
    let dir = dir_with("app.properties", text);
    std::fs::write(dir.path().join("settings.conf"), text).expect("seed");
    let keys = |keys: &[&str]| keys.iter().map(|key| (*key).to_owned()).collect::<Vec<_>>();
    for (args, want) in [
        (&["app.properties"][..], &["a", "b"][..]),
        (&["--input-format", "ini", "app.properties"], &["a", "b"]),
        (&["--input-format", "ini", "settings.conf"], &["a"]),
    ] {
        assert_eq!(
            lint_messages(dir.path(), rule, args).1,
            keys(want),
            "{args:?}"
        );
    }
}

#[test]
fn a_rule_goes_over_the_lines_of_an_ini_value() {
    let rule = "id: t.pinned\ndescription: pinned\nseverity: error\nmatch:\n  format: ini\n\
                check:\n  jq: '.testenv.deps | split(\"\\n\")[] | select(. != \"\" and \
                (contains(\"==\") | not)) | {dep: .}'\n  message: '{{ .dep }} is not pinned'\n";
    for (deps, code, want) in [
        (
            "\n    pytest==8.0\n    coverage>=7\n    # a comment\n    tox\n",
            4,
            vec!["coverage>=7 is not pinned", "tox is not pinned"],
        ),
        ("\n    pytest==8.0\n    coverage==7\n", 0, vec![]),
    ] {
        let dir = dir_with("tox.ini", &format!("[testenv]\ndeps ={deps}"));
        let got = lint_messages(dir.path(), rule, &["tox.ini"]);
        let want = want.into_iter().map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(got, (code, want), "{deps:?}");
    }
}

/// A comment behind a header is read in INI, and an error in `.properties`.
#[test]
fn a_comment_behind_a_header_is_read_in_ini_only() {
    for comment in ["; c", "# c = d"] {
        let text = format!("[s] {comment}\nk=1\n");
        let dir = dir_with("a.ini", &text);
        std::fs::write(dir.path().join("a.properties"), &text).expect("seed");
        assert_eq!(
            run(dir.path(), &["-F", "json", "get", "a.ini", "/s/k"]),
            (0, "\"1\"\n".to_owned(), String::new()),
            "{text:?}"
        );
        let (code, stdout, stderr) = run(dir.path(), &["get", "a.properties", "/s/k"]);
        assert_eq!((code, stdout.as_str()), (3, ""), "{text:?}");
        assert!(stderr.contains("a.properties:1:5"), "{stderr}");
    }
}
