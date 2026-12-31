//! INI / Java `.properties` parser and writer.
//!
//! Top-level shape: `Map<section-name, Map<key, String>>`. Sections preserve
//! source order. Keys before the first `[header]` are stored under the
//! empty-string section name `""`. The `:` separator (Java `.properties`)
//! is accepted alongside `=`.
//!
//! In the reader ([`Reader`]) a key and a section name end with their line, so
//! a line with no delimiter is an error at that line. The writer ([`render`])
//! writes what the reader reads back as the same text, or refuses the value.
//!
//! Comments and the original quote style are NOT preserved through round-trip
//! (per spec D5 — quote preservation is a nice-to-have, not a contract).

use std::borrow::Cow;
use std::io::Write;
use std::ops::Range;

use camino::Utf8PathBuf;
use indexmap::IndexMap;

use crate::Result;
use crate::WriteOptions;
use crate::document::{Document, FormatTag, Value, bom_end};
use crate::error::{Error, char_span};
use crate::format::Format;
use crate::pointer::{Pointer, Segment};
use crate::write_options::canonicalize_keys;

/// INI / `.properties` format implementation.
#[derive(Debug, Clone, Copy)]
pub struct Ini;

impl Format for Ini {
    fn name(&self) -> &'static str {
        "ini"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["ini", "properties", "cfg"]
    }

    fn parse(&self, bytes: &[u8]) -> Result<Document> {
        let text = std::str::from_utf8(bytes).map_err(|e| Error::invalid_utf8(bytes, e, "INI"))?;
        let top = Reader::new(text)
            .sections()?
            .into_iter()
            .map(|(name, keys)| (name, Value::Map(keys)))
            .collect();
        Ok(Document::value_only(Value::Map(top), FormatTag::Ini).with_source_bytes(bytes))
    }

    fn write(&self, doc: &Document, w: &mut dyn Write) -> Result<()> {
        let Value::Map(top) = doc.value() else {
            return Err(Error::Format {
                format: "ini",
                message: format!(
                    "expected top-level map<section, map<key, string>>, got {}",
                    doc.value().type_name(),
                ),
            });
        };
        let text = render(top)?;
        // The last line of defence: a file that reads as something else is
        // never written.
        if let Some(pointer) = first_misread(top, &Reader::new(&text).sections()?) {
            return Err(rejected(
                pointer,
                "the ini dq would write reads back as another value".to_owned(),
            ));
        }
        w.write_all(text.as_bytes())
            .map_err(|source| Error::WriteIo {
                path: Utf8PathBuf::from("<ini-writer>"),
                source,
            })
    }

    fn write_with_options(
        &self,
        doc: &Document,
        w: &mut dyn Write,
        opts: &WriteOptions,
    ) -> Result<()> {
        // `--indent` is a no-op for INI: the format has no nested indentation
        // to width. Only `--sort-keys` has a meaningful effect, sorting both
        // the section names and the keys within each section alphabetically.
        if !opts.sort_keys {
            return self.write(doc, w);
        }
        // Deep canonicalize: section names sorted alphabetically and, because
        // each section's value is itself a `Value::Map`, the per-section keys
        // are sorted too. We re-emit through `Document::value_only` because
        // the INI writer ignores spans and operates entirely off the value
        // tree — the rendered bytes are determined by `top` alone.
        let canon = canonicalize_keys(doc.value());
        let canon_doc = Document::value_only(canon, FormatTag::Ini);
        self.write(&canon_doc, w)
    }
}

