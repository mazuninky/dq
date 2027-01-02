//! Reading TOML: one pass over the text fills a [`NodeTable`], and values
//! are made from the table ([`crate::document::make`]), all of them or
//! one.
//!
//! [`read`] gives up, without a reason, at every mistake and at what is rare:
//! a dotted key that goes on under `[[a]]`, or in an inline table after
//! another key (`{a.b = 1, c = 2, a.d = 3}`). The parser of `toml_edit` then
//! reads the text from the start ([`super::toml`]), so there is one source of
//! refusals, and nothing here is taken that it would refuse: a build with
//! debug assertions reads every text both ways and fails where they differ
//! ([`super::toml_check`]).
//!
//! # The order of the tree
//!
//! A table of TOML is written in pieces that may lie anywhere: `[a.b]`, then
//! `[c]`, then `[a]`. They are put together by an [`Assembly`].
//!
//! Tables are in the order `toml_edit` has: one is behind what its parent
//! held when its name first came up, and a table whose own `[header]` comes
//! after those of its children moves to the end at that header.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::document::make;
use crate::document::nodes::assembly::{Assembly, Content, GroupId, PieceId};
use crate::document::nodes::{ESCAPED, FLOW, Kind, Node, NodeId, NodeTable, Syntax};
use crate::document::spans::{SpanContext, ValueSpan};
use crate::document::{Value, bom_end};

/// How deep inline collections may nest, and how many keys a dotted key may
/// have: `toml_edit` refuses more.
const MAX_DEPTH: usize = 80;

/// From this many keys on those of a table are in an index; below it looking
/// at every key is as fast.
const INDEXED_FROM: u32 = 16;

const ROOT: GroupId = 0;
/// What is under a key that has a value and no table.
const NO_PIECE: PieceId = PieceId::MAX;

/// The nodes of the TOML text `bytes`; `None` when this reader does not take
/// it, whether the text is at fault or not.
pub(crate) fn read(bytes: &[u8]) -> Option<NodeTable> {
    NodeTable::check_len(bytes.len()).ok()?;
    let nodes = nodes_of(std::str::from_utf8(bytes).ok()?)?;
    #[cfg(debug_assertions)]
    super::toml_check::check(bytes, &nodes);
    Some(nodes)
}

fn nodes_of(text: &str) -> Option<NodeTable> {
    let mut reader = Reader {
        text,
        bytes: text.as_bytes(),
        at: bom_end(text.as_bytes()),
        depth: 0,
        // Memory that is not written to costs nothing.
        parts: Assembly::new(Syntax::Toml, text.len() / 8 + 1),
        tables: Vec::new(),
        index: HashMap::new(),
        path: Vec::new(),
    };
    reader.new_table(TableKind::Explicit);
    if reader.document().is_none() {
        tracing::debug!(at = reader.at, "toml_edit reads the text");
        return None;
    }
    reader.into_table()
}

/// A table written with headers or dotted keys, or an array of such tables.
#[derive(Debug, Clone, Copy)]
struct Table {
    kind: TableKind,
    /// How many keys it has; none are counted in an array.
    keys: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TableKind {
    /// A table that only the headers of its children name: a header of its
    /// own may follow.
    Implicit,
    /// A table made by dotted keys, which no header may name.
    Dotted,
    /// The root, or a table with a header.
    Explicit,
    /// An array of tables, which are all its pieces.
    List,
}

/// What is under a key.
#[derive(Debug, Clone, Copy)]
enum Found {
    Value,
    Table { piece: PieceId, id: GroupId },
}

/// A key as the text has it.
#[derive(Debug, Clone, Copy)]
struct Key {
    start: usize,
    end: usize,
    escaped: bool,
}

/// An inline table being read.
struct Inline<'a> {
    id: NodeId,
    /// How many keys it has.
    keys: u32,
    /// The keys of the tables made by dotted keys in it, each with its table,
    /// and its own once they are many.
    seen: HashSet<(NodeId, Cow<'a, str>)>,
    /// The keys of the tables that the dots of the last key led through, each
    /// table behind its key.
    open: Vec<NodeId>,
}

struct Reader<'a> {
    text: &'a str,
    bytes: &'a [u8],
    /// The byte to read next.
    at: usize,
    /// How many inline collections are open.
    depth: usize,
    /// The nodes, and which make up each table.
    parts: Assembly,
    /// What is known of each group of `parts`.
    tables: Vec<Table>,
    /// What is under each key of the groups that have many: the piece of a
    /// table, [`NO_PIECE`] for a value.
    index: HashMap<(GroupId, Cow<'a, str>), PieceId>,
    /// The keys of the header or the dotted key read last.
    path: Vec<Key>,
}

impl<'a> Reader<'a> {
    // ---- lines -----------------------------------------------------------

