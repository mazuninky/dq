//! Reading YAML without the libraries: one pass over the text fills a
//! [`NodeTable`], from which values are made, all of them or one
//! ([`crate::document::make`]).
//!
//! It takes the YAML most files are written in: block mappings and
//! sequences, flow collections, scalars of every style, comments, streams.
//! What is rare or hard to tell it does not read at all: [`read`] gives up
//! at the first place that has it, and `serde_norway` and `saphyr-parser`
//! read the text, as they read every one that is no YAML and has to be
//! refused in their words. That is so for anchors, aliases, tags, merge
//! keys, directives, a collection or `? ` as a key, a scalar that runs over
//! several lines without being a block scalar, a tab where a blank could
//! count, a key given twice, and for whatever the two libraries do not read
//! alike.
//!
//! So a text it takes is one both libraries take, and it makes of it what
//! they do: a build with debug assertions reads every text both ways and
//! fails where they differ ([`super::yaml_check`]).

use crate::document::make::string_at;
use crate::document::nodes::{
    BlockHeader, DocumentStart, ESCAPED, FLOW, ITEM, Kind, NodeId, NodeTable, PLAIN, YamlNotes,
    offset,
};
use crate::document::{Value, bom_end};

pub(crate) use super::yaml_numbers::{key_text, plain_value};

/// How deep collections may nest. `serde_norway` takes 128 levels.
const MAX_DEPTH: usize = 100;

/// A key and its `:` have to be within 1,024 characters of each other.
const MAX_KEY_LEN: usize = 1_000;

/// What a step over the text comes to.
type Step<T> = Result<T, GaveUp>;

/// Where the reader met what it does not read, and what that is.
#[derive(Debug, PartialEq, Eq)]
struct GaveUp {
    at: usize,
    why: &'static str,
}

/// The nodes of the YAML text `bytes`, [`NodeTable::yaml_notes`] with them.
/// `None` for a text that is for the libraries to read.
pub(crate) fn read(bytes: &[u8]) -> Option<NodeTable> {
    match nodes_of(bytes) {
        Ok(nodes) => {
            #[cfg(debug_assertions)]
            super::yaml_check::check(bytes, &nodes);
            Some(nodes)
        }
        Err(GaveUp { at, why }) => {
            tracing::debug!(at, why, "the YAML libraries read the text");
            None
        }
    }
}

fn nodes_of(bytes: &[u8]) -> Step<NodeTable> {
    let gave_up = |at, why| GaveUp { at, why };
    NodeTable::check_len(bytes.len()).map_err(|_| gave_up(0, "a text of 4 GB"))?;
    let text = std::str::from_utf8(bytes).map_err(|e| gave_up(e.valid_up_to(), "no UTF-8"))?;
    let start = bom_end(bytes);
    if let Some(at) = odd_character(bytes, start) {
        return Err(gave_up(at, "a character that is a fault or a line break"));
    }
    let mut reader = Reader {
        text,
        bytes,
        at: start,
        line: start,
        column: None,
        depth: 0,
        // The densest text there is has a node for every second byte; what
        // is not written to costs no memory.
        nodes: NodeTable::with_capacity(bytes.len() / 8 + 1),
        notes: YamlNotes::default(),
        keys: Vec::new(),
        has_plain: false,
    };
    reader.stream()?;
    let nodes = reader.nodes.with_yaml_notes(reader.notes);
    nodes.checked().map_err(|_| gave_up(0, "too many nodes"))
}

/// Where the first character from `start` on is that YAML does not allow,
/// that one of the libraries takes for a line break, or that is a `\r` with
/// no `\n` behind it.
fn odd_character(bytes: &[u8], start: usize) -> Option<usize> {
    let is_suspect =
        |b: u8| (b < 0x20 && b != b'\n') | (b == 0x7F) | matches!(b, 0xC2 | 0xE2 | 0xEF);
    let is_odd = |at: usize| {
        let next = |n: usize| bytes.get(at + n).copied().unwrap_or(0);
        match bytes[at] {
            b'\t' => false,
            b'\r' => next(1) != b'\n',
            0..0x20 | 0x7F => true,
            // U+0080 to U+009F.
            0xC2 => next(1) < 0xA0,
            // U+2028 and U+2029.
            0xE2 => next(1) == 0x80 && matches!(next(2), 0xA8 | 0xA9),
            // U+FEFF, U+FFFE and U+FFFF.
            0xEF => matches!((next(1), next(2)), (0xBB, 0xBF) | (0xBF, 0xBE | 0xBF)),
            _ => false,
        }
    };
    let mut at = start;
    for chunk in bytes[start..].chunks(32) {
        // No early end, so that the compiler makes one comparison of many.
        if chunk.iter().fold(false, |any, &b| any | is_suspect(b)) {
            let found = (at..at + chunk.len()).find(|&at| is_suspect(bytes[at]) && is_odd(at));
            if found.is_some() {
                return found;
            }
        }
        at += chunk.len();
    }
    None
}

