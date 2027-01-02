//! TOML whose tables come in any order, the orders that are not TOML, and
//! the scalars of TOML, through the binary.
//!
//! A refusal is pinned by its exit code and the line and column it names,
//! not by its wording.

mod common;

use assert_cmd::Command;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

/// `dq` with a clean environment.
fn dq() -> Command {
    let mut cmd = Command::cargo_bin("dq").expect("dq binary built");
    cmd.env_clear();
    if let Ok(p) = std::env::var("PATH") {
        cmd.env("PATH", p);
    }
    cmd.env("HOME", "/tmp");
    cmd
}

/// A temp dir holding one file.
fn dir_with(name: &str, src: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join(name), src).expect("write fixture");
    dir
}

fn read(dir: &TempDir, name: &str) -> String {
    std::fs::read_to_string(dir.path().join(name)).expect("read back")
}

/// `dq --no-color <args>` in `dir`: exit code, stdout, and stderr without
/// the source line of a parse error.
fn run(dir: &TempDir, args: &[&str]) -> (i32, String, String) {
    let out = dq()
        .current_dir(dir.path())
        .arg("--no-color")
        .args(args)
        .output()
        .expect("dq runs");
    (
        out.status.code().expect("exit code"),
        String::from_utf8(out.stdout).expect("UTF-8 stdout"),
        common::without_source_block(&String::from_utf8_lossy(&out.stderr)),
    )
}

/// Stdout of a successful `dq --no-color <args>` in `dir`.
fn stdout_of(dir: &TempDir, args: &[&str]) -> String {
    let (code, stdout, stderr) = run(dir, args);
    assert_eq!(code, 0, "{args:?}: {stderr}");
    stdout
}

/// The value at the jq path `path`, as one line of JSON.
fn json_of(dir: &TempDir, path: &str, file: &str) -> String {
    let filter = format!("{path} | tojson");
    let out = stdout_of(dir, &["query", &filter, file, "-F", "json"]);
    let out: serde_json::Value = serde_json::from_str(&out).expect("JSON out");
    out[0].as_str().expect("tojson gives a string").to_owned()
}

/// A table before its parent, tables of an array of tables apart from their
/// item, dotted keys and an inline table.
const TABLES: &str = r#"title = "t" # c
[a.b]
x = 1
[[srv]]
name = "one"
[a]
y = 2   # keep
[srv.opts]
port = 80
[[srv]]
name = "two"
[srv.opts]
port = 81
[c]
d.e = 3
d.f = { g = 4, h = [5] }
[c.i]
j = 6
"#;

#[test]
fn tables_in_any_order_are_one_value() {
    let dir = dir_with("t.toml", TABLES);
    // `srv` stands before `a`: a table takes the place of its own header,
    // not of `[a.b]` that named it first.
    assert_eq!(
        json_of(&dir, ".", "t.toml"),
        r#"{"title":"t","srv":[{"name":"one","opts":{"port":80}},{"name":"two","opts":{"port":81}}],"a":{"b":{"x":1},"y":2},"c":{"d":{"e":3,"f":{"g":4,"h":[5]}},"i":{"j":6}}}"#
    );
    let converted = stdout_of(&dir, &["convert", "-F", "json", "t.toml"]);
    let compact: String = converted.split_whitespace().collect();
    assert_eq!(
        compact,
        json_of(&dir, ".", "t.toml"),
        "convert and query agree"
    );
    assert_eq!(
        stdout_of(&dir, &["paths", "t.toml"]),
        ": object\n/title: string\n/srv: array\n/srv/0: object\n/srv/0/name: string\n\
         /srv/0/opts: object\n/srv/0/opts/port: int\n/srv/1: object\n/srv/1/name: string\n\
         /srv/1/opts: object\n/srv/1/opts/port: int\n/a: object\n/a/b: object\n/a/b/x: int\n\
         /a/y: int\n/c: object\n/c/d: object\n/c/d/e: int\n/c/d/f: object\n/c/d/f/g: int\n\
         /c/d/f/h: array\n/c/d/f/h/0: int\n/c/i: object\n/c/i/j: int\n"
    );
    for (pointer, want) in [
        ("/a", "b: {x: 1}\ny: 2\n"),
        ("/a/b/x", "1\n"),
        ("/srv/0/opts/port", "80\n"),
        ("/srv/1/opts/port", "81\n"),
        ("/c/d", "e: 3\nf: {g: 4, h: [5]}\n"),
        ("/c/d/f/h/0", "5\n"),
        ("/c/i/j", "6\n"),
    ] {
        assert_eq!(
            stdout_of(&dir, &["get", "t.toml", pointer]),
            want,
            "{pointer}"
        );
    }
}

