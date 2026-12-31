//! Console output escapes every control character a terminal acts on, but
//! for a string that is itself the result: off a terminal that is printed as
//! it is, whatever it holds (on one: `cli_stream_colors.rs`).
//!
//! C0 controls and DEL have been escaped as `\xNN` since the console
//! reporter was written; C1 controls (U+0080–U+009F) went through raw, and
//! U+009B (CSI) starts a terminal control sequence on its own, the way
//! `ESC [` does. They are now escaped the same way, `\xNN` with the code
//! point (`\x9b`, as dq's YAML writer spells it), in values, in keys and in
//! the source line of a parse error. The invisible direction controls of
//! Trojan Source and the line / paragraph separators went through raw as
//! well; they print as `\uNNNN`, as a YAML double-quoted string reads them.
//! Other non-ASCII text stays raw.

use std::path::Path;

use assert_cmd::Command;

fn dq() -> Command {
    let mut cmd = Command::cargo_bin("dq").expect("dq binary built");
    cmd.env_clear();
    if let Ok(p) = std::env::var("PATH") {
        cmd.env("PATH", p);
    }
    cmd.env("HOME", "/tmp");
    cmd
}

fn write(dir: &Path, name: &str, contents: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, contents).expect("write fixture");
    path.to_str().expect("UTF-8 path").to_owned()
}

fn stdout_of(args: &[&str]) -> String {
    let out = dq().args(args).assert().success();
    String::from_utf8(out.get_output().stdout.clone()).expect("stdout is UTF-8")
}

/// A value in a row holding C1 controls — CSI, NEL, the first and the last
/// of the block — prints them as `\xNN`; é, NBSP and an emoji stay raw. As
/// the result itself it is printed as it is.
#[test]
fn get_escapes_c1_controls_in_a_value_of_a_row() {
    let dir = tempfile::tempdir().unwrap();
    let file = write(
        dir.path(),
        "c1.json",
        "{\"v\": \"a\\u009b31mb\\u0085c\\u0080\\u009f é\\u00a0🦀\\u001b\"}",
    );
    assert_eq!(
        stdout_of(&["--no-color", "get", &file, ""]),
        "v: a\\x9b31mb\\x85c\\x80\\x9f é\u{a0}🦀\\x1b\n"
    );
    assert_eq!(
        stdout_of(&["--no-color", "get", &file, "/v"]),
        "a\u{9b}31mb\u{85}c\u{80}\u{9f} é\u{a0}🦀\u{1b}\n"
    );
}

/// A key holding a C1 control is escaped too — both as a top-level row
/// and inside an inline object, where it is a double-quoted YAML scalar
/// the escape reads back from.
#[test]
fn get_escapes_c1_controls_in_keys() {
    let dir = tempfile::tempdir().unwrap();
    let file = write(
        dir.path(),
        "keys.json",
        "{\"k\\u009bx\": {\"i\\u0085j\": \"v\"}}",
    );
    assert_eq!(
        stdout_of(&["--no-color", "get", &file, ""]),
        "k\\x9bx: {\"i\\x85j\": v}\n"
    );
}

/// `validate` prints the offending line; a C1 control in it is escaped like
/// in any other text, and the caret is under the character at fault.
#[test]
fn validate_escapes_c1_controls_in_the_snippet() {
    let dir = tempfile::tempdir().unwrap();
    let file = write(dir.path(), "bad.json", "{\"a\": \"x\u{9b}y\" oops}\n");
    let out = dq()
        .args(["--no-color", "validate", &file])
        .assert()
        .code(4);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("UTF-8 stderr");
    assert!(
        !stderr.contains('\u{9b}'),
        "raw U+009B reached the terminal: {stderr:?}"
    );
    assert!(
        stderr.ends_with("\n   |\n 1 | {\"a\": \"x\\x9by\" oops}\n   |                ^\n"),
        "expected the escaped line, got: {stderr:?}"
    );
}

