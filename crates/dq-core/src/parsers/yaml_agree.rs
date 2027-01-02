//! Whether `serde_norway` reads a YAML text as dq's own reader did, told
//! while it reads: neither makes a value tree.
//!
//! dq writes no YAML that only its own reader reads as it should, and the
//! two have no code in common.

use std::fmt;

use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};

use super::yaml_numbers::plain_value;
use super::yaml_read::block_text;
use crate::Value;
use crate::document::bom_end;
use crate::document::make::{ROOT, string_at};
use crate::document::nodes::{Kind, NodeId, NodeTable};

/// Whether `serde_norway` reads `bytes` as `nodes`, the table of
/// [`super::yaml_read`], has it. A `false` says that it does not, or that
/// this cannot tell.
pub(crate) fn library_agrees(bytes: &[u8], nodes: &NodeTable) -> bool {
    let Ok(text) = std::str::from_utf8(&bytes[bom_end(bytes)..]) else {
        return false;
    };
    let roots: Vec<NodeId> = match nodes.yaml_notes().map(|notes| notes.documents.len()) {
        None | Some(0) => return false,
        Some(1) => vec![ROOT],
        Some(_) => nodes.children(ROOT).collect(),
    };
    let mut roots = roots.into_iter();
    let all_agree = serde_norway::Deserializer::from_str(text).all(|document| {
        roots.next().is_some_and(|id| {
            let read = Read { nodes, bytes, id }.deserialize(document);
            read.inspect_err(|err| tracing::debug!(%err, "serde_norway reads the text otherwise"))
                .is_ok()
        })
    });
    all_agree && roots.next().is_none()
}

/// Reads one node, which fails when it is not the node `id`.
#[derive(Clone, Copy)]
struct Read<'a> {
    nodes: &'a NodeTable,
    bytes: &'a [u8],
    id: NodeId,
}

impl Read<'_> {
    fn agrees<E: de::Error>(self, agrees: bool) -> Result<(), E> {
        if agrees {
            return Ok(());
        }
        let at = self.nodes.node(self.id).start;
        Err(E::custom(format!("another node at byte {at}")))
    }

    /// What the scalar is when it is no string, with its text.
    fn typed(self) -> Option<Value> {
        let node = self.nodes.node(self.id);
        match node.kind {
            Kind::Null => Some(Value::Null),
            Kind::Plain | Kind::Key if node.is_plain() => plain_value(&string_at(node, self.bytes)),
            _ => None,
        }
    }

    /// Whether the scalar is an integer that is `n` in decimal.
    fn is_integer(self, n: impl Into<i128> + fmt::Display) -> bool {
        match self.typed() {
            Some(Value::Int(i)) => i128::from(i) == n.into(),
            Some(Value::BigInt(digits)) => digits == n.to_string(),
            _ => false,
        }
    }
}

impl<'de> DeserializeSeed<'de> for Read<'_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

