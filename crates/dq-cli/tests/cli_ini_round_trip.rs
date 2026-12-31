//! A command that writes INI writes what reads back as the same value, or
//! refuses and leaves the file as it is. It used to drop the escapes of the
//! file it read and go on, exit 0: `a\=b=1` became `a=b=1`, the key `a`.

use std::path::Path;

use assert_cmd::Command;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

/// A file whose every key, and one section name, needs an escape or a quote.
const ESCAPED: &str = "\
a\\=b=1
\\#x=2
\\[z=3
q=\\'v
w=\" v \"
[a\\]b]
k=1
";

fn escaped_value() -> Value {
    json!({
        "": {"a=b": "1", "#x": "2", "[z": "3", "q": "'v", "w": " v "},
        "a]b": {"k": "1"},
    })
}

/// As the writer writes it: nothing in it needs more.
const PLAIN: &str = "\
top=1

[server]
url=http://h:1/?a=b#c
note=it's a ; b
dir=C:\\\\x
имя=é 😀
empty=

[s two]
k=v
";

fn plain_value() -> Value {
    json!({
        "": {"top": "1"},
        "server": {
            "url": "http://h:1/?a=b#c",
            "note": "it's a ; b",
            "dir": "C:\\x",
            "имя": "é 😀",
            "empty": "",
        },
        "s two": {"k": "v"},
    })
}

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

/// What dq reads in the file `name`; its error when it cannot.
fn read_back(dir: &Path, name: &str) -> Result<Value, String> {
    let (code, stdout, stderr) = run(dir, &["-F", "json", "get", name, ""]);
    if code == 0 {
        Ok(serde_json::from_str(&stdout).expect("JSON"))
    } else {
        Err(stderr)
    }
}

/// `dq ARGS` rewrites `conf.ini`, which holds [`ESCAPED`], to a file that
/// reads as `want`.
fn rewrites_to(args: &[&str], want: Value) {
    let dir = dir_with("conf.ini", ESCAPED);
    let (code, _, stderr) = run(dir.path(), args);
    assert_eq!((code, stderr.as_str()), (0, ""), "{args:?}");
    let text = std::fs::read_to_string(dir.path().join("conf.ini")).expect("read back");
    assert_eq!(
        read_back(dir.path(), "conf.ini"),
        Ok(want),
        "{args:?}: {text}"
    );
}

#[test]
fn fmt_in_place_keeps_the_value_of_an_escaped_file() {
    // Read as it stands, before any command.
    let dir = dir_with("conf.ini", ESCAPED);
    assert_eq!(read_back(dir.path(), "conf.ini"), Ok(escaped_value()));

    rewrites_to(&["-i", "fmt", "conf.ini"], escaped_value());
}

#[test]
fn set_jq_in_place_keeps_the_value_of_an_escaped_file() {
    let mut want = escaped_value();
    want["n"] = json!({"x": " =1"});
    rewrites_to(
        &["-i", "set", "conf.ini", "--jq", ".n = {x: \" =1\"}"],
        want,
    );
}

/// Was: exit 7, the file dq would write being another value.
#[test]
fn a_point_set_in_place_works_on_an_escaped_file() {
    for (pointer, text) in [("/a]b/k", "2"), ("/a]b/#new", " v "), ("/a]b/x=y", "\"q\"")] {
        let mut want = escaped_value();
        let key = pointer.rsplit('/').next().expect("a key");
        want["a]b"][key] = json!(text);
        rewrites_to(
            &["-i", "set", "--value-string", "conf.ini", pointer, text],
            want,
        );
    }
}

#[test]
fn convert_to_ini_writes_what_reads_back() {
    let value = json!({
        "s": {"a=b": "1", "#x": "2", "k": " v ", "q": "\"a\"", "e": "a\\", "l": "a\nb\r\n"},
        "a]b": {"[k": ""},
    });
    let dir = dir_with("doc.json", &value.to_string());
    let (code, stdout, stderr) = run(dir.path(), &["convert", "-F", "ini", "doc.json"]);
    assert_eq!((code, stderr.as_str()), (0, ""));
    std::fs::write(dir.path().join("out.ini"), &stdout).expect("seed");
    assert_eq!(read_back(dir.path(), "out.ini"), Ok(value), "{stdout}");
}