/// The invisible direction controls of Trojan Source — LRM, RLM, the
/// embeddings and overrides U+202A–U+202E, the isolates U+2066–U+2069 —
/// and the line and paragraph separators print as `\uNNNN`, lowercase hex,
/// as a YAML double-quoted string reads them: they reorder or break the
/// line a terminal shows without being visible themselves.
#[test]
fn get_escapes_direction_controls_and_separators_in_values_and_keys() {
    let dir = tempfile::tempdir().unwrap();
    let file = write(
        dir.path(),
        "bidi.json",
        "{\"k\\u202ex\": \"a\\u200eb\\u200fc\\u202ad\\u202be\\u202cf\\u202dg\\u2066h\\u2067i\\u2068j\\u2069k\\u2028l\\u2029m\"}",
    );
    assert_eq!(
        stdout_of(&["--no-color", "get", &file, ""]),
        "k\\u202ex: a\\u200eb\\u200fc\\u202ad\\u202be\\u202cf\\u202dg\\u2066h\\u2067i\\u2068j\\u2069k\\u2028l\\u2029m\n"
    );
    // Neighbours stay raw: ZWJ (U+200D) in an emoji sequence, U+2065
    // (unassigned) and U+206A are not in the set.
    let file = write(
        dir.path(),
        "near.json",
        "{\"v\": \"\\u200d\\u2065\\u206a\"}",
    );
    assert_eq!(
        stdout_of(&["--no-color", "get", &file, ""]),
        "v: \u{200d}\u{2065}\u{206a}\n"
    );
}

/// Every kind of character the console escapes, line breaks at the end.
const HOSTILE: &str =
    "one\r\n\ttwo\0\u{7}\u{1b}[31m\u{7f}\u{85}\u{9b}\u{202e}\u{2028}\u{feff}é\n\n";
/// [`HOSTILE`] on one line.
const HOSTILE_SHOWN: &str =
    "one\\x0d\\x0a\\x09two\\x00\\x07\\x1b[31m\\x7f\\x85\\x9b\\u202e\\u2028\u{feff}é\\x0a\\x0a";

/// Off a terminal a string that is the result is printed exactly, then a
/// line break, so that a certificate or a script can be read out of a file.
/// Was: on one line, its line breaks `\x0a`.
#[test]
fn a_string_result_off_a_terminal_is_exact() {
    let dir = tempfile::tempdir().unwrap();
    let doc = serde_json::json!({ "v": HOSTILE, "w": "x\ny", "e": "" });
    let file = write(dir.path(), "doc.json", &doc.to_string());
    let string = write(
        dir.path(),
        "string.json",
        &serde_json::json!(HOSTILE).to_string(),
    );
    let one = format!("{HOSTILE}\n");
    let all = format!("{HOSTILE}\nx\ny\n\n");
    for (args, want) in [
        (&["get", &file, "/v"][..], &one),
        (&["query", ".v", &file], &one),
        (&["select", &file, "$.v"], &one),
        (&["values", &file, ""], &all),
        (&["query", ".[]", &file], &all),
        (&["select", &file, "$.*"], &all),
        (&["get", &file, "/e"], &"\n".to_owned()),
        // A document that is a string.
        (&["get", &string, ""], &one),
        (&["convert", &string], &one),
        (&["convert", "-F", "console", &string], &one),
    ] {
        assert_eq!(&stdout_of(args), want, "{args:?}");
    }
    // Forced colour is no terminal.
    let out = dq()
        .env("CLICOLOR_FORCE", "1")
        .args(["get", &file, "/v"])
        .assert()
        .success();
    assert_eq!(
        String::from_utf8(out.get_output().stdout.clone()).expect("stdout is UTF-8"),
        one
    );
}

/// The block scalar of a YAML file comes out as the file has it.
#[test]
fn a_block_scalar_off_a_terminal_keeps_its_lines() {
    let dir = tempfile::tempdir().unwrap();
    let file = write(dir.path(), "f.yaml", "cert: |\n  one\n  two\n");
    assert_eq!(stdout_of(&["get", &file, "/cert"]), "one\ntwo\n\n");
}

/// A string inside a map or a list stays on its line, also where the list is
/// the result and each item has a line of its own; so does a key.
#[test]
fn a_string_inside_a_result_stays_on_one_line() {
    let dir = tempfile::tempdir().unwrap();
    let doc = serde_json::json!({ "l": [HOSTILE, "b"], "m": { HOSTILE: HOSTILE } });
    let file = write(dir.path(), "doc.json", &doc.to_string());
    let list = format!("{HOSTILE_SHOWN}\nb\n");
    let row = format!("{HOSTILE_SHOWN}: {HOSTILE_SHOWN}\n");
    let flow_list = format!("[\"{HOSTILE_SHOWN}\", b]\n");
    let flow_map = format!("{{\"{HOSTILE_SHOWN}\": \"{HOSTILE_SHOWN}\"}}\n");
    let key = format!("{HOSTILE_SHOWN}\n");
    for (args, want) in [
        (&["get", &file, "/l"][..], &list),
        (&["get", &file, "/m"], &row),
        (&["query", ".l", &file], &flow_list),
        (&["query", ".m", &file], &flow_map),
        (&["select", &file, "$.l"], &flow_list),
        (&["values", &file, ""], &format!("{flow_list}{flow_map}")),
        (&["keys", &file, "/m"], &key),
    ] {
        assert_eq!(&stdout_of(args), want, "{args:?}");
    }
}