/// The text of a file holding the sections `top`.
///
/// The keys of the section `""` stand above the first header, wherever it is
/// in `top`; without keys it is nothing, as a file with no such keys has no
/// such section. A blank line parts sections that have keys.
///
/// # Errors
///
/// [`Error::Format`] for a section that is no map, or a value that is a map or
/// an array; [`Error::EditRejected`] for a name the file has no spelling for
/// ([`check_name`]).
fn render(top: &IndexMap<String, Value>) -> Result<String> {
    let mut out = String::new();
    let mut keys_above = false;
    let (anonymous, named): (Vec<_>, Vec<_>) = top.iter().partition(|(name, _)| name.is_empty());
    for (name, section) in anonymous.into_iter().chain(named) {
        let Value::Map(keys) = section else {
            return Err(Error::Format {
                format: "ini",
                message: format!(
                    "section '{name}' must be a map of string values, got {}",
                    section.type_name(),
                ),
            });
        };
        check_name(name, None)?;
        if !keys.is_empty() {
            if keys_above {
                out.push('\n');
            }
            keys_above = true;
        }
        if !name.is_empty() {
            out.push('[');
            push_escaped(&mut out, name, &[']']);
            out.push_str("]\n");
        }
        for (key, value) in keys {
            check_name(name, Some(key))?;
            push_key(&mut out, key);
            out.push('=');
            push_value(&mut out, &scalar_text(name, key, value)?);
            out.push('\n');
        }
    }
    Ok(out)
}

/// Refuse a section name, or a `key` in the section, that no file spells: the
/// reader takes the blanks off both ends of either, escaped or not, and a key
/// has at least one character.
fn check_name(section: &str, key: Option<&str>) -> Result<()> {
    let segment = |name: &str| Segment::Key(name.to_owned());
    let (what, name, place, pointer) = match key {
        None => (
            "a section name",
            section,
            format!("section '{section}'"),
            vec![segment(section)],
        ),
        Some(key) => (
            "a key",
            key,
            format!("section '{section}' key '{key}'"),
            vec![segment(section), segment(key)],
        ),
    };
    let why = if key == Some("") {
        "cannot be empty in INI"
    } else if name.trim() != name {
        "cannot begin or end with a blank in INI"
    } else {
        return Ok(());
    };
    Err(rejected(
        Pointer::new(pointer).as_canonical(),
        format!("{place}: {what} {why}"),
    ))
}

/// The refusal to write what `pointer` points at.
fn rejected(pointer: String, reason: String) -> Error {
    Error::EditRejected {
        action: "write",
        pointer,
        reason,
    }
}

/// Write `key` as a line begins with it, so that nothing in it is read as the
/// delimiter, and its first character not as a comment, a header or, where
/// the file begins, a byte order mark.
fn push_key(out: &mut String, key: &str) {
    if key.starts_with([';', '#', '[']) {
        out.push('\\');
    }
    let key = match key.strip_prefix('\u{feff}') {
        Some(rest) if out.is_empty() => {
            out.push_str("\\xfeff");
            rest
        }
        _ => key,
    };
    push_escaped(out, key, &['=', ':']);
}

/// Write `value` as it stands behind its delimiter: in quotes when it begins
/// or ends with a blank, which the reader takes off any other value.
fn push_value(out: &mut String, value: &str) {
    if value.trim() != value {
        out.push('"');
        push_escaped(out, value, &['"']);
        out.push('"');
        return;
    }
    if value.starts_with(['"', '\'']) {
        out.push('\\');
    }
    push_escaped(out, value, &[]);
}