/// The format has no form for an empty key. Was: `=1`, exit 0, a file dq
/// does not read.
#[test]
fn an_empty_key_is_refused_and_the_file_left_alone() {
    let source = "; note\n[s]\nk = 1\n";
    for args in [
        &["-i", "set", "conf.ini", "--jq", ".s[\"\"] = \"1\""][..],
        &["-i", "merge", "conf.ini", "{\"s\": {\"\": \"1\"}}"],
    ] {
        let dir = dir_with("conf.ini", source);
        let (code, stdout, stderr) = run(dir.path(), args);
        let left = std::fs::read_to_string(dir.path().join("conf.ini")).expect("read back");
        assert_eq!(left, source, "{args:?}: exit {code}");
        assert_eq!((code, stdout.as_str()), (7, ""), "{args:?}: {stderr}");
        assert!(!stderr.is_empty(), "{args:?}");
    }
    let dir = dir_with("doc.json", "{\"s\": {\"\": \"1\"}}");
    let (code, stdout, stderr) = run(dir.path(), &["convert", "-F", "ini", "doc.json"]);
    assert_ne!(code, 0, "{stdout}");
    assert_eq!(stdout, "", "{stderr}");
}

/// The section of the keys above the first header is nothing without keys, and
/// a named one is its header. Was: `[]`.
#[test]
fn only_a_named_section_is_written_without_keys() {
    for (source, args, want) in [
        ("k=1\n", &["set", "--jq", "del(.[\"\"].k)"][..], ""),
        ("[]\n", &["fmt"], ""),
        ("[]\n[s]\na=1\n", &["fmt"], "[s]\na=1\n"),
        ("[s]\n", &["fmt"], "[s]\n"),
        ("[s]\nk=1\n", &["del", "/s/k"], "[s]\n"),
        ("[s]\nk=1\n", &["set", "--jq", "del(.s.k)"], "[s]\n"),
    ] {
        let dir = dir_with("conf.properties", source);
        let mut argv = vec!["-i", args[0], "conf.properties"];
        argv.extend_from_slice(&args[1..]);
        let out = run(dir.path(), &argv);
        let text = std::fs::read_to_string(dir.path().join("conf.properties")).expect("read back");
        assert_eq!(out, (0, String::new(), String::new()), "{argv:?}");
        assert_eq!(text, want, "{source:?}: {argv:?}");
    }
}

/// Text that needs no escape is written byte for byte as it was.
#[test]
fn a_plain_file_is_written_as_it_is() {
    for args in [
        &["fmt", "conf.ini"][..],
        &["set", "conf.ini", "--jq", "."],
        &["set", "conf.ini", "/s two/k", "v"],
        &["convert", "-F", "ini", "conf.ini"],
    ] {
        let dir = dir_with("conf.ini", PLAIN);
        assert_eq!(
            run(dir.path(), args),
            (0, PLAIN.to_owned(), String::new()),
            "{args:?}"
        );
    }
    let dir = dir_with("doc.json", &plain_value().to_string());
    assert_eq!(
        run(dir.path(), &["convert", "-F", "ini", "doc.json"]),
        (0, PLAIN.to_owned(), String::new())
    );
    for (args, want) in [
        (&["-i", "fmt", "conf.ini"][..], PLAIN.to_owned()),
        (
            &["-i", "set", "conf.ini", "/s two/k", "w"],
            PLAIN.replace("k=v", "k=w"),
        ),
        (
            &["-i", "set", "conf.ini", "--jq", ".server.empty = \"x\""],
            PLAIN.replace("empty=", "empty=x"),
        ),
    ] {
        let dir = dir_with("conf.ini", PLAIN);
        let (code, _, stderr) = run(dir.path(), args);
        let text = std::fs::read_to_string(dir.path().join("conf.ini")).expect("read back");
        assert_eq!((code, text), (0, want), "{args:?}: {stderr}");
    }
}