/// Ends a plain scalar in a block collection, or has to be looked at.
const ENDS_PLAIN: u8 = 1;
/// The same in a flow collection.
const ENDS_FLOW_PLAIN: u8 = 1 << 1;
/// Ends a stretch of a double-quoted scalar, or of a single-quoted one.
const ENDS_DOUBLE: u8 = 1 << 2;
const ENDS_SINGLE: u8 = 1 << 3;
/// Ends a line.
const ENDS_LINE: u8 = 1 << 4;
/// Starts no plain scalar.
const NO_PLAIN: u8 = 1 << 5;
/// Starts a plain scalar that may be no string.
const MAY_BE_TYPED: u8 = 1 << 6;

/// What each byte can mean.
static CLASSES: [u8; 256] = {
    let classes = with_class([0; 256], b"\n\r\t:#", ENDS_PLAIN | ENDS_FLOW_PLAIN);
    let classes = with_class(classes, b",[]{}", ENDS_FLOW_PLAIN);
    let classes = with_class(classes, b"\"\\\n\r", ENDS_DOUBLE);
    let classes = with_class(classes, b"'\n\r", ENDS_SINGLE);
    let classes = with_class(classes, b"\n\r", ENDS_LINE);
    let classes = with_class(classes, b" \n\r\t?:,[]{}#&*!|>%@`", NO_PLAIN);
    with_class(classes, b"~nNtTfF0123456789+-.", MAY_BE_TYPED)
};

/// `classes`, where each of `bytes` is of `class` too.
const fn with_class(mut classes: [u8; 256], bytes: &[u8], class: u8) -> [u8; 256] {
    let mut at = 0;
    while at < bytes.len() {
        classes[bytes[at] as usize] |= class;
        at += 1;
    }
    classes
}

fn is(byte: u8, class: u8) -> bool {
    CLASSES[byte as usize] & class != 0
}

/// How many bytes `bytes` starts with that are none of `class`.
fn len_without(bytes: &[u8], class: u8) -> usize {
    bytes
        .iter()
        .position(|&b| is(b, class))
        .unwrap_or(bytes.len())
}

/// A scalar that was read and is in no table yet.
#[derive(Debug, Clone, Copy)]
struct Scalar {
    start: usize,
    end: usize,
    kind: Kind,
    flags: u8,
}

struct Reader<'a> {
    text: &'a str,
    bytes: &'a [u8],
    /// The byte to read next.
    at: usize,
    /// Where the line it is on starts.
    line: usize,
    /// The column of the token to read next, when that is the first of its
    /// line; `None` at the end of a document.
    column: Option<usize>,
    /// How many collections are open.
    depth: usize,
    nodes: NodeTable,
    notes: YamlNotes,
    /// A hash of every key read so far of the mappings that are open, those
    /// of the innermost last.
    keys: Vec<u64>,
    /// Whether the flow collection that is open has a plain scalar in it.
    has_plain: bool,
}

