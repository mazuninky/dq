//! Component tests for the INI / `.properties` parser and writer.
//!
//! Stage 2's inline `#[cfg(test)]` covers basic parse and section-order
//! preservation. These tests pin the rest of the documented contract:
//! anonymous sections under the empty-string key, the `:` separator,
//! round-trip via parse→write→parse, and parse-error variant pinning.

use camino::Utf8Path;
use dq_core::{Document, Format, Value};
use pretty_assertions::assert_eq;

fn ini() -> &'static dyn Format {
    dq_core::by_name("ini").expect("ini format must be registered")
}

fn parse_ini(s: &str) -> Document {
    ini()
        .parse(s.as_bytes())
        .unwrap_or_else(|e| panic!("ini parse failed: {e}\n---input---\n{s}\n-----------"))
}

#[test]
fn parse_simple_section_and_key_pair() {
    // The fundamental `[section] key = value` shape — pin that the section
    // becomes a nested Map keyed by section name and that the value lands as
    // a plain `Value::String` (no numeric type inference).
    let doc = parse_ini("[server]\nport = 8080\n");
    let Value::Map(top) = doc.value() else {
        panic!("expected top-level Map, got: {:?}", doc.value());
    };
    let Some(Value::Map(server)) = top.get("server") else {
        panic!("missing [server] section, got: {top:?}");
    };
    assert_eq!(
        server.get("port"),
        Some(&Value::String("8080".into())),
        "INI is fundamentally string→string; the value must NOT be coerced to Int",
    );
}

#[test]
fn parse_anonymous_section_keys_under_empty_string() {
    // Keys appearing before any `[header]` are stored under the empty-string
    // section name `""` so callers can address them through a stable JSON
    // pointer like `//log_level`. (Two slashes — empty key + child key.)
    let doc = parse_ini("log_level = info\n[server]\nport = 80\n");
    let Value::Map(top) = doc.value() else {
        panic!()
    };
    let Some(Value::Map(anon)) = top.get("") else {
        panic!("anonymous section must be keyed under empty string, got top: {top:?}");
    };
    assert_eq!(
        anon.get("log_level"),
        Some(&Value::String("info".into())),
        "key from the anonymous section must round-trip",
    );
    // The named section is also reachable.
    let Some(Value::Map(server)) = top.get("server") else {
        panic!("named section [server] missing");
    };
    assert!(server.contains_key("port"));
}

#[test]
fn parse_multiple_sections_preserve_source_order() {
    // Source order matters because INI files are usually read by humans —
    // arbitrary reordering would surprise users. `IndexMap` guarantees this
    // shape; the test pins it so a future swap to a `BTreeMap` would surface.
    //
    // The anonymous section is there only when it has keys, so the top-level
    // map only carries the named sections — in source order.
    let doc = parse_ini("[c]\nx = 1\n[a]\ny = 2\n[b]\nz = 3\n");
    let Value::Map(top) = doc.value() else {
        panic!()
    };
    let order: Vec<&str> = top.keys().map(String::as_str).collect();
    assert_eq!(
        order,
        vec!["c", "a", "b"],
        "named-section order must be preserved (insertion order, not alphabetic); \
         the empty anonymous section is dropped because the source has no \
         anonymous keys",
    );
}

#[test]
fn parse_colon_separator_works_like_equals() {
    // `.properties` files use `:` as the key/value separator; the parser
    // takes both.
    let doc = parse_ini("[s]\nkey: value\n");
    let Value::Map(top) = doc.value() else {
        panic!()
    };
    let Some(Value::Map(s)) = top.get("s") else {
        panic!("missing [s]")
    };
    assert_eq!(
        s.get("key"),
        Some(&Value::String("value".into())),
        "`:` separator must produce the same value as `=`",
    );
}

#[test]
fn round_trip_through_parse_write_parse_is_semantically_equivalent() {
    // INI's writer drops comments and quote style by design (D5). The
    // structural contract is: keys, values, and section ORDER survive a
    // parse → write → parse trip. We pin the order via key-vector
    // comparison, the values via tree equality.
    let source = "log = info\n[server]\nport = 80\nhost = localhost\n[client]\ntimeout = 30\n";
    let doc1 = parse_ini(source);
    let mut buf: Vec<u8> = Vec::new();
    ini()
        .write(&doc1, &mut buf)
        .expect("ini write must succeed for a clean parsed tree");
    let rendered = String::from_utf8(buf).expect("ini writer produces utf-8");
    let doc2 = parse_ini(&rendered);
    assert_eq!(
        doc1.value(),
        doc2.value(),
        "round-trip must preserve the value tree exactly",
    );
    // And section order survives the trip too.
    let Value::Map(top) = doc2.value() else {
        panic!()
    };
    let order: Vec<&str> = top.keys().map(String::as_str).collect();
    assert_eq!(
        order,
        vec!["", "server", "client"],
        "section order must be preserved through the round trip",
    );
}

