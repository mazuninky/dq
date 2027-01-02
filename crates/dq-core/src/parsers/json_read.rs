//! Reading JSON: one pass over the text fills a [`NodeTable`], from which
//! values are made, all of them or one ([`crate::document::make`]).
//!
//! The grammar is RFC 8259 and nothing more: no comments, no trailing
//! comma, no lone half of a surrogate pair. A byte order mark may open the
//! text. Containers nest up to [`MAX_DEPTH`] deep.

use crate::Result;
use crate::document::bom_end;
use crate::document::nodes::{Kind, NodeTable};
use crate::error::{Error, char_span, invalid_utf8_span};

/// How deep arrays and objects may nest: reading them, and every walk over
/// the value they make, takes stack for each level.
const MAX_DEPTH: usize = 127;

/// What a step over the text comes to.
type Checked<T> = std::result::Result<T, Fault>;

/// What is wrong with a text, and at which byte.
struct Fault {
    at: usize,
    message: &'static str,
}

const INVALID_ESCAPE: &str = "invalid escape";
const INVALID_NUMBER: &str = "invalid number";
const NO_VALUE: &str = "EOF while parsing a value";

/// The nodes of the JSON text `bytes`.
///
/// # Errors
///
/// [`Error::Parse`] at the first byte that is no JSON, or no UTF-8, and
/// with no place for a text too long for a table.
pub(crate) fn read(bytes: &[u8]) -> Result<NodeTable> {
    NodeTable::check_len(bytes.len())?;
    if let Err(err) = std::str::from_utf8(bytes) {
        let at = invalid_utf8_span(bytes, err);
        return Err(Error::parse_at(bytes, at, "source is not valid UTF-8"));
    }
    let mut reader = Reader {
        bytes,
        at: bom_end(bytes),
        depth: 0,
        // The densest text there is has a node for every second byte; what
        // is not written to costs no memory.
        nodes: NodeTable::with_capacity(bytes.len() / 8 + 1),
    };
    match reader.document() {
        Ok(()) => reader.nodes.checked(),
        Err(Fault { at, message }) => Err(Error::parse_at(bytes, char_span(bytes, at), message)),
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    /// The byte to read next.
    at: usize,
    /// How many containers are open.
    depth: usize,
    nodes: NodeTable,
}

impl Reader<'_> {
    fn document(&mut self) -> Checked<()> {
        if self.past_blanks()?.is_none() {
            return Err(self.fault(NO_VALUE));
        }
        self.value()?;
        match self.past_blanks()? {
            None => Ok(()),
            Some(_) => Err(self.fault("trailing characters")),
        }
    }

    /// `message` about the byte to read next.
    fn fault(&self, message: &'static str) -> Fault {
        Fault {
            at: self.at,
            message,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    /// The byte to read next, blanks passed.
    fn past_blanks(&mut self) -> Checked<Option<u8>> {
        loop {
            match self.peek() {
                Some(b' ' | b'\n' | b'\r' | b'\t') => self.at += 1,
                Some(b'/') if matches!(self.bytes.get(self.at + 1), Some(b'/' | b'*')) => {
                    return Err(self.fault("comments are not valid JSON; JSONC is not supported"));
                }
                next => return Ok(next),
            }
        }
    }

    fn value(&mut self) -> Checked<()> {
        let next = self.past_blanks()?;
        let start = self.at;
        let (kind, escaped) = match next {
            Some(b'"') => (Kind::String, self.string()?),
            Some(b'{') => return self.container(Kind::Object),
            Some(b'[') => return self.container(Kind::Array),
            Some(b'-' | b'0'..=b'9') => {
                self.number()?;
                (Kind::Number, false)
            }
            Some(b't') => self.word(b"true", Kind::True, "expected 'true' or 'false'")?,
            Some(b'f') => self.word(b"false", Kind::False, "expected 'true' or 'false'")?,
            Some(b'n') => self.word(b"null", Kind::Null, "expected 'null'")?,
            Some(_) => return Err(self.fault("expected JSON value (object, array, scalar)")),
            None => return Err(self.fault("unexpected EOF while parsing value")),
        };
        self.nodes.source_node(kind, start, self.at, escaped);
        Ok(())
    }

    fn word(&mut self, word: &[u8], kind: Kind, expected: &'static str) -> Checked<(Kind, bool)> {
        if !self.bytes[self.at..].starts_with(word) {
            return Err(self.fault(expected));
        }
        self.at += word.len();
        Ok((kind, false))
    }

    /// An array or object, from its bracket on.
    fn container(&mut self, kind: Kind) -> Checked<()> {
        if self.depth == MAX_DEPTH {
            return Err(self.fault("recursion limit exceeded"));
        }
        self.depth += 1;
        let id = self.nodes.open_source(kind, self.at);
        self.at += 1;
        let (close, expected) = match kind {
            Kind::Object => (b'}', "expected ',' or '}' in object"),
            _ => (b']', "expected ',' or ']' in array"),
        };
        if self.past_blanks()? == Some(close) {
            self.at += 1;
        } else {
            loop {
                if kind == Kind::Object {
                    self.key()?;
                }
                self.value()?;
                let next = self.past_blanks()?;
                if next != Some(b',') && next != Some(close) {
                    return Err(self.fault(expected));
                }
                self.at += 1;
                if next == Some(close) {
                    break;
                }
            }
        }
        self.depth -= 1;
        self.nodes.close_source(id, self.at);
        Ok(())
    }

    /// The key of a member, with its colon.
    fn key(&mut self) -> Checked<()> {
        if self.past_blanks()? != Some(b'"') {
            return Err(self.fault("expected string key in object"));
        }
        let start = self.at;
        let escaped = self.string()?;
        self.nodes.source_node(Kind::Key, start, self.at, escaped);
        if self.past_blanks()? != Some(b':') {
            return Err(self.fault("expected ':' after object key"));
        }
        self.at += 1;
        Ok(())
    }

    /// A string, from its quote on; whether it has an escape in it.
    fn string(&mut self) -> Checked<bool> {
        let mut escaped = false;
        self.at += 1;
        loop {
            self.at += plain_len(&self.bytes[self.at..]);
            match self.peek() {
                Some(b'"') => {
                    self.at += 1;
                    return Ok(escaped);
                }
                Some(b'\\') => {
                    escaped = true;
                    self.at += 1;
                    self.escape()?;
                }
                Some(_) => return Err(self.control_character()),
                None => return Err(self.fault("unterminated string literal")),
            }
        }
    }

    /// The fault of the control character to read next: a string that is
    /// never closed runs to the end of the text, whatever is in it.
    fn control_character(&self) -> Fault {
        let mut at = self.at;
        loop {
            match self.bytes.get(at) {
                Some(b'"') => {
                    return self
                        .fault("control character (\\u0000-\\u001F) found while parsing a string");
                }
                Some(b'\\') => at += 2,
                Some(_) => at += 1,
                None => {
                    return Fault {
                        at: self.bytes.len(),
                        message: "unterminated string literal",
                    };
                }
            }
        }
    }

    /// An escape, behind its backslash.
    fn escape(&mut self) -> Checked<()> {
        match self.peek() {
            Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => self.at += 1,
            Some(b'u') => match self.hex()? {
                0xDC00..=0xDFFF => {
                    self.at -= 1;
                    return Err(self.fault("lone leading surrogate in hex escape"));
                }
                0xD800..=0xDBFF => self.second_half()?,
                _ => {}
            },
            Some(_) => return Err(self.fault(INVALID_ESCAPE)),
            None => {}
        }
        Ok(())
    }

    /// The escape that has to follow the first half of a surrogate pair.
    fn second_half(&mut self) -> Checked<()> {
        for expected in *b"\\u" {
            match self.peek() {
                Some(next) if next != expected => {
                    return Err(self.fault("unexpected end of hex escape"));
                }
                Some(b'\\') => self.at += 1,
                Some(_) => {}
                None => return Err(self.fault("unterminated string literal")),
            }
        }
        if matches!(self.hex()?, 0xDC00..=0xDFFF) {
            return Ok(());
        }
        self.at -= 1;
        Err(self.fault("lone leading surrogate in hex escape"))
    }

    /// The `u` of an escape and its four digits.
    fn hex(&mut self) -> Checked<u32> {
        self.at += 1;
        let mut code = 0;
        for _ in 0..4 {
            let digit = match self.peek() {
                Some(digit) => char::from(digit).to_digit(16),
                None => return Err(self.fault("unterminated string literal")),
            };
            code = code * 16 + digit.ok_or_else(|| self.fault(INVALID_ESCAPE))?;
            self.at += 1;
        }
        Ok(code)
    }

    fn number(&mut self) -> Checked<()> {
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        if self.peek() == Some(b'0') {
            self.at += 1;
            if matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.fault(INVALID_NUMBER));
            }
        } else {
            self.digits()?;
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            self.digits()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            self.digits()?;
        }
        Ok(())
    }

    /// One digit or more.
    fn digits(&mut self) -> Checked<()> {
        let start = self.at;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.at += 1;
        }
        if self.at > start {
            return Ok(());
        }
        Err(self.fault(match self.peek() {
            Some(_) => INVALID_NUMBER,
            None => NO_VALUE,
        }))
    }
}