    fn document(&mut self) -> Option<()> {
        let mut current = ROOT;
        loop {
            self.past_blanks();
            match self.peek() {
                None => return Some(()),
                Some(b'#' | b'\r' | b'\n') => {}
                Some(b'[') => current = self.header()?,
                Some(_) => self.entry(current)?,
            }
            self.line_end()?;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    /// Goes past `expected` if it comes next.
    fn take(&mut self, expected: u8) -> bool {
        let is_next = self.peek() == Some(expected);
        self.at += usize::from(is_next);
        is_next
    }

    fn past_blanks(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.at += 1;
        }
    }

    /// The end of a line: blanks, a comment, and the line break or the end of
    /// the text.
    fn line_end(&mut self) -> Option<()> {
        self.past_blanks();
        self.past_comment()?;
        (self.at == self.bytes.len() || self.take_line_break()).then_some(())
    }

    fn take_line_break(&mut self) -> bool {
        let length = match &self.bytes[self.at..] {
            [b'\n', ..] => 1,
            [b'\r', b'\n', ..] => 2,
            _ => return false,
        };
        self.at += length;
        true
    }

    fn past_comment(&mut self) -> Option<()> {
        if self.peek() != Some(b'#') {
            return Some(());
        }
        let rest = &self.bytes[self.at..];
        let length = rest.iter().position(|&b| is_control(b));
        self.at += length.unwrap_or(rest.len());
        matches!(self.peek(), None | Some(b'\r' | b'\n')).then_some(())
    }

    /// Past the blanks, comments and line breaks between the parts of an
    /// inline collection; what comes next.
    fn past_gap(&mut self) -> Option<u8> {
        loop {
            self.past_blanks();
            self.past_comment()?;
            if !self.take_line_break() {
                return self.peek();
            }
        }
    }

    // ---- keys ------------------------------------------------------------

    /// One key, bare or in quotes.
    fn key(&mut self) -> Option<Key> {
        let start = self.at;
        let escaped = match self.peek()? {
            quote @ (b'"' | b'\'') => {
                if self.is_multiline(quote) {
                    return None;
                }
                self.string(quote)?
            }
            _ => {
                let is_bare = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
                let rest = &self.bytes[start..];
                let length = rest.iter().position(|&b| !is_bare(b));
                self.at += length.unwrap_or(rest.len());
                if self.at == start {
                    return None;
                }
                false
            }
        };
        Some(Key {
            start,
            end: self.at,
            escaped,
        })
    }

    /// Keys with dots between them, put into `path`, and the blanks behind.
    fn dotted_key(&mut self) -> Option<()> {
        self.path.clear();
        loop {
            self.past_blanks();
            let key = self.key()?;
            self.path.push(key);
            if self.path.len() > MAX_DEPTH {
                return None;
            }
            self.past_blanks();
            if !self.take(b'.') {
                return Some(());
            }
        }
    }

    fn text_of(&self, key: Key) -> Cow<'a, str> {
        unquote(&self.text[key.start..key.end], key.escaped)
    }

    fn key_node(&mut self, key: Key) -> NodeId {
        self.parts
            .nodes
            .source_node(Kind::Key, key.start, key.end, key.escaped);
        self.parts.nodes.len() - 1
    }

    // ---- tables ----------------------------------------------------------

    /// `[a.b]` or `[[a.b]]`; the table it begins.
    fn header(&mut self) -> Option<GroupId> {
        self.at += 1;
        let is_list = self.take(b'[');
        self.dotted_key()?;
        if !self.take(b']') || (is_list && !self.take(b']')) {
            return None;
        }
        let (parent, key, text) = self.descend(ROOT, false)?;
        let found = self.find(parent, &text);
        if is_list {
            let list = match found {
                None => self.add_table(parent, key, text, TableKind::List),
                Some(Found::Table { id, .. }) if self.kind(id) == TableKind::List => id,
                Some(_) => return None,
            };
            let item = self.new_table(TableKind::Explicit);
            self.parts.add(list, Content::Item { id: item });
            return Some(item);
        }
        match found {
            None => Some(self.add_table(parent, key, text, TableKind::Explicit)),
            Some(Found::Table { piece, id }) if self.kind(id) == TableKind::Implicit => {
                self.tables[id as usize].kind = TableKind::Explicit;
                let piece = self.parts.move_to_end(parent, piece);
                if self.tables[parent as usize].keys >= INDEXED_FROM {
                    self.index.insert((parent, text), piece);
                }
                Some(id)
            }
            Some(_) => None,
        }
    }