#[test]
fn a_finding_in_a_scattered_table_is_at_its_value() {
    let dir = dir_with("t.toml", TABLES);
    for (pointer, line, col) in [
        ("/title", 1, 9),
        ("/a/b/x", 3, 5),
        ("/a/y", 7, 5),
        ("/srv/0/opts/port", 9, 8),
        ("/srv/1/opts/port", 13, 8),
        ("/c/d/e", 15, 7),
        ("/c/d/f/g", 16, 13),
        ("/c/d/f/h/0", 16, 21),
    ] {
        let rule = format!(
            "{{id: r, description: d, match: {{format: toml}}, \
             check: {{jq: '{{p: \"{pointer}\"}}', message: x}}, \
             loc: {{pointer: .p}}, severity: error}}"
        );
        let (code, stdout, stderr) = run(&dir, &["check", "--inline", &rule, "t.toml"]);
        assert_eq!(code, 4, "{pointer}: {stderr}");
        assert_eq!(
            stdout,
            format!("t.toml:{line}:{col}: error: x [r]\n"),
            "{pointer}"
        );
    }
}

/// `TABLES` with each `from`, there exactly once or first, turned into `to`.
fn edited(changes: &[(&str, &str)]) -> String {
    changes.iter().fold(TABLES.to_owned(), |text, (from, to)| {
        assert!(text.contains(from), "{from:?}");
        text.replacen(from, to, 1)
    })
}

/// `(from, to)` pieces of `TABLES`.
type Changes<'a> = &'a [(&'a str, &'a str)];

#[test]
fn an_edit_of_a_scattered_table_changes_only_its_bytes() {
    let rows: &[(&[&str], Changes)] = &[
        (&["set", "t.toml", "/a/y", "20"], &[("y = 2 ", "y = 20 ")]),
        (
            &["set", "t.toml", "/a/b/x", "10"],
            &[("x = 1\n", "x = 10\n")],
        ),
        (
            &["set", "t.toml", "/srv/0/opts/port", "8080"],
            &[("port = 80\n", "port = 8080\n")],
        ),
        (
            &["set", "t.toml", "/srv/1/opts/port", "8081"],
            &[("port = 81\n", "port = 8081\n")],
        ),
        (
            &["set", "t.toml", "/c/d/f/g", "40"],
            &[("g = 4,", "g = 40,")],
        ),
        (
            &["set", "t.toml", "/c/d/e", "30"],
            &[("d.e = 3", "d.e = 30")],
        ),
        (
            &["set", "t.toml", "/a/z", "9"],
            &[("# keep\n", "# keep\nz = 9\n")],
        ),
        (
            &["set", "t.toml", "/srv/1/new", "1"],
            &[("\"two\"\n", "\"two\"\nnew = 1\n")],
        ),
        (&["del", "t.toml", "/a/y"], &[("y = 2   # keep\n", "")]),
        (&["del", "t.toml", "/a/b/x"], &[("x = 1\n", "")]),
        (
            &["del", "t.toml", "/srv/0/opts/port"],
            &[("port = 80\n", "")],
        ),
        (&["del", "t.toml", "/c/d/f/g"], &[("g = 4, ", "")]),
        (&["del", "t.toml", "/c/d/e"], &[("d.e = 3\n", "")]),
        (&["del", "t.toml", "/a/b"], &[("[a.b]\nx = 1\n", "")]),
        (
            &["del", "t.toml", "/a"],
            &[("[a.b]\nx = 1\n", ""), ("[a]\ny = 2   # keep\n", "")],
        ),
        (
            &["del", "t.toml", "/srv/0"],
            &[
                ("[[srv]]\nname = \"one\"\n", ""),
                ("[srv.opts]\nport = 80\n", ""),
            ],
        ),
    ];
    for (args, changes) in rows {
        let dir = dir_with("t.toml", TABLES);
        stdout_of(&dir, &[&["-i"], *args].concat());
        assert_eq!(read(&dir, "t.toml"), edited(changes), "{args:?}");
    }
}