/// How many bytes `bytes` starts with that stand for themselves in a JSON
/// string: neither a quote, a backslash nor a control character.
fn plain_len(bytes: &[u8]) -> usize {
    const ONES: u64 = u64::from_ne_bytes([1; 8]);
    const HIGH: u64 = ONES << 7;
    // The high bit of every byte of `word` that is under `limit`, which is
    // right up to the first such byte.
    let under = |word: u64, limit: u64| word.wrapping_sub(ONES * limit) & !word & HIGH;
    let mut at = 0;
    while let Some(chunk) = bytes[at..].first_chunk::<8>() {
        let word = u64::from_le_bytes(*chunk);
        let found = under(word, 0x20)
            | under(word ^ (ONES * u64::from(b'"')), 1)
            | under(word ^ (ONES * u64::from(b'\\')), 1);
        if found != 0 {
            return at + found.trailing_zeros() as usize / 8;
        }
        at += 8;
    }
    let rest = &bytes[at..];
    at + rest
        .iter()
        .position(|&b| matches!(b, b'"' | b'\\' | 0..0x20))
        .unwrap_or(rest.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::make::value_of;
    use crate::parsers::Json;
    use crate::{Format, Map, Pointer, Value};
    use proptest::prelude::*;

    fn parse(text: &str) -> Result<Value> {
        let nodes = read(text.as_bytes())?;
        Ok(value_of(&nodes, 0, text.as_bytes()))
    }

    fn value_of_serde(value: serde_json::Value) -> Value {
        match value {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(value) => Value::Bool(value),
            serde_json::Value::Number(number) => Value::from_number_literal(number.as_str())
                .unwrap_or_else(|| Value::BigFloat(number.to_string())),
            serde_json::Value::String(text) => Value::String(text),
            serde_json::Value::Array(items) => {
                Value::Array(items.into_iter().map(value_of_serde).collect())
            }
            serde_json::Value::Object(members) => {
                let mut map = Map::new();
                for (key, value) in members {
                    map.insert(key, value_of_serde(value));
                }
                Value::Map(map)
            }
        }
    }

    /// Checks `text` against `serde_json`: the same values, the same order of
    /// keys, and a text one refuses is refused by the other, for what is
    /// wrong at the same place.
    fn agrees_with_serde(text: &str) -> std::result::Result<(), TestCaseError> {
        let theirs = serde_json::from_str::<serde_json::Value>(text);
        match (parse(text), theirs) {
            (Ok(ours), Ok(theirs)) => {
                // `Debug` tells `1` from `1.0`, and the order of keys.
                prop_assert_eq!(
                    format!("{ours:?}"),
                    format!("{:?}", value_of_serde(theirs)),
                    "{}",
                    text
                );
            }
            (
                Err(Error::Parse {
                    line,
                    span,
                    message,
                    ..
                }),
                Err(theirs),
            ) => {
                let at = span.start;
                // A file without a `\n` has its lines end in `\r`.
                let line_break = if text.contains('\n') { '\n' } else { '\r' };
                prop_assert_eq!(text[..at].matches(line_break).count() + 1, line as usize);
                if message == "unterminated string literal" {
                    prop_assert_eq!(at, text.len(), "{}: {}", text, message);
                    return Ok(());
                }
                // Everything in front of the fault may begin a document.
                let before = serde_json::from_str::<serde_json::Value>(&text[..at]);
                prop_assert!(
                    before.as_ref().err().is_none_or(serde_json::Error::is_eof),
                    "{text:?}: {message} at {at}, but {before:?}"
                );
                // `serde_json` stops there too, or further on in the same
                // word, number or escape.
                let line_start = text
                    .split_inclusive('\n')
                    .take(theirs.line() - 1)
                    .map(str::len)
                    .sum::<usize>();
                let stop = (line_start + theirs.column()).min(text.len());
                prop_assert!(
                    stop + 1 >= at,
                    "{text:?}: {message} at {at}, theirs {theirs}"
                );
                let between = text.as_bytes().get(at + 1..stop).unwrap_or_default();
                let in_one_token = !between.iter().any(|b| b" \t\r\n{}[]:,\"".contains(b));
                let in_a_word = message.starts_with("expected '") || message == INVALID_ESCAPE;
                prop_assert!(
                    in_one_token || (in_a_word && between.len() < 6),
                    "{text:?}: {message} at {at}, theirs {theirs}"
                );
            }
            (ours, theirs) => {
                prop_assert!(false, "{text:?}: {ours:?}, theirs {theirs:?}");
            }
        }
        Ok(())
    }

    /// The text of a JSON value, in any spelling JSON has for it.
    fn document() -> impl Strategy<Value = String> {
        let blank = || prop_oneof![4 => Just(""), 1 => "[ \t\r\n]{1,3}".prop_map(|s| &*s.leak())];
        let string = || {
            let part = prop_oneof![
                4 => "[a-cé😀/ '{}:,\u{7f}\u{2028}]{0,9}",
                1 => r#"\\["\\/bfnrt]"#,
                1 => r"\\u[0-9a-cA-CeEfF][0-9a-fA-F]{3}"
                    .prop_filter("no half of a pair", |s| !s[2..].starts_with(['d', 'D'])),
                1 => r"\\u[dD][89abAB][0-9a-f]{2}\\u[dD][c-fC-F][0-9A-F]{2}",
            ];
            proptest::collection::vec(part, 0..4)
                .prop_map(|parts| format!("\"{}\"", parts.concat()))
        };
        let number = r"-?(0|[1-9][0-9]{0,24})(\.[0-9]{1,20})?([eE][+-]?[0-9]{1,3})?";
        let scalar = prop_oneof![
            Just("null".to_owned()),
            Just("true".to_owned()),
            Just("false".to_owned()),
            number,
            string(),
        ];
        scalar.prop_recursive(5, 60, 8, move |inner| {
            let item = (blank(), inner, blank()).prop_map(|(a, v, b)| format!("{a}{v}{b}"));
            // Few enough keys that one comes twice now and then.
            let key = prop_oneof![1 => "\"[ab]?\"", 1 => string()];
            let member = (blank(), key, blank(), item.clone())
                .prop_map(|(a, key, b, value)| format!("{a}{key}{b}:{value}"));
            prop_oneof![
                (blank(), proptest::collection::vec(item, 0..8))
                    .prop_map(|(blank, items)| format!("[{blank}{}]", items.join(","))),
                (blank(), proptest::collection::vec(member, 0..8))
                    .prop_map(|(blank, members)| format!("{{{blank}{}}}", members.join(","))),
            ]
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2_000))]

        #[test]
        fn a_document_reads_as_serde_json_reads_it(text in document()) {
            prop_assert!(parse(&text).is_ok(), "{text:?}");
            agrees_with_serde(&text)?;
        }

        #[test]
        fn a_document_with_a_mistake_is_taken_or_refused_as_by_serde_json(
            text in document(),
            at in any::<prop::sample::Index>(),
            length in 0usize..3,
            put in prop_oneof![
                Just(String::new()),
                "[]\\[{}:,\"\\\\0-9eE.+\\-tfnud \n\u{1}é]{1,2}",
            ],
        ) {
            let mut chars: Vec<char> = text.chars().collect();
            let at = at.index(chars.len() + 1);
            let end = (at + length).min(chars.len());
            chars.splice(at..end, put.chars());
            agrees_with_serde(&chars.into_iter().collect::<String>())?;
        }

        #[test]
        fn one_value_read_alone_is_that_of_the_whole_document(
            text in document(),
            extra in "(/([ab]|[0-9]|01|-|~0)){0,3}",
        ) {
            let doc = || Json.parse(text.as_bytes()).unwrap();
            let whole = doc();
            let pointers = crate::enumerate_pointers(&whole).map(|(pointer, _)| pointer);
            for pointer in pointers.chain([Pointer::parse(&extra).unwrap()]) {
                let expected = pointer.resolve(whole.value());
                // Each from a document whose tree nobody asked for.
                let (alone, outline) = (doc(), doc());
                let (alone, outline) = (alone.value_at(&pointer), outline.outline_at(&pointer));
                let Ok(expected) = expected else {
                    prop_assert!(alone.is_err() && outline.is_err(), "{text}: {pointer:?}");
                    continue;
                };
                let alone = alone.unwrap();
                prop_assert_eq!(alone.as_ref(), expected);
                let outline = outline.unwrap();
                match (&*outline, expected) {
                    (Value::Map(outline), Value::Map(expected)) => {
                        prop_assert!(outline.keys().eq(expected.keys()));
                    }
                    (Value::Array(outline), Value::Array(expected)) => {
                        prop_assert_eq!(outline.len(), expected.len());
                    }
                    (outline, expected) => prop_assert!(outline == expected, "{outline:?}"),
                }
            }
        }

        #[test]
        fn a_document_cut_short_is_refused(text in document(), at in any::<prop::sample::Index>()) {
            let cut = text.floor_char_boundary(at.index(text.len() + 1));
            agrees_with_serde(&text[..cut])?;
        }
    }

    /// `(line, col, message)` of the error `text` is refused with.
    fn refusal(text: &str) -> (u32, u32, String) {
        match parse(text).expect_err(text) {
            Error::Parse {
                line, col, message, ..
            } => (line, col, message),
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn a_refusal_names_the_place_of_the_mistake() {
        for (text, line, col, message) in [
            ("", 1, 1, NO_VALUE),
            (" \n ", 2, 2, NO_VALUE),
            ("[1,]", 1, 4, "expected JSON value (object, array, scalar)"),
            ("{\"a\":1,}", 1, 8, "expected string key in object"),
            ("{\"a\" 1}", 1, 6, "expected ':' after object key"),
            ("{\"a\":1 \"b\"}", 1, 8, "expected ',' or '}' in object"),
            ("[1\n 2]", 2, 2, "expected ',' or ']' in array"),
            ("[trux]", 1, 2, "expected 'true' or 'false'"),
            ("[nul]", 1, 2, "expected 'null'"),
            ("{} {}", 1, 4, "trailing characters"),
            ("[01]", 1, 3, INVALID_NUMBER),
            ("[1.]", 1, 4, INVALID_NUMBER),
            ("[-]", 1, 3, INVALID_NUMBER),
            ("[1e+]", 1, 5, INVALID_NUMBER),
            ("[\"\\x\"]", 1, 4, INVALID_ESCAPE),
            ("[\"\\u00g0\"]", 1, 7, INVALID_ESCAPE),
            ("[\"a", 1, 4, "unterminated string literal"),
            ("[1,", 1, 4, "unexpected EOF while parsing value"),
            (
                "[1, // one\n2]",
                1,
                5,
                "comments are not valid JSON; JSONC is not supported",
            ),
        ] {
            assert_eq!(refusal(text), (line, col, message.to_owned()), "{text:?}");
        }
    }

    #[test]
    fn half_of_a_surrogate_pair_is_refused() {
        for text in [
            r#""\udc00""#,
            r#""\ud800""#,
            r#""\ud800x""#,
            r#""\ud800\n""#,
            r#""\ud800\u0041""#,
            r#""\ud800\ud800""#,
        ] {
            let (.., message) = refusal(text);
            assert!(message.contains("hex escape"), "{text}: {message}");
        }
        assert_eq!(
            parse(r#""\uD83D\uDE00""#).unwrap(),
            Value::String("😀".into())
        );
    }

    #[test]
    fn nesting_has_a_limit() {
        let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(parse(&nested(MAX_DEPTH)).is_ok());
        assert_eq!(
            refusal(&nested(MAX_DEPTH + 1)),
            (1, 128, "recursion limit exceeded".to_owned())
        );
    }

    #[test]
    fn a_byte_order_mark_may_open_the_text() {
        assert_eq!(
            parse("\u{feff}[1]").unwrap(),
            Value::Array(vec![Value::Int(1)])
        );
        assert!(parse("[\u{feff}1]").is_err());
    }

    #[test]
    fn plain_len_stops_at_each_byte_a_string_cannot_hold_as_it_is() {
        for stop in [b'"', b'\\', 0, 0x1f, b'\n'] {
            for at in 0..20 {
                let mut text = vec![0xFF_u8; 24];
                text[at] = stop;
                assert_eq!(plain_len(&text), at, "{stop:#x}");
                assert_eq!(plain_len(&text[..at]), at);
            }
        }
        let plain: Vec<u8> = (0x20..=0xFF)
            .filter(|b| !matches!(b, b'"' | b'\\'))
            .collect();
        assert_eq!(plain_len(&plain), plain.len());
    }
}