    /// `a.b = value` in the table `current`.
    fn entry(&mut self, current: GroupId) -> Option<()> {
        self.dotted_key()?;
        if !self.take(b'=') {
            return None;
        }
        self.past_blanks();
        let (parent, key, text) = self.descend(current, true)?;
        if self.find(parent, &text).is_some() {
            return None;
        }
        let start = self.key_node(key);
        self.value(false)?;
        self.parts.add_entries(parent, start);
        self.note_key(parent, text, NO_PIECE);
        Some(())
    }

    /// The group that all the keys of `path` but the last lead to from
    /// `group` on, made where it is not there, and the last key. `dotted`
    /// tells the keys of an entry from those of a header.
    fn descend(
        &mut self,
        mut group: GroupId,
        dotted: bool,
    ) -> Option<(GroupId, Key, Cow<'a, str>)> {
        let last = self.path.len() - 1;
        for at in 0..last {
            let key = self.path[at];
            let text = self.text_of(key);
            group = match self.find(group, &text) {
                None => {
                    let kind = if dotted {
                        TableKind::Dotted
                    } else {
                        TableKind::Implicit
                    };
                    self.add_table(group, key, text, kind)
                }
                Some(Found::Value) => return None,
                Some(Found::Table { id, .. }) => match self.kind(id) {
                    TableKind::Explicit | TableKind::List if dotted => return None,
                    TableKind::List => self.last_item(id)?,
                    TableKind::Implicit if dotted => {
                        self.tables[id as usize].kind = TableKind::Dotted;
                        id
                    }
                    _ => id,
                },
            };
        }
        let key = self.path[last];
        Some((group, key, self.text_of(key)))
    }

    fn kind(&self, group: GroupId) -> TableKind {
        self.tables[group as usize].kind
    }

    fn last_item(&self, list: GroupId) -> Option<GroupId> {
        match self.parts.last(list)? {
            Content::Item { id } => Some(id),
            _ => None,
        }
    }

    fn new_table(&mut self, kind: TableKind) -> GroupId {
        self.tables.push(Table { kind, keys: 0 });
        let kind = match kind {
            TableKind::List => Kind::Array,
            _ => Kind::Object,
        };
        self.parts.group(kind, None)
    }

    /// Puts a new table under `key` into `parent`, behind all that is there.
    fn add_table(
        &mut self,
        parent: GroupId,
        key: Key,
        text: Cow<'a, str>,
        kind: TableKind,
    ) -> GroupId {
        let id = self.new_table(kind);
        let key = self.key_node(key);
        let piece = self.parts.add(parent, Content::Member { key, id });
        self.note_key(parent, text, piece);
        id
    }

    /// The keys of `group`, in any order, with what the index has for each.
    fn keys_of(&self, group: GroupId) -> impl Iterator<Item = (NodeId, PieceId)> + '_ {
        self.parts.pieces_of(group).flat_map(|(piece, content)| {
            let (table, entries) = match content {
                Content::Member { key, .. } => (Some((key, piece)), 0..0),
                Content::Entries { start, end } => (None, start..end),
                Content::Item { .. } | Content::Moved => (None, 0..0),
            };
            let entries = self
                .parts
                .nodes
                .keys_within(entries)
                .map(|key| (key, NO_PIECE));
            table.into_iter().chain(entries)
        })
    }

    /// Notes that the last entry or group of `group` is there under `key`.
    fn note_key(&mut self, group: GroupId, key: Cow<'a, str>, piece: PieceId) {
        let keys = &mut self.tables[group as usize].keys;
        *keys += 1;
        if *keys > INDEXED_FROM {
            self.index.insert((group, key), piece);
        } else if *keys == INDEXED_FROM {
            let all: Vec<_> = self
                .keys_of(group)
                .map(|(key, piece)| ((group, self.node_text(key)), piece))
                .collect();
            self.index.extend(all);
        }
    }