/// Write `text` with an escape for a `\`, an ASCII control character and each
/// of `special`.
fn push_escaped(out: &mut String, text: &str, special: &[char]) {
    for c in text.chars() {
        match c {
            '\0' => out.push_str("\\0"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            c if c.is_ascii_control() => out.push_str(&format!("\\x{:04x}", u32::from(c))),
            c => {
                if c == '\\' || special.contains(&c) {
                    out.push('\\');
                }
                out.push(c);
            }
        }
    }
}

/// The pointer of the first section or key of `top` that `read`, the file
/// written from it, does not hold as it is; that of the root when `read` holds
/// more than `top`. The section `""` without keys is the same as none.
fn first_misread(top: &IndexMap<String, Value>, read: &Sections) -> Option<String> {
    let pointer = |names: &[&String]| {
        let segments = names.iter().map(|&name| Segment::Key(name.clone()));
        Some(Pointer::new(segments.collect()).as_canonical())
    };
    let mut written = 0;
    for (name, section) in top {
        if name.is_empty() && matches!(section, Value::Map(keys) if keys.is_empty()) {
            continue;
        }
        written += 1;
        let (Value::Map(keys), Some(read)) = (section, read.get(name)) else {
            return pointer(&[name]);
        };
        for (key, value) in keys {
            let same = match (scalar_text(name, key, value), read.get(key)) {
                (Ok(text), Some(Value::String(read))) => text == read.as_str(),
                _ => false,
            };
            if !same {
                return pointer(&[name, key]);
            }
        }
        if read.len() != keys.len() {
            return pointer(&[name]);
        }
    }
    if read.len() == written {
        None
    } else {
        pointer(&[])
    }
}

/// The text a leaf value is in the file, before any escaping.
///
/// INI is fundamentally `string → string`; numeric / boolean scalars in the
/// in-memory tree (typically introduced by callers converting from another
/// format) are stringified through `Display`, a float as
/// [`shortest_float`](crate::document::shortest_float) spells it (`3.0`,
/// `1e300` — not 301 digits). Containers (Map / Array) are
/// not representable in INI and surface as `Error::Format`.
fn scalar_text<'a>(section: &str, key: &str, val: &'a Value) -> Result<Cow<'a, str>> {
    match val {
        Value::String(s) | Value::BigInt(s) | Value::BigFloat(s) => Ok(Cow::Borrowed(s)),
        Value::Bool(b) => Ok(Cow::Owned(b.to_string())),
        Value::Int(n) => Ok(Cow::Owned(n.to_string())),
        Value::Float(n) => Ok(Cow::Owned(crate::document::shortest_float(*n))),
        Value::Null => Ok(Cow::Borrowed("")),
        Value::Array(_) | Value::Map(_) => Err(Error::Format {
            format: "ini",
            message: format!(
                "section '{section}' key '{key}': nested {} cannot be serialized to INI",
                val.type_name(),
            ),
        }),
    }
}

/// The sections of a file by name, each with its keys, in source order.
type Sections = IndexMap<String, IndexMap<String, Value>>;

/// The characters that end a line, each on its own: `\r\n` is a line break
/// and an empty line.
const LINE_BREAKS: [char; 2] = ['\n', '\r'];

/// Reads the text of an INI file, front to back.
///
/// A line is blank, a comment (`;` or `#`, blanks before it allowed), or any
/// number of `[section]` headers and at most one `key = value` after them.
/// A `\` escapes the character after it, and one before `\n` or `\r\n`
/// continues a key or a value on the next line; before a `\r` alone it does
/// not. A quote at the
/// start of a value goes on to the closing one, over line breaks. What
/// stands on the line behind it is part of the value too.
struct Reader<'a> {
    /// The whole file, a byte order mark included, so that an offset into it
    /// is one into the source.
    text: &'a str,
    /// The offset of the next character.
    at: usize,
}

impl<'a> Reader<'a> {
    /// A reader at the start of `text`, past a byte order mark.
    fn new(text: &'a str) -> Self {
        Self {
            text,
            at: bom_end(text.as_bytes()),
        }
    }

    /// Every section of the file. Headers of one name make one section, and
    /// the last of the values a key is given in it wins. Keys before the
    /// first header are in the section `""`, there only when it has some or
    /// has the header `[]`.
    fn sections(mut self) -> Result<Sections> {
        let mut sections = Sections::new();
        // The index of the section the keys belong to; none before the first
        // key or header. An index, as looking its name up at every key reads
        // the whole of a long name each time.
        let mut current = None;
        let open = |sections: &mut Sections, name: String| {
            let entry = sections.entry(name);
            let index = entry.index();
            entry.or_default();
            index
        };
        loop {
            self.skip_while(char::is_whitespace);
            match self.peek() {
                None => return Ok(sections),
                Some(';' | '#') => self.comment()?,
                Some('[') => {
                    let name = self.header()?;
                    current = Some(open(&mut sections, name));
                }
                Some(_) => {
                    let key = self.key()?;
                    let value = Value::String(self.value()?);
                    let index = *current.get_or_insert_with(|| open(&mut sections, String::new()));
                    sections[index].insert(key, value);
                }
            }
        }
    }