impl Reader<'_> {
    fn gave_up<T>(&self, why: &'static str) -> Step<T> {
        Err(GaveUp { at: self.at, why })
    }

    fn peek(&self) -> Option<u8> {
        self.byte(self.at)
    }

    fn byte(&self, at: usize) -> Option<u8> {
        self.bytes.get(at).copied()
    }

    /// Whether the byte `at` is a blank, a line break or behind the end.
    fn is_blank(&self, at: usize) -> bool {
        matches!(self.byte(at), None | Some(b' ' | b'\n' | b'\r' | b'\t'))
    }

    /// Whether the token to read next is the `-` of an item.
    fn is_at_item(&self) -> bool {
        self.peek() == Some(b'-') && self.is_blank(self.at + 1)
    }

    /// Whether the token to read next, the first of a line with nothing in
    /// front of it, is a `---` or `...`.
    fn is_at_marker(&self) -> bool {
        self.at == self.line
            && matches!(self.bytes.get(self.at..self.at + 3), Some(b"---" | b"..."))
            && self.is_blank(self.at + 3)
    }

    fn past_blanks(&mut self) {
        while self.peek() == Some(b' ') {
            self.at += 1;
        }
    }

    /// Passes blanks, and a comment behind one or at the start of the line.
    fn past_comment(&mut self) {
        self.past_blanks();
        let begins_comment = self.at == self.line || self.bytes[self.at - 1] == b' ';
        if self.peek() == Some(b'#') && begins_comment {
            self.at += len_without(&self.bytes[self.at..], ENDS_LINE);
        }
    }

    /// Passes the line break to read next, when one is.
    fn past_line_break(&mut self) -> bool {
        // No `\r` is without its `\n`.
        if self.peek() == Some(b'\r') {
            self.at += 1;
        }
        if self.peek() != Some(b'\n') {
            return false;
        }
        self.at += 1;
        self.line = self.at;
        true
    }

    /// Goes to the first token of a line to come, or of the line `at` is at
    /// the start of.
    fn next_token(&mut self) -> Step<()> {
        loop {
            self.past_comment();
            if !self.past_line_break() {
                break;
            }
        }
        if self.peek() == Some(b'\t') {
            return self.gave_up("a tab between tokens");
        }
        let ends_document = self.peek().is_none() || self.is_at_marker();
        self.column = (!ends_document).then_some(self.at - self.line);
        Ok(())
    }

    /// Goes from the end of a node on its line to the first token of a line
    /// behind it.
    fn end_of_line(&mut self) -> Step<()> {
        self.past_comment();
        if !matches!(self.peek(), None | Some(b'\n' | b'\r')) {
            return self.gave_up("something behind a value on its line");
        }
        self.next_token()
    }

    /// One more collection is open.
    fn deeper(&mut self) -> Step<()> {
        if self.depth == MAX_DEPTH {
            return self.gave_up("collections nested deep");
        }
        self.depth += 1;
        Ok(())
    }

    fn push(&mut self, scalar: Scalar, context: u8) {
        self.nodes.flagged_node(
            scalar.kind,
            scalar.start,
            scalar.end,
            scalar.flags | context,
        );
    }

    /// Puts a node there that has no text, with the place `start..end`.
    fn push_empty(&mut self, start: usize, end: usize, context: u8) {
        self.nodes.flagged_node(Kind::Null, start, end, context);
    }

    // ---- documents -------------------------------------------------------

    fn stream(&mut self) -> Step<()> {
        self.next_token()?;
        while self.at < self.bytes.len() {
            let at = self.at;
            let explicit = self.column.is_none();
            if explicit {
                if self.peek() == Some(b'.') {
                    return self.gave_up("the end marker of a document");
                }
                self.at += 3;
                self.end_of_line()?;
            } else if !self.notes.documents.is_empty() {
                return self.gave_up("something behind the root of a document");
            }
            if self.notes.documents.len() == 1 {
                // The documents of a stream are the items of an array.
                self.nodes.wrap();
                for (id, _) in &mut self.notes.headers {
                    *id += 1;
                }
            }
            self.notes.documents.push(DocumentStart {
                at: offset(at),
                explicit,
            });
            if self.column.is_some() {
                self.block(None, 0)?;
            } else {
                // The place of an empty root is the token behind it.
                let end = (self.at + 3).min(self.bytes.len());
                self.push_empty(self.at, end, 0);
            }
            if self.column.is_some() {
                return self.gave_up("something behind the root of a document");
            }
        }
        if self.notes.documents.len() > 1 {
            self.nodes.close(0);
        }
        Ok(())
    }

    // ---- block collections -----------------------------------------------

    /// The node whose first token is the one to read next, in a collection
    /// at the column `parent`.
    fn block(&mut self, parent: Option<usize>, context: u8) -> Step<()> {
        let column = self.at - self.line;
        if self.is_at_item() {
            return self.sequence(column);
        }
        if let Some(b'[' | b'{') = self.peek() {
            return self.flow(parent);
        }
        if let Some(b'|' | b'>') = self.peek() {
            return self.block_scalar(parent, context);
        }
        let scalar = self.scalar(false)?;
        if let Some(colon) = self.colon(&scalar)? {
            return self.mapping(column, scalar, colon);
        }
        self.push(scalar, context);
        self.end_of_line()
    }

    /// A mapping whose keys are at `column`: the first is `key`, with its
    /// `:` at `colon`.
    fn mapping(&mut self, column: usize, key: Scalar, colon: usize) -> Step<()> {
        self.deeper()?;
        let id = self.nodes.open_source(Kind::Object, key.start);
        let keys = self.keys.len();
        let (mut key, mut colon) = (key, colon);
        loop {
            self.key(key)?;
            self.member(column, colon)?;
            if self.column != Some(column) {
                break;
            }
            key = self.scalar(false)?;
            colon = match self.colon(&key)? {
                Some(colon) => colon,
                None => return self.gave_up("something between the keys of a mapping"),
            };
        }
        self.ends_collection(column)?;
        self.end_of_keys(keys)?;
        self.nodes.close(id);
        self.depth -= 1;
        Ok(())
    }

    /// The value of the mapping at `column` that stands behind the `:` at
    /// `colon`.
    fn member(&mut self, column: usize, colon: usize) -> Step<()> {
        self.past_comment();
        match self.peek() {
            None | Some(b'\n' | b'\r') => {
                self.next_token()?;
                match self.column {
                    Some(at) if at > column => self.block(Some(column), 0),
                    // The `-` of a list may be right under its key.
                    Some(at) if at == column && self.is_at_item() => self.sequence(column),
                    _ => {
                        self.push_empty(colon, colon, 0);
                        Ok(())
                    }
                }
            }
            Some(b'[' | b'{') => self.flow(Some(column)),
            Some(b'|' | b'>') => self.block_scalar(Some(column), 0),
            _ => {
                let scalar = self.scalar(false)?;
                if self.colon(&scalar)?.is_some() {
                    return self.gave_up("a mapping on the line of its key");
                }
                self.push(scalar, 0);
                self.end_of_line()
            }
        }
    }

    /// A sequence whose `-` are at `column`, the first being the token to
    /// read next.
    fn sequence(&mut self, column: usize) -> Step<()> {
        self.deeper()?;
        let id = self.nodes.open_source(Kind::Array, self.at);
        loop {
            self.at += 1;
            self.past_comment();
            if matches!(self.peek(), None | Some(b'\n' | b'\r')) {
                let end = self.at;
                self.next_token()?;
                if self.column.is_some_and(|at| at > column) {
                    self.block(Some(column), ITEM)?;
                } else {
                    self.push_empty(end, end, ITEM);
                }
            } else {
                self.block(Some(column), ITEM)?;
            }
            if self.column != Some(column) || !self.is_at_item() {
                break;
            }
        }
        self.ends_collection(column)?;
        self.nodes.close(id);
        self.depth -= 1;
        Ok(())
    }

    /// Gives up at a token deeper than the collection at `column` that ended
    /// in front of it: it goes on with a scalar, or is a fault.
    fn ends_collection(&self, column: usize) -> Step<()> {
        if self.column.is_some_and(|at| at > column) {
            return self.gave_up("a scalar over several lines");
        }
        Ok(())
    }

    /// The `:` of the key `scalar`, when it is one, passed then.
    fn colon(&mut self, scalar: &Scalar) -> Step<Option<usize>> {
        let mut at = self.at;
        while self.byte(at) == Some(b' ') {
            at += 1;
        }
        if self.byte(at) != Some(b':') {
            return Ok(None);
        }
        if !self.is_blank(at + 1) {
            return self.gave_up("a `:` with no blank behind it");
        }
        self.at = at + 1;
        self.near(scalar, at)?;
        Ok(Some(at))
    }

    /// Gives up when the key `scalar` and its `:` are far from each other.
    fn near(&self, scalar: &Scalar, colon: usize) -> Step<()> {
        if colon - scalar.start > MAX_KEY_LEN {
            return self.gave_up("a long key");
        }
        Ok(())
    }

    // ---- keys ------------------------------------------------------------

    /// Puts the key `scalar` there, and its text to those of its mapping.
    fn key(&mut self, scalar: Scalar) -> Step<()> {
        let id = self
            .nodes
            .flagged_node(Kind::Key, scalar.start, scalar.end, scalar.flags);
        let literal = string_at(self.nodes.node(id), self.bytes);
        if scalar.flags & PLAIN != 0 && literal == "<<" {
            return self.gave_up("a merge key");
        }
        let value = (scalar.kind == Kind::Plain)
            .then(|| plain_value(&literal))
            .flatten();
        let hash = match value {
            None => hash_of(literal.as_bytes()),
            // `0.0` and `-0.0` are one key spelled in two ways.
            Some(Value::Float(0.0)) => return self.gave_up("a zero as a key"),
            Some(Value::BigFloat(text)) if text != literal => {
                return self.gave_up("a key that is a number past `f64`");
            }
            Some(value) => {
                let text = key_text(value);
                self.notes.has_respelled_keys |= text != literal;
                hash_of(text.as_bytes())
            }
        };
        self.keys.push(hash);
        Ok(())
    }

    /// Ends the mapping whose keys are those from `start` on. Gives up when
    /// two may be one, which is for the libraries to name.
    fn end_of_keys(&mut self, start: usize) -> Step<()> {
        let keys = &mut self.keys[start..];
        keys.sort_unstable();
        if keys.windows(2).any(|pair| pair[0] == pair[1]) {
            return self.gave_up("a key given twice");
        }
        self.keys.truncate(start);
        Ok(())
    }

    // ---- flow collections ------------------------------------------------

    /// A flow collection in the block collection at the column `parent`.
    fn flow(&mut self, parent: Option<usize>) -> Step<()> {
        self.has_plain = false;
        self.flow_collection(parent.map_or(0, |column| column + 1))?;
        self.end_of_line()
    }

    /// A flow collection, from its bracket on. Its lines start at the column
    /// `min` or behind it.
    fn flow_collection(&mut self, min: usize) -> Step<()> {
        self.deeper()?;
        let is_mapping = self.peek() == Some(b'{');
        let (kind, context, close) = if is_mapping {
            (Kind::Object, FLOW, b'}')
        } else {
            (Kind::Array, FLOW | ITEM, b']')
        };
        let id = self.nodes.flagged_node(kind, self.at, self.at, context);
        let keys = self.keys.len();
        self.at += 1;
        loop {
            self.next_in_flow(min)?;
            if self.peek() == Some(close) {
                break;
            }
            if is_mapping {
                let key = self.scalar(true)?;
                self.flow_member(key, min, FLOW)?;
            } else if let Some(b'[' | b'{') = self.peek() {
                self.flow_collection(min)?;
            } else {
                let scalar = self.scalar(true)?;
                self.past_blanks();
                if self.peek() == Some(b':') {
                    // `[a: 1]`, an item that is a mapping of one key. It has
                    // no bracket of its own, so its value counts as one of a
                    // block mapping.
                    self.deeper()?;
                    let pair = self.nodes.open_source(Kind::Object, scalar.start);
                    let (before, line) = (self.keys.len(), self.line);
                    self.flow_member(scalar, min, 0)?;
                    if self.line != line {
                        return self.gave_up("a single pair over several lines");
                    }
                    self.keys.truncate(before);
                    self.nodes.close(pair);
                    self.depth -= 1;
                } else {
                    self.push(scalar, context);
                }
            }
            self.next_in_flow(min)?;
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b) if b == close => break,
                _ => return self.gave_up("no `,` between the entries of a flow collection"),
            }
        }
        self.at += 1;
        self.end_of_keys(keys)?;
        self.nodes.close_source(id, self.at);
        self.depth -= 1;
        Ok(())
    }

    /// The key `key` of a flow mapping, from the `:` behind it on, and its
    /// value, whose context is `context` when it is a scalar.
    fn flow_member(&mut self, key: Scalar, min: usize, context: u8) -> Step<()> {
        self.past_blanks();
        if self.peek() != Some(b':') {
            return self.gave_up("a key with no value in a flow mapping");
        }
        self.near(&key, self.at)?;
        self.at += 1;
        self.key(key)?;
        self.next_in_flow(min)?;
        if let Some(b'[' | b'{') = self.peek() {
            return self.flow_collection(min);
        }
        let value = self.scalar(true)?;
        self.push(value, context);
        Ok(())
    }

    /// Goes to the next token of a flow collection, whose lines start at
    /// the column `min` or behind it.
    fn next_in_flow(&mut self, min: usize) -> Step<()> {
        let line = self.line;
        loop {
            self.past_comment();
            if !self.past_line_break() {
                break;
            }
        }
        let Some(next) = self.peek() else {
            return self.gave_up("a flow collection that is not closed");
        };
        if self.line == line {
            return Ok(());
        }
        let column = self.at - self.line;
        // saphyr-parser lets a line start one column before when there was a
        // plain scalar, if it is not one itself.
        let closes = matches!(next, b']' | b'}') && self.has_plain;
        if column + usize::from(closes) < min {
            return self.gave_up("a flow collection not indented");
        }
        if self.is_at_marker() {
            return self.gave_up("a marker in a flow collection");
        }
        Ok(())
    }

    // ---- scalars ---------------------------------------------------------

    /// A scalar on one line, from its first byte on.
    fn scalar(&mut self, in_flow: bool) -> Step<Scalar> {
        let start = self.at;
        let Some(first) = self.peek() else {
            return self.gave_up("no scalar");
        };
        match first {
            b'"' => return self.double_quoted(),
            b'\'' => return self.single_quoted(),
            b'-' if self.is_blank(start + 1) || is(self.bytes[start + 1], NO_PLAIN) => {
                return self.gave_up("a `-` that starts no scalar");
            }
            _ if is(first, NO_PLAIN) => {
                return self.gave_up(match first {
                    b'&' => "an anchor",
                    b'*' => "an alias",
                    b'!' => "a tag",
                    b'?' => "a `?`",
                    b'%' => "a directive",
                    b'[' | b'{' => "a collection as a key",
                    b',' | b']' | b'}' | b':' => "no scalar where one belongs",
                    b'|' | b'>' => "a block scalar as a key or in a flow collection",
                    _ => "a character that starts no scalar",
                });
            }
            _ => {}
        }
        let ends = if in_flow { ENDS_FLOW_PLAIN } else { ENDS_PLAIN };
        self.at += 1;
        loop {
            self.at += len_without(&self.bytes[self.at..], ends);
            match self.peek() {
                Some(b'\t') => return self.gave_up("a tab in a plain scalar"),
                Some(b':') if !self.is_blank(self.at + 1) => {
                    if in_flow && is(self.bytes[self.at + 1], ENDS_FLOW_PLAIN | NO_PLAIN) {
                        return self.gave_up("a `:` with no blank behind it in a flow collection");
                    }
                    self.at += 1;
                }
                Some(b'#') if self.bytes[self.at - 1] != b' ' => self.at += 1,
                _ => break,
            }
        }
        self.has_plain = true;
        if in_flow && self.bytes[self.at - 1] == b'-' {
            return self.gave_up("a `-` at the end of a scalar in a flow collection");
        }
        while self.bytes[self.at - 1] == b' ' {
            self.at -= 1;
        }
        let kind = if is(first, MAY_BE_TYPED) {
            Kind::Plain
        } else {
            Kind::String
        };
        Ok(Scalar {
            start,
            end: self.at,
            kind,
            flags: PLAIN,
        })
    }

    fn single_quoted(&mut self) -> Step<Scalar> {
        let start = self.at;
        let mut flags = 0;
        self.at += 1;
        loop {
            self.at += len_without(&self.bytes[self.at..], ENDS_SINGLE);
            if self.peek() != Some(b'\'') {
                return self.gave_up("a quoted scalar over several lines");
            }
            self.at += 1;
            if self.peek() != Some(b'\'') {
                break;
            }
            flags = ESCAPED;
            self.at += 1;
        }
        Ok(Scalar {
            start,
            end: self.at,
            kind: Kind::String,
            flags,
        })
    }

    fn double_quoted(&mut self) -> Step<Scalar> {
        let start = self.at;
        let mut flags = 0;
        self.at += 1;
        loop {
            self.at += len_without(&self.bytes[self.at..], ENDS_DOUBLE);
            match self.peek() {
                Some(b'"') => break,
                Some(b'\\') => {
                    flags = ESCAPED;
                    self.escape()?;
                }
                _ => return self.gave_up("a quoted scalar over several lines"),
            }
        }
        self.at += 1;
        Ok(Scalar {
            start,
            end: self.at,
            kind: Kind::String,
            flags,
        })
    }

    /// An escape both libraries know, from its `\` on.
    fn escape(&mut self) -> Step<()> {
        let digits = match self.byte(self.at + 1) {
            Some(
                b'0' | b'a' | b'b' | b't' | b'\t' | b'n' | b'v' | b'f' | b'r' | b'e' | b' ' | b'"'
                | b'/' | b'\\' | b'N' | b'_' | b'L' | b'P',
            ) => 0,
            Some(b'x') => 2,
            Some(b'u') => 4,
            Some(b'U') => 8,
            _ => return self.gave_up("an escape"),
        };
        let digits = self.at + 2..self.at + 2 + digits;
        if !digits.is_empty() {
            let is_character = self
                .text
                .get(digits.clone())
                .filter(|code| code.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|code| u32::from_str_radix(code, 16).ok())
                .and_then(char::from_u32)
                .is_some();
            if !is_character {
                return self.gave_up("an escape");
            }
        }
        self.at = digits.end;
        Ok(())
    }

    /// A block scalar in the collection at the column `parent`, from its `|`
    /// or `>` on.
    fn block_scalar(&mut self, parent: Option<usize>, context: u8) -> Step<()> {
        let Some(parent) = parent else {
            return self.gave_up("a block scalar as a root");
        };
        let header = self.at;
        self.at += 1;
        let (mut chomping, mut digit) = (None, None);
        for _ in 0..2 {
            match self.peek() {
                Some(b @ (b'+' | b'-')) if chomping.is_none() => chomping = Some(b),
                Some(b @ b'1'..=b'9') if digit.is_none() => digit = Some(usize::from(b - b'0')),
                _ => break,
            }
            self.at += 1;
        }
        self.past_comment();
        if !self.past_line_break() {
            return self.gave_up("no line behind the header of a block scalar");
        }
        // The blank lines in front of the text, and its indentation.
        let mut longest_blank = 0;
        let indent = loop {
            let most = digit.map_or(usize::MAX, |digit| parent + digit);
            self.past_indent(most)?;
            let column = self.at - self.line;
            match self.peek() {
                None => return self.gave_up("a block scalar with no text"),
                Some(b'\n' | b'\r') => {
                    longest_blank = longest_blank.max(column);
                    self.past_line_break();
                }
                Some(_) if digit.is_some() => {
                    if column < most {
                        return self.gave_up("a block scalar with no text");
                    }
                    break most;
                }
                Some(_) => {
                    if column <= parent || longest_blank > column {
                        return self.gave_up("a block scalar with no text or an odd first line");
                    }
                    break column;
                }
            }
        };
        let start = self.at;
        // Its lines, and the blank ones behind it.
        loop {
            self.at += len_without(&self.bytes[self.at..], ENDS_LINE);
            while self.past_line_break() {
                self.past_indent(indent)?;
            }
            if self.at - self.line < indent || self.peek().is_none() {
                break;
            }
        }
        let last_line = &self.bytes[self.line..self.at];
        if self.peek().is_none() && !last_line.is_empty() && last_line.iter().all(|&b| b == b' ') {
            return self.gave_up("blanks with no line break behind a block scalar");
        }
        let header = BlockHeader {
            at: offset(header),
            indent: offset(indent),
        };
        let id = self
            .nodes
            .flagged_node(Kind::Block, start, self.at, context);
        self.notes.headers.push((id, header));
        self.next_token()
    }

    /// Passes up to `most` blanks at the start of a line.
    fn past_indent(&mut self, most: usize) -> Step<()> {
        while self.peek() == Some(b' ') && self.at - self.line < most {
            self.at += 1;
        }
        if self.peek() == Some(b'\t') && self.at - self.line < most {
            return self.gave_up("a tab in the indentation");
        }
        Ok(())
    }
}