/// A tag comes as an enum, which has no method here: it fails, and a text
/// with one is none that dq's own reader takes.
impl<'de> Visitor<'de> for Read<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("the node dq read")
    }

    fn visit_bool<E: de::Error>(self, b: bool) -> Result<(), E> {
        self.agrees(self.typed() == Some(Value::Bool(b)))
    }

    fn visit_i64<E: de::Error>(self, i: i64) -> Result<(), E> {
        self.agrees(self.is_integer(i))
    }

    fn visit_u64<E: de::Error>(self, u: u64) -> Result<(), E> {
        self.agrees(self.is_integer(u))
    }

    fn visit_i128<E: de::Error>(self, i: i128) -> Result<(), E> {
        self.agrees(self.is_integer(i))
    }

    fn visit_u128<E: de::Error>(self, u: u128) -> Result<(), E> {
        let typed = self.typed();
        self.agrees(matches!(typed, Some(Value::BigInt(digits)) if digits == u.to_string()))
    }

    fn visit_f64<E: de::Error>(self, f: f64) -> Result<(), E> {
        self.agrees(match self.typed() {
            Some(Value::Float(g)) => g.to_bits() == f.to_bits(),
            // A number no `f64` holds, which it reads as the nearest.
            Some(Value::BigFloat(_) | Value::BigInt(_)) => {
                let literal = string_at(self.nodes.node(self.id), self.bytes);
                let nearest = literal.parse::<serde_norway::Number>().ok();
                let nearest = nearest.filter(serde_norway::Number::is_f64);
                nearest
                    .and_then(|number| number.as_f64())
                    .is_some_and(|g| g.to_bits() == f.to_bits())
            }
            _ => false,
        })
    }

    fn visit_str<E: de::Error>(self, s: &str) -> Result<(), E> {
        let node = self.nodes.node(self.id);
        self.agrees(match node.kind {
            Kind::Block => block_text(self.nodes, self.id, self.bytes) == s,
            Kind::String | Kind::Plain | Kind::Key => {
                string_at(node, self.bytes) == s
                    // A number past `f64` is a string to it.
                    && matches!(self.typed(), None | Some(Value::BigInt(_) | Value::BigFloat(_)))
            }
            _ => false,
        })
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        self.agrees(self.typed() == Some(Value::Null))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut data: A) -> Result<(), A::Error> {
        self.agrees(self.nodes.node(self.id).kind == Kind::Array)?;
        for id in self.nodes.children(self.id) {
            let item = data.next_element_seed(Read { id, ..self })?;
            self.agrees(item.is_some())?;
        }
        let is_end = data.next_element::<de::IgnoredAny>()?.is_none();
        self.agrees(is_end)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut data: A) -> Result<(), A::Error> {
        self.agrees(self.nodes.node(self.id).kind == Kind::Object)?;
        for id in self.nodes.children(self.id) {
            let key = data.next_key_seed(Read { id: id - 1, ..self })?;
            self.agrees(key.is_some())?;
            data.next_value_seed(Read { id, ..self })?;
        }
        let is_end = data.next_key::<de::IgnoredAny>()?.is_none();
        self.agrees(is_end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsers::yaml_read::read;

    const TEXT: &str = "a: [1, x, {b: null}]\n1.5: 'it''s'\nc: |\n  é\n\nd: 123456789012345678901\n\
                        e: 0.12345678901234567890123\nf: -7\n";

    #[test]
    fn the_library_agrees_on_what_it_reads_the_same() {
        for text in [
            TEXT,
            "a: 1\n---\n- 2\n---\n",
            "\u{feff}a: 18446744073709551615\nb: 0xFF\nc: 1e999\n",
            "true: yes\n~: .inf\n",
        ] {
            let nodes = read(text.as_bytes()).expect("dq reads it");
            assert!(library_agrees(text.as_bytes(), &nodes), "{text}");
        }
    }

    #[test]
    fn the_library_disagrees_on_another_text() {
        let nodes = read(TEXT.as_bytes()).expect("dq reads it");
        // Of the same length, so every place is in both.
        for (from, to) in [
            ("1,", "2,"),
            ("x", "y"),
            ("null", "true"),
            ("1.5", "1.6"),
            ("''s", "''t"),
            ("  é", "  я"),
            ("901\n", "902\n"),
            ("0.12345", "0.12346"),
            ("-7", "+7"),
            ("[1, x, {b: null}]", "[1, x, [b, null]]"),
            ("[1, x, {b: null}]", "[1,           x ]"),
            ("f: -7\n", "     \n"),
        ] {
            let other = TEXT.replacen(from, to, 1);
            assert_eq!(other.len(), TEXT.len(), "{from}");
            // The places are those of `text`, the library reads `other`.
            let agrees = serde_norway::Deserializer::from_str(&other).all(|document| {
                let bytes = TEXT.as_bytes();
                let id = ROOT;
                let nodes = &nodes;
                Read { nodes, bytes, id }.deserialize(document).is_ok()
            });
            assert!(!agrees, "{from} -> {to}");
        }
    }
}
