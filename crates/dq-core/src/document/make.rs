//! Values made from a [`NodeTable`] and the text it is of: the whole
//! document or one node of it, as a [`Value`] or as the value of an engine.
//!
//! Only the table of a reader that leaves the values to this module can be
//! asked, which are dq's own of JSON, YAML and TOML.

use std::borrow::Cow;

use super::Value;
use super::nodes::{Kind, Node, NodeId, NodeTable, Syntax};
use crate::Map;
use crate::parsers::{toml_read, yaml_read};

/// A type a document is made into: [`Value`], or that of an engine.
pub trait FromNodes: Sized {
    /// From `null`, a boolean or a number.
    fn scalar(value: Value) -> Self;

    /// From a string.
    fn string(text: Cow<'_, str>) -> Self;

    /// From the items of an array.
    fn array(items: Vec<Self>) -> Self;

    /// From the members of an object, `len` of them, in the order of the
    /// text. Of a key given twice the last value counts, at the place of
    /// the first.
    fn object<'a>(len: usize, members: impl Iterator<Item = (Cow<'a, str>, Self)>) -> Self;
}

impl FromNodes for Value {
    fn scalar(value: Value) -> Self {
        value
    }

    fn string(text: Cow<'_, str>) -> Self {
        Self::String(text.into_owned())
    }

    fn array(items: Vec<Self>) -> Self {
        Self::Array(items)
    }

    fn object<'a>(len: usize, members: impl Iterator<Item = (Cow<'a, str>, Self)>) -> Self {
        let mut map = Map::with_capacity(len);
        for (key, value) in members {
            map.insert(key.into_owned(), value);
        }
        Self::Map(map)
    }
}

/// The node of the whole document in its table.
pub(crate) const ROOT: NodeId = 0;

/// The value of the node `id` of `nodes`, the table of `source`.
pub(crate) fn value_of<T: FromNodes>(nodes: &NodeTable, id: NodeId, source: &[u8]) -> T {
    Maker::new(nodes, source).value(id, usize::MAX)
}

/// [`value_of`], a container holding `null` for each of its members.
pub(crate) fn outline_of(nodes: &NodeTable, id: NodeId, source: &[u8]) -> Value {
    Maker::new(nodes, source).value(id, 1)
}

struct Maker<'a> {
    nodes: &'a NodeTable,
    source: &'a [u8],
    /// [`NodeTable::has_respelled_keys`], asked once and not for every key.
    has_respelled_keys: bool,
}

impl<'a> Maker<'a> {
    fn new(nodes: &'a NodeTable, source: &'a [u8]) -> Self {
        Self {
            nodes,
            source,
            has_respelled_keys: nodes.has_respelled_keys(),
        }
    }

    /// The value of the node `id`, down to the nodes `levels` below it.
    fn value<T: FromNodes>(&self, id: NodeId, levels: usize) -> T {
        // A YAML file of comments alone has no node and is null.
        if self.nodes.is_empty() {
            return T::scalar(Value::Null);
        }
        self.make(id, levels)
    }

    /// [`Maker::value`] of a node that is there.
    fn make<T: FromNodes>(&self, id: NodeId, levels: usize) -> T {
        if levels == 0 {
            return T::scalar(Value::Null);
        }
        let node = self.nodes.node(id);
        match node.kind {
            Kind::Null => T::scalar(Value::Null),
            Kind::True => T::scalar(Value::Bool(true)),
            Kind::False => T::scalar(Value::Bool(false)),
            Kind::Number => T::scalar(self.number(node)),
            Kind::Plain | Kind::Block => self.yaml_scalar(id),
            Kind::Scalar => {
                let date = toml_read::date(literal_of(node, self.source));
                T::string(date.unwrap_or_default().into())
            }
            Kind::String | Kind::Key => T::string(self.nodes.string_at(node, self.source)),
            Kind::Array => {
                let mut items = Vec::with_capacity(self.nodes.children(id).count());
                items.extend(
                    self.nodes
                        .children(id)
                        .map(|item| self.make(item, levels - 1)),
                );
                T::array(items)
            }
            Kind::Object => T::object(
                self.nodes.children(id).count(),
                self.nodes.children(id).map(|member| {
                    let key = self.key(self.nodes.node(member - 1));
                    (key, self.make(member, levels - 1))
                }),
            ),
        }
    }

