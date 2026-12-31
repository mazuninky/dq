//! A line of an INI or `.properties` file that has neither `=` nor `:` is a
//! parse error at that line, with every command. It used to be joined with
//! the lines below it, up to the next delimiter, into one key: a section
//! header there was lost, and the command went on, exit 0.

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

/// The allowed neighbours: an empty value, a continued one, comments.
#[test]
fn a_file_whose_every_line_has_a_delimiter_is_edited_in_place() {
    let dir = dir_with(
        "conf.ini",
        "; note\ne=\nc:\nv=a\\\nb\n\n# x\n[a]\nq=\"m n\"\n",
    );
    assert_eq!(
        run(dir.path(), &["validate", "conf.ini"]),
        (0, String::new(), String::new())
    );
    let (code, stdout, stderr) = run(dir.path(), &["-i", "set", "conf.ini", "/a/k", "1"]);
    assert_eq!((code, stdout.as_str()), (0, ""), "{stderr}");
    let (code, stdout, stderr) = run(dir.path(), &["get", "conf.ini", ""]);
    assert_eq!(
        (code, stdout.as_str(), stderr.as_str()),
        (0, ": {e: '', c: '', v: ab}\na: {q: m n, k: '1'}\n", "")
    );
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