/// The other formats spell a string by their own rules.
#[test]
fn a_string_result_in_another_format_is_spelled_by_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = write(dir.path(), "doc.json", r#"{"v": "x\ny"}"#);
    for (args, want) in [
        (&["-F", "json", "get", &file, "/v"][..], "\"x\\ny\"\n"),
        (&["-F", "jsonl", "query", ".v", &file], "\"x\\ny\"\n"),
        (&["-F", "yaml", "get", &file, "/v"], "|-\n  x\n  y\n"),
        (&["-F", "toon", "get", &file, "/v"], "\"x\\ny\"\n"),
    ] {
        assert_eq!(stdout_of(args), want, "{args:?}");
    }
}

/// The `validate` snippet escapes them as well.
#[test]
fn validate_escapes_direction_controls_in_the_snippet() {
    let dir = tempfile::tempdir().unwrap();
    let file = write(dir.path(), "bad.json", "{\"a\": \"x\u{202e}y\" oops}\n");
    let out = dq()
        .args(["--no-color", "validate", &file])
        .assert()
        .code(4);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("UTF-8 stderr");
    assert!(
        !stderr.contains('\u{202e}'),
        "raw U+202E reached the terminal: {stderr:?}"
    );
    assert!(
        stderr.ends_with("\n   |\n 1 | {\"a\": \"x\\u202ey\" oops}\n   |                  ^\n"),
        "expected the escaped line, got: {stderr:?}"
    );
}

fn stderr_of(args: &[&str]) -> String {
    let out = dq().args(args).assert().failure();
    String::from_utf8(out.get_output().stderr.clone()).expect("stderr is UTF-8")
}

/// The error on stderr escapes what the user or the file put in it, as the
/// console reporter does: the `did_you_mean:` key from the file (a U+202E
/// override), the pointer echoed back (ESC, a C1 CSI, a tab). The message's
/// own line breaks stay.
#[test]
fn errors_escape_controls_in_did_you_mean_and_the_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let file = write(dir.path(), "k.json", "{\"ab\u{202e}c\": 1}\n");
    let err = stderr_of(&["--no-color", "get", &file, "/abc"]);
    assert!(err.contains("did_you_mean: ab\\u202ec\n"), "{err:?}");
    assert!(!err.contains('\u{202e}'), "{err:?}");

    let err = stderr_of(&["--no-color", "get", &file, "/x\u{1b}[31m\u{9b}2J\ty"]);
    assert!(
        err.contains("pointer: /x\\x1b[31m\\x9b2J\\x09y\n"),
        "{err:?}"
    );
    assert!(
        !err.contains(['\u{1b}', '\u{9b}', '\t']),
        "no raw control on stderr: {err:?}"
    );
    assert!(err.lines().count() >= 2, "line breaks kept: {err:?}");
}

/// Any other error the anyhow chain renders — here the I/O error naming a
/// missing file — escapes the same way.
#[test]
fn errors_escape_controls_in_any_message() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("no\u{1b}]0;t\u{7}.json");
    let err = stderr_of(&["--no-color", "get", missing.to_str().unwrap(), "/a"]);
    assert!(err.contains("no\\x1b]0;t\\x07.json"), "{err:?}");
    assert!(!err.contains(['\u{1b}', '\u{7}']), "{err:?}");
}

