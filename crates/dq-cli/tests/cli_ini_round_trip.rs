//! A command that writes INI writes what reads back as the same value, or
//! refuses and leaves the file as it is. It used to drop the escapes of the
//! file it read and go on, exit 0: `a\=b=1` became `a=b=1`, the key `a`.
//!
//! Only `.properties` has escapes. In INI a `\` is a character: an edit of one
//! key leaves the text of the others.

use std::path::Path;

use assert_cmd::Command;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

/// A `.properties` file whose every key, and one section name, needs an escape
/// or a quote.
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
dir=C:\\x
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

/// What dq reads in the file `name`; its error when it cannot.
fn read_back(dir: &Path, name: &str) -> Result<Value, String> {
    let (code, stdout, stderr) = run(dir, &["-F", "json", "get", name, ""]);
    if code == 0 {
        Ok(serde_json::from_str(&stdout).expect("JSON"))
    } else {
        Err(stderr)
    }
}

/// `dq ARGS` rewrites `app.properties`, which holds [`ESCAPED`], to a file that
/// reads as `want`.
fn rewrites_to(args: &[&str], want: Value) {
    let dir = dir_with("app.properties", ESCAPED);
    let (code, _, stderr) = run(dir.path(), args);
    assert_eq!((code, stderr.as_str()), (0, ""), "{args:?}");
    let text = std::fs::read_to_string(dir.path().join("app.properties")).expect("read back");
    assert_eq!(
        read_back(dir.path(), "app.properties"),
        Ok(want),
        "{args:?}: {text}"
    );
}

#[test]
fn fmt_in_place_keeps_the_value_of_an_escaped_file() {
    // Read as it stands, before any command.
    let dir = dir_with("app.properties", ESCAPED);
    assert_eq!(read_back(dir.path(), "app.properties"), Ok(escaped_value()));

    rewrites_to(&["-i", "fmt", "app.properties"], escaped_value());
}

#[test]
fn set_jq_in_place_keeps_the_value_of_an_escaped_file() {
    let mut want = escaped_value();
    want["n"] = json!({"x": " =1"});
    rewrites_to(
        &["-i", "set", "app.properties", "--jq", ".n = {x: \" =1\"}"],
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
            &[
                "-i",
                "set",
                "--value-string",
                "app.properties",
                pointer,
                text,
            ],
            want,
        );
    }
}