#[test]
fn an_order_that_is_not_toml_is_refused_at_the_fault() {
    let rows: &[(&str, &str, u32, u32)] = &[
        ("table twice", "[a]\nx = 1\n[a]\ny = 2\n", 3, 2),
        ("table twice, around another", "[a]\n[b]\n  [a]\n", 3, 4),
        ("subtable twice", "[a.b]\n[a]\n[a.b]\n", 3, 4),
        ("key twice", "x = 1\n  x = 2\n", 2, 3),
        ("key twice in a table", "[t]\nk = 1\nj = 2\nk = 3\n", 4, 1),
        ("key twice inline", "a = {b = 1, b = 2}\n", 1, 13),
        ("dotted key twice", "a.b = 1\na.b = 2\n", 2, 3),
        ("dotted into inline", "a = {b = 1}\na.c = 2\n", 2, 1),
        (
            "dotted into inline in a table",
            "[t]\na = {b = 1}\na.c = 2\n",
            3,
            1,
        ),
        ("header into inline", "a = {b = 1}\n[a.c]\nd = 1\n", 2, 2),
        ("[a] after [[a]]", "[[a]]\nx = 1\n[a]\ny = 2\n", 3, 2),
        ("[[a]] after [a]", "[a]\n[[a]]\n", 2, 3),
        ("[[a]] after a = []", "a = []\n[[a]]\n", 2, 3),
        ("[[a]] after [a.b]", "[a.b]\n[[a]]\n", 2, 3),
        ("table over a value", "a = 1\n[a]\n", 2, 2),
        ("table under a value", "a = 1\n[a.b]\n", 2, 2),
        ("dotted key over a value", "a = 1\na.b = 2\n", 2, 1),
        ("header over a dotted key", "a.b = 1\n[a]\n", 2, 2),
        (
            "header over a dotted key below",
            "[f]\na.b = 1\n[f.a]\n",
            3,
            4,
        ),
        (
            "dotted key into a header",
            "[a.b]\nx = 1\n[a]\nb.y = 2\n",
            4,
            1,
        ),
        ("key over an implicit table", "[a.b]\n[a]\nb = 1\n", 3, 1),
        ("no value", "a =\n", 1, 4),
        ("string never closed", "a = \"x\n", 1, 7),
        ("CRLF", "x = 1\r\ny = 2\r\nx = 3\r\n", 3, 1),
        ("behind a BOM", "\u{feff}x = 1\nx = 2\n", 2, 1),
        ("past 64 bits", "k = 9223372036854775808\n", 1, 5),
        ("below 64 bits", "k = -9223372036854775809\n", 1, 5),
        ("hex past 64 bits", "k = 0xffffffffffffffff\n", 1, 5),
        ("float past f64", "k = 1e400\n", 1, 5),
    ];
    for (label, src, line, col) in rows {
        let dir = dir_with("e.toml", src);
        for (args, want) in [
            (&["get", "e.toml", ""][..], 3),
            (&["validate", "e.toml"][..], 4),
        ] {
            let (code, stdout, stderr) = run(&dir, args);
            assert_eq!(code, want, "{label} {args:?}: {stderr}");
            assert_eq!(stdout, "", "{label} {args:?}");
            assert!(
                stderr.starts_with("parse error in e.toml: ")
                    && stderr.contains(&format!("\n  --> e.toml:{line}:{col}\n")),
                "{label} {args:?}: expected {line}:{col}, got {stderr}"
            );
        }
    }
}