    /// Skip the comment here: the rest of the line.
    fn comment(&mut self) -> Result<()> {
        let line = self.line_at(self.at);
        if !self.text[line.start..self.at].trim().is_empty() {
            return Err(self.error_here("doesn't support inline comment"));
        }
        self.at = line.end;
        Ok(())
    }

    /// The name in the `[section]` header here.
    fn header(&mut self) -> Result<String> {
        let start = self.at;
        self.bump();
        let (name, end) = self.text_until(&[Some(']'), Some('\n'), Some('\r')])?;
        // A line break in it stands behind a `\`, which joins no header.
        if end != Some(']') || self.text[start..self.at].contains('\n') {
            let line_end = self.line_at(start).end;
            return Err(self.error(start..line_end, "the section header is not closed"));
        }
        self.bump();
        Ok(name.trim().to_owned())
    }

    /// The key here, and past its delimiter.
    fn key(&mut self) -> Result<String> {
        let start = self.at;
        let (key, end) = self.text_until(&[Some('='), Some(':'), Some('\n'), Some('\r')])?;
        if !matches!(end, Some('=' | ':')) {
            let line = self.line_at(start);
            let text = &self.text[line.clone()];
            let from = line.start + (text.len() - text.trim_start().len());
            let span = from..from + text.trim().len();
            return Err(self.error(span, "the line has neither `=` nor `:`"));
        }
        let key = key.trim();
        if key.is_empty() {
            return Err(self.error_here("missing key"));
        }
        self.bump();
        Ok(key.to_owned())
    }

    /// The value here, behind its delimiter, up to the end of the line.
    fn value(&mut self) -> Result<String> {
        self.skip_while(|c| c.is_whitespace() && !LINE_BREAKS.contains(&c));
        let mut value = String::new();
        let mut quoted = false;
        while let Some(quote @ ('"' | '\'')) = self.peek() {
            self.bump();
            let (text, end) = self.text_until(&[Some(quote)])?;
            if end.is_none() {
                return Err(self.error_at_end(&[Some(quote)]));
            }
            self.bump();
            value.push_str(&text);
            quoted = true;
        }
        let (text, _) = self.text_until(&[Some('\n'), Some('\r'), None])?;
        // A blank behind a quote is part of the value.
        value.push_str(if quoted { text.trim_end() } else { text.trim() });
        Ok(value)
    }

    /// The text up to the first of `ends`, its escapes read, and which one
    /// that is; it is left unread. `None` is the end of the file, where the
    /// text ends in any case: `ends` names it for an error's message.
    fn text_until(&mut self, ends: &[Option<char>]) -> Result<(String, Option<char>)> {
        let mut text = String::new();
        while let Some(c) = self.peek() {
            if ends.contains(&Some(c)) {
                return Ok((text, Some(c)));
            }
            self.bump();
            if c != '\\' {
                text.push(c);
                continue;
            }
            match self.peek() {
                None => text.push('\\'),
                Some('\r') if self.text[self.at..].starts_with("\r\n") => {
                    self.at += "\r\n".len();
                }
                // Alone it ends the line all the same.
                Some('\r') if ends.contains(&Some('\r')) => {}
                Some('x') => {
                    self.bump();
                    text.push(self.code_point(ends)?);
                }
                Some(escaped) => {
                    self.bump();
                    match escaped {
                        '\n' => {}
                        '0' => text.push('\0'),
                        'a' => text.push('\x07'),
                        'b' => text.push('\x08'),
                        't' => text.push('\t'),
                        'r' => text.push('\r'),
                        'n' => text.push('\n'),
                        other => text.push(other),
                    }
                }
            }
        }
        Ok((text, None))
    }

