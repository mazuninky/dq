//! JSON (RFC 8259): the format, its writer, and how values are written into
//! a text that stays. The reader is [`super::json_read`].
//!
//! Numbers keep the text they are written with when they overflow `i64` or
//! a round trip through `f64` would lose digits. Object key order is kept;
//! of a key given twice the last value counts, at the place of the first.
//! Comments (JSONC) are an [`Error::Parse`].
//!
//! ## Insertion-renderer indent
//!
//! [`JsonInsertionRenderer`] hard-codes a 2-space indent step. The parser
//! detects the source's indent style (2-space, 4-space, tab) for diagnostic
//! purposes but the renderer has no access to the parsed document — passing
//! it through the trait would require a wider API change. M3 will revisit;
//! the M2 baseline accepts that newly inserted keys may use a different
//! indent step than the surrounding source. Existing keys are byte-spliced
//! so their indent is byte-preserved.

use std::io::Write;
use std::str::FromStr;

use crate::Map;
use crate::Result;
use crate::WriteOptions;
use crate::document::spans::SpanContext;
use crate::document::{Document, FormatTag, Value};
use crate::error::Error;
use crate::format::Format;
use crate::parsers::json_read::read;
use crate::textual_edit::{InsertionRenderer, ScalarRenderer};
use crate::write_options::canonicalize_keys;

/// JSON format implementation.
#[derive(Debug, Clone, Copy)]
pub struct Json;

impl Format for Json {
    fn name(&self) -> &'static str {
        "json"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["json"]
    }

    fn parse(&self, bytes: &[u8]) -> Result<Document> {
        let nodes = read(bytes)?;
        Ok(Document::lazy(bytes.to_vec(), nodes, FormatTag::Json))
    }

    fn parse_owned(&self, bytes: Vec<u8>) -> Result<Document> {
        let nodes = read(&bytes)?;
        Ok(Document::lazy(bytes, nodes, FormatTag::Json))
    }

    fn write(&self, doc: &Document, w: &mut dyn Write) -> Result<()> {
        // Write-aware path: `original_bytes` already reflects every prior
        // splice, so a verbatim copy is the round-trip contract. This is the
        // §3 / §4 baseline — every other byte (whitespace, key order,
        // number literals, indent style) is preserved.
        if !doc.original_bytes().is_empty() {
            return w
                .write_all(doc.original_bytes())
                .map_err(|source| Error::Io {
                    path: camino::Utf8PathBuf::from("<json-writer>"),
                    source,
                });
        }
        // JSON has no stream of documents: one of YAML is written as the
        // array of them, which its value is.
        write_value_pretty(doc.value(), w, 0)?;
        end_line(w)
    }

    fn write_with_options(
        &self,
        doc: &Document,
        w: &mut dyn Write,
        opts: &WriteOptions,
    ) -> Result<()> {
        // M4 §2 default-equivalence contract: when no options are set we
        // delegate to `write` so the byte-output is identical to the M2
        // baseline (including the `original_bytes` verbatim copy for write-
        // aware documents). Any opted-in change forces a re-emit through the
        // value tree — `original_bytes` is bypassed because options like
        // `--sort-keys` and `--indent` are inherently re-emit knobs.
        if !opts.sort_keys && opts.indent.is_none() {
            return self.write(doc, w);
        }

        let sorted;
        let value = if opts.sort_keys {
            sorted = canonicalize_keys(doc.value());
            &sorted
        } else {
            doc.value()
        };

        match opts.indent {
            // `Some(0)` → compact: no newlines, no indent. Matches the
            // shape `serde_json::to_writer` would emit with the default
            // `CompactFormatter`. We use the local helper so big-numeric
            // literals stay byte-perfect.
            Some(0) => write_value_compact(value, w)?,
            // `Some(n)` (n >= 1) → pretty-print with `n` spaces per level.
            Some(n) => write_value_pretty_with_step(value, w, 0, n as usize)?,
            // `None` → preserve the M2 default whitespace shape (2-space
            // indent, surrounding newlines). This is the shape `dq fmt`
            // produces when only `--sort-keys` was passed.
            None => write_value_pretty(value, w, 0)?,
        }
        end_line(w)
    }
}

/// The line break a re-emitted JSON file ends with, as the YAML and TOML
/// writers end theirs.
fn end_line(w: &mut dyn Write) -> Result<()> {
    w.write_all(b"\n").map_err(|source| Error::Io {
        path: camino::Utf8PathBuf::from("<json-writer>"),
        source,
    })
}

/// Parse `bytes` as JSON into a [`Document`] that can be edited.
///
/// # Errors
///
/// - [`Error::Parse`] when the input is not valid UTF-8, contains JSONC
///   comments, or fails strict JSON parsing.
pub fn parse_json_with_spans(bytes: &[u8]) -> Result<Document> {
    Json.parse(bytes)
}