/// The orders next to the refused ones that are TOML.
#[test]
fn an_order_close_to_a_refused_one_reads() {
    for (label, src, want) in [
        (
            "parent after child",
            "[a.b]\n[a]\nx = 1\n",
            r#"{"a":{"b":{},"x":1}}"#,
        ),
        (
            "a subtable in each item",
            "[[a]]\n[a.b]\nx = 1\n[[a]]\n[a.b]\nx = 2\n",
            r#"{"a":[{"b":{"x":1}},{"b":{"x":2}}]}"#,
        ),
        (
            "two dotted keys of one table",
            "a.b = 1\na.c = 2\n",
            r#"{"a":{"b":1,"c":2}}"#,
        ),
        (
            "a table below a dotted one",
            "[f]\na.b = 1\n[f.a.c]\nd = 2\n",
            r#"{"f":{"a":{"b":1,"c":{"d":2}}}}"#,
        ),
        (
            "a table beside an inline one",
            "[t]\na = {b = 1}\n[t.c]\n",
            r#"{"t":{"a":{"b":1},"c":{}}}"#,
        ),
    ] {
        let dir = dir_with("e.toml", src);
        assert_eq!(json_of(&dir, ".", "e.toml"), want, "{label}");
    }
}

/// `(as written, as get prints it, type, as JSON spells it)`; JSON has no
/// infinity and no NaN.
#[test]
fn a_scalar_reads_as_its_toml_type() {
    let rows: &[(&str, &str, &str, Option<&str>)] = &[
        (
            "1979-05-27T07:32:00Z",
            "1979-05-27T07:32:00Z",
            "string",
            Some("\"1979-05-27T07:32:00Z\""),
        ),
        (
            "1979-05-27T00:32:00.999999-07:00",
            "1979-05-27T00:32:00.999999-07:00",
            "string",
            Some("\"1979-05-27T00:32:00.999999-07:00\""),
        ),
        (
            "1979-05-27 07:32:00Z",
            "1979-05-27T07:32:00Z",
            "string",
            Some("\"1979-05-27T07:32:00Z\""),
        ),
        (
            "1979-05-27T07:32:00",
            "1979-05-27T07:32:00",
            "string",
            Some("\"1979-05-27T07:32:00\""),
        ),
        ("1979-05-27", "1979-05-27", "string", Some("\"1979-05-27\"")),
        ("07:32:00", "07:32:00", "string", Some("\"07:32:00\"")),
        (
            "9223372036854775807",
            "9223372036854775807",
            "int",
            Some("9223372036854775807"),
        ),
        (
            "-9223372036854775808",
            "-9223372036854775808",
            "int",
            Some("-9223372036854775808"),
        ),
        ("0xDEADBEEF", "3735928559", "int", Some("3735928559")),
        ("0o755", "493", "int", Some("493")),
        ("0b1101", "13", "int", Some("13")),
        ("+99", "99", "int", Some("99")),
        ("-0", "0", "int", Some("0")),
        ("1_000", "1000", "int", Some("1000")),
        ("1_000.5_0", "1000.5", "float", Some("1000.5")),
        ("1.0", "1.0", "float", Some("1.0")),
        ("-0.0", "-0.0", "float", Some("-0.0")),
        ("6.626e-34", "6.626e-34", "float", Some("6.626e-34")),
        ("1e-400", "0.0", "float", Some("0.0")),
        (
            "0.1000000000000000000000000001",
            "0.1",
            "float",
            Some("0.1"),
        ),
        ("inf", ".inf", "float", None),
        ("+inf", ".inf", "float", None),
        ("-inf", "-.inf", "float", None),
        ("nan", ".nan", "float", None),
        ("-nan", ".nan", "float", None),
    ];
    for (written, shown, kind, json) in rows {
        let dir = dir_with("v.toml", &format!("k = {written}\nz = 1\n"));
        assert_eq!(
            stdout_of(&dir, &["get", "v.toml", "/k"]),
            format!("{shown}\n"),
            "get {written}"
        );
        assert_eq!(
            stdout_of(&dir, &["type", "v.toml", "/k"]),
            format!("{kind}\n"),
            "type {written}"
        );
        let (code, stdout, stderr) = run(&dir, &["query", ".k", "v.toml", "-F", "json"]);
        match json {
            Some(json) => assert_eq!(
                (code, stdout),
                (0, format!("[\n  {json}\n]\n")),
                "query {written}: {stderr}"
            ),
            None => assert_eq!(
                (code, stdout.as_str()),
                (1, ""),
                "query {written}: {stderr}"
            ),
        }
        stdout_of(&dir, &["-i", "set", "v.toml", "/z", "2"]);
        assert_eq!(read(&dir, "v.toml"), format!("k = {written}\nz = 2\n"));
    }
}

