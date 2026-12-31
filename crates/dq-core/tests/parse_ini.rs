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
        // An escaped delimiter is part of the key.
        ("a\\=b\nk=1\n", 1, "a\\=b"),
        // Line breaks of the other kinds.
        ("flag\r\nk=1\r\n", 1, "flag"),
        ("flag\rk=1\r", 1, "flag"),
        // The last line.
        ("x=1\nflag", 2, "flag"),
        ("x=1\nflag\n", 2, "flag"),
        ("x=1\n  flag", 2, "  flag"),
        ("  flag\n", 1, "  flag"),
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
        // A `\` at the end of a line continues the value.
        ("k=a\\\nb\nx=1\n", json!({"": {"k": "ab", "x": "1"}})),
        ("k=a\\\nb\\\nc", json!({"": {"k": "abc"}})),
        // And the key.
        ("fl\\\nag=1\nx=1\n", json!({"": {"flag": "1", "x": "1"}})),
        // A quoted value goes on to its closing quote.
        (
            "k=\"a\nflag\n[z]\"\nx=1\n",
            json!({"": {"k": "a\nflag\n[z]", "x": "1"}}),
        ),
        ("k='a\n; b'\nx=1\n", json!({"": {"k": "a\n; b", "x": "1"}})),
        // A quote inside a value opens nothing.
        ("k=it's\nx=1\n", json!({"": {"k": "it's", "x": "1"}})),
        // Comments and blank lines, with a delimiter in them or not.
        (
            "; note\n# a=b\n\n  \n\t\nk=1\n; end",
            json!({"": {"k": "1"}}),
        ),
        // The key holds a line break by its escape.
        ("a\\nb=1\n", json!({"": {"a\nb": "1"}})),
        ("a\\=b=1\n", json!({"": {"a=b": "1"}})),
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

/// A `\` at the end of a line continues it, whether the line ends in LF or in
/// CRLF. Was: before CRLF the line ended, and what continued it was read as a
/// key of its own.
#[test]
fn a_backslash_continues_an_ini_line_before_crlf_as_before_lf() {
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
            match ini().parse(text.as_bytes()) {
                Ok(doc) => assert_eq!(doc.value().to_serde_json(), want, "{text:?}"),
                Err(err) => panic!("{text:?}: {err:?}"),
            }
        }
    }
    // The lines are counted as they stand in the file.
    for text in ["k=a\\\nb\nflag\n", "k=a\\\r\nb\r\nflag\r\n"] {
        match ini().parse(text.as_bytes()) {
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
    for text in ["=1\n", "[s]\n = 1\n", "\\ =1\n"] {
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
/// delimiter fails at the first of them, any other is read, and no key holds
/// a line break.
#[test]
fn no_ini_key_is_read_across_a_line_break() {
    // The text, and whether it is a line of no delimiter.
    let lines = [
        ("k=1", false),
        ("j: 2", false),
        ("e=", false),
        ("[s]", false),
        ("; c", false),
        ("", false),
        (" \t", false),
        ("q=\"a\nflag\"", false),
        ("v=a\\\nflag", false),
        ("fl\\\nag=1", false),
        ("  # note", false),
        ("flag", true),
        ("  two words", true),
    ];
    let mut wrong = Vec::new();
    for first in lines {
        for second in lines {
            for third in lines {
                let file = [first, second, third];
                let text = file.map(|(line, _)| line).join("\n") + "\n";
                let bad = file.iter().position(|(_, bad)| *bad).map(|at| {
                    let above = file[..at].iter().map(|(line, _)| line);
                    1 + above.map(|line| line.split('\n').count()).sum::<usize>()
                });
                let got = match ini().parse(text.as_bytes()) {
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
    assert!(
        wrong.is_empty(),
        "{} wrong, the first:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(5)].join("\n")
    );
}