    fn node_text(&self, key: NodeId) -> Cow<'a, str> {
        let node = self.parts.nodes.node(key);
        unquote(&self.text[node.range()], node.is_escaped())
    }

    /// What is under `key` in `group`.
    fn find(&self, group: GroupId, key: &str) -> Option<Found> {
        let piece = if self.tables[group as usize].keys >= INDEXED_FROM {
            *self.index.get(&(group, Cow::Borrowed(key)))?
        } else {
            self.keys_of(group)
                .find_map(|(node, piece)| (self.node_text(node) == key).then_some(piece))?
        };
        Some(match self.parts.piece(piece) {
            Some(Content::Member { id, .. }) => Found::Table { piece, id },
            _ => Found::Value,
        })
    }

    // ---- values ----------------------------------------------------------

    /// A value and all that is in it; `in_flow` inside another one.
    fn value(&mut self, in_flow: bool) -> Option<()> {
        let start = self.at;
        let (kind, escaped) = match self.peek()? {
            b'[' => return self.container(Kind::Array, in_flow),
            b'{' => return self.container(Kind::Object, in_flow),
            quote @ (b'"' | b'\'') => {
                let escaped = if self.is_multiline(quote) {
                    self.multiline_string(quote)?
                } else {
                    self.string(quote)?
                };
                (Kind::String, escaped)
            }
            _ => (self.word()?, false),
        };
        let flags = if escaped { ESCAPED } else { 0 } | if in_flow { FLOW } else { 0 };
        self.parts.nodes.flagged_node(kind, start, self.at, flags);
        Some(())
    }

    /// An inline array or table, from its bracket on.
    fn container(&mut self, kind: Kind, in_flow: bool) -> Option<()> {
        if self.depth >= MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let flags = if in_flow { FLOW } else { 0 };
        let id = self.parts.nodes.flagged_node(kind, self.at, self.at, flags);
        self.at += 1;
        let close = if kind == Kind::Array { b']' } else { b'}' };
        let mut table = Inline {
            id,
            keys: 0,
            seen: HashSet::new(),
            open: Vec::new(),
        };
        while self.past_gap()? != close {
            if kind == Kind::Object {
                self.member_key(&mut table)?;
            }
            // Tables made by dotted keys nest as those in braces do.
            self.depth += table.open.len();
            if self.depth > MAX_DEPTH {
                return None;
            }
            self.value(true)?;
            self.depth -= table.open.len();
            for key in &table.open {
                self.parts.nodes.close(key + 1);
            }
            if self.past_gap()? != close && !self.take(b',') {
                return None;
            }
        }
        self.at += 1;
        self.depth -= 1;
        self.parts.nodes.close_source(id, self.at);
        Some(())
    }

    /// The key of the next member of `table`, with the `=` behind it. One with
    /// dots goes on in the tables of the key before it, as far as they are the
    /// same; those of a key further up are left to `toml_edit`.
    fn member_key(&mut self, table: &mut Inline<'a>) -> Option<()> {
        self.dotted_key()?;
        if !self.take(b'=') {
            return None;
        }
        self.past_blanks();
        let last = self.path.len() - 1;
        let is_same = |&(&open, &key): &(&NodeId, &Key)| self.node_text(open) == self.text_of(key);
        let shared = table.open.iter().zip(&self.path[..last]);
        let shared = shared.take_while(is_same).count();
        table.open.truncate(shared);
        for at in shared..=last {
            let key = self.path[at];
            if !self.is_new(table, self.text_of(key)) {
                return None;
            }
            let node = self.key_node(key);
            if at < last {
                self.parts.nodes.open_at(Kind::Object, None);
                table.open.push(node);
            }
        }
        Some(())
    }

    /// Whether the innermost table open in `table` has no key `text` yet,
    /// which it is to get now.
    fn is_new(&self, table: &mut Inline<'a>, text: Cow<'a, str>) -> bool {
        if let Some(key) = table.open.last() {
            return table.seen.insert((key + 1, text));
        }
        let id = table.id;
        let members = self.parts.nodes.keys_within(id + 1..self.parts.nodes.len());
        let mut members = members.map(|key| self.node_text(key));
        table.keys += 1;
        if table.keys <= INDEXED_FROM {
            return members.all(|key| key != text);
        }
        if table.keys == INDEXED_FROM + 1 {
            table.seen.extend(members.map(|key| (id, key)));
        }
        table.seen.insert((id, text))
    }

    fn is_multiline(&self, quote: u8) -> bool {
        self.bytes[self.at..].starts_with(&[quote; 3])
    }

    /// A string on one line, from its quote on; whether it has an escape.
    fn string(&mut self, quote: u8) -> Option<bool> {
        let mut escaped = false;
        self.at += 1;
        loop {
            match self.peek()? {
                b if b == quote => {
                    self.at += 1;
                    return Some(escaped);
                }
                b'\\' if quote == b'"' => {
                    escaped = true;
                    self.escape()?;
                }
                b if is_control(b) => return None,
                _ => self.at += 1,
            }
        }
    }

    /// A string in three quotes on each side; whether it has an escape.
    fn multiline_string(&mut self, quote: u8) -> Option<bool> {
        let mut escaped = false;
        self.at += 3;
        loop {
            match self.peek()? {
                b if b == quote && self.is_multiline(quote) => {
                    self.at += 3;
                    // One or two more are the end of the text in it.
                    let _ = self.take(quote) && self.take(quote);
                    return Some(escaped);
                }
                b'\\' if quote == b'"' => {
                    escaped = true;
                    if !self.escaped_line_break()? {
                        self.escape()?;
                    }
                }
                b'\r' | b'\n' => {
                    if !self.take_line_break() {
                        return None;
                    }
                }
                b if is_control(b) => return None,
                _ => self.at += 1,
            }
        }
    }

    /// Goes past a backslash with nothing but blanks behind it on its line,
    /// if it is one.
    fn escaped_line_break(&mut self) -> Option<bool> {
        if !matches!(
            self.bytes.get(self.at + 1),
            Some(b' ' | b'\t' | b'\r' | b'\n')
        ) {
            return Some(false);
        }
        self.at += 1;
        self.past_blanks();
        self.take_line_break().then_some(true)
    }

    /// An escape, from its backslash on.
    fn escape(&mut self) -> Option<()> {
        self.at += 1;
        let digits = match self.peek()? {
            b'b' | b'e' | b'f' | b'n' | b'r' | b't' | b'\\' | b'"' => 0,
            b'x' => 2,
            b'u' => 4,
            b'U' => 8,
            _ => return None,
        };
        self.at += 1;
        if digits > 0 {
            code_point(self.text.get(self.at..self.at + digits)?)?;
            self.at += digits;
        }
        Some(())
    }

    /// A value with no brackets and no quotes.
    fn word(&mut self) -> Option<Kind> {
        let start = self.at;
        self.past_word();
        let word = &self.text[start..self.at];
        match word {
            "true" => return Some(Kind::True),
            "false" => return Some(Kind::False),
            _ => {}
        }
        let is_date = matches!(
            word.as_bytes().split_first_chunk::<4>(),
            Some((year, [b'-', ..])) if year.iter().all(u8::is_ascii_digit)
        );
        if !is_date && !word.contains(':') {
            return number(word).map(|_| Kind::Number);
        }
        // A date may have its time behind a space.
        if is_date
            && !word.contains(':')
            && let [b' ', b'0'..=b'9', ..] = self.bytes[self.at..]
        {
            self.at += 1;
            self.past_word();
        }
        date(&self.text[start..self.at]).map(|_| Kind::Scalar)
    }

    fn past_word(&mut self) {
        let in_word =
            |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_' | b':');
        let rest = &self.bytes[self.at..];
        let length = rest.iter().position(|&b| !in_word(b));
        self.at += length.unwrap_or(rest.len());
    }

    // ---- the table of all ------------------------------------------------

    fn into_table(self) -> Option<NodeTable> {
        if self.tables[ROOT as usize].keys == 0 {
            let mut table = NodeTable::with_syntax(Syntax::Toml, 1);
            let root = table.open(Kind::Object);
            table.place(root, empty_root().into());
            return Some(table);
        }
        let Self { parts, .. } = self;
        parts.into_table(ROOT, |_| {}).ok()
    }
}