/// Write a `Value` as pretty-printed JSON with the M2 default 2-space indent
/// step, preserving big-numeric literals byte-for-byte.
pub(crate) fn write_value_pretty(v: &Value, w: &mut dyn Write, indent: usize) -> Result<()> {
    write_value_with(v, w, indent, true, 2)
}

/// Write a `Value` as compact JSON (no extra whitespace, no trailing newline).
pub(crate) fn write_value_compact(v: &Value, w: &mut dyn Write) -> Result<()> {
    write_value_with(v, w, 0, false, 2)
}

/// Fail the way the JSON writer does when `value` is or holds a NaN or
/// infinite float — for an output path that renders JSON without going
/// through this writer.
///
/// # Errors
///
/// [`Error::Format`] naming the non-finite float when `value` holds one.
pub fn ensure_finite(value: &Value) -> Result<()> {
    if value.holds_non_finite() {
        return Err(non_finite_error());
    }
    Ok(())
}

/// JSON has no token for NaN or ±Infinity.
fn non_finite_error() -> Error {
    Error::Format {
        format: "json",
        message: "non-finite float (NaN or Infinity) cannot be serialized as JSON".to_owned(),
    }
}

/// Write a `Value` as pretty-printed JSON with an explicit indent step.
///
/// `indent_step` is the number of spaces per indent level — the M4
/// `--indent N` flag drives this. The `indent` argument is the *starting*
/// nesting level (always `0` for top-level callers); the M2 callers pass
/// `0` and use `indent_step = 2` via [`write_value_pretty`]. Used by the
/// `Format::write_with_options` override on `Json` to honour `opts.indent`.
pub(crate) fn write_value_pretty_with_step(
    v: &Value,
    w: &mut dyn Write,
    indent: usize,
    indent_step: usize,
) -> Result<()> {
    write_value_with(v, w, indent, true, indent_step)
}

fn write_value_with(
    v: &Value,
    w: &mut dyn Write,
    indent: usize,
    pretty: bool,
    indent_step: usize,
) -> Result<()> {
    match v {
        Value::Null => write_io(w, b"null")?,
        Value::Bool(b) => write_io(w, if *b { b"true" } else { b"false" })?,
        Value::Int(n) => {
            let s = n.to_string();
            write_io(w, s.as_bytes())?;
        }
        // A YAML `.nan` / `.inf` arrives as a literal no JSON number spells.
        Value::BigInt(s) | Value::BigFloat(s) => {
            if serde_json::Number::from_str(s).is_err() {
                return Err(non_finite_error());
            }
            write_io(w, s.as_bytes())?;
            // A float spelled as an integer (`!!float 18446744073709551617`)
            // stays a float to a JSON reader.
            if matches!(v, Value::BigFloat(_)) && s.bytes().all(|b| b.is_ascii_digit() || b == b'-')
            {
                write_io(w, b".0")?;
            }
        }
        Value::Float(n) => {
            // NaN and ±Infinity are not valid JSON (RFC 8259 § 6) — fail
            // loudly instead of emitting `NaN`/`inf` literals that downstream
            // consumers would reject.
            if !n.is_finite() {
                return Err(non_finite_error());
            }
            // The shortest round-trip spelling, an exponent past the
            // plain-decimal range (`1e300`, not 301 digits); a whole float
            // keeps its `.0`.
            write_io(w, crate::document::shortest_float(*n).as_bytes())?;
        }
        Value::String(s) => {
            write_io(w, b"\"")?;
            write_escaped_string(w, s)?;
            write_io(w, b"\"")?;
        }
        Value::Array(items) => write_array(items, w, indent, pretty, indent_step)?,
        Value::Map(map) => write_object(map, w, indent, pretty, indent_step)?,
    }
    Ok(())
}

fn write_array(
    items: &[Value],
    w: &mut dyn Write,
    indent: usize,
    pretty: bool,
    indent_step: usize,
) -> Result<()> {
    if items.is_empty() {
        return write_io(w, b"[]");
    }
    write_io(w, b"[")?;
    let next_indent = indent + 1;
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            write_io(w, b",")?;
        }
        if pretty {
            write_io(w, b"\n")?;
            write_indent(w, next_indent, indent_step)?;
        }
        write_value_with(item, w, next_indent, pretty, indent_step)?;
    }
    if pretty {
        write_io(w, b"\n")?;
        write_indent(w, indent, indent_step)?;
    }
    write_io(w, b"]")
}