    /// The character the four hex digits of a `\xHHHH` here name.
    fn code_point(&mut self, ends: &[Option<char>]) -> Result<char> {
        let start = self.at;
        for digit in 1..=4 {
            let Some(c) = self.peek() else {
                return Err(self.error_at_end(ends));
            };
            let after = self.at + c.len_utf8();
            if digit == 4
                && let Some(named) = u32::from_str_radix(&self.text[start..after], 16)
                    .ok()
                    .and_then(char::from_u32)
            {
                self.at = after;
                return Ok(named);
            }
            // At the last of the four, or at the line break before it.
            if digit == 4 || LINE_BREAKS.contains(&c) {
                break;
            }
            self.at = after;
        }
        Err(self.error_here("unknown character in \\xHH form"))
    }

    fn peek(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }

    fn bump(&mut self) {
        self.at += self.peek().map_or(0, char::len_utf8);
    }

    fn skip_while(&mut self, skipped: impl Fn(char) -> bool) {
        let rest = &self.text[self.at..];
        self.at += rest.len() - rest.trim_start_matches(skipped).len();
    }

    /// The bytes of the line holding `at`, without its line break and a byte
    /// order mark.
    fn line_at(&self, at: usize) -> Range<usize> {
        let start = self.text[..at]
            .rfind(LINE_BREAKS)
            .map_or(bom_end(self.text.as_bytes()), |i| i + 1);
        let end = self.text[at..]
            .find(LINE_BREAKS)
            .map_or(self.text.len(), |i| at + i);
        start..end
    }

    fn error(&self, span: Range<usize>, message: impl Into<String>) -> Error {
        Error::parse_at(self.text.as_bytes(), span, message)
    }

    /// An error at the next character.
    fn error_here(&self, message: &str) -> Error {
        self.error(char_span(self.text.as_bytes(), self.at), message)
    }