/// Where the root of a text with no key in it stands: an empty container like
/// any other, whose place also tells an empty file from a document that
/// cannot be edited.
pub(crate) fn empty_root() -> ValueSpan {
    ValueSpan {
        value_range: 0..0,
        line_range: 0..0,
        indent: 1,
        context: SpanContext::BlockMapValue,
    }
}

/// Whether no string on one line and no comment may have `b` in it.
fn is_control(b: u8) -> bool {
    (b < 0x20 && b != b'\t') || b == 0x7F
}

/// What the key or string spelled `literal` stands for.
fn unquote(literal: &str, escaped: bool) -> Cow<'_, str> {
    let in_three = ["\"\"\"", "'''"]
        .iter()
        .find_map(|quotes| literal.strip_prefix(quotes)?.strip_suffix(quotes));
    let Some(inner) = in_three else {
        return match literal.as_bytes().first() {
            Some(b'"' | b'\'') => make::unquote(literal, escaped),
            _ => Cow::Borrowed(literal),
        };
    };
    let inner = inner
        .strip_prefix('\n')
        .or_else(|| inner.strip_prefix("\r\n"))
        .unwrap_or(inner);
    if escaped {
        Cow::Owned(make::unescaped(inner))
    } else {
        Cow::Borrowed(inner)
    }
}

/// The character with the hexadecimal number `digits`.
fn code_point(digits: &str) -> Option<char> {
    let are_digits = digits.bytes().all(|b| b.is_ascii_hexdigit());
    let code = are_digits.then(|| u32::from_str_radix(digits, 16).ok())??;
    char::from_u32(code)
}

/// The text of the string or key `node` of the TOML text `source`.
pub(crate) fn string_at<'a>(node: &Node, source: &'a [u8]) -> Cow<'a, str> {
    unquote(make::literal_of(node, source), node.is_escaped())
}

/// The date or time `literal` spells, as `toml_edit` writes it: there is no
/// value for a point in time, so its text is one.
pub(crate) fn date(literal: &str) -> Option<String> {
    let date: toml_edit::Datetime = literal.parse().ok()?;
    Some(date.to_string())
}