fn write_object(
    map: &Map,
    w: &mut dyn Write,
    indent: usize,
    pretty: bool,
    indent_step: usize,
) -> Result<()> {
    if map.is_empty() {
        return write_io(w, b"{}");
    }
    write_io(w, b"{")?;
    let next_indent = indent + 1;
    for (i, (k, v)) in map.iter().enumerate() {
        if i > 0 {
            write_io(w, b",")?;
        }
        if pretty {
            write_io(w, b"\n")?;
            write_indent(w, next_indent, indent_step)?;
        }
        write_io(w, b"\"")?;
        write_escaped_string(w, k)?;
        write_io(w, if pretty { b"\": " } else { b"\":" })?;
        write_value_with(v, w, next_indent, pretty, indent_step)?;
    }
    if pretty {
        write_io(w, b"\n")?;
        write_indent(w, indent, indent_step)?;
    }
    write_io(w, b"}")
}

fn write_indent(w: &mut dyn Write, level: usize, step: usize) -> Result<()> {
    let total = level.saturating_mul(step);
    // Reuse a stack-allocated chunk of spaces to avoid an allocation for the
    // common indent widths. Up to 64 spaces per `write_io` call covers every
    // realistic depth/step combination dq targets.
    const SPACES: &[u8; 64] = &[b' '; 64];
    let mut remaining = total;
    while remaining > 0 {
        let chunk = remaining.min(SPACES.len());
        write_io(w, &SPACES[..chunk])?;
        remaining -= chunk;
    }
    Ok(())
}

fn write_escaped_string(w: &mut dyn Write, s: &str) -> Result<()> {
    for c in s.chars() {
        match c {
            '"' => write_io(w, br#"\""#)?,
            '\\' => write_io(w, br"\\")?,
            '\n' => write_io(w, br"\n")?,
            '\r' => write_io(w, br"\r")?,
            '\t' => write_io(w, br"\t")?,
            '\u{08}' => write_io(w, br"\b")?,
            '\u{0c}' => write_io(w, br"\f")?,
            c if (c as u32) < 0x20 => {
                let s = format!("\\u{:04x}", c as u32);
                write_io(w, s.as_bytes())?;
            }
            c => {
                let mut buf = [0u8; 4];
                write_io(w, c.encode_utf8(&mut buf).as_bytes())?;
            }
        }
    }
    Ok(())
}

fn write_io(w: &mut dyn Write, bytes: &[u8]) -> Result<()> {
    w.write_all(bytes).map_err(|source| Error::Io {
        path: camino::Utf8PathBuf::from("<json-writer>"),
        source,
    })
}

// ---------------------------------------------------------------------------
// Renderers
// ---------------------------------------------------------------------------

/// Renderer for in-span scalar replacements in JSON documents.
///
/// JSON has only one string quote style (`"..."`) and no comment syntax, so
/// the renderer's job is simpler than YAML's or TOML's: emit a strict
/// RFC 8259-conformant literal for the new value. Big-numeric values
/// (`BigInt` / `BigFloat`) are emitted as their literal text — `dq` users
/// preserve precision by passing the literal through `Value::BigInt(s)`.
#[derive(Debug, Default, Clone, Copy)]
pub struct JsonScalarRenderer;

impl ScalarRenderer for JsonScalarRenderer {
    fn render_replacement(
        &self,
        value: &Value,
        _context: SpanContext,
        _original: &[u8],
    ) -> Vec<u8> {
        let mut buf: Vec<u8> = Vec::new();
        // The inner write helpers fail on I/O, infallible into a `Vec<u8>`,
        // and on NaN / Infinity, which `Document::set_at` refuses before
        // rendering. `expect` keeps the trait signature simple (no
        // `Result` propagation) without hiding a real bug.
        write_value_compact(value, &mut buf)
            .expect("writing to Vec<u8> is infallible; `set_at` refuses NaN and Infinity");
        buf
    }
}

/// Renderer for brand-new key/value pairs inserted into a parent JSON
/// container.
///
/// The §5 baseline emits a leading newline + 2-space indent + `"key": value`
/// fragment with no trailing comma — the splice caller is responsible for
/// fixing up commas (per design D14 the caller already inserts a `,` after
/// the previous sibling when the parent had one). The 2-space indent is
/// hardcoded; see the module docs for the rationale.
#[derive(Debug, Default, Clone, Copy)]
pub struct JsonInsertionRenderer;

impl InsertionRenderer for JsonInsertionRenderer {
    fn render_insertion(
        &self,
        key: &str,
        value: &Value,
        parent_indent: u32,
        _parent_context: SpanContext,
    ) -> Vec<u8> {
        // Hardcoded 2-space indent step. See module docs.
        let outer_spaces = parent_indent.saturating_add(2) as usize;
        let mut out = Vec::new();
        out.push(b'\n');
        out.extend(std::iter::repeat_n(b' ', outer_spaces));
        // Emit the key as a JSON string.
        let mut key_buf: Vec<u8> = Vec::with_capacity(key.len() + 2);
        key_buf.push(b'"');
        // Escape into a temporary writer.
        write_escaped_string(&mut key_buf, key).expect("writing to Vec<u8> is infallible");
        key_buf.push(b'"');
        out.extend_from_slice(&key_buf);
        out.extend_from_slice(b": ");
        let mut val_buf: Vec<u8> = Vec::new();
        write_value_compact(value, &mut val_buf)
            .expect("writing to Vec<u8> is infallible; `set_at` refuses NaN and Infinity");
        out.extend_from_slice(&val_buf);
        out
    }
}

// ---------------------------------------------------------------------------
// Indent style detection (used by diagnostics; renderer hardcodes 2-space)
// ---------------------------------------------------------------------------

/// Indent style detected from a JSON source's first indented line.
///
/// Currently only used by tests / diagnostic surfaces — the
/// [`JsonInsertionRenderer`] hard-codes 2-space indent because the trait
/// has no access to per-document state. Exposed as `pub(crate)` so future
/// section that widens the trait can plumb this through without an API
/// shape change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndentStyle {
    /// Two-space indent (the default RFC 7159-era convention).
    TwoSpace,
    /// Four-space indent (PEP-8-style).
    FourSpace,
    /// Tab indent.
    Tab,
}