    /// The value of a scalar that only YAML has, kept out of [`Maker::make`],
    /// the path of every JSON node.
    #[inline(never)]
    fn yaml_scalar<T: FromNodes>(&self, id: NodeId) -> T {
        let node = self.nodes.node(id);
        if node.kind == Kind::Block {
            let text = yaml_read::block_text(self.nodes, id, self.source);
            return T::string(Cow::Owned(text));
        }
        let literal = literal_of(node, self.source);
        match yaml_read::plain_value(literal) {
            Some(value) => T::scalar(value),
            None => T::string(Cow::Borrowed(literal)),
        }
    }

    /// The key a value has for the key `node`.
    fn key(&self, node: &Node) -> Cow<'a, str> {
        if self.has_respelled_keys && node.is_plain() {
            return self.respelled_key(node);
        }
        self.nodes.string_at(node, self.source)
    }

    fn number(&self, node: &Node) -> Value {
        let literal = literal_of(node, self.source);
        match self.nodes.syntax() {
            Syntax::Json => number(literal),
            // The reader let only numbers pass.
            Syntax::Toml => toml_read::number(literal).unwrap_or(Value::Null),
            // The reader makes the value itself.
            Syntax::Hcl => Value::Null,
        }
    }

    #[inline(never)]
    fn respelled_key(&self, node: &Node) -> Cow<'a, str> {
        let literal = literal_of(node, self.source);
        match yaml_read::plain_value(literal) {
            Some(value) => yaml_read::key_text(value),
            None => Cow::Borrowed(literal),
        }
    }
}

/// The number `literal` spells. One that stays a literal, as no `f64` has
/// all its digits, has its exponent as `e+2`, however it is written: two
/// spellings of a number are one value.
fn number(literal: &str) -> Value {
    match Value::from_number_literal(literal) {
        Some(Value::BigFloat(_)) | None => {
            let spelled = match literal.split_once(['e', 'E']) {
                Some((digits, power)) if power.starts_with(['+', '-']) => {
                    format!("{digits}e{power}")
                }
                Some((digits, power)) => format!("{digits}e+{power}"),
                None => literal.to_owned(),
            };
            Value::BigFloat(spelled)
        }
        Some(number) => number,
    }
}

/// The text of the string or key `node` of `source`, a text of JSON or YAML:
/// see [`NodeTable::string_at`].
#[inline]
pub(crate) fn string_at<'a>(node: &Node, source: &'a [u8]) -> Cow<'a, str> {
    let literal = literal_of(node, source);
    if node.is_plain() {
        return Cow::Borrowed(literal);
    }
    unquote(literal, node.is_escaped())
}

/// How the scalar or key `node` is spelled in `source`.
#[inline]
pub(crate) fn literal_of<'a>(node: &Node, source: &'a [u8]) -> &'a str {
    let literal = source.get(node.range()).unwrap_or_default();
    // The text a table is of is UTF-8.
    std::str::from_utf8(literal).unwrap_or_default()
}

/// What the string literal `literal` stands for, in its quotes. Whether an
/// escape is one of the format is for its reader to check: this knows those
/// of JSON, YAML and TOML, and none means one thing here and another there.
#[inline]
pub(crate) fn unquote(literal: &str, escaped: bool) -> Cow<'_, str> {
    let inner = literal
        .get(1..literal.len().saturating_sub(1))
        .unwrap_or_default();
    if !escaped {
        return Cow::Borrowed(inner);
    }
    if literal.starts_with('\'') {
        return Cow::Owned(inner.replace("''", "'"));
    }
    Cow::Owned(unescaped(inner))
}