/// The number `literal` spells. `None` for what is none, and for one that
/// `i64` or `f64` does not reach.
pub(crate) fn number(literal: &str) -> Option<Value> {
    let radix = match literal.as_bytes() {
        [b'0', b'x', ..] => 16,
        [b'0', b'o', ..] => 8,
        [b'0', b'b', ..] => 2,
        _ => return decimal(literal),
    };
    let digits = digits_of(&literal[2..], radix)?;
    let is_all = digits.len() == literal.len() - 2;
    let number = i64::from_str_radix(&without_underscores(digits), radix).ok();
    number.filter(|_| is_all).map(Value::Int)
}

fn decimal(literal: &str) -> Option<Value> {
    let unsigned = literal.strip_prefix(['+', '-']).unwrap_or(literal);
    if matches!(unsigned, "inf" | "nan") {
        return literal.parse().ok().map(Value::Float);
    }
    let whole = digits_of(unsigned, 10)?;
    if whole.len() > 1 && whole.starts_with('0') {
        return None;
    }
    let mut rest = &unsigned[whole.len()..];
    let is_whole = rest.is_empty();
    if let Some(after) = rest.strip_prefix('.') {
        rest = &after[digits_of(after, 10)?.len()..];
    }
    if let Some(after) = rest.strip_prefix(['e', 'E']) {
        let after = after.strip_prefix(['+', '-']).unwrap_or(after);
        rest = &after[digits_of(after, 10)?.len()..];
    }
    if !rest.is_empty() {
        return None;
    }
    let digits = without_underscores(literal);
    if is_whole {
        return digits.parse().ok().map(Value::Int);
    }
    let number: f64 = digits.parse().ok()?;
    number.is_finite().then_some(Value::Float(number))
}

/// The digits `text` starts with, one at least, each underscore among them
/// between two.
fn digits_of(text: &str, radix: u32) -> Option<&str> {
    let is_digit = |b: u8| char::from(b).is_digit(radix);
    let bytes = text.as_bytes();
    let end = bytes
        .iter()
        .position(|&b| !is_digit(b) && b != b'_')
        .unwrap_or(bytes.len());
    let digits = &text[..end];
    let is_apart = !digits.starts_with('_') && !digits.ends_with('_') && !digits.contains("__");
    (is_apart && !digits.is_empty()).then_some(digits)
}