/// A hash of `text`. Two keys with one hash make the reader give up, so a
/// bad one costs time and nothing else.
fn hash_of(text: &[u8]) -> u64 {
    const SEED: u64 = 0x9E37_79B9_7F4A_7C15;
    let mix = |hash: u64, word: u64| {
        let product = u128::from(hash ^ word) * u128::from(SEED);
        // The two halves of the product.
        (product as u64) ^ ((product >> 64) as u64)
    };
    let mut hash = mix(SEED, text.len() as u64);
    let (words, rest) = text.as_chunks::<8>();
    for &word in words {
        hash = mix(hash, u64::from_le_bytes(word));
    }
    mix(hash, rest.iter().fold(0, |w, &b| w << 8 | u64::from(b)))
}

/// The text of the block scalar `id` of `nodes`, the table of `source`.
pub(crate) fn block_text(nodes: &NodeTable, id: NodeId, source: &[u8]) -> String {
    let headers = nodes
        .yaml_notes()
        .map(|notes| notes.headers.as_slice())
        .unwrap_or_default();
    let Ok(header) = headers.binary_search_by_key(&id, |(node, _)| *node) else {
        return String::new();
    };
    let header = headers[header].1;
    let text = source
        .get(header.at as usize..nodes.node(id).end as usize)
        .and_then(|text| std::str::from_utf8(text).ok())
        .unwrap_or_default();
    let (first, lines) = text.split_once('\n').unwrap_or((text, ""));
    let folded = first.starts_with('>');
    let chomping = first[1..]
        .bytes()
        .take_while(|b| matches!(b, b'+' | b'-' | b'1'..=b'9'))
        .find(|b| matches!(b, b'+' | b'-'));

    let mut out = String::with_capacity(lines.len());
    // The line breaks not written yet: the one of the last line with text,
    // and those of the blank lines behind it.
    let (mut is_pending, mut blank_lines) = (false, 0);
    let mut was_indented = false;
    let breaks = |out: &mut String, count: usize| out.extend(std::iter::repeat_n('\n', count));
    for line in lines.split_inclusive('\n') {
        let (line, ends) = match line.strip_suffix('\n') {
            Some(line) => (line.strip_suffix('\r').unwrap_or(line), true),
            None => (line, false),
        };
        let indent = line
            .bytes()
            .take(header.indent as usize)
            .take_while(|&b| b == b' ')
            .count();
        let line = &line[indent..];
        if line.is_empty() {
            blank_lines += usize::from(ends);
            continue;
        }
        let is_indented = line.starts_with([' ', '\t']);
        if folded && is_pending && !was_indented && !is_indented {
            if blank_lines == 0 {
                out.push(' ');
            }
        } else if is_pending {
            out.push('\n');
        }
        breaks(&mut out, blank_lines);
        out.push_str(line);
        (is_pending, blank_lines, was_indented) = (ends, 0, is_indented);
    }
    if chomping != Some(b'-') && is_pending {
        out.push('\n');
    }
    if chomping == Some(b'+') {
        breaks(&mut out, blank_lines);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::make::{ROOT, value_of};

    /// What the reader makes of `text`, as JSON; in a build with debug
    /// assertions the libraries have made the same of it.
    fn json(text: &str) -> String {
        let nodes = match nodes_of(text.as_bytes()) {
            Ok(_) => read(text.as_bytes()).expect("it was read"),
            Err(gave_up) => panic!("{text:?}: {gave_up:?}"),
        };
        let value: Value = value_of(&nodes, ROOT, text.as_bytes());
        value.to_serde_json().to_string()
    }

    fn assert_read(cases: &[(&str, &str)]) {
        for (text, expected) in cases {
            assert_eq!(json(text), *expected, "{text:?}");
        }
    }

    #[test]
    fn block_collections_are_read() {
        assert_read(&[
            ("a: 1\nb:\n  c: x y\n", r#"{"a":1,"b":{"c":"x y"}}"#),
            ("- 1\n- - 2\n  - 3\n-\n  - 4\n", "[1,[2,3],[4]]"),
            ("- a: 1\n  b: 2\n- c: 3\n", r#"[{"a":1,"b":2},{"c":3}]"#),
            ("a:\n- 1\n- 2\nb: 3\n", r#"{"a":[1,2],"b":3}"#),
            ("a:\nb:\n- \n-\n", r#"{"a":null,"b":[null,null]}"#),
            ("a : 1\n\"b\" : 2\n'c': 3", r#"{"a":1,"b":2,"c":3}"#),
            ("  a: 1\n  b: 2\n", r#"{"a":1,"b":2}"#),
        ]);
    }

    #[test]
    fn flow_collections_are_read() {
        assert_read(&[
            ("[]", "[]"),
            ("{}\n", "{}"),
            ("a: [1, x y, 'z', ]\n", r#"{"a":[1,"x y","z"]}"#),
            (
                "a: {b: 1, c: {d: [2]}, \"e\":3}\n",
                r#"{"a":{"b":1,"c":{"d":[2]},"e":3}}"#,
            ),
            ("a: [\n  1, # one\n\n  2\n  ]\n", r#"{"a":[1,2]}"#),
            (
                "a: [b: 1, c, d: {e: 2}]\n",
                r#"{"a":[{"b":1},"c",{"d":{"e":2}}]}"#,
            ),
            ("a: [http://x/y, a:b]\n", r#"{"a":["http://x/y","a:b"]}"#),
        ]);
    }

    #[test]
    fn scalars_are_typed_as_the_libraries_type_them() {
        assert_read(&[
            (
                "[1, -2, 0x1F, 1.50, .5, true, False, yes, ~, null, 012]",
                r#"[1,-2,31,1.5,0.5,true,false,"yes",null,null,"012"]"#,
            ),
            ("a: b#c d # e\n", r#"{"a":"b#c d"}"#),
            ("a: b:c\n", r#"{"a":"b:c"}"#),
            ("a: '#'\n", r##"{"a":"#"}"##),
            ("a: -x\n", r#"{"a":"-x"}"#),
        ]);
        assert_eq!(json("a: 'it''s'\n"), r#"{"a":"it's"}"#);
        assert_eq!(
            json("a: \"\\x41\\u00e9\\U0001F600\\t\\\"\\/\"\n"),
            "{\"a\":\"A\u{e9}\u{1f600}\\t\\\"/\"}"
        );
    }

    #[test]
    fn block_scalars_are_read() {
        assert_read(&[
            ("a: |\n  x\n\n   y\nb: 1\n", r#"{"a":"x\n\n y\n","b":1}"#),
            ("a: |-\n  x\n\n", r#"{"a":"x"}"#),
            ("a: |+\n  x\n\n", r#"{"a":"x\n\n"}"#),
            ("a: |2\n   x\n  y\n", r#"{"a":" x\ny\n"}"#),
            ("a: |\n  x", r#"{"a":"x"}"#),
            (
                "a: >\n  x\n  y\n\n  z\n   in\n  u\n",
                r#"{"a":"x y\nz\n in\nu\n"}"#,
            ),
            ("- >- # why\n  x\n  y\n- 1\n", r#"["x y",1]"#),
            ("a: |\n\n  x\n", r#"{"a":"\nx\n"}"#),
        ]);
    }

    #[test]
    fn keys_are_the_text_of_their_value() {
        assert_read(&[
            (
                "1: a\n0x10: b\n1.50: c\ntrue: d\n~: e\non: f\n",
                r#"{"1":"a","16":"b","1.5":"c","true":"d","":"e","on":"f"}"#,
            ),
            ("'1': a\n\"true\": b\n", r#"{"1":"a","true":"b"}"#),
        ]);
        let is_respelled = |text: &str| {
            let nodes = read(text.as_bytes()).expect("it is read");
            nodes.has_respelled_keys()
        };
        assert!(is_respelled("1.50: a"));
        assert!(!is_respelled("1: a\ntrue: b\n'1.50': c\n"));
    }

    #[test]
    fn streams_are_read_with_their_documents() {
        let documents = |text: &str| {
            let nodes = read(text.as_bytes()).expect("it is read");
            let notes = nodes.yaml_notes().expect("its reader makes them");
            let starts = notes.documents.iter();
            starts.map(|d| (d.at, d.explicit)).collect::<Vec<_>>()
        };
        assert_eq!(documents("# x\na: 1\n"), [(4, false)]);
        assert_eq!(
            documents("---\na: 1\n---\n- |\n  x\n"),
            [(0, true), (9, true)]
        );
        assert_eq!(documents("a: |\n  x\n---\n"), [(0, false), (9, true)]);
        assert_eq!(documents("# x\n"), []);
        assert_read(&[
            ("a: |\n  x\n---\n- |\n  y\n", r#"[{"a":"x\n"},["y\n"]]"#),
            ("---\n---\n", "[null,null]"),
            ("---\n", "null"),
            ("", "null"),
        ]);
    }

    #[test]
    fn a_byte_order_mark_and_line_breaks_of_windows_are_read() {
        assert_read(&[(
            "\u{feff}a: |\r\n  x\r\n  y\r\nb: [1,\r\n  2]\r\n",
            r#"{"a":"x\ny\n","b":[1,2]}"#,
        )]);
    }

    #[test]
    fn what_it_does_not_read_is_left_to_the_libraries() {
        let long = format!("{}: 1", "k".repeat(1_100));
        let deep = "[".repeat(101) + &"]".repeat(101);
        for (text, why) in [
            ("a: &x 1\n", "an anchor"),
            ("a: *x\n", "an alias"),
            ("a: !!str 1\n", "a tag"),
            ("<<: {a: 1}\n", "a merge key"),
            ("%YAML 1.2\n---\na: 1\n", "a directive"),
            ("? a\n: 1\n", "a `?`"),
            ("a: 1\n...\n", "the end marker of a document"),
            ("a: 1\n\tb: 2\n", "a tab between tokens"),
            ("a: |\n\tx\n", "a tab in the indentation"),
            ("a: x\ty\n", "a tab in a plain scalar"),
            ("a: 1\na: 2\n", "a key given twice"),
            ("{a: 1, 'a': 2}", "a key given twice"),
            ("1.5: a\n1.50: b\n", "a key given twice"),
            ("0.0: a\n", "a zero as a key"),
            ("a: x\n  y\n", "a scalar over several lines"),
            ("a: 'x\n  y'\n", "a quoted scalar over several lines"),
            ("a: \"x\n  y\"\n", "a quoted scalar over several lines"),
            ("a: b: c\n", "a mapping on the line of its key"),
            ("a: \"\\q\"\n", "an escape"),
            ("a: \"\\uD800\"\n", "an escape"),
            ("{[a]: 1}", "a collection as a key"),
            ("{a, b: 1}", "a key with no value in a flow mapping"),
            ("[a: 1 }", "no `,` between the entries of a flow collection"),
            ("[1, 2", "a flow collection that is not closed"),
            ("a: [\n1]\n", "a flow collection not indented"),
            (
                "[a b-]",
                "a `-` at the end of a scalar in a flow collection",
            ),
            ("a: 'x' y\n", "something behind a value on its line"),
            ("a: 1\nb\n", "something between the keys of a mapping"),
            ("| \n  x\n", "a block scalar as a root"),
            ("a: |\n", "a block scalar with no text"),
            (
                "a: |\n  x\n ",
                "blanks with no line break behind a block scalar",
            ),
            ("a: @x\n", "a character that starts no scalar"),
            ("a: \u{85}\n", "a character that is a fault or a line break"),
            (
                "a: 1\rb: 2\n",
                "a character that is a fault or a line break",
            ),
            (&long, "a long key"),
            (&deep, "collections nested deep"),
        ] {
            let found = nodes_of(text.as_bytes()).map(|_| "taken");
            assert_eq!(found.map_err(|gave_up| gave_up.why), Err(why), "{text:?}");
        }
    }

    #[test]
    fn it_says_where_it_gave_up() {
        let gave_up = nodes_of(b"a: 1\nb: *x\n").expect_err("an alias is not read");
        assert_eq!(gave_up.at, 8);
        let gave_up = nodes_of(b"a: \xff").expect_err("that is no UTF-8");
        assert_eq!((gave_up.at, gave_up.why), (3, "no UTF-8"));
    }

    #[test]
    fn collections_as_deep_as_the_limit_are_read() {
        let deep = "[".repeat(MAX_DEPTH) + &"]".repeat(MAX_DEPTH);
        assert_eq!(json(&deep), deep);
    }
}