/// A line break in what the user or the file put in an error — a pointer,
/// a key, a file name — prints as `\x0a` (`\x0d` for a carriage return),
/// so it cannot start a line of its own that passes for one of dq's; the
/// message's own line breaks stay. Was: `dq get x.json $'/a\nY'` printed
/// `Y' not found …` as a line of its own.
#[test]
fn errors_escape_line_breaks_in_user_data() {
    let dir = tempfile::tempdir().unwrap();
    let file = write(dir.path(), "x.json", "{\"a\\nb\": 1, \"a\": {\"x\": 1}}\n");

    let err = stderr_of(&["--no-color", "get", &file, "/a\nY"]);
    assert_eq!(
        err,
        "path '/a\\x0aY' not found (matched up to '')\n  \
         did_you_mean: a\\x0ab, a\n  pointer: /a\\x0aY\n"
    );
    let err = stderr_of(&["--no-color", "get", &file, "/a/y\r\nZ"]);
    assert_eq!(
        err,
        "path '/a/y\\x0d\\x0aZ' not found (matched up to '/a')\n  \
         matched prefix: /a\n  pointer: /a/y\\x0d\\x0aZ\n"
    );
    let err = stderr_of(&["--no-color", "keys", &file, "/a\nb"]);
    assert_eq!(
        err,
        "cannot list the keys of '/a\\x0ab': it is int, not an object or an array\n"
    );
    let missing = format!("{}/n\new.json", dir.path().to_str().unwrap());
    let err = stderr_of(&["--no-color", "get", &missing, "/a"]);
    assert!(
        err.starts_with(&format!(
            "I/O error reading '{}': ",
            missing.replace('\n', "\\x0a")
        )),
        "{err:?}"
    );
    assert!(!err.contains("/n\new"), "{err:?}");
}

/// A cause that says something the message above it does not is escaped as
/// the message is: here globset's, which quotes the pattern. Its line breaks
/// stay, indented, so a line of the pattern is no line of dq's.
#[test]
fn errors_escape_controls_in_a_cause() {
    assert_eq!(
        stderr_of(&["--no-color", "-i", "set", "[z\u{1b}\u{202e}", "/a", "1"]),
        "invalid glob pattern: [z\\x1b\\u202e\n\nCaused by:\n    \
         error parsing glob '[z\\x1b\\u202e': unclosed character class; missing ']'\n"
    );
    assert_eq!(
        stderr_of(&["--no-color", "-i", "set", "[z\n\u{9b}\u{2028}", "/a", "1"]),
        "invalid glob pattern: [z\\x0a\\x9b\\u2028\n\nCaused by:\n    \
         error parsing glob '[z\n    \\x9b\\u2028': unclosed character class; missing ']'\n"
    );
}

/// So is a usage error dq raises after parsing the arguments, which quotes
/// the file. clap would drop terminal sequences from its text and keep a line
/// break, which could start a line of its own.
#[test]
fn errors_escape_controls_in_a_usage_error() {
    let err = stderr_of(&[
        "--no-color",
        "-i",
        "-F",
        "yaml",
        "set",
        "f\u{202e}g\u{2028}h\u{9b}i\u{7}j\u{1b}k\nerror: forged.json",
        "/a",
        "1",
    ]);
    assert!(
        err.starts_with(
            "error: -F yaml is the output format, but `dq set` keeps \
             f\\u202eg\\u2028h\\x9bi\\x07j\\x1bk\\x0aerror: forged.json in its own"
        ),
        "{err:?}"
    );
    assert!(
        !err.contains(['\u{202e}', '\u{2028}', '\u{9b}', '\u{7}', '\u{1b}']),
        "{err:?}"
    );
    assert!(
        !err.lines().any(|line| line.starts_with("error: forged")),
        "{err:?}"
    );
}

/// `ConsoleReporter::new` is the reporter for a terminal, the careful one: a
/// string that is the whole result keeps its line feeds and tabs, and
/// nothing else a terminal acts on. One inside a collection is on one line.
#[test]
fn the_reporter_for_a_terminal_keeps_line_feeds_and_tabs_of_a_string() {
    use dq::output::{ConsoleReporter, Reporter as _};

    let render = |value: serde_json::Value| {
        let mut out = Vec::new();
        ConsoleReporter::new(false)
            .report_value(&dq_core::Value::from_serde_json(&value), &mut out)
            .expect("write to a buffer");
        String::from_utf8(out).expect("UTF-8")
    };
    assert_eq!(
        render(serde_json::json!([HOSTILE])),
        format!("{HOSTILE_SHOWN}\n")
    );
    assert_eq!(
        render(serde_json::json!({ "k\n": "a\tb" })),
        "k\\x0a: a\\x09b\n"
    );
    assert_eq!(
        render(serde_json::json!("a\n\tb\r\u{1b}[31m\u{9b}\u{202e}é\n")),
        "a\n\tb\\x0d\\x1b[31m\\x9b\\u202eé\n\n"
    );
}