fn without_underscores(digits: &str) -> Cow<'_, str> {
    if digits.contains('_') {
        Cow::Owned(digits.replace('_', ""))
    } else {
        Cow::Borrowed(digits)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use proptest::sample::{Index, select};

    use super::*;
    use crate::document::{Document, FormatTag};
    use crate::parsers::toml::parse_by_toml_edit;

    /// What the reader makes of `text`, which [`read`] holds against what
    /// `toml_edit` does; `None` when it gives up.
    fn own(text: &str) -> Option<Document> {
        let nodes = read(text.as_bytes())?;
        Some(Document::lazy(text.into(), nodes, FormatTag::Toml))
    }

    #[test]
    fn a_text_reads_as_toml_edit_reads_it() {
        for text in [
            "",
            "\u{feff}",
            "# only a comment",
            "\u{feff}a = 1",
            "\u{feff}  a = []\n",
            "a = 1\r\n  b = 2 # x\r\n\r\n",
            r#"s = "\b\e\f\n\r\t\"\\\x41\u00e9\U0001F600 é""#,
            "s = 'a\\n\t\"'\ne = ''\nd = \"\"",
            "\"a.b\" = 1\n'' = 2\n\"\\u0061\" = 3\n'c' . \"d\" = 4\n1.2 = 5",
            "s = \"\"\"\n a \\  \n\n  b\"\" c\"\"\"\"\"\nt = '''\r\n\\x\r\n''''\nu = \"\"\"\"\"\"",
            "a = [ # x\n 1,\n\t[], {}, { a = 1, 'b' = [2, 3,], },\n]\nb = [  ]\nc = {\n}",
            "a = [[[1]], \"x\", {y = {z = {}}}]",
            "a = {b.c = 1, b . 'd' = [{}], \"b\".e.f = {g.h = 2, i = 3}, b.e.j = {}, k = 4}\nl = 5",
            "a = [{b.c = 1}, {b.c = 2, d.c = 3,}]",
            "i = [0, -0, +7, 1_000, 0xdead_BEEF, 0o17, 0b1_0, -9223372036854775808]",
            "f = [1.0, -0.0, 1e3, 1.5e-3, 6_6.2_6E+1_0, 5e-324, inf, -inf, +nan, nan]",
            "d = [1979-05-27T07:32:00Z, 1979-05-27 07:32:00.5-07:30, 1979-05-27, 07:32, 07:32:01.25]",
            "d = 1979-05-27 # x\nt = 1979-05-27t07:32z",
            "b = [true, false]",
        ] {
            assert!(own(text).is_some(), "given up: {text}");
        }
    }

    #[test]
    fn tables_in_any_order_are_in_that_of_the_tree() {
        for (text, json) in [
            (
                "[a.b]\nx = 1\n[c]\n[a]\ny = 2",
                r#"{"c":{},"a":{"b":{"x":1},"y":2}}"#,
            ),
            (
                "z = 0\n[a]\nx = 1\n[b]\n[a.c]\n[b.d]\n[a.e]",
                r#"{"z":0,"a":{"x":1,"c":{},"e":{}},"b":{"d":{}}}"#,
            ),
            (
                "[[l]]\nx = 1\n[l.t]\ny = 2\n[m]\n[[l]]\n[[l.k]]\n[[l.k]]\nz = 3",
                r#"{"l":[{"x":1,"t":{"y":2}},{"k":[{},{"z":3}]}],"m":{}}"#,
            ),
            (
                "a.b = 1\nc = 2\na.d.e = 3\n[x.y.z]\n[x]\ny.w = 4",
                r#"{"a":{"b":1,"d":{"e":3}},"c":2,"x":{"y":{"z":{},"w":4}}}"#,
            ),
        ] {
            let doc = own(text).expect(text);
            assert_eq!(json_of(&doc), json, "{text}");
        }
    }

    fn json_of(doc: &Document) -> String {
        serde_json::to_string(doc.value()).expect("is JSON")
    }

    #[test]
    fn a_table_with_many_keys_is_read_alike() {
        let many = |line: &dyn Fn(usize) -> String| (0..40).map(line).collect::<String>();
        let entries = many(&|i| format!("k{i} = {i}\n"));
        let tables = many(&|i| format!("[t{i}.a]\n"));
        let members = many(&|i| format!("k{i} = {i}, "));
        let text = format!("{entries}{tables}[t3]\nx = 1\n[t3.b]\n[o]\no = {{{members}}}");
        let doc = own(&text).expect("is taken");
        let Value::Map(keys) = doc.value() else {
            panic!("no table: {text}");
        };
        let last: Vec<_> = keys.keys().skip(78).collect();
        assert_eq!(last, ["t39", "t3", "o"]);
        for again in ["[t3]", "[k5]", "[t9.a]", "[[t7]]", "[k5.x]"] {
            assert!(own(&format!("{text}\n{again}\n")).is_none(), "{again}");
        }
        assert!(own(&format!("{entries}k0 = 1")).is_none());
        assert!(own(&format!("a = {{{members} k0 = 1}}")).is_none());
        let dotted = many(&|i| format!("t{i}.a = {i}, t{i}.b = 0, "));
        assert!(own(&format!("a = {{{dotted} k.a = 1}}")).is_some());
        assert!(own(&format!("a = {{{dotted} t0.a = 1}}")).is_none());
    }

    #[test]
    fn what_is_at_fault_is_not_taken() {
        for text in [
            "a",
            "a =",
            "= 1",
            "a = 1 b = 2",
            "a = 1\rb = 2",
            "a b = 1",
            "a. = 1",
            ".a = 1",
            "a = 1\na = 2",
            "a = 1\na.b = 2",
            "a.b = 1\n[a]",
            "[a]\n[a]",
            "[a]\n[[a]]",
            "[[a]]\n[a]",
            "a = []\n[[a]]",
            "a = {}\n[a.b]",
            "a = {}\na.b = 1",
            "[a.b]\nc = 1\n[a]\nb.c = 2",
            "[a]\n[x]\n[a]",
            "[a] b = 1",
            "[a",
            "[]",
            "[[a]",
            "[ [a]]",
            "[[a] ]",
            "a = {b = 1, b = 2}",
            "a = {b = 1 c = 2}",
            "a = {b.c = 1, b.c = 2}",
            "a = {b.c = 1, b = 2}",
            "a = {b = 1, b.c = 2}",
            "a = {b = {}, b.c = 2}",
            "a = {b.c = 1, b.c.d = 2}",
            "a = {b.c.d = 1, b.c = 2}",
            "a = {b. = 1}",
            "a = {, }",
            "a = [,]",
            "a = [1 2]",
            "a = [1,,]",
            "a = [1",
            "a = \"x",
            "a = 'x",
            "a = \"\"\"x\"\"",
            r#"a = "\q""#,
            r#"a = "\/""#,
            r#"a = "\ud800""#,
            r#"a = "\x4""#,
            r#"a = "\u+041""#,
            "a = \"x\ny\"",
            "a = \"\u{7f}\"",
            "a = 1 # \u{1}",
            "a = \"\"\"\\ x\"\"\"",
            "a = \"\"\"\r\"\"\"",
            "\"\"\"a\"\"\" = 1",
            "a = 01",
            "a = 1__0",
            "a = _1",
            "a = 1_",
            "a = 0x",
            "a = -0x1",
            "a = 0X1",
            "a = 1.",
            "a = .1",
            "a = 1e",
            "a = 1._0",
            "a = 1e400",
            "a = 9223372036854775808",
            "a = Inf",
            "a = True",
            "a = null",
            "a = 1979-13-01",
            "a = 1979-05-27 x",
            "a = 25:00",
            "é = 1",
            "a = \u{a0}1",
        ] {
            assert!(own(text).is_none(), "taken: {text}");
        }
    }

    #[test]
    fn what_is_rare_is_left_to_toml_edit() {
        let deep = |depth: usize| format!("a = {}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(own(&deep(MAX_DEPTH)).is_some());
        let long = |keys: usize| format!("{} = 1", vec!["a"; keys].join("."));
        assert!(own(&long(MAX_DEPTH)).is_some());
        for text in [&deep(MAX_DEPTH + 1), &long(MAX_DEPTH + 1)] {
            assert!(own(text).is_none(), "{text}");
        }
        let nested = |keys: usize| format!("a = {{{} = []}}", vec!["a"; keys].join("."));
        assert!(own(&nested(MAX_DEPTH - 1)).is_some());
        assert!(own(&nested(MAX_DEPTH)).is_none());
        for text in [
            "a = {b.c = 1, d = 2, b.e = 3}",
            "[[a]]\nb.c = 1\n[a.d]\n[x]\na = {b.c.d = 1, b.e = 2, b.c.f = 3}",
        ] {
            assert!(own(text).is_none(), "{text}");
            assert!(parse_by_toml_edit(text.as_bytes()).is_ok(), "{text}");
        }
    }

    /// A line of a document: headers and entries over few names, so that
    /// they meet.
    fn line() -> impl Strategy<Value = String> {
        let path = || {
            let name = select(vec!["a", "b", "c", "\"a\"", "'b'", r#""\u0063""#, "d-1"]);
            prop::collection::vec(name, 1..4).prop_map(|names| names.join("."))
        };
        let value = select(vec![
            "1",
            "-0.5",
            "0x1F",
            "true",
            "'x'",
            r#""\t""#,
            "[]",
            "{}",
            "[1, [2]]",
            "{a = 1, b = {}}",
            "{a.b = 1, a.'c' = {}, c.d.e = [], c.d-1 = 2}",
            "1979-05-27 07:32:00Z",
            "\"\"\"\nx\\\n  y\"\"\"",
            "[\n  1, # x\n]",
            "inf",
        ]);
        prop_oneof![
            3 => path().prop_map(|path| format!("[{path}]")),
            2 => path().prop_map(|path| format!("[[{path}]]")),
            4 => (path(), value).prop_map(|(path, value)| format!("  {path} = {value} # x")),
            1 => Just(String::new()),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4096))]

        #[test]
        fn headers_and_entries_in_any_order_read_alike(
            lines in prop::collection::vec(line(), 0..9),
        ) {
            let text = lines.join("\n");
            let is_valid = parse_by_toml_edit(text.as_bytes()).is_ok();
            // What goes on under the last table of an array by a dotted key
            // is left to `toml_edit`.
            prop_assert!(own(&text).is_some() || !is_valid || text.contains("[["), "{}", text);
        }

        #[test]
        fn dotted_keys_in_an_inline_table_read_alike(
            members in prop::collection::vec(
                (prop::collection::vec(select(vec!["a", "b", "'a'"]), 1..4), select(vec!["1", "{}", "{a.b = 1}"])),
                0..6,
            ),
        ) {
            let members = members.iter().map(|(path, value)| format!("{} = {value}", path.join(".")));
            own(&format!("t = {{{}}}", members.collect::<Vec<_>>().join(", ")));
        }

        #[test]
        fn a_text_with_a_byte_changed_reads_alike(
            lines in prop::collection::vec(line(), 1..6),
            at in any::<Index>(),
            byte in select(b"\"'\\[]{}=.,#\n\r\t 0_-:eaT".to_vec()),
            is_added in any::<bool>(),
        ) {
            let mut bytes = lines.join("\n").into_bytes();
            bytes.push(b'\n');
            let at = at.index(bytes.len());
            bytes.splice(at..at + usize::from(!is_added), [byte]);
            own(std::str::from_utf8(&bytes).expect("is ASCII"));
        }
    }
}