    /// The error of a file that ends where one of `ends` has to follow.
    fn error_at_end(&self, ends: &[Option<char>]) -> Error {
        let end = self.text.len();
        self.error(end..end, format!("expecting \"{ends:?}\" but found EOF."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_section_and_key() {
        let doc = Ini.parse(b"[s]\nk = v\n").expect("parse simple ini");
        let Value::Map(top) = doc.value() else {
            panic!("expected top map")
        };
        let Some(Value::Map(s)) = top.get("s") else {
            panic!("expected section map for 's'")
        };
        assert_eq!(s.get("k"), Some(&Value::String("v".into())));
    }

    #[test]
    fn parse_anonymous_section_keyed_under_empty_string() {
        let doc = Ini
            .parse(b"foo = bar\n[s]\nk = v\n")
            .expect("parse with anon section");
        let Value::Map(top) = doc.value() else {
            panic!()
        };
        let Some(Value::Map(anon)) = top.get("") else {
            panic!("anonymous section missing")
        };
        assert_eq!(anon.get("foo"), Some(&Value::String("bar".into())));
    }

    /// `(line, col, span, snippet, message)` of the error `bytes` fail with.
    fn parse_error(bytes: &[u8]) -> (u32, u32, std::ops::Range<usize>, String, String) {
        match Ini.parse(bytes).expect_err("must fail") {
            Error::Parse {
                file: None,
                line,
                col,
                span,
                snippet,
                message,
            } => (line, col, span, snippet, message),
            other => panic!("expected a parse error, got {other:?}"),
        }
    }

    #[test]
    fn a_parse_error_is_at_the_character_or_the_line_at_fault() {
        for (text, line, col, span, snippet) in [
            ("[s]\nя=1\n  = 2\n", 3, 3, 11..12, "  = 2"),
            ("[s] ; я\n", 1, 5, 4..5, "[s] ; я"),
            // A line break is on the line it ends.
            ("я=\\x123\nb=1\n", 1, 9, 8..9, "я=\\x123"),
            // A line break before the last digit.
            ("я=\\x1\nb=1\n", 1, 7, 6..7, "я=\\x1"),
            // The line that lacks its delimiter, the header that is open.
            ("[s]\nя\n", 2, 1, 4..6, "я"),
            ("[я", 1, 1, 0..3, "[я"),
            ("[s] я \n", 1, 1, 0..6, "[s] я "),
            // The first line of a key that goes on behind a `\`.
            ("a=1\nя\\\nb\nc=1\n", 2, 1, 4..7, "я\\"),
            // A `\` closes no header, and continues none.
            ("[a\\\nb]\n", 1, 1, 0..3, "[a\\"),
            // More is wanted at the end of the input.
            ("я='x\n", 2, 1, 6..6, ""),
        ] {
            let (got_line, got_col, got_span, got_snippet, message) = parse_error(text.as_bytes());
            assert_eq!(
                (got_line, got_col, got_span, got_snippet.as_str()),
                (line, col, span, snippet),
                "{text:?}: {message}"
            );
        }
    }

    /// Every kind of token ends at a lone `\r` as at a `\n`: a comment, too,
    /// and a value whose last character is a `\`, which joins the next line
    /// before `\r\n` as before `\n`.
    #[test]
    fn a_carriage_return_ends_a_line() {
        for (text, want) in [
            ("; c\ra=1\r  # c\rb=2\r", r#"{"":{"a":"1","b":"2"}}"#),
            ("k=a\\\rb=2\r", r#"{"":{"k":"a","b":"2"}}"#),
            ("k=a\\\r\nb=2\r\n", r#"{"":{"k":"ab=2"}}"#),
            ("k\\\r\ny=1\r\n", r#"{"":{"ky":"1"}}"#),
            ("k='a\\\r\nb'\r\n", r#"{"":{"k":"ab"}}"#),
        ] {
            let doc = Ini.parse(text.as_bytes()).expect(text);
            assert_eq!(doc.value().to_serde_json().to_string(), want, "{text:?}");
        }
        assert_eq!(parse_error(b"k=a\\\r\nb\r\nc\r\n").0, 3);
        // It joins no header.
        assert_eq!(parse_error(b"[a\\\r\nb]\r\n").0, 1);
    }

    /// A rewrite drops a byte order mark, as that of CSV and JSON Lines does.
    #[test]
    fn a_rewrite_drops_the_byte_order_mark() {
        let mut doc = Ini.parse("\u{feff}[s]\nk=1\n".as_bytes()).expect("parse");
        doc.set_at(
            &crate::pointer::Pointer::parse("/s/k").unwrap(),
            Value::String("2".into()),
        )
        .expect("set");
        assert_eq!(doc.original_bytes(), b"[s]\nk=2\n");
    }

    #[test]
    fn write_round_trips_section_order() {
        let doc = Ini
            .parse(b"[c]\nx = 1\n[a]\ny = 2\n[b]\nz = 3\n")
            .expect("parse");
        let mut buf: Vec<u8> = Vec::new();
        Ini.write(&doc, &mut buf).expect("write");
        let out = String::from_utf8(buf).expect("utf8");
        // Section headers should appear in source order.
        let pos_c = out.find("[c]").expect("[c] missing");
        let pos_a = out.find("[a]").expect("[a] missing");
        let pos_b = out.find("[b]").expect("[b] missing");
        assert!(pos_c < pos_a, "c before a");
        assert!(pos_a < pos_b, "a before b");
    }

    #[test]
    fn deleting_the_last_key_of_a_section_keeps_the_section() {
        let pointer = |p: &str| crate::pointer::Pointer::parse(p).unwrap();
        let mut doc = Ini.parse(b"[s]\nk = v\n[t]\nx = 1\n").expect("parse");
        doc.del_at(&pointer("/s/k")).expect("del");
        assert_eq!(doc.original_bytes(), b"[s]\n[t]\nx=1\n");
        let Value::Map(top) = doc.value() else {
            panic!()
        };
        assert_eq!(top.get("s"), Some(&Value::Map(IndexMap::new())));
        // Deleting the section is what removes it.
        doc.del_at(&pointer("/s")).expect("del");
        assert_eq!(doc.original_bytes(), b"[t]\nx=1\n");
    }

    fn written(json: serde_json::Value) -> Result<String> {
        let doc = Document::value_only(Value::from_serde_json(&json), FormatTag::Ini);
        let mut out = Vec::new();
        Ini.write(&doc, &mut out)?;
        Ok(String::from_utf8(out).expect("UTF-8"))
    }

    #[test]
    fn what_the_reader_gives_a_meaning_to_is_escaped_or_quoted() {
        for (json, want) in [
            (
                serde_json::json!({"": {"a=b:c": "1", "#x": "2", ";y": "3", "[z": "4"}}),
                "a\\=b\\:c=1\n\\#x=2\n\\;y=3\n\\[z=4\n",
            ),
            (
                serde_json::json!({"a]b": {"k": "'v", "l": " \"v\" ", "m": "a\t"}}),
                "[a\\]b]\nk=\\'v\nl=\" \\\"v\\\" \"\nm=\"a\\t\"\n",
            ),
            (
                serde_json::json!({"s": {"k": "\0\u{7}\u{8}\u{b}\u{c}\r\u{7f}é"}}),
                "[s]\nk=\\0\\a\\b\\x000b\\x000c\\r\\x007fé\n",
            ),
            // A byte order mark only where the file begins.
            (
                serde_json::json!({"": {"\u{feff}a": "1", "\u{feff}b": "2"}}),
                "\\xfeffa=1\n\u{feff}b=2\n",
            ),
        ] {
            assert_eq!(written(json).expect("written"), want);
        }
    }

    /// The keys of the section `""` stand above the first header; without
    /// keys it leaves nothing, where a named section leaves its header.
    #[test]
    fn the_section_of_no_name_is_written_first() {
        for (json, want) in [
            (serde_json::json!({"": {}}), ""),
            (serde_json::json!({"": {}, "s": {}}), "[s]\n"),
            (serde_json::json!({"s": {"a": 1}, "": {}}), "[s]\na=1\n"),
            (
                serde_json::json!({"s": {"a": 1}, "": {"b": 2}}),
                "b=2\n\n[s]\na=1\n",
            ),
        ] {
            assert_eq!(written(json).expect("written"), want);
        }
    }

    #[test]
    fn a_name_the_file_cannot_spell_is_refused() {
        for (json, want) in [
            (
                serde_json::json!({"s": {"": "1"}}),
                "cannot write '/s/': section 's' key '': a key cannot be empty in INI",
            ),
            (
                serde_json::json!({"s": {" k": "1"}}),
                "cannot write '/s/ k': section 's' key ' k': a key cannot begin or end with a \
                 blank in INI",
            ),
            (
                serde_json::json!({"s ": {}}),
                "cannot write '/s ': section 's ': a section name cannot begin or end with a \
                 blank in INI",
            ),
        ] {
            let err = written(json).expect_err("refused");
            assert_eq!(err.kind_name(), "edit_rejected");
            assert_eq!(err.to_string(), want);
        }
    }

    #[test]
    fn the_first_misread_place_is_found() {
        let Value::Map(top) = Value::from_serde_json(
            &serde_json::json!({"": {}, "s": {"n": 1.5, "z": null}, "t": {}}),
        ) else {
            panic!("a map")
        };
        for (text, want) in [
            ("[s]\nn=1.5\nz=\n[t]\n", None),
            ("[s]\nn=1.6\nz=\n[t]\n", Some("/s/n")),
            ("[s]\nn=1.5\n[t]\n", Some("/s/z")),
            ("[s]\nn=1.5\nz=\nx=\n[t]\n", Some("/s")),
            ("[s]\nn=1.5\nz=\n", Some("/t")),
            ("[s]\nn=1.5\nz=\n[t]\n[u]\n", Some("")),
        ] {
            let read = Reader::new(text).sections().expect(text);
            assert_eq!(first_misread(&top, &read).as_deref(), want, "{text:?}");
        }
    }
}