/// Multi-line and literal strings in a file with CRLF line ends.
const CRLF: &str = "s1 = \"\"\"\r\nline one\r\nline two \\\r\n   joined\r\n\"\"\"\r\n\
                    s2 = '''\r\nraw\\n\r\nlast'''\r\ns3 = 'C:\\a\\n'\r\n\
                    s4 = \"\\u00e9\\t\\U0001F600\"\r\nz = 1 # c\r\n";

#[test]
fn multi_line_and_literal_strings_read_with_crlf() {
    let dir = dir_with("s.toml", CRLF);
    assert_eq!(
        json_of(&dir, ".", "s.toml"),
        "{\"s1\":\"line one\\r\\nline two joined\\r\\n\",\"s2\":\"raw\\\\n\\r\\nlast\",\
         \"s3\":\"C:\\\\a\\\\n\",\"s4\":\"é\\t😀\",\"z\":1}"
    );
}

#[test]
fn an_edit_beside_multi_line_strings_keeps_crlf() {
    let s1 = "s1 = \"\"\"\r\nline one\r\nline two \\\r\n   joined\r\n\"\"\"\r\n";
    for (args, want) in [
        (
            &["set", "s.toml", "/z", "2"][..],
            CRLF.replace("z = 1", "z = 2"),
        ),
        (
            &["set", "s.toml", "/s3", "q"],
            CRLF.replace("'C:\\a\\n'", "'q'"),
        ),
        (&["del", "s.toml", "/s1"], CRLF.replace(s1, "")),
    ] {
        let dir = dir_with("s.toml", CRLF);
        stdout_of(&dir, &[&["-i"], args].concat());
        assert_eq!(read(&dir, "s.toml"), want, "{args:?}");
    }
}

/// Dotted keys in inline tables, side by side and apart from each other.
#[test]
fn dotted_keys_in_an_inline_table_are_read_and_edited() {
    for (src, table, value, paths, set, del) in [
        (
            "a = {b.c = 1, b.d = 2}\n",
            "/a",
            "b: {c: 1, d: 2}\n",
            "/a/b/c: int\n/a/b/d: int\n",
            (["/a/b/c", "9"], "a = {b.c = 9, b.d = 2}\n"),
            ("/a/b/c", "a = {b.d = 2}\n"),
        ),
        // The two keys under `a` do not stand together.
        (
            "t = {a.b = 1, c = 2, a.d = 3}\n",
            "/t",
            "a: {b: 1, d: 3}\nc: 2\n",
            "/t/a/b: int\n/t/a/d: int\n/t/c: int\n",
            (["/t/a/d", "9"], "t = {a.b = 1, c = 2, a.d = 9}\n"),
            ("/t/a/b", "t = {c = 2, a.d = 3}\n"),
        ),
    ] {
        let dir = dir_with("t.toml", src);
        assert_eq!(stdout_of(&dir, &["get", "t.toml", table]), value, "{src}");
        let listed = stdout_of(&dir, &["paths", "t.toml"]);
        let leaves: String = listed
            .lines()
            .filter(|line| line.ends_with(": int"))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_eq!(leaves, paths, "{src}");
        let ([pointer, new], want) = set;
        assert_eq!(
            stdout_of(&dir, &["set", "t.toml", pointer, new]),
            want,
            "{src}"
        );
        let (pointer, want) = del;
        assert_eq!(stdout_of(&dir, &["del", "t.toml", pointer]), want, "{src}");
    }
}