/// Detect the indent style from the first indented line of `bytes`.
///
/// Returns `IndentStyle::TwoSpace` as the fallback when no indentation is
/// observed (e.g. the source is single-line or empty). Walks every line
/// looking for the first one that starts with whitespace; classifies a
/// tab-indented line as [`IndentStyle::Tab`], a space-indented line of
/// four-or-more spaces (multiple of 4) as [`IndentStyle::FourSpace`], and
/// every other space-indented line as [`IndentStyle::TwoSpace`].
#[allow(dead_code)] // used only by tests; see module docs for the rationale.
pub(crate) fn detect_indent_style(bytes: &[u8]) -> IndentStyle {
    let mut i = 0_usize;
    while i < bytes.len() {
        // A "line start" is byte 0 or one immediately after a newline.
        if i == 0 || bytes[i - 1] == b'\n' {
            match bytes[i] {
                b'\t' => return IndentStyle::Tab,
                b' ' => {
                    let mut count: usize = 0;
                    while i + count < bytes.len() && bytes[i + count] == b' ' {
                        count += 1;
                    }
                    return if count >= 4 && count.is_multiple_of(4) {
                        IndentStyle::FourSpace
                    } else {
                        IndentStyle::TwoSpace
                    };
                }
                _ => {}
            }
        }
        i += 1;
    }
    IndentStyle::TwoSpace
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use super::*;
    use crate::Pointer;

    fn parse(s: &str) -> Document {
        Json.parse(s.as_bytes()).unwrap()
    }

    #[test]
    fn a_byte_order_mark_before_the_text_is_read_past() {
        let src = "\u{feff}{\"a\": [1]}\n";
        let doc = parse(src);
        assert_eq!(doc.value().to_serde_json(), serde_json::json!({"a": [1]}));
        let spanned = parse_json_with_spans(src.as_bytes()).unwrap();
        assert_eq!(spanned.value(), doc.value());
        assert_eq!(write(&doc), src, "the bytes are written as they came");
    }

    fn write(doc: &Document) -> String {
        let mut buf: Vec<u8> = Vec::new();
        Json.write(doc, &mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }

    // -- M1 read-pat (preserved) ---------------------------------------

    #[test]
    fn parse_basic_types() {
        let doc = parse(r#"{"a": 1, "b": "x", "c": true, "d": null}"#);
        let Value::Map(m) = doc.value() else {
            panic!("expected map");
        };
        assert_eq!(m.get("a"), Some(&Value::Int(1)));
        assert_eq!(m.get("b"), Some(&Value::String("x".into())));
        assert_eq!(m.get("c"), Some(&Value::Bool(true)));
        assert_eq!(m.get("d"), Some(&Value::Null));
    }

    #[test]
    fn parse_preserves_key_order() {
        let doc = parse(r#"{"z": 1, "a": 2, "m": 3}"#);
        let Value::Map(m) = doc.value() else { panic!() };
        let keys: Vec<&str> = m.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["z", "a", "m"]);
    }

    #[test]
    fn parse_preserves_big_int_literal() {
        let big = "4722366482869645213696";
        let s = format!(r#"{{"id": {big}}}"#);
        let doc = parse(&s);
        let Value::Map(m) = doc.value() else { panic!() };
        assert_eq!(m.get("id"), Some(&Value::BigInt(big.to_owned())));
    }

    #[test]
    fn parse_keeps_a_float_literal_longer_than_f64() {
        let doc = parse(r#"{"b": 0.1000000000000000000000000001, "c": 0.5, "d": 1e400}"#);
        let Value::Map(m) = doc.value() else { panic!() };
        assert_eq!(
            m.get("b"),
            Some(&Value::BigFloat("0.1000000000000000000000000001".into()))
        );
        assert_eq!(m.get("c"), Some(&Value::Float(0.5)));
        // serde_json's `arbitrary_precision` spells it `1e+400`.
        assert!(m["d"].same_data(&Value::BigFloat("1e400".into())));
    }

    #[test]
    fn write_pretty_is_two_space_indent() {
        // After §5 the writer is byte-preserving when `original_bytes` is
        // populated. Build a value-only doc to exercise the pretty path.
        let mut map = Map::new();
        let arr = Value::Array(vec![Value::Int(1), Value::Int(2)]);
        map.insert("a".into(), arr);
        let doc = Document::single(Value::Map(map));
        let out = write(&doc);
        assert_eq!(out, "{\n  \"a\": [\n    1,\n    2\n  ]\n}\n");
    }

    #[test]
    fn big_int_round_trip_byte_for_byte() {
        let big = "4722366482869645213696";
        let s = format!(r#"{{"id":{big}}}"#);
        let doc = parse(&s);
        let mut buf: Vec<u8> = Vec::new();
        // JSON parser never produces a multi-document; assert that
        // invariant explicitly so the test breaks loudly if the contract
        // changes.
        assert!(
            !doc.is_multi(),
            "JSON parser must never produce a multi-document"
        );
        write_value_compact(doc.value(), &mut buf).unwrap();
        let out = String::from_utf8(buf).unwrap();
        assert!(out.contains(big), "expected literal preserved: got {out}");
    }

    #[test]
    fn writer_rejects_non_finite_floats() {
        // NaN, +Inf, -Inf are all invalid in JSON. The writer must surface
        // them as `Error::Format` rather than emit a literal that downstream
        // parsers would reject.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut buf: Vec<u8> = Vec::new();
            let result = write_value_compact(&Value::Float(bad), &mut buf);
            let err = result.expect_err("non-finite float must error");
            match err {
                Error::Format { format, .. } => assert_eq!(format, "json"),
                other => panic!("expected Format error, got {other:?}"),
            }
        }
    }

    #[test]
    fn ensure_finite_fails_like_the_writer_on_a_nested_nan_or_infinity() {
        let nested = Value::Array(vec![Value::Int(1), Value::BigFloat("-.inf".into())]);
        for bad in [Value::Float(f64::NAN), nested] {
            let err = ensure_finite(&bad).expect_err("non-finite float must error");
            let mut buf: Vec<u8> = Vec::new();
            let written = write_value_compact(&bad, &mut buf).expect_err("writer errors too");
            assert_eq!(err.to_string(), written.to_string());
        }
        assert!(ensure_finite(&Value::BigFloat("1e400".into())).is_ok());
        assert!(ensure_finite(&Value::Float(1.5)).is_ok());
    }

    #[test]
    fn writer_accepts_finite_floats_round_trip() {
        let mut buf: Vec<u8> = Vec::new();
        write_value_compact(&Value::Float(3.5), &mut buf).unwrap();
        assert_eq!(String::from_utf8(buf).unwrap(), "3.5");

        let mut buf: Vec<u8> = Vec::new();
        write_value_compact(&Value::Float(2.0), &mut buf).unwrap();
        assert_eq!(String::from_utf8(buf).unwrap(), "2.0");
    }

    /// `(line, col, span, snippet, message)` of the error `bytes` fail with,
    /// the same from both entry points.
    fn parse_error(bytes: &[u8]) -> (u32, u32, Range<usize>, String, String) {
        let from = |err: Error| match err {
            Error::Parse {
                file: None,
                line,
                col,
                span,
                snippet,
                message,
            } => (line, col, span, snippet, message),
            other => panic!("expected Parse error, got {other:?}"),
        };
        let read = from(Json.parse(bytes).expect_err("must fail"));
        let with_spans = from(parse_json_with_spans(bytes).expect_err("must fail"));
        assert_eq!(read, with_spans);
        read
    }

    #[test]
    fn parse_error_carries_line_col_and_snippet() {
        // Trailing comma — invalid JSON. The error should carry the line, col,
        // and offending source line as the snippet.
        assert_eq!(
            parse_error(b"{\n  \"a\": 1,\n}"),
            (
                3,
                1,
                12..13,
                "}".to_owned(),
                "expected string key in object".to_owned()
            )
        );
        // Past a byte order mark and a multi-byte character, on a CRLF line.
        assert_eq!(
            parse_error("\u{feff}[\"я\", я]\r\n".as_bytes()),
            (
                1,
                8,
                10..12,
                "[\"я\", я]".to_owned(),
                "expected JSON value (object, array, scalar)".to_owned()
            )
        );
    }

    #[test]
    fn parse_error_of_serde_json_is_placed_like_the_scanner_s() {
        // The scanner lets these through to `serde_json`.
        for (bytes, line, col, span, snippet, message) in [
            (&b""[..], 1, 1, 0..0, "", "EOF while parsing a value"),
            (b"\n\n", 3, 1, 2..2, "", "EOF while parsing a value"),
            (b"1.", 1, 3, 2..2, "1.", "EOF while parsing a value"),
            (b"1\n 2", 2, 2, 3..4, " 2", "trailing characters"),
            (b"1 \xD1\x8F", 1, 3, 2..4, "1 я", "trailing characters"),
            (b"[1]\r\r x", 3, 2, 6..7, " x", "trailing characters"),
            (b"01", 1, 2, 1..2, "01", "invalid number"),
            (b"\xEF\xBB\xBF{}x", 1, 3, 5..6, "{}x", "trailing characters"),
            (
                b"[\"a\",\n\"\\q\"]",
                2,
                3,
                8..9,
                "\"\\q\"]",
                "invalid escape",
            ),
            // A raw line break in a string: the break, on the line it ends.
            (
                b"[\"a\nb\"]",
                1,
                4,
                3..4,
                "[\"a",
                "control character (\\u0000-\\u001F) found while parsing a string",
            ),
        ] {
            assert_eq!(
                parse_error(bytes),
                (line, col, span, snippet.to_owned(), message.to_owned()),
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn parse_error_on_non_utf8_input_is_at_the_first_bad_byte() {
        assert_eq!(
            parse_error(b"[1,\n\"\xFF\"]"),
            (
                2,
                2,
                5..6,
                "\"\u{fffd}\"]".to_owned(),
                "source is not valid UTF-8".to_owned()
            )
        );
    }

    // -- M2 §5 span builder ---------------------------------------------

    #[test]
    fn parse_records_value_byte_range_for_int() {
        // Input: `{"x": 42}` — the integer `42` lives at bytes 6..8.
        let bytes = b"{\"x\": 42}";
        let doc = Json.parse(bytes).expect("parse");
        let span = doc.spans().shift_remove("/x").expect("/x span");
        assert_eq!(&bytes[span.value_range.clone()], b"42");
        assert_eq!(span.context, SpanContext::BlockMapValue);
    }

    #[test]
    fn parse_records_value_byte_range_for_string_including_quotes() {
        let bytes = b"{\"name\": \"dq\"}";
        let doc = Json.parse(bytes).expect("parse");
        let span = doc.spans().shift_remove("/name").expect("/name span");
        assert_eq!(&bytes[span.value_range.clone()], b"\"dq\"");
    }

    #[test]
    fn parse_records_array_items_with_block_seq_context() {
        let bytes = b"{\"tags\": [\"rust\", \"cli\"]}";
        let doc = Json.parse(bytes).expect("parse");
        let span0 = doc.spans().shift_remove("/tags/0").expect("/tags/0");
        assert_eq!(&bytes[span0.value_range.clone()], b"\"rust\"");
        assert_eq!(span0.context, SpanContext::BlockSeqItem);
    }

    #[test]
    fn parse_records_nested_object_pointers() {
        let bytes = b"{\"server\": {\"host\": \"localhost\", \"port\": 8080}}";
        let doc = Json.parse(bytes).expect("parse");
        let span_host = doc
            .spans()
            .shift_remove("/server/host")
            .expect("/server/host");
        assert_eq!(&bytes[span_host.value_range.clone()], b"\"localhost\"");
        let span_port = doc
            .spans()
            .shift_remove("/server/port")
            .expect("/server/port");
        assert_eq!(&bytes[span_port.value_range.clone()], b"8080");
    }

    #[test]
    fn parse_jsonc_double_slash_returns_parse_error() {
        // `//` line comment is not valid JSON.
        let bytes = b"{\n  // comment\n  \"a\": 1\n}";
        let err = Json.parse(bytes).expect_err("JSONC must error");
        match err {
            Error::Parse { message, .. } => assert!(
                message.contains("JSONC is not supported"),
                "diagnostic must mention JSONC; got: {message}",
            ),
            other => panic!("expected Parse error, got: {other:?}"),
        }
    }

    #[test]
    fn parse_jsonc_block_comment_returns_parse_error() {
        let bytes = b"{ /* block */ \"a\": 1}";
        let err = Json.parse(bytes).expect_err("JSONC block must error");
        match err {
            Error::Parse { message, .. } => assert!(
                message.contains("JSONC is not supported"),
                "diagnostic must mention JSONC; got: {message}",
            ),
            other => panic!("expected Parse error, got: {other:?}"),
        }
    }

    #[test]
    fn parse_with_spans_returns_write_aware_document() {
        let bytes = b"{\"a\": 1}";
        let doc = parse_json_with_spans(bytes).expect("parse_json_with_spans");
        assert_eq!(doc.original_bytes(), bytes);
        assert_eq!(doc.format(), FormatTag::Json);
        assert!(doc.spans().contains_key("/a"));
    }

    // -- M2 §5 ScalarRenderer -------------------------------------------

    #[test]
    fn scalar_renderer_renders_int() {
        let r = JsonScalarRenderer;
        let out = r.render_replacement(&Value::Int(42), SpanContext::BlockMapValue, b"1");
        assert_eq!(out, b"42");
    }

    #[test]
    fn scalar_renderer_renders_string_with_quotes() {
        let r = JsonScalarRenderer;
        let out = r.render_replacement(
            &Value::String("hello".into()),
            SpanContext::BlockMapValue,
            b"\"old\"",
        );
        assert_eq!(out, b"\"hello\"");
    }

    #[test]
    fn scalar_renderer_renders_bool() {
        let r = JsonScalarRenderer;
        let out = r.render_replacement(&Value::Bool(true), SpanContext::BlockMapValue, b"false");
        assert_eq!(out, b"true");
    }

    #[test]
    fn scalar_renderer_renders_null() {
        let r = JsonScalarRenderer;
        let out = r.render_replacement(&Value::Null, SpanContext::BlockMapValue, b"42");
        assert_eq!(out, b"null");
    }

    #[test]
    fn scalar_renderer_escapes_special_chars_in_string() {
        let r = JsonScalarRenderer;
        let out = r.render_replacement(
            &Value::String("a\"b\nc".into()),
            SpanContext::BlockMapValue,
            b"\"x\"",
        );
        assert_eq!(out, b"\"a\\\"b\\nc\"");
    }

    #[test]
    fn scalar_renderer_renders_float_with_fractional() {
        let r = JsonScalarRenderer;
        let out = r.render_replacement(&Value::Float(1.0), SpanContext::BlockMapValue, b"0.5");
        assert_eq!(out, b"1.0");
    }

    #[test]
    fn scalar_renderer_renders_big_int_literal() {
        let r = JsonScalarRenderer;
        let out = r.render_replacement(
            &Value::BigInt("4722366482869645213696".into()),
            SpanContext::BlockMapValue,
            b"0",
        );
        assert_eq!(out, b"4722366482869645213696");
    }

    // -- M2 §5 InsertionRenderer ----------------------------------------

    #[test]
    fn insertion_renderer_emits_indented_key_value_pair() {
        let r = JsonInsertionRenderer;
        let out = r.render_insertion(
            "name",
            &Value::String("dq".into()),
            0,
            SpanContext::BlockMapValue,
        );
        assert_eq!(out, b"\n  \"name\": \"dq\"");
    }

    #[test]
    fn insertion_renderer_escapes_special_chars_in_keys() {
        let r = JsonInsertionRenderer;
        let out = r.render_insertion("with\"quote", &Value::Int(1), 0, SpanContext::BlockMapValue);
        assert_eq!(out, b"\n  \"with\\\"quote\": 1");
    }

    // -- M2 §5 set_at end-to-end ----------------------------------------

    #[test]
    fn document_set_at_replaces_int_byte_perfect() {
        let bytes = b"{\"a\": 1, \"b\": 2}";
        let mut doc = Json.parse(bytes).expect("parse");
        let pointer = Pointer::parse("/a").expect("pointer");
        doc.set_at(&pointer, Value::Int(99))
            .expect("set_at must succeed once JSON renderer is registered");
        assert_eq!(
            doc.original_bytes(),
            b"{\"a\": 99, \"b\": 2}",
            "set_at must splice exactly the value bytes",
        );
        match doc.value() {
            Value::Map(m) => assert_eq!(m.get("a"), Some(&Value::Int(99))),
            other => panic!("expected map, got: {other:?}"),
        }
    }

    #[test]
    fn document_set_at_preserves_two_space_indent() {
        // 2-space indented JSON: every byte except the value must be
        // identical after set_at.
        let bytes = b"{\n  \"x\": 1\n}";
        let mut doc = Json.parse(bytes).expect("parse");
        let pointer = Pointer::parse("/x").expect("pointer");
        doc.set_at(&pointer, Value::Int(42)).expect("set_at");
        assert_eq!(doc.original_bytes(), b"{\n  \"x\": 42\n}");
    }

    #[test]
    fn document_set_at_preserves_four_space_indent() {
        // 4-space indented JSON is preserved byte-for-byte by the splice.
        let bytes = b"{\n    \"x\": 1\n}";
        let mut doc = Json.parse(bytes).expect("parse");
        let pointer = Pointer::parse("/x").expect("pointer");
        doc.set_at(&pointer, Value::Int(42)).expect("set_at");
        assert_eq!(doc.original_bytes(), b"{\n    \"x\": 42\n}");
    }

    #[test]
    fn document_set_at_preserves_tab_indent() {
        let bytes = b"{\n\t\"x\": 1\n}";
        let mut doc = Json.parse(bytes).expect("parse");
        let pointer = Pointer::parse("/x").expect("pointer");
        doc.set_at(&pointer, Value::Int(42)).expect("set_at");
        assert_eq!(doc.original_bytes(), b"{\n\t\"x\": 42\n}");
    }

    #[test]
    fn document_set_at_preserves_quote_style_for_strings() {
        let bytes = b"{\"title\": \"Hello\"}";
        let mut doc = Json.parse(bytes).expect("parse");
        let pointer = Pointer::parse("/title").expect("pointer");
        doc.set_at(&pointer, Value::String("Updated".into()))
            .expect("set_at");
        assert_eq!(doc.original_bytes(), b"{\"title\": \"Updated\"}");
    }

    // -- mkdir-p (Bug #1) -----------------------------------------------

    #[test]
    fn insertion_renderer_inserts_into_populated_map() {
        // End-to-end mkdir-p smoke: parse `{"a": 1}`, set `/b` to 42 via
        // `Document::set_at`, and assert the rendered bytes re-parse as
        // `{"a": 1, "b": 42}`. The renderer + splice path is wired in
        // `document::Document::try_single_level_mkdir_p`.
        let bytes = br#"{"a": 1}"#;
        let mut doc = Json.parse(bytes).expect("parse");
        let pointer = Pointer::parse("/b").expect("pointer");
        doc.set_at(&pointer, Value::Int(42))
            .expect("mkdir-p set_at must succeed");
        let parsed: serde_json::Value =
            serde_json::from_slice(doc.original_bytes()).expect("rendered bytes are valid JSON");
        assert_eq!(parsed.pointer("/a"), Some(&serde_json::json!(1)));
        assert_eq!(parsed.pointer("/b"), Some(&serde_json::json!(42)));
    }

    #[test]
    fn insertion_renderer_inserts_into_nested_map() {
        // Bug #1 main scenario: `dq set FILE /a/c 42` on `{"a":{"b":1}}`
        // must produce `{"a":{"b":1,"c":42}}`-equivalent JSON.
        let bytes = br#"{"a":{"b":1}}"#;
        let mut doc = Json.parse(bytes).expect("parse");
        let pointer = Pointer::parse("/a/c").expect("pointer");
        doc.set_at(&pointer, Value::Int(42))
            .expect("mkdir-p set_at must succeed");
        let parsed: serde_json::Value =
            serde_json::from_slice(doc.original_bytes()).expect("rendered bytes are valid JSON");
        assert_eq!(parsed.pointer("/a/b"), Some(&serde_json::json!(1)));
        assert_eq!(parsed.pointer("/a/c"), Some(&serde_json::json!(42)));
    }

    #[test]
    fn insertion_renderer_into_empty_map_succeeds() {
        // Empty parent (`{"a":{}}`) → `set_at(/a/b, 42)` must splice the
        // new key inside the empty `{}` body. Pre-fix this returned
        // MissingKey because the JSON scanner didn't record container
        // spans; the scanner now emits an empty-container span at the
        // parent's pointer and the splicer anchors between the `{` and
        // `}`. The rendered bytes re-parse as a well-formed JSON object.
        let bytes = br#"{"a":{}}"#;
        let mut doc = Json.parse(bytes).expect("parse");
        let pointer = Pointer::parse("/a/b").expect("pointer");
        doc.set_at(&pointer, Value::Int(42))
            .expect("empty-parent mkdir-p must succeed on `{\"a\":{}}`");
        let parsed: serde_json::Value =
            serde_json::from_slice(doc.original_bytes()).expect("re-parses as JSON");
        assert_eq!(parsed.pointer("/a/b"), Some(&serde_json::json!(42)));
    }

    // -- M2 §5 indent style detection ----------------------------------

    #[test]
    fn detect_indent_style_identifies_two_space() {
        assert_eq!(
            detect_indent_style(b"{\n  \"a\": 1\n}"),
            IndentStyle::TwoSpace
        );
    }

    #[test]
    fn detect_indent_style_identifies_four_space() {
        assert_eq!(
            detect_indent_style(b"{\n    \"a\": 1\n}"),
            IndentStyle::FourSpace
        );
    }

    #[test]
    fn detect_indent_style_identifies_tab() {
        assert_eq!(detect_indent_style(b"{\n\t\"a\": 1\n}"), IndentStyle::Tab);
    }

    #[test]
    fn detect_indent_style_falls_back_to_two_space_when_no_indent() {
        assert_eq!(detect_indent_style(b"{\"a\": 1}"), IndentStyle::TwoSpace);
    }
}