/// `inner`, what is in the double quotes of a string, without escapes.
pub(crate) fn unescaped(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut rest = inner;
    while let Some((plain, escape)) = rest.split_once('\\') {
        out.push_str(plain);
        let mut after = escape.chars();
        match after.next() {
            Some('0') => out.push('\0'),
            Some('a') => out.push('\u{7}'),
            Some('b') => out.push('\u{8}'),
            Some('e') => out.push('\u{1b}'),
            Some('f') => out.push('\u{c}'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('v') => out.push('\u{b}'),
            Some('N') => out.push('\u{85}'),
            Some('_') => out.push('\u{a0}'),
            Some('L') => out.push('\u{2028}'),
            Some('P') => out.push('\u{2029}'),
            Some('u') => {
                let (character, past) = utf16_escape(escape);
                out.push(character);
                rest = escape.get(past..).unwrap_or_default();
                continue;
            }
            Some(digits @ ('x' | 'U')) => {
                let past = if digits == 'x' { 3 } else { 9 };
                let code = escape
                    .get(1..past)
                    .and_then(|code| u32::from_str_radix(code, 16).ok());
                out.push(
                    code.and_then(char::from_u32)
                        .unwrap_or(char::REPLACEMENT_CHARACTER),
                );
                rest = escape.get(past..).unwrap_or_default();
                continue;
            }
            // TOML: a line break, and all the blanks up to the next text.
            Some(' ' | '\t' | '\r' | '\n') if ends_line(escape) => {
                rest = escape.trim_start_matches([' ', '\t', '\r', '\n']);
                continue;
            }
            // `"`, `\`, `/` and a blank stand for themselves.
            Some(c) => out.push(c),
            None => {}
        }
        rest = after.as_str();
    }
    out.push_str(rest);
    out
}

/// Whether nothing but blanks is on the line before its end.
fn ends_line(text: &str) -> bool {
    text.trim_start_matches([' ', '\t'])
        .starts_with(['\r', '\n'])
}

/// The character the escape `uXXXX` at the start of `escape` stands for,
/// with the `\uXXXX` behind it when the two are a surrogate pair, and how
/// many bytes it takes.
fn utf16_escape(escape: &str) -> (char, usize) {
    let code = |digits: Option<&str>| digits.and_then(|code| u16::from_str_radix(code, 16).ok());
    let units = [code(escape.get(1..5)), code(escape.get(7..11))];
    let is_pair = matches!(units[0], Some(0xD800..=0xDBFF));
    let units = units.into_iter().take(1 + usize::from(is_pair)).flatten();
    let character = char::decode_utf16(units)
        .next()
        .and_then(std::result::Result::ok)
        .unwrap_or(char::REPLACEMENT_CHARACTER);
    (character, if is_pair { 11 } else { 5 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_literal_is_unquoted_with_its_escapes() {
        for (literal, text) in [
            (r#""a""#, "a"),
            (r#""\"\\\/\b\f\n\r\t""#, "\"\\/\u{8}\u{c}\n\r\t"),
            (
                r#""\0\a\e\v\ \N\_\L\P""#,
                "\0\u{7}\u{1b}\u{b} \u{85}\u{a0}\u{2028}\u{2029}",
            ),
            (r#""\x41\u00e9\U0001F600z""#, "Aé😀z"),
            (r#""\ud83d\ude00z""#, "😀z"),
            ("\"a\\ \t\r\n\n b\\ c\"", "ab c"),
            ("'it''s \\n'", "it's \\n"),
            ("''", ""),
        ] {
            assert_eq!(unquote(literal, true), text, "{literal}");
        }
        assert!(matches!(unquote("'a'", false), Cow::Borrowed("a")));
    }

    #[test]
    fn two_spellings_of_a_number_are_one_value() {
        assert_eq!(number("1.5"), Value::Float(1.5));
        assert_eq!(number("1E400"), Value::BigFloat("1e+400".to_owned()));
        assert_eq!(number("1e+400"), number("1E400"));
        assert_eq!(number("1e-400"), Value::BigFloat("1e-400".to_owned()));
    }
}