#[test]
fn convert_to_ini_writes_what_reads_back() {
    let value = json!({
        "s": {"k": " v ", "q": "\"a\"", "e": "a\\", "n": "a\\nb", "l": "a\n\nb"},
        "a=b [c": {"k #1": "", "k]": "it's \"so\""},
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

/// An edit of another key keeps a value of several lines, and its lines.
#[test]
fn a_value_of_several_lines_survives_an_edit_of_another_key() {
    let dir = dir_with(
        "tox.ini",
        "[tox]\nenvlist = py\n[testenv]\ndeps =\n  pytest\n  coverage>=7\n",
    );
    let (code, stdout, stderr) = run(
        dir.path(),
        &["-i", "set", "tox.ini", "/tox/envlist", "lint"],
    );
    assert_eq!((code, stdout.as_str(), stderr.as_str()), (0, "", ""));
    let text = std::fs::read_to_string(dir.path().join("tox.ini")).expect("read back");
    assert_eq!(
        text,
        "[tox]\nenvlist=lint\n\n[testenv]\ndeps=\n    pytest\n    coverage>=7\n"
    );
    assert_eq!(
        read_back(dir.path(), "tox.ini"),
        Ok(json!({
            "tox": {"envlist": "lint"},
            "testenv": {"deps": "\npytest\ncoverage>=7"},
        }))
    );
}

/// In `.properties` a deeper line would be another key: every way to rewrite
/// the file keeps the escape.
#[test]
fn a_line_break_in_a_properties_value_stays_escaped() {
    for args in [
        &["-i", "set", "app.properties", "/s/j", "2"][..],
        &["-i", "set", "app.properties", "--jq", ".s.j = \"2\""],
        &["-i", "merge", "app.properties", "{\"s\": {\"j\": \"2\"}}"],
    ] {
        let dir = dir_with("app.properties", "[s]\nk = a\\nb=c\nj = 1\n");
        let (code, _, stderr) = run(dir.path(), args);
        let text = std::fs::read_to_string(dir.path().join("app.properties")).expect("read back");
        assert_eq!(
            (code, text.as_str(), stderr.as_str()),
            (0, "[s]\nk=a\\nb=c\nj=2\n", ""),
            "{args:?}"
        );
    }
    let dir = dir_with("app.properties", "k = a\\nb=c\n");
    let (code, _, stderr) = run(dir.path(), &["-i", "fmt", "app.properties"]);
    let text = std::fs::read_to_string(dir.path().join("app.properties")).expect("read back");
    assert_eq!(
        (code, text.as_str(), stderr.as_str()),
        (0, "k=a\\nb=c\n", "")
    );
}

/// A block scalar without its last line break is written in lines; one that
/// ends in a line break, which lines cannot show, is refused.
#[test]
fn a_yaml_block_scalar_is_converted_to_an_ini_value_of_several_lines() {
    let args = ["-q", "convert", "-F", "ini", "doc.yaml"];
    let dir = dir_with("doc.yaml", "s:\n  k: |-\n    a=1\n    b\n  j: x\n");
    let (code, stdout, stderr) = run(dir.path(), &args);
    assert_eq!(
        (code, stdout.as_str(), stderr.as_str()),
        (0, "[s]\nk=a=1\n    b\nj=x\n", "")
    );
    std::fs::write(dir.path().join("out.ini"), &stdout).expect("seed");
    assert_eq!(
        read_back(dir.path(), "out.ini"),
        Ok(json!({"s": {"k": "a=1\nb", "j": "x"}}))
    );

    let dir = dir_with("doc.yaml", "s:\n  k: |\n    a=1\n    b\n  j: x\n");
    let (code, stdout, stderr) = run(dir.path(), &args);
    assert_eq!((code, stdout.as_str()), (7, ""), "{stderr}");
    assert!(
        stderr.contains("a value cannot end with a line break in INI"),
        "{stderr}"
    );
}

/// A rule that sets the key `j` of section `s` to two lines.
const FIX_OPS: &str = r#"id: t.j
description: j has two lines
severity: error
match:
  format: ini
check:
  jq: 'select(.s.j != "x\ny=z")'
  message: j
fix:
  ops: 'if .s.j == "x\ny=z" then [] else [{op: "replace", path: "/s/j", value: "x\ny=z"}] end'
"#;

/// The file `name`, which held `source`, after `dq -i ARGS`.
fn rewritten(name: &str, source: &str, args: &[&str]) -> String {
    let dir = dir_with(name, source);
    std::fs::write(dir.path().join("rule.yml"), FIX_OPS).expect("seed");
    let mut argv = vec!["-i"];
    argv.extend_from_slice(args);
    let (code, stdout, stderr) = run(dir.path(), &argv);
    assert_eq!(code, 0, "{argv:?}: {stdout}{stderr}");
    std::fs::read_to_string(dir.path().join(name)).expect("read back")
}

/// The edits below: of the key `j`, of the value `k` itself, and of another
/// section. What each writes in `s` after `k`, whose value has two lines.
const EDITS: [(&[&str], &str); 5] = [
    (
        &[
            "patch",
            "FILE",
            r#"[{"op": "replace", "path": "/s/j", "value": "2"}]"#,
        ],
        "j=2\n",
    ),
    (&["del", "FILE", "/s/j"], ""),
    (&["set", "--value-string", "FILE", "/s/j", "2"], "j=2\n"),
    (&["fix", "--rules", "rule.yml", "FILE"], "J"),
    (&["set", "FILE", "--jq", ".s.j = \"x\\ny=z\""], "J"),
];

fn edits_keep(name: &str, flags: &[&str], source: &str, value: &str, lines: &str) {
    for (args, rest) in EDITS {
        let mut argv = flags.to_vec();
        argv.extend(
            args.iter()
                .map(|arg| if *arg == "FILE" { name } else { *arg }),
        );
        let rest = if rest == "J" {
            format!("j={lines}\n")
        } else {
            rest.to_owned()
        };
        assert_eq!(
            rewritten(name, source, &argv),
            format!("[s]\nk={value}\n{rest}"),
            "{argv:?}"
        );
    }
}

/// Every edit of a `.properties` file keeps a line break escaped, and writes a
/// new one so, with the format named or not.
#[test]
fn an_edit_of_a_properties_file_writes_no_value_in_lines() {
    let source = "[s]\nk = a\\nb=c\n  j = 1\n";
    for flags in [&[][..], &["--input-format", "ini"]] {
        edits_keep("app.properties", flags, source, "a\\nb=c", "x\\ny=z");
    }
}

/// And every edit of an INI file the value in its lines.
#[test]
fn an_edit_of_an_ini_file_writes_a_value_in_its_lines() {
    let source = "[s]\nk = a\n  b=c\nj = 1\n";
    let (value, new) = ("a\n    b=c", "x\n    y=z");
    edits_keep("tox.ini", &[], source, value, new);
    edits_keep(
        "settings.conf",
        &["--input-format", "ini"],
        source,
        value,
        new,
    );
}

/// `set` of a value with a line break, the file being stdin, `.properties` or
/// INI.
#[test]
fn a_line_break_that_is_set_is_written_as_the_file_reads_it() {
    let set = |name: &str, flags: &[&str]| {
        let mut args = flags.to_vec();
        args.extend(["set", "--value-string", name, "/s/k", "a\nb=c"]);
        rewritten(name, "[s]\nk = 1\n", &args)
    };
    let named = ["--input-format", "ini"];
    for flags in [&[][..], &named] {
        assert_eq!(
            set("app.properties", flags),
            "[s]\nk=a\\nb=c\n",
            "{flags:?}"
        );
        assert_eq!(set("tox.ini", flags), "[s]\nk=a\n    b=c\n", "{flags:?}");
    }
    assert_eq!(set("settings.conf", &named), "[s]\nk=a\n    b=c\n");

    let dir = tempfile::tempdir().expect("tempdir");
    let args = [
        "--input-format",
        "ini",
        "set",
        "--value-string",
        "-",
        "/s/j",
        "2",
    ];
    assert_eq!(
        run_on(dir.path(), &args, "[s]\nk = a\n  b=c\nj = 1\n"),
        (0, "[s]\nk=a\n    b=c\nj=2\n".to_owned(), String::new())
    );
}

#[test]
fn sorted_keys_take_their_lines_along() {
    for (name, source, want) in [
        (
            "tox.ini",
            "[t]\nz = 1\nb =\n  y\n\n  x=1\na = 2\n[s]\nk = 1\n",
            "[s]\nk=1\n\n[t]\na=2\nb=\n    y\n\n    x=1\nz=1\n",
        ),
        (
            "app.properties",
            "[t]\nz = 1\n  b = y\\nx=1\na = 2\n[s]\nk = 1\n",
            "[s]\nk=1\n\n[t]\na=2\nb=y\\nx=1\nz=1\n",
        ),
    ] {
        assert_eq!(
            rewritten(name, source, &["fmt", "--sort-keys", name]),
            want,
            "{name}"
        );
    }
}

/// A `.properties` file stays one, any other becomes INI: `convert` writes a
/// value with a line break escaped or in lines.
#[test]
fn convert_to_ini_writes_a_value_in_lines_but_for_a_properties_file() {
    let value = json!({"s": {"k": "\na=b\n\n[c]", "j": "x"}});
    let lines = "[s]\nk=\n    a=b\n\n    [c]\nj=x\n";
    for (name, source, want, out) in [
        (
            "app.properties",
            "[s]\nk = \"\\na=b\\n\\n[c]\"\n  j = x\n",
            "[s]\nk=\"\\na=b\\n\\n[c]\"\nj=x\n",
            "out.properties",
        ),
        (
            "doc.yaml",
            "s:\n  k: |-\n\n    a=b\n\n    [c]\n  j: x\n",
            lines,
            "out.ini",
        ),
        (
            "tox.ini",
            "[s]\nk =\n a=b\n\n [c]\nj = x\n",
            lines,
            "out.ini",
        ),
    ] {
        let dir = dir_with(name, source);
        assert_eq!(read_back(dir.path(), name), Ok(value.clone()), "{name}");
        let (code, stdout, stderr) = run(dir.path(), &["-q", "convert", "-F", "ini", name]);
        assert_eq!(
            (code, stdout.as_str(), stderr.as_str()),
            (0, want, ""),
            "{name}"
        );
        std::fs::write(dir.path().join(out), &stdout).expect("seed");
        assert_eq!(read_back(dir.path(), out), Ok(value.clone()), "{name}");
    }
}

/// As the writer writes it, but for the key `j` below: patterns, Windows paths
/// and what would be escapes elsewhere, in values, keys and a section name;
/// quotes around a part of a value.
const BACKSLASHES: &str = r#"[s]
k=x
j=1

[coverage:report]
exclude_lines=
    pragma: no cover
    def __repr__\(
    \bfoo\b

    \#a \; b
one=__repr__\(

[paths]
new=C:\new\table
share=\\host\share\
re=^\d+\.py$
nl=a\nb\tc
eq\=1
last=a\
    b\\
\key\n=v
quote=\'a\'
cmd="C:\Program Files\x.exe" --flag
pair="a" 'b'
below="a"
    b

[a\nb\]
end=\"#;

/// Was: `__repr__\(` became `__repr__(`, exit 0.
#[test]
fn an_edit_of_one_ini_key_leaves_the_text_of_every_other() {
    let short = "[s]\nk=x\nj=1\n\n[report]\nexclude_lines=\n    def __repr__\\(\n    \\bfoo\\b\n";
    let long = format!("{BACKSLASHES}\n");
    for (name, source) in [
        ("tox.ini", short),
        ("tox.ini", long.as_str()),
        ("setup.cfg", long.as_str()),
    ] {
        for (args, rest) in EDITS {
            let args: Vec<_> = args
                .iter()
                .map(|arg| if *arg == "FILE" { name } else { *arg })
                .collect();
            let rest = if rest == "J" { "j=x\n    y=z\n" } else { rest };
            assert_eq!(
                rewritten(name, source, &args),
                source.replace("j=1\n", rest),
                "{args:?}"
            );
        }
        assert_eq!(
            rewritten(name, source, &["merge", name, r#"{"s": {"j": "2"}}"#]),
            source.replace("j=1\n", "j=2\n")
        );
        assert_eq!(rewritten(name, source, &["fmt", name]), source);
    }
}

/// What has no spelling on a line of its own is set in quotes.
#[test]
fn an_ini_value_that_needs_quotes_is_set_in_them() {
    for (value, want) in [
        (" v ", "[s]\nk=\" v \"\n"),
        ("\"v\"", "[s]\nk='\"v\"'\n"),
        ("'v'", "[s]\nk=\"'v'\"\n"),
        ("\\\" ", "[s]\nk='\\\" '\n"),
    ] {
        let args = ["set", "--value-string", "tox.ini", "/s/k", value];
        let text = rewritten("tox.ini", "[s]\nk = 1\n", &args);
        assert_eq!(text, want, "{value:?}");
        let dir = dir_with("tox.ini", &text);
        assert_eq!(
            read_back(dir.path(), "tox.ini"),
            Ok(json!({"s": {"k": value}})),
            "{value:?}"
        );
    }
}

/// INI has no escape for these. `.properties` has: the same `set` is written
/// there.
#[test]
fn what_ini_cannot_spell_is_refused_and_the_file_left_alone() {
    let source = "; note\n[s]\nk = \\(\n";
    for (pointer, value) in [
        ("/s/k", "\"a'b\""),
        ("/s/k", " a\"b'c"),
        ("/s/k", "a\rb"),
        ("/s/k", "a\r\nb"),
        ("/s/k", "a\nb\n"),
        ("/s/k", "a\n b"),
        ("/s/k", "a\n#b"),
        ("/s/k", " a\nb"),
        ("/s/a=b", "1"),
        ("/s/a:b", "1"),
        ("/s/#a", "1"),
        ("/s/[a", "1"),
        ("/s/a\nb", "1"),
        ("/a]b", "{\"k\": \"1\"}"),
    ] {
        let set = |name: &str| {
            let dir = dir_with(name, source);
            let mut args = vec!["-i", "set", name, pointer, value];
            if !value.starts_with('{') {
                args.insert(2, "--value-string");
            }
            let out = run(dir.path(), &args);
            let left = std::fs::read_to_string(dir.path().join(name)).expect("read back");
            (out, left)
        };
        let ((code, stdout, stderr), left) = set("tox.ini");
        assert_eq!(left, source, "{pointer} {value:?}: exit {code}");
        assert_eq!((code, stdout.as_str()), (7, ""), "{pointer} {value:?}");
        assert!(!stderr.is_empty(), "{pointer} {value:?}");
        if value.ends_with('\n') {
            assert_eq!(
                stderr,
                "cannot write '/s/k': section 's' key 'k': a value cannot end with a line break \
                 in INI\n"
            );
        }

        let ((code, _, stderr), left) = set("app.properties");
        assert_eq!(code, 0, "{pointer} {value:?}: {stderr}");
        assert_ne!(left, source, "{pointer} {value:?}");
    }
}

/// The same of a line as a person writes it: only its blanks go.
#[test]
fn an_edit_leaves_the_quotes_around_a_part_of_an_ini_value() {
    let source = "[s]\ncmd = \"C:\\Program Files\\x.exe\" --flag\nj = 1\n";
    let args = ["set", "tox.ini", "/s/j", "2"];
    assert_eq!(
        rewritten("tox.ini", source, &args),
        "[s]\ncmd=\"C:\\Program Files\\x.exe\" --flag\nj=2\n"
    );
}

/// On stdout a `.properties` file stays one; `convert -i` names its target
/// `.ini`, which has no escapes.
#[test]
fn convert_in_place_writes_a_properties_file_as_ini() {
    let source = "[s]\nk = a\\nb=c\ndir = C:\\\\new\nj = \\ x\\ty\n";
    let dir = dir_with("app.properties", source);
    let value = read_back(dir.path(), "app.properties").expect("read");
    assert_eq!(
        value,
        json!({"s": {"k": "a\nb=c", "dir": "C:\\new", "j": "x\ty"}})
    );
    assert_eq!(
        run(
            dir.path(),
            &["-q", "convert", "-F", "ini", "app.properties"]
        ),
        (
            0,
            "[s]\nk=a\\nb=c\ndir=C:\\\\new\nj=x\\ty\n".to_owned(),
            String::new()
        )
    );
    let (code, _, stderr) = run(
        dir.path(),
        &["-q", "-i", "convert", "-F", "ini", "app.properties"],
    );
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("app.ini")).expect("app.ini"),
        "[s]\nk=a\n    b=c\ndir=C:\\new\nj=x\ty\n"
    );
    assert_eq!(read_back(dir.path(), "app.ini"), Ok(value));
}

/// Another reader, Python's `configparser` among them, takes a line that is not
/// indented for a key, or cannot read the file; so no edit leaves one below the
/// line of its key.
#[test]
fn every_line_of_a_value_behind_the_first_is_empty_or_indented() {
    let mut accepted = 0;
    for value in [
        "\npytest\ncoverage>=7",
        "a\nb",
        "a\n\nb=c",
        "a\n[t]\n: x",
        "\n\n'b'",
        "\"a\" b\nc",
        "\"a\"\nb",
        "\"a\nb\"\nc",
        "\"a\nb",
        "a\nb\n",
        "a\n b",
        " a\nb",
        "a\n#b",
        "a\r\nb",
        "\n",
    ] {
        let patch = json!({"s": {"k": value}}).to_string();
        for args in [
            &["-i", "set", "--value-string", "tox.ini", "/s/k", value][..],
            &["-i", "merge", "tox.ini", &patch],
        ] {
            let source = "[s]\nk = 1\nj = 2\n";
            let dir = dir_with("tox.ini", source);
            let (code, _, stderr) = run(dir.path(), args);
            let text = std::fs::read_to_string(dir.path().join("tox.ini")).expect("read back");
            if code != 0 {
                assert_eq!((code, text.as_str()), (7, source), "{args:?}: {stderr}");
                continue;
            }
            accepted += 1;
            let begun: Vec<_> = text
                .split(['\n', '\r'])
                .filter(|line| !line.is_empty() && !line.starts_with([' ', '\t']))
                .map(|line| line.split('=').next().unwrap_or_default())
                .collect();
            assert_eq!(begun, ["[s]", "k", "j"], "{args:?}: {text:?}");
            assert_eq!(
                read_back(dir.path(), "tox.ini"),
                Ok(json!({"s": {"k": value, "j": "2"}})),
                "{args:?}"
            );
        }
    }
    // The first seven at least, by both commands.
    assert!(accepted >= 14, "{accepted}");
}

/// Was: the value of `k0` went on to the quote of `k1`, and the rewrite lost
/// the keys between the two, exit 0.
#[test]
fn an_edit_of_a_file_with_an_open_quote_leaves_every_key_and_section() {
    for (source, pointer, was, now) in [
        ("[t]\nk0='\nk1=;d'\nk2=x\n", "/t/k2", "k2=x", "k2=y"),
        (
            "[a]\nk='tis\n\n[b]\nj=1'\n\n[c]\ni=x\n",
            "/c/i",
            "i=x",
            "i=y",
        ),
        // Around several lines the quotes are no less a part of the value.
        ("[s]\nk=\"a\n    b\"\nj=1\n", "/s/j", "j=1", "j=y"),
    ] {
        for source in [source.to_owned(), source.replace('=', " = ")] {
            assert_eq!(
                rewritten("tox.ini", &source, &["set", "tox.ini", pointer, "y"]),
                source.replace(" = ", "=").replace(was, now),
                "{source}"
            );
        }
    }
}