#[test]
fn parse_malformed_input_returns_parse_error_variant() {
    // An unterminated section header is an `Error::Parse`. Pinning the
    // variant ensures exit-code mapping picks PARSE_ERROR (3).
    let err = ini()
        .parse(b"[unterminated\nkey = value\n")
        .expect_err("malformed [section] header must error");
    assert!(
        matches!(err, dq_core::Error::Parse { .. }),
        "expected Error::Parse, got: {err:?}",
    );
}

#[test]
fn registry_detects_ini_and_properties_extensions() {
    // Both `.ini` and `.properties` (and `.cfg`) must dispatch to the INI
    // parser. Catches a regression where the registry's `extensions()` slice
    // accidentally drops one variant.
    for ext in ["ini", "properties", "cfg"] {
        let path = format!("a.{ext}");
        let fmt = dq_core::detect(Utf8Path::new(&path))
            .unwrap_or_else(|| panic!("dq_core::detect must resolve `.{ext}` to INI"));
        assert_eq!(fmt.name(), "ini");
    }
}

/// `text` as `{section: {key: value}}`, in source order.
fn ini_sections(text: &str) -> serde_json::Value {
    parse_ini(text).value().to_serde_json()
}

/// A line that has text but no delimiter is an error at that line, wherever
/// it stands. Was: a key was read up to the next `=` or `:`, over any number
/// of lines, so `flag`, `[a]`, `k=1` gave the one key `"flag\n[a]\nk"` and no
/// section `a`; a last line with blanks in front was dropped.
#[test]
fn an_ini_line_without_a_delimiter_is_an_error_at_that_line() {
    let mut wrong = Vec::new();
    for (text, line, source) in [
        ("flag\n[a]\nk=1\n", 1, "flag"),
        ("x=1\nflag\n[a]\nk=1", 2, "flag"),
        ("x=1\nflag\ny=2\n", 2, "flag"),
        // A comment, a blank line between it and the next delimiter.
        ("flag\n; note\nk=1\n", 1, "flag"),
        ("flag\n# a=b\nk=1\n", 1, "flag"),
        ("flag\n\n\nk=1\n", 1, "flag"),
        // `.properties`: a blank for a delimiter, a `!` comment.
        ("d 3\ne=1\n", 1, "d 3"),
        ("! note\nk=1\n", 1, "! note"),
        // Blanks in front, a section header in front.
        ("[s]\n  flag\nk=1\n", 2, "  flag"),
        ("[s] flag\nk=1\n", 1, "[s] flag"),
        // A `\` at the end of the line joins none to it.
        ("fl\\\nag=1\n", 1, "fl\\"),
        ("k=a\\\nb\n", 2, "b"),
        // Line breaks of the other kinds.
        ("flag\r\nk=1\r\n", 1, "flag"),
        ("flag\rk=1\r", 1, "flag"),
        // The last line.
        ("x=1\nflag", 2, "flag"),
        ("x=1\nflag\n", 2, "flag"),
        ("  flag\n", 1, "  flag"),
        // Blanks in front, but no deeper than the key: as deep, less deep,
        // and with neither indentation the beginning of the other.
        ("  x=1\n  flag\n", 2, "  flag"),
        ("  x=1\n flag\n", 2, " flag"),
        ("\tx=1\n  flag\n", 2, "  flag"),
        ("  x=1\n\tflag\n", 2, "\tflag"),
        ("  x=1\n \tflag\n", 2, " \tflag"),
        // Deeper than a key, but of the section above.
        ("x=1\n[s]\n  flag\n", 3, "  flag"),
        ("x=1\n  y\n[s]\n; note\n\n  flag\n", 6, "  flag"),
        // Below a value of several lines.
        ("x=\n  y\nflag\n", 3, "flag"),
        // The first of two.
        ("x=1\none\ntwo\n", 2, "one"),
    ] {
        match ini().parse(text.as_bytes()) {
            Err(dq_core::Error::Parse {
                line: at,
                snippet,
                message,
                ..
            }) if (at, snippet.as_str()) == (line, source)
                && message.contains("neither `=` nor `:`") => {}
            Ok(doc) => wrong.push(format!(
                "{text:?} is read as {}",
                doc.value().to_serde_json()
            )),
            Err(other) => wrong.push(format!("{text:?} fails with {other:?}")),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What has a delimiter, or needs none, reads as it did.
#[test]
fn ini_lines_that_need_no_other_delimiter_are_read() {
    use serde_json::json;
    for (text, want) in [
        ("k=\nj:\nx=1\n", json!({"": {"k": "", "j": "", "x": "1"}})),
        ("k=", json!({"": {"k": ""}})),
        // A quote joins no lines.
        ("k='a\n; b'\nx=1\n", json!({"": {"k": "'a", "x": "1"}})),
        // A quote inside a value opens nothing.
        ("k=it's\nx=1\n", json!({"": {"k": "it's", "x": "1"}})),
        // Comments and blank lines, with a delimiter in them or not.
        (
            "; note\n# a=b\n\n  \n\t\nk=1\n; end",
            json!({"": {"k": "1"}}),
        ),
        ("a b = c d\n", json!({"": {"a b": "c d"}})),
        ("  k=1\n", json!({"": {"k": "1"}})),
        ("[s] k=1\n", json!({"s": {"k": "1"}})),
        (" [s]\nk=1\n[t]\n", json!({"s": {"k": "1"}, "t": {}})),
        (
            "a=1\r\n\r\n[s]\r\nb=2\r\n",
            json!({"": {"a": "1"}, "s": {"b": "2"}}),
        ),
        ("a=1\rb=2\r", json!({"": {"a": "1", "b": "2"}})),
        ("  \n", json!({})),
    ] {
        assert_eq!(ini_sections(text), want, "{text:?}");
    }
}

/// A `\` at the end of a `.properties` line continues it, whether the line ends in LF or in
/// CRLF. Was: before CRLF the line ended, and what continued it was read as a
/// key of its own.
#[test]
fn a_backslash_continues_a_properties_line_before_crlf_as_before_lf() {
    use serde_json::json;
    for (text, want) in [
        // The value.
        (
            "k=a\\\n  b=c\nx=1\n",
            json!({"": {"k": "a  b=c", "x": "1"}}),
        ),
        ("k=a\\\nb\\\nc\n", json!({"": {"k": "abc"}})),
        ("k=a\\\n[s]\n", json!({"": {"k": "a[s]"}})),
        ("k=a\\\n", json!({"": {"k": "a"}})),
        ("k=\"a\\\nb\"\nx=1\n", json!({"": {"k": "ab", "x": "1"}})),
        // An escaped `\` continues nothing.
        ("k=a\\\\\nb=c\n", json!({"": {"k": "a\\", "b": "c"}})),
        // The key.
        ("fl\\\nag=1\nx=1\n", json!({"": {"flag": "1", "x": "1"}})),
    ] {
        let crlf = text.replace('\n', "\r\n");
        for text in [text, &crlf] {
            match format_of("app.properties").parse(text.as_bytes()) {
                Ok(doc) => assert_eq!(doc.value().to_serde_json(), want, "{text:?}"),
                Err(err) => panic!("{text:?}: {err:?}"),
            }
        }
    }
    // The lines are counted as they stand in the file.
    for text in ["k=a\\\nb\nflag\n", "k=a\\\r\nb\r\nflag\r\n"] {
        match format_of("app.properties").parse(text.as_bytes()) {
            Err(dq_core::Error::Parse { line, snippet, .. }) => {
                assert_eq!((line, snippet.as_str()), (3, "flag"), "{text:?}");
            }
            other => panic!("{text:?}: {other:?}"),
        }
    }
}

/// A key has a name; a section named by nothing is the one of the keys above
/// the first header.
#[test]
fn an_empty_ini_key_is_an_error_and_an_empty_section_name_is_the_anonymous_one() {
    use serde_json::json;
    for text in ["=1\n", "[s]\n = 1\n"] {
        assert!(
            matches!(
                ini().parse(text.as_bytes()),
                Err(dq_core::Error::Parse { message, .. }) if message == "missing key"
            ),
            "{text:?}"
        );
    }
    for (text, want) in [
        ("[]\nk=1\n", json!({"": {"k": "1"}})),
        (
            "[s]\na=1\n[ ]\nk=1\n",
            json!({"s": {"a": "1"}, "": {"k": "1"}}),
        ),
    ] {
        assert_eq!(ini_sections(text), want, "{text:?}");
    }
}

/// A comment with blanks in front is a comment. Was: read into the next key,
/// or as a key of its own where it holds a delimiter.
#[test]
fn an_indented_ini_comment_is_no_key() {
    use serde_json::json;
    for (text, want) in [
        ("  # note\nk=1\n", json!({"": {"k": "1"}})),
        ("a=1\n\t; note\nb=2\n", json!({"": {"a": "1", "b": "2"}})),
        ("a=1\n \t# x=y\nb=2\n", json!({"": {"a": "1", "b": "2"}})),
        (
            "a=1\n  # note\n[s]\nb=2\n",
            json!({"": {"a": "1"}, "s": {"b": "2"}}),
        ),
        ("[s]\n  ; it's\nb=2\n", json!({"s": {"b": "2"}})),
        ("a=1\n  # note", json!({"": {"a": "1"}})),
        ("a=1\n  ; x=y\n", json!({"": {"a": "1"}})),
    ] {
        assert_eq!(ini_sections(text), want, "{text:?}");
    }
}

/// Was: a byte order mark went into the first key, and a header behind it
/// was no header.
#[test]
fn a_byte_order_mark_is_no_part_of_an_ini_file() {
    use serde_json::json;
    for (text, want) in [
        ("\u{feff}[s]\nk=1\n", json!({"s": {"k": "1"}})),
        ("\u{feff}k=1\n", json!({"": {"k": "1"}})),
        ("\u{feff}; note\nk=1\n", json!({"": {"k": "1"}})),
        ("\u{feff}", json!({})),
        // Anywhere else it is a character.
        ("k=\u{feff}1\n", json!({"": {"k": "\u{feff}1"}})),
    ] {
        assert_eq!(ini_sections(text), want, "{text:?}");
    }
}

/// Every file of three lines out of these: one with a line that has no
/// delimiter, and is no deeper line below a key of its section, fails at the
/// first of them, any other is read, and no key holds a line break. In
/// `.properties` no line is a deeper one, and a `\` or a quote joins two.
#[test]
fn no_ini_key_is_read_across_a_line_break() {
    #[derive(Clone, Copy, PartialEq)]
    enum Line {
        Key,
        Header,
        Blank,
        NoDelimiter,
        Deeper,
    }
    use Line::*;
    let both = [
        ("k=1", Key),
        ("j: 2", Key),
        ("e=", Key),
        ("[s]", Header),
        ("; c", Blank),
        ("", Blank),
        (" \t", Blank),
        ("  # note", Blank),
        ("flag", NoDelimiter),
    ];
    let of_ini = [
        ("v=a\\", Key),
        ("q=\"a", Key),
        ("flag\"", NoDelimiter),
        ("fl\\", NoDelimiter),
        ("  two words", Deeper),
    ];
    let of_properties = [
        ("v=a\\\nflag", Key),
        ("q=\"a\nflag\"", Key),
        ("q='a'", Key),
        ("fl\\\nag=1", Key),
        ("  two words", NoDelimiter),
    ];
    let mut wrong = Vec::new();
    for (file, own) in [("tox.ini", of_ini), ("app.properties", of_properties)] {
        let format = format_of(file);
        let lines: Vec<_> = both.into_iter().chain(own).collect();
        for &first in &lines {
            for &second in &lines {
                for &third in &lines {
                    let file = [first, second, third];
                    let text = file.map(|(line, _)| line).join("\n") + "\n";
                    let below_a_key = |at: usize| {
                        let kinds = file[..at].iter().map(|(_, kind)| *kind);
                        matches!(kinds.rev().find(|kind| *kind != Blank), Some(Key | Deeper))
                    };
                    let is_bad = |at: &usize| match file[*at].1 {
                        NoDelimiter => true,
                        Deeper => !below_a_key(*at),
                        Key | Header | Blank => false,
                    };
                    let bad = (0..file.len()).find(is_bad).map(|at| {
                        let above = file[..at].iter().map(|(line, _)| line);
                        1 + above.map(|line| line.split('\n').count()).sum::<usize>()
                    });
                    let got = match format.parse(text.as_bytes()) {
                        Ok(doc) => {
                            let Value::Map(sections) = doc.value() else {
                                panic!("{text:?}: {:?}", doc.value());
                            };
                            for section in sections.values() {
                                let Value::Map(keys) = section else {
                                    panic!("{text:?}: {section:?}");
                                };
                                if let Some(key) = keys.keys().find(|key| key.contains('\n')) {
                                    wrong.push(format!("{text:?} has the key {key:?}"));
                                }
                            }
                            None
                        }
                        Err(dq_core::Error::Parse { line, .. }) => Some(line as usize),
                        Err(other) => panic!("{text:?}: {other:?}"),
                    };
                    if got != bad {
                        wrong.push(format!("{text:?} fails at line {got:?}, not {bad:?}"));
                    }
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong, the first:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(5)].join("\n")
    );
}

fn format_of(file: &str) -> &'static dyn Format {
    dq_core::detect(Utf8Path::new(file)).unwrap_or_else(|| panic!("{file} has a format"))
}

fn read_as(file: &str, text: &str) -> serde_json::Value {
    match format_of(file).parse(text.as_bytes()) {
        Ok(doc) => doc.value().to_serde_json(),
        Err(err) => panic!("{file} {text:?}: {err:?}"),
    }
}

/// `text` reads as `want` under the names of an INI file, with every kind of
/// line break, behind a byte order mark, and without its last line break.
fn reads_in_every_file_as(text: &str, want: &serde_json::Value) {
    let mut wrong = Vec::new();
    for text in [text, text.strip_suffix('\n').unwrap_or(text)] {
        for line_break in ["\n", "\r\n", "\r"] {
            for mark in ["", "\u{feff}"] {
                let text = format!("{mark}{}", text.replace('\n', line_break));
                for format in [ini(), format_of("tox.ini"), format_of("setup.cfg")] {
                    match format.parse(text.as_bytes()) {
                        Ok(doc) if doc.value().to_serde_json() == *want => {}
                        Ok(doc) => {
                            wrong.push(format!("{text:?}: {}", doc.value().to_serde_json()));
                        }
                        Err(err) => wrong.push(format!("{text:?}: {err}")),
                    }
                }
            }
        }
    }
    wrong.dedup();
    assert!(wrong.is_empty(), "want {want}, got\n{}", wrong.join("\n"));
}

/// A line deeper than that of its key continues the value, whatever is in it:
/// the lines are joined with a line break, each without its outer blanks.
#[test]
fn a_deeper_ini_line_continues_the_value() {
    use serde_json::json;
    for (text, want) in [
        // Nothing on the key's line.
        (
            "[t]\ndeps =\n    pytest\n    coverage>=7\n",
            json!({"t": {"deps": "\npytest\ncoverage>=7"}}),
        ),
        ("k=\n  a=b\n", json!({"": {"k": "\na=b"}})),
        ("k=\n  a: b\n", json!({"": {"k": "\na: b"}})),
        ("k=\n  [x]\n", json!({"": {"k": "\n[x]"}})),
        ("k=\n  [x\n", json!({"": {"k": "\n[x"}})),
        ("k=\n  --a=b\n", json!({"": {"k": "\n--a=b"}})),
        ("k=\n  = 2\n", json!({"": {"k": "\n= 2"}})),
        // Something on it.
        ("k=a\n  b\n", json!({"": {"k": "a\nb"}})),
        ("k: a\n  b\n  c\n", json!({"": {"k": "a\nb\nc"}})),
        ("k=a\n  b=c\n", json!({"": {"k": "a\nb=c"}})),
        ("k=a\n  [b]\n  c: d\n", json!({"": {"k": "a\n[b]\nc: d"}})),
        // One blank is enough, and the outer ones are no part of the value.
        ("k=a\n b\n", json!({"": {"k": "a\nb"}})),
        ("k=a \n\t b c \t\n", json!({"": {"k": "a\nb c"}})),
        // Every one of them is deeper than the key.
        ("k=\n      a\n  b\n    c\n", json!({"": {"k": "\na\nb\nc"}})),
        // A `;` or `#` behind text begins no comment.
        (
            "k=\n  a # b\n  c ; d\n",
            json!({"": {"k": "\na # b\nc ; d"}}),
        ),
    ] {
        reads_in_every_file_as(text, &want);
    }
}

#[test]
fn comments_in_an_ini_value_are_skipped_and_blank_lines_inside_it_kept() {
    use serde_json::json;
    for (text, want) in [
        // Comments, as deep as the value or not.
        ("k=\n  a\n  # x\n  b\n", json!({"": {"k": "\na\nb"}})),
        ("k=\n  a\n; x=y\n  b\n", json!({"": {"k": "\na\nb"}})),
        ("k=a\n# x\n  b\n", json!({"": {"k": "a\nb"}})),
        ("k=\n  # x\n  a\n  ; y\n", json!({"": {"k": "\na"}})),
        // Blank lines inside.
        ("k=\n  a\n\n  b\n", json!({"": {"k": "\na\n\nb"}})),
        ("k=\n  a\n \t\n\n  b\n", json!({"": {"k": "\na\n\n\nb"}})),
        ("k=a\n\n  b\n", json!({"": {"k": "a\n\nb"}})),
        ("k=\n\n  a\n", json!({"": {"k": "\n\na"}})),
        (
            "k=\n  a\n\n  # x\n\n  b\n",
            json!({"": {"k": "\na\n\n\nb"}}),
        ),
        // Those at the end.
        ("k=\n  a\n\n  \n\n", json!({"": {"k": "\na"}})),
        ("k=\n  a\n\n# x\n\n", json!({"": {"k": "\na"}})),
        ("k=\n\n\n", json!({"": {"k": ""}})),
        ("k=\n\n\nj=1\n", json!({"": {"k": "", "j": "1"}})),
        // What is as deep as the key ends the value.
        (
            "[s]\nk=\n  a\n\nj=1\n  b\n\n[t]\nk=2\n",
            json!({"s": {"k": "\na", "j": "1\nb"}, "t": {"k": "2"}}),
        ),
    ] {
        reads_in_every_file_as(text, &want);
    }
}

/// The depth that counts is that of the key's line; a header has no value to
/// continue.
#[test]
fn an_ini_line_no_deeper_than_its_key_is_read_as_a_line_of_its_own() {
    use serde_json::json;
    for (text, want) in [
        // An indented key.
        (
            "  k=\n    a=b\n  j=1\n",
            json!({"": {"k": "\na=b", "j": "1"}}),
        ),
        ("  k=1\n   j=2\n", json!({"": {"k": "1\nj=2"}})),
        ("  k=1\n j=2\n", json!({"": {"k": "1", "j": "2"}})),
        (
            "  k=1\n[s]\nj=2\n",
            json!({"": {"k": "1"}, "s": {"j": "2"}}),
        ),
        (
            "  k=1\n  [s]\n  j=2\n",
            json!({"": {"k": "1"}, "s": {"j": "2"}}),
        ),
        (
            "    k=1\n  j=2\n    l=3\n",
            json!({"": {"k": "1", "j": "2\nl=3"}}),
        ),
        ("\tk=1\n\t  j=2\n", json!({"": {"k": "1\nj=2"}})),
        // Keys of one depth, as in a git config.
        (
            "[core]\n\teditor = vim\n\tbare = false\n[alias]\n\tst = status\n",
            json!({"core": {"editor": "vim", "bare": "false"}, "alias": {"st": "status"}}),
        ),
        // A header between the key and the deeper line.
        (
            "k=1\n[s]\n  j=2\n    a\n",
            json!({"": {"k": "1"}, "s": {"j": "2\na"}}),
        ),
        (
            "k=1\n[s]\n  [t]\n  j=2\n",
            json!({"": {"k": "1"}, "s": {}, "t": {"j": "2"}}),
        ),
    ] {
        reads_in_every_file_as(text, &want);
    }
}

/// Of two indentations neither of which begins with the other, neither is the
/// deeper one, however many characters it has.
#[test]
fn an_ini_line_indented_with_other_blanks_than_its_key_is_not_deeper() {
    use serde_json::json;
    for (text, want) in [
        ("\tk=1\n        j=2\n", json!({"": {"k": "1", "j": "2"}})),
        ("  k=1\n\t\t\tj=2\n", json!({"": {"k": "1", "j": "2"}})),
        ("  k=1\n \t  j=2\n", json!({"": {"k": "1", "j": "2"}})),
        (
            "\tk=1\n    [s]\nj=2\n",
            json!({"": {"k": "1"}, "s": {"j": "2"}}),
        ),
    ] {
        reads_in_every_file_as(text, &want);
    }
}

/// A quote is a plain character in a deeper line, as it opens nothing inside a
/// value.
#[test]
fn quotes_in_and_above_a_deeper_ini_line() {
    use serde_json::json;
    for (text, want) in [
        (
            "k=\n  \"a\"\n  'b\nj=1\n",
            json!({"": {"k": "\n\"a\"\n'b", "j": "1"}}),
        ),
        ("k=\n  \"a\n  b\"\n", json!({"": {"k": "\n\"a\nb\""}})),
        // A deeper line below makes the quotes a part of the value.
        ("k=\"a\"\n  b\n", json!({"": {"k": "\"a\"\nb"}})),
        ("k=\"a\n  b\"\n  c\n", json!({"": {"k": "\"a\nb\"\nc"}})),
        // A comment or a blank line below does not.
        ("k=\"a\"\n  # b\n\nj=1\n", json!({"": {"k": "a", "j": "1"}})),
        // Quotes around several lines are characters too.
        (
            "k=\"a\n  b\"\nj=1\n",
            json!({"": {"k": "\"a\nb\"", "j": "1"}}),
        ),
        (
            "k=\"a\n  b\n\n  # c\"\nj=1\n",
            json!({"": {"k": "\"a\nb", "j": "1"}}),
        ),
        // A `\` escapes no quote.
        (
            "k=\"C:\\new\\\"\nj=1\n",
            json!({"": {"k": "C:\\new\\", "j": "1"}}),
        ),
    ] {
        assert_eq!(read_as("tox.ini", text), want, "{text:?}");
    }
}

/// Quotes are taken off an INI value where they are around the whole of it, a
/// line, and none of the kind is between.
/// Was: `"C:\Program Files\x.exe" --flag` lost them.
#[test]
fn quotes_around_a_part_of_an_ini_value_stay() {
    use serde_json::json;
    for value in [
        "\"a\" b",
        "\"a\" \"b\"",
        "\"a\"b\"",
        "\"a\"\"b\"",
        "'a' b",
        "'a' 'b'",
        "\"a\" 'b'",
        "\"\" b",
        "\"C:\\Program Files\\x.exe\" --flag",
        "a \"b\"",
        "'tis",
        "\"a' b",
        "'",
        "\"",
        "\"\"\"",
        "\"a'",
    ] {
        reads_in_every_file_as(
            &format!("[s]\nk = {value} \nj=1\n"),
            &json!({"s": {"k": value, "j": "1"}}),
        );
    }
    for (text, want) in [
        ("k=\"a\"\n", "a"),
        ("k = \"a\" \t\n", "a"),
        ("k=\" a \"\n", " a "),
        ("k='a \"b\"'\n", "a \"b\""),
        ("k=\"\"\n", ""),
    ] {
        reads_in_every_file_as(text, &json!({"": {"k": want}}));
    }
}

/// A quote does not go on to the next one on a later line. Was: it did, and
/// the keys and sections between the two were a part of the value.
#[test]
fn an_ini_quote_takes_in_no_key_and_no_section_below() {
    use serde_json::json;
    for (text, want) in [
        (
            "[t]\nk0 = '\nk1 = ;d'\nk2 = x\n",
            json!({"t": {"k0": "'", "k1": ";d'", "k2": "x"}}),
        ),
        (
            "[a]\nk = 'tis\n[b]\nj = 1'\n[c]\ni = \"x\n; \"\nh = 2\n",
            json!({"a": {"k": "'tis"}, "b": {"j": "1'"}, "c": {"i": "\"x", "h": "2"}}),
        ),
        ("k='tis\nj=1'\n", json!({"": {"k": "'tis", "j": "1'"}})),
        ("k='tis\nj=it's\n", json!({"": {"k": "'tis", "j": "it's"}})),
        ("k=\"a\n\"=1\n", json!({"": {"k": "\"a", "\"": "1"}})),
    ] {
        reads_in_every_file_as(text, &want);
    }
}

/// In `.properties` quotes at the start are taken off, whatever follows.
#[test]
fn quotes_at_the_start_of_a_properties_value_are_taken_off() {
    use serde_json::json;
    for (text, want) in [
        ("k=\"a\" b\n", json!({"": {"k": "a b"}})),
        ("k=\"a\" \"b\"\n", json!({"": {"k": "a \"b\""}})),
        ("k=\"a\"b\"\n", json!({"": {"k": "ab\""}})),
        ("k=\"a\"\"b\"\n", json!({"": {"k": "ab"}})),
        ("k=\"a\"\n  b=1\n", json!({"": {"k": "a", "b": "1"}})),
        ("k=\"a\nb\" c\n", json!({"": {"k": "a\nb c"}})),
        // Over any number of lines.
        (
            "k=\"a\nflag\n[z]\"\nx=1\n",
            json!({"": {"k": "a\nflag\n[z]", "x": "1"}}),
        ),
        ("k='a\n; b'\nx=1\n", json!({"": {"k": "a\n; b", "x": "1"}})),
        (
            "k=\"a\n  b\n\n  # c\"\nj=1\n",
            json!({"": {"k": "a\n  b\n\n  # c", "j": "1"}}),
        ),
    ] {
        assert_eq!(read_as("app.properties", text), want, "{text:?}");
    }
}

/// INI has no escapes: a `\` is a character wherever it stands, and continues
/// no line. Was: `\(` was read as `(`.
#[test]
fn a_backslash_is_a_plain_character_in_ini() {
    use serde_json::json;
    for (text, want) in [
        // In a value.
        ("k=__repr__\\(\n", json!({"": {"k": "__repr__\\("}})),
        ("k=\\bfoo\\b\n", json!({"": {"k": "\\bfoo\\b"}})),
        ("k=C:\\new\\table\n", json!({"": {"k": "C:\\new\\table"}})),
        ("k=\\x\n", json!({"": {"k": "\\x"}})),
        ("k=\\x0041\n", json!({"": {"k": "\\x0041"}})),
        ("k=\\\\\n", json!({"": {"k": "\\\\"}})),
        ("k=a\\nb\n", json!({"": {"k": "a\\nb"}})),
        ("k=\\\"a\\\"\n", json!({"": {"k": "\\\"a\\\""}})),
        // In a deeper line, where an escaped comment sign is no comment.
        (
            "k=\n  \\(\\n\n  a\\tb\n  \\\\\n  \\#c\n",
            json!({"": {"k": "\n\\(\\n\na\\tb\n\\\\\n\\#c"}}),
        ),
        // At the end of a line: before a deeper one, one that is not, a
        // header, and the end of the file.
        ("k=a\\\n  b\\\n  c\n", json!({"": {"k": "a\\\nb\\\nc"}})),
        ("k=\\\n  b\n", json!({"": {"k": "\\\nb"}})),
        ("k=a\\\nj=1\n", json!({"": {"k": "a\\", "j": "1"}})),
        ("k=\n  a\\\nj=1\n", json!({"": {"k": "\na\\", "j": "1"}})),
        ("k=a\\\\\nj=1\n", json!({"": {"k": "a\\\\", "j": "1"}})),
        ("k=a\\\n[s]\n", json!({"": {"k": "a\\"}, "s": {}})),
        ("k=a\\\n", json!({"": {"k": "a\\"}})),
        // In a key and a section name.
        (
            "\\(=1\n\\bfoo\\b=2\na\\nb=3\n\\x=4\n\\\\=5\n\\#a=6\n",
            json!({"": {"\\(": "1", "\\bfoo\\b": "2", "a\\nb": "3", "\\x": "4", "\\\\": "5",
                "\\#a": "6"}}),
        ),
        ("a\\=b=1\n", json!({"": {"a\\": "b=1"}})),
        ("a\\ =1\n", json!({"": {"a\\": "1"}})),
        (
            "[\\(]\n[C:\\new\\x]\n[a\\nb]\n[\\\\]\nk=1\n[c\\]\n",
            json!({"\\(": {}, "C:\\new\\x": {}, "a\\nb": {}, "\\\\": {"k": "1"}, "c\\": {}}),
        ),
    ] {
        reads_in_every_file_as(text, &want);
    }
}

/// Behind a header a `;` or `#` begins a comment, whatever is in it.
#[test]
fn a_comment_behind_an_ini_header_is_skipped() {
    use serde_json::json;
    for (text, want) in [
        ("[s] ; c\nk=1\n", json!({"s": {"k": "1"}})),
        ("[s] # c\nk=1\n", json!({"s": {"k": "1"}})),
        ("[s] ; k=1\nj=2\n", json!({"s": {"j": "2"}})),
        (
            "a=1\n[s]\t# c\n  j=2\n",
            json!({"": {"a": "1"}, "s": {"j": "2"}}),
        ),
        ("[s] ; c\n", json!({"s": {}})),
    ] {
        reads_in_every_file_as(text, &want);
    }
}

/// `.properties` has escapes, in a value, a key and a section name.
#[test]
fn escapes_are_read_in_a_properties_file() {
    use serde_json::json;
    for (text, want) in [
        // A `\` at the end of a line continues the value.
        ("k=a\\\nb\nx=1\n", json!({"": {"k": "ab", "x": "1"}})),
        ("k=a\\\nb\\\nc", json!({"": {"k": "abc"}})),
        // And the key.
        ("fl\\\nag=1\nx=1\n", json!({"": {"flag": "1", "x": "1"}})),
        // The key holds a line break by its escape.
        ("a\\nb=1\n", json!({"": {"a\nb": "1"}})),
        ("a\\=b=1\n", json!({"": {"a=b": "1"}})),
        ("\\#a=1\n", json!({"": {"#a": "1"}})),
        ("k=\\(\\bfoo\n", json!({"": {"k": "(\u{8}foo"}})),
        ("k=C:\\\\new\\table\n", json!({"": {"k": "C:\\new\table"}})),
        ("k=\\x0041\n", json!({"": {"k": "A"}})),
        ("k=\\'a\\'\n", json!({"": {"k": "'a'"}})),
        ("k=\"a\\\"b\\n\"\n", json!({"": {"k": "a\"b\n"}})),
        ("[a\\]b]\nk=1\n", json!({"a]b": {"k": "1"}})),
    ] {
        assert_eq!(read_as("app.properties", text), want, "{text:?}");
    }
    for (text, message) in [
        ("a\\=b\nk=1\n", "the line has neither `=` nor `:`"),
        ("\\ =1\n", "missing key"),
        ("k=\\xzzzz\n", "unknown character in \\xHH form"),
        // Nor has it a comment behind a header.
        ("[s] ; c\nk=1\n", "doesn't support inline comment"),
        ("[s] # c\nk=1\n", "doesn't support inline comment"),
    ] {
        match format_of("app.properties").parse(text.as_bytes()) {
            Err(dq_core::Error::Parse {
                line: 1,
                message: got,
                ..
            }) => assert_eq!(got, message, "{text:?}"),
            other => panic!("{text:?}: {other:?}"),
        }
    }
}

/// Blanks in front of a `.properties` line mean nothing: only a `\` continues
/// a value.
#[test]
fn a_deeper_properties_line_is_a_line_of_its_own() {
    use serde_json::json;
    for (text, want) in [
        ("a=1\n  b=2\n", json!({"": {"a": "1", "b": "2"}})),
        (
            "a=\n    b=2\n\tc: 3\n",
            json!({"": {"a": "", "b": "2", "c": "3"}}),
        ),
        (
            "a=1\n  [s]\n  b=2\n",
            json!({"": {"a": "1"}, "s": {"b": "2"}}),
        ),
        ("a=1\n  # b\n  c=3\n", json!({"": {"a": "1", "c": "3"}})),
        (
            "a=1\\\n  b=2\nc=3\n",
            json!({"": {"a": "1  b=2", "c": "3"}}),
        ),
    ] {
        assert_eq!(read_as("app.properties", text), want, "{text:?}");
    }
    for (text, line) in [("a=1\n  flag\n", 2), ("a=\n\n  b\n", 3)] {
        match format_of("app.properties").parse(text.as_bytes()) {
            Err(dq_core::Error::Parse { line: at, .. }) => assert_eq!(at, line, "{text:?}"),
            other => panic!("{text:?}: {other:?}"),
        }
    }
}
