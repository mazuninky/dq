//! What the binary accepts and refuses as JSON, and what it reads from it.
//!
//! A refusal is pinned by its exit code and the line and column it names,
//! not by its wording. Numbers, strings and keys are pinned as the commands
//! print them and as an edit leaves them in the file.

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
fn dir_with(name: &str, src: &[u8]) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join(name), src).expect("write fixture");
    dir
}

fn read(dir: &TempDir, name: &str) -> String {
    std::fs::read_to_string(dir.path().join(name)).expect("read back")
}

/// `dq --no-color <args>` in `dir`: exit code, stdout, and stderr without
/// the source line of a parse error. A process killed by a signal fails here.
fn run(dir: &TempDir, args: &[&str]) -> (i32, String, String) {
    let out = dq()
        .current_dir(dir.path())
        .arg("--no-color")
        .args(args)
        .output()
        .expect("dq runs");
    (
        out.status.code().unwrap_or_else(|| {
            panic!("{args:?} was killed: {}", out.status);
        }),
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

/// `get` and `validate` both refuse `src` at `line:col`, with their own
/// exit codes, and print nothing on stdout.
fn assert_refused(label: &str, src: &[u8], line: u32, col: u32) {
    let dir = dir_with("f.json", src);
    for (args, want) in [
        (&["get", "f.json", ""][..], 3),
        (&["validate", "f.json"][..], 4),
    ] {
        let (code, stdout, stderr) = run(&dir, args);
        assert_eq!(code, want, "{label} {args:?}: {stderr}");
        assert_eq!(stdout, "", "{label} {args:?}");
        assert!(
            stderr.starts_with("parse error in f.json: "),
            "{label} {args:?}: {stderr}"
        );
        assert!(
            stderr.contains(&format!("\n  --> f.json:{line}:{col}\n")),
            "{label} {args:?}: expected {line}:{col}, got {stderr}"
        );
    }
}

#[test]
fn a_text_that_is_not_json_is_refused_at_the_fault() {
    let rows: &[(&str, &[u8], u32, u32)] = &[
        ("zero before a digit", b"[-01]", 1, 4),
        ("the same on line 2", b"{\n  \"a\": [-01]\n}\n", 2, 11),
        ("line comment after the value", br#"{"a":1}//"#, 1, 8),
        ("only a block comment", b"/* */", 1, 1),
        ("block comment inside", br#"{"a": /* x */ 1}"#, 1, 7),
        ("bad escape", br#"{"a": "x\q"}"#, 1, 10),
        ("raw tab in a string", b"{\"a\": \"x\ty\"}", 1, 9),
        ("raw line break in a string", b"{\"a\": \"x\ny\"}", 1, 9),
        ("high surrogate alone", br#"{"a":"\ud800"}"#, 1, 13),
        ("low surrogate alone", br#"["\udc00"]"#, 1, 8),
        ("NaN", br#"{"a": NaN}"#, 1, 7),
        ("Infinity", b"[Infinity]", 1, 2),
        ("comma before a brace", br#"{"a":1,}"#, 1, 8),
        ("comma before a bracket", b"[1,]", 1, 4),
        ("two documents", b"{\"a\":1}\n{\"b\":2}\n", 2, 1),
        ("empty file", b"", 1, 1),
        ("blank lines only", b" \n\n", 3, 1),
        ("only a BOM", "\u{feff}".as_bytes(), 1, 1),
        ("fault behind a BOM", "\u{feff}{\"a\":}".as_bytes(), 1, 6),
        ("multi-byte key before", r#"{"я": 1, x}"#.as_bytes(), 1, 11),
        ("CRLF", b"{\"a\":1,\r\n \"b\" 2}\r\n", 2, 6),
        ("not UTF-8", b"{\"a\":\n\"\xFF\"}", 2, 2),
        ("NUL after the value", b"{\"a\":1}\x00", 1, 8),
    ];
    for (label, src, line, col) in rows {
        assert_refused(label, src, *line, *col);
    }
}

/// The texts next to the refused ones that are JSON.
#[test]
fn a_text_close_to_a_refused_one_reads() {
    let rows: &[(&str, &str, &str)] = &[
        ("negative below one", "[-0.1]", "[-0.1]"),
        (
            "comment marks in a string",
            r#"["//","/* */"]"#,
            r#"["//","/* */"]"#,
        ),
        (
            "escapes of a tab and a line break",
            r#"["x\ty\n"]"#,
            r#"["x\ty\n"]"#,
        ),
        ("NaN as a string", r#"["NaN"]"#, r#"["NaN"]"#),
        ("comma inside a string", r#"{"a":",}"}"#, r#"{"a":",}"}"#),
        (
            "one document, blank lines behind",
            "{\"a\":1}\n\n \t\r\n",
            r#"{"a":1}"#,
        ),
        ("a BOM", "\u{feff}{\"a\":1}\n", r#"{"a":1}"#),
    ];
    for (label, src, want) in rows {
        let dir = dir_with("f.json", src.as_bytes());
        let out = stdout_of(&dir, &["query", ".", "f.json", "-F", "json"]);
        let got: serde_json::Value = serde_json::from_str(&out).expect("JSON out");
        let want: serde_json::Value = serde_json::from_str(want).expect("JSON");
        assert_eq!(got, serde_json::Value::Array(vec![want]), "{label}");
        assert_eq!(stdout_of(&dir, &["validate", "f.json"]), "", "{label}");
    }
}

#[test]
fn an_edit_keeps_the_bom() {
    let dir = dir_with("f.json", "\u{feff}{\"a\":1}\n".as_bytes());
    stdout_of(&dir, &["-i", "set", "f.json", "/a", "2"]);
    assert_eq!(read(&dir, "f.json"), "\u{feff}{\"a\":2}\n");
}

/// The deepest nesting that reads, in containers.
const DEEPEST: usize = 127;

#[test]
fn nesting_up_to_the_limit_reads() {
    for (open, close) in [("[", "]"), ("{\"a\":", "}")] {
        let src = format!("{}1{}", open.repeat(DEEPEST), close.repeat(DEEPEST));
        let dir = dir_with("n.json", src.as_bytes());
        let query = stdout_of(&dir, &["query", ".", "n.json", "-F", "json"]);
        let compact: String = query.split_whitespace().collect();
        assert_eq!(compact, format!("[{src}]"), "{open}");
        for args in [
            &["get", "n.json", ""][..],
            &["fmt", "n.json"],
            &["validate", "n.json"],
        ] {
            stdout_of(&dir, args);
        }
    }
}

#[test]
fn nesting_past_the_limit_is_a_parse_error_with_a_place() {
    // The place is that of the first bracket too many: byte 128 of `[[[…`,
    // byte 636 of `{"a":{"a":…`.
    for depth in [DEEPEST + 1, 100_000] {
        for (label, src, col) in [
            (
                "arrays",
                format!("{}{}", "[".repeat(depth), "]".repeat(depth)),
                128,
            ),
            ("arrays never closed", "[".repeat(depth), 128),
            (
                "objects",
                format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth)),
                636,
            ),
        ] {
            let dir = dir_with("n.json", src.as_bytes());
            for (args, want) in [
                (&["get", "n.json", ""][..], 3),
                (&["query", ".", "n.json"], 3),
                (&["fmt", "n.json"], 3),
                (&["set", "n.json", "/a", "1"], 3),
                (&["validate", "n.json"], 4),
            ] {
                let (code, stdout, stderr) = run(&dir, args);
                let shown: String = stderr.chars().take(300).collect();
                assert_eq!(code, want, "{label} {depth} {args:?}: {shown}");
                assert_eq!(stdout, "", "{label} {depth} {args:?}");
                assert!(
                    stderr.contains("recursion limit exceeded")
                        && stderr.contains(&format!("\n  --> n.json:1:{col}\n")),
                    "{label} {depth} {args:?}: {shown}"
                );
            }
        }
    }
}

/// `a` is given three times: the last value counts, at the place of the
/// first key.
const REPEATED: &str = "{\n  \"a\": 1,\n  \"b\": 2,\n  \"a\": {\"x\": 1},\n  \"a\": 3\n}\n";

#[test]
fn a_repeated_key_reads_as_its_last_value_at_the_place_of_the_first() {
    let dir = dir_with("d.json", REPEATED.as_bytes());
    let rows: &[(&[&str], &str)] = &[
        (&["get", "d.json", "/a"], "3\n"),
        (&["get", "d.json", ""], "a: 3\nb: 2\n"),
        (&["type", "d.json", "/a"], "int\n"),
        (&["keys", "d.json", ""], "a\nb\n"),
        (&["values", "d.json", ""], "3\n2\n"),
        (&["len", "d.json", ""], "2\n"),
        (&["paths", "d.json"], ": object\n/a: int\n/b: int\n"),
        (&["select", "d.json", "$.a"], "3\n"),
        (&["fmt", "d.json"], "{\n  \"a\": 3,\n  \"b\": 2\n}\n"),
    ];
    for (args, want) in rows {
        assert_eq!(stdout_of(&dir, args), *want, "{args:?}");
    }
    assert_eq!(
        stdout_of(&dir, &["query", "tojson", "d.json", "-F", "json"]),
        "[\n  \"{\\\"a\\\":3,\\\"b\\\":2}\"\n]\n"
    );
    // The member of an earlier value of `a` is gone.
    assert_eq!(run(&dir, &["exists", "d.json", "/a/x"]).0, 1);
    assert_eq!(run(&dir, &["get", "d.json", "/a/x"]).0, 2);
}

#[test]
fn a_finding_about_a_repeated_key_is_at_its_last_value() {
    const RULE: &str = "{id: r, description: d, match: {format: json}, \
        check: {jq: 'select(.a == 3) | {pointer: \"/a\"}', message: 'a is 3'}, \
        loc: {pointer: .pointer}, severity: error}";
    let dir = dir_with("d.json", REPEATED.as_bytes());
    let (code, stdout, stderr) = run(&dir, &["check", "--inline", RULE, "d.json"]);
    assert_eq!(code, 4, "{stderr}");
    assert_eq!(stdout, "d.json:5:8: error: a is 3 [r]\n");
}

#[test]
fn an_edit_of_a_repeated_key_changes_the_bytes_of_the_last_one() {
    let edited = REPEATED.replace("\"a\": 3", "\"a\": 9");
    let dir = dir_with("d.json", REPEATED.as_bytes());
    assert_eq!(stdout_of(&dir, &["set", "d.json", "/a", "9"]), edited);
    stdout_of(&dir, &["-i", "set", "d.json", "/a", "9"]);
    assert_eq!(read(&dir, "d.json"), edited);
}

/// Keys a reader could take for something else.
const ODD_KEYS: &str =
    r#"{"$serde_json::private::Number": "x", "": 2, "n": {"$serde_json::private::Number": "1e5"}}"#;

#[test]
fn a_key_named_as_a_number_marker_and_an_empty_key_are_keys() {
    let dir = dir_with("k.json", ODD_KEYS.as_bytes());
    let rows: &[(&[&str], &str)] = &[
        (
            &["keys", "k.json", ""],
            "$serde_json::private::Number\n\nn\n",
        ),
        (&["get", "k.json", "/$serde_json::private::Number"], "x\n"),
        (&["type", "k.json", "/n"], "object\n"),
        (&["keys", "k.json", "/n"], "$serde_json::private::Number\n"),
        (&["query", ".[\"\"]", "k.json", "-F", "json"], "[\n  2\n]\n"),
        (&["query", ".n | type", "k.json"], "object\n"),
        (
            &["fmt", "k.json"],
            "{\n  \"$serde_json::private::Number\": \"x\",\n  \"\": 2,\n  \"n\": {\n    \
             \"$serde_json::private::Number\": \"1e5\"\n  }\n}\n",
        ),
    ];
    for (args, want) in rows {
        assert_eq!(stdout_of(&dir, args), *want, "{args:?}");
    }
    stdout_of(
        &dir,
        &[
            "-i",
            "set",
            "k.json",
            "/n/$serde_json::private::Number",
            "q",
        ],
    );
    assert_eq!(read(&dir, "k.json"), ODD_KEYS.replace("\"1e5\"", "\"q\""));
}

/// `(as written, as get prints it, as JSON output spells it)`.
const NUMBERS: &[(&str, &str, &str)] = &[
    ("1.0", "1.0", "1.0"),
    ("1.50", "1.5", "1.5"),
    ("1e5", "100000.0", "100000.0"),
    ("1E5", "100000.0", "100000.0"),
    ("100e-2", "1.0", "1.0"),
    ("2.5E-3", "0.0025", "0.0025"),
    ("0e0", "0.0", "0.0"),
    ("-0", "0", "0"),
    ("-0.0", "-0.0", "-0.0"),
    (
        "18446744073709551615",
        "18446744073709551615",
        "18446744073709551615",
    ),
    (
        "18446744073709551616",
        "18446744073709551616",
        "18446744073709551616",
    ),
    (
        "-9223372036854775809",
        "-9223372036854775809",
        "-9223372036854775809",
    ),
    (
        "123456789012345678901234567890",
        "123456789012345678901234567890",
        "123456789012345678901234567890",
    ),
    (
        "-123456789012345678901234567890",
        "-123456789012345678901234567890",
        "-123456789012345678901234567890",
    ),
    ("1E400", "1.0e+400", "1e+400"),
    ("1e+400", "1.0e+400", "1e+400"),
    ("-1e-400", "-1.0e-400", "-1e-400"),
    (
        "0.1000000000000000000000000001",
        "0.1000000000000000000000000001",
        "0.1000000000000000000000000001",
    ),
    (
        "3.14159265358979323846264338327950288",
        "3.14159265358979323846264338327950288",
        "3.14159265358979323846264338327950288",
    ),
    (
        "1.7976931348623157e308",
        "1.7976931348623157e+308",
        "1.7976931348623157e308",
    ),
    ("4.9e-324", "5.0e-324", "5e-324"),
];

/// An object of the numbers, each spelled by `spelling`, and `s` after them.
fn numbers(spelling: impl Fn(&(&str, &str, &str)) -> String, s: u8) -> String {
    let members: String = NUMBERS
        .iter()
        .enumerate()
        .map(|(i, row)| format!("  \"n{i}\": {},\n", spelling(row)))
        .collect();
    format!("{{\n{members}  \"s\": {s}\n}}\n")
}

#[test]
fn a_number_is_read_to_the_digit() {
    let dir = dir_with("n.json", numbers(|row| row.0.to_owned(), 1).as_bytes());
    for (i, (written, console, json)) in NUMBERS.iter().enumerate() {
        let pointer = format!("/n{i}");
        assert_eq!(
            stdout_of(&dir, &["get", "n.json", &pointer]),
            format!("{console}\n"),
            "get {written}"
        );
        assert_eq!(
            stdout_of(&dir, &["query", &format!(".n{i}"), "n.json", "-F", "json"]),
            format!("[\n  {json}\n]\n"),
            "query {written}"
        );
    }
    let whole = stdout_of(&dir, &["query", ".", "n.json", "-F", "json"]);
    for (i, (written, _, json)) in NUMBERS.iter().enumerate() {
        assert!(
            whole.contains(&format!("\"n{i}\": {json},\n")),
            "query . {written}: {whole}"
        );
    }
}

#[test]
fn a_rewrite_keeps_every_digit() {
    let dir = dir_with("n.json", numbers(|row| row.0.to_owned(), 1).as_bytes());
    assert_eq!(
        stdout_of(&dir, &["fmt", "n.json"]),
        numbers(|row| row.2.to_owned(), 1)
    );
    assert_eq!(
        stdout_of(&dir, &["set", "n.json", "--jq", ".s = 2"]),
        numbers(|row| row.2.to_owned(), 2)
    );
}

#[test]
fn a_set_of_a_neighbour_leaves_the_numbers_as_written() {
    let dir = dir_with("n.json", numbers(|row| row.0.to_owned(), 1).as_bytes());
    stdout_of(&dir, &["-i", "set", "n.json", "/s", "2"]);
    assert_eq!(read(&dir, "n.json"), numbers(|row| row.0.to_owned(), 2));
}

/// Escapes in keys and in strings, among them a surrogate pair and NUL.
const ESCAPED: &str = r#"{"pair": "\ud83d\ude00", "nul": "a\u0000b", "k\u0065y\n": 1, "a\/b": 2, "t~\u007e": 3, "c": "\b\f\n\r\t\"\\\/"}"#;

#[test]
fn an_escaped_key_or_string_is_found_and_read_decoded() {
    let dir = dir_with("u.json", ESCAPED.as_bytes());
    let rows: &[(&[&str], &str)] = &[
        (&["get", "u.json", "/pair"], "\u{1f600}\n"),
        (&["get", "u.json", "/nul"], "a\0b\n"),
        (&["get", "u.json", "/key\n"], "1\n"),
        (&["get", "u.json", "/a~1b"], "2\n"),
        (&["get", "u.json", "/t~0~0"], "3\n"),
        (&["get", "u.json", "/c"], "\u{8}\u{c}\n\r\t\"\\/\n"),
        (&["query", ".nul | length", "u.json"], "3\n"),
        (
            &["query", ".c", "u.json", "-F", "json"],
            "[\n  \"\\b\\f\\n\\r\\t\\\"\\\\/\"\n]\n",
        ),
    ];
    for (args, want) in rows {
        assert_eq!(stdout_of(&dir, args), *want, "{args:?}");
    }
}

#[test]
fn a_set_through_an_escaped_key_leaves_every_escape_as_written() {
    let dir = dir_with("u.json", ESCAPED.as_bytes());
    stdout_of(&dir, &["-i", "set", "u.json", "/key\n", "9"]);
    assert_eq!(
        read(&dir, "u.json"),
        ESCAPED.replace(r#"y\n": 1"#, r#"y\n": 9"#)
    );
}

/// Keys given twice, at the root and below it, with numbers no `f64` or `i64`
/// holds. A rule in jq and a JSON Schema read the file, whichever runs first:
/// both see the last value of a key, and spell a number as `get` does.
#[test]
fn a_jq_rule_and_a_schema_read_a_repeated_key_alike_in_either_order() {
    const DOCUMENT: &str = "{\n  \"a\": \"first\",\n  \"big\": 1,\n  \"a\": 123456789012345678901234567890,\n  \
        \"o\": {\"k\": 1, \"k\": 1e400, \"v\": 7, \"v\": 1.10},\n  \"big\": 1e400\n}\n";
    const JQ: &str = "{id: t.jq, description: d, severity: error, match: {format: json}, \
        check: {jq: '{a: .a, big: .big, k: .o.k, v: .o.v}', \
        message: 'a={{.a}} big={{.big}} k={{.k}} v={{.v}}'}}\n";
    const SCHEMA: &str = "{id: t.schema, description: d, severity: error, match: {format: json}, \
        check: {schema: {type: object, properties: {a: {type: string}, big: {maximum: 5}, \
        o: {type: object, properties: {k: {maximum: 5}, v: {maximum: 1}}}}}}}\n";
    let by_jq =
        "d.json:1:1: error: a=123456789012345678901234567890 big=1e+400 k=1e+400 v=1.1 [t.jq]\n";
    let by_schema = "\
d.json:4:8: error: /properties/a/type: 123456789012345678901234567890 is not of type \"string\" [t.schema]
d.json:6:10: error: /properties/big/maximum: 1e+400 is greater than the maximum of 5 [t.schema]
d.json:5:22: error: /properties/o/properties/k/maximum: 1e+400 is greater than the maximum of 5 [t.schema]
d.json:5:42: error: /properties/o/properties/v/maximum: 1.1 is greater than the maximum of 1 [t.schema]
";
    let dir = dir_with("d.json", DOCUMENT.as_bytes());
    std::fs::write(dir.path().join("jq.yml"), JQ).expect("write rule");
    std::fs::write(dir.path().join("schema.yml"), SCHEMA).expect("write rule");
    for (first, second, want) in [
        ("jq.yml", "schema.yml", format!("{by_jq}{by_schema}")),
        ("schema.yml", "jq.yml", format!("{by_schema}{by_jq}")),
    ] {
        let args = ["lint", "--rules", first, "--rules", second, "d.json"];
        let (code, stdout, stderr) = run(&dir, &args);
        assert_eq!(code, 4, "{first} first: {stderr}");
        assert_eq!(stdout, want, "{first} first");
    }
}
