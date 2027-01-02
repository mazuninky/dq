//! [`NodeTable`] — where every node of a document stands in its text.
//!
//! One flat list, in the order of the tree: a container, then everything
//! in it. A node is 16 bytes: where its text starts and ends, how many
//! nodes it is with all that is below it, and its kind. A key is a node in
//! front of its value. So a node has a number and no path, and a pointer
//! is found by going down the table: from one child to the next is one step,
//! however much is below it.
//!
//! The table of a JSON document holds all there is to know about it, and so
//! does that of a YAML or TOML one dq's own reader took: the
//! [`Value`](super::Value) is made from the table and the text
//! ([`super::make`]). The readers of other formats, and the YAML libraries
//! and `toml_edit`, make the value themselves and fill the table beside it.

pub(crate) mod assembly;

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::source::SourceBytes;
use super::spans::{SpanContext, SpanMap, ValueSpan};
use super::{bom_end, make};
use crate::error::Error;
use crate::ir::InlineBaseline;
use crate::parsers::toml_read;
use crate::pointer::{Pointer, Segment};

/// The number of a node in its [`NodeTable`].
pub(crate) type NodeId = u32;

/// What a node is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Kind {
    Null,
    True,
    False,
    Number,
    String,
    /// A YAML scalar without quotes that its text makes what it is.
    Plain,
    /// A YAML block scalar: a string, its header in [`YamlNotes::headers`].
    Block,
    /// A scalar of a format whose reader makes the values itself; in a text
    /// of TOML a date or time.
    Scalar,
    Array,
    Object,
    /// The key of the node behind it.
    Key,
}

impl Kind {
    pub(crate) fn is_container(self) -> bool {
        matches!(self, Self::Array | Self::Object)
    }
}

/// A string or key with an escape in it, as the source has it.
pub(crate) const ESCAPED: u8 = 1;
/// A key whose text is in [`NodeTable::texts`], not in the source.
const STORED: u8 = 1 << 1;
/// Nobody said where the node stands: no position is given for it.
const UNPLACED: u8 = 1 << 2;
/// A key nobody can name: no lookup finds its value.
const NAMELESS: u8 = 1 << 5;
/// The contexts of a [`ValueSpan`] in two bits. Of a node of TOML that has
/// its lines from the text only the first is kept: it is inside an inline
/// collection.
pub(crate) const FLOW: u8 = 1 << 3;
pub(crate) const ITEM: u8 = 1 << 4;
/// A string or key that has no quotes around it in the source.
pub(crate) const PLAIN: u8 = 1 << 6;

/// How the keys and scalars of a source are spelled, and what its lines are
/// to a node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Syntax {
    /// That of JSON, and of YAML, whose table has [`YamlNotes`] beside it.
    #[default]
    Json,
    Toml,
    /// The reader makes the values, and stores a key that the text does not
    /// have as it reads. A node has a position and no lines, but for a
    /// heredoc, the one node with a baseline.
    Hcl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Node {
    pub(crate) start: u32,
    pub(crate) end: u32,
    /// The node and everything below it.
    size: u32,
    pub(crate) kind: Kind,
    flags: u8,
}

impl Node {
    pub(crate) fn range(&self) -> Range<usize> {
        self.start as usize..self.end as usize
    }

    /// Whether the text, a string or a key, has an escape in it.
    pub(crate) fn is_escaped(&self) -> bool {
        self.flags & ESCAPED != 0
    }

    /// Whether the text, a string or a key, has no quotes around it.
    pub(crate) fn is_plain(&self) -> bool {
        self.flags & PLAIN != 0
    }

    /// Where the node stands among others, as its reader put it down.
    pub(crate) fn context(&self) -> SpanContext {
        match (self.flags & FLOW != 0, self.flags & ITEM != 0) {
            (false, false) => SpanContext::BlockMapValue,
            (false, true) => SpanContext::BlockSeqItem,
            (true, false) => SpanContext::FlowMapValue,
            (true, true) => SpanContext::FlowSeqItem,
        }
    }
}

/// What the table of a YAML text says beside its nodes, when dq's own reader
/// filled it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct YamlNotes {
    /// The header of every block scalar, by number of its node.
    pub(crate) headers: Vec<(NodeId, BlockHeader)>,
    /// The documents of the text.
    pub(crate) documents: Vec<DocumentStart>,
    /// A key without quotes is another text as the key of a value: `1.0` of
    /// `1.00`, nothing of `~`.
    pub(crate) has_respelled_keys: bool,
}

/// The line that begins a block scalar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockHeader {
    /// Where its `|` or `>` is.
    pub(crate) at: u32,
    /// How many blanks are taken off every line of the text.
    pub(crate) indent: u32,
}

/// Where a document of a YAML stream starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DocumentStart {
    /// Its `---`, or its first token.
    pub(crate) at: u32,
    /// Whether it has a `---`.
    pub(crate) explicit: bool,
}

/// The lines of a node, where its text does not tell them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Lines {
    start: u32,
    end: u32,
    indent: u32,
}

/// The nodes of a document. See the [module docs](self).
#[derive(Debug, Default)]
pub struct NodeTable {
    nodes: Vec<Node>,
    syntax: Syntax,
    /// The keys that are not in the source as they read, one after another.
    texts: String,
    /// One entry a node, or none at all: then the lines of a node are those
    /// its text is on, as in JSON.
    lines: Vec<Lines>,
    /// The nodes a text of another format begins in, by number.
    baselines: Vec<(NodeId, InlineBaseline)>,
    /// Of a YAML text read by dq's own reader.
    yaml: Option<Box<YamlNotes>>,
    /// See [`NodeTable::mark_astray`].
    astray: bool,
    /// Behind a lock only so that a document is `Sync`. Who reads many
    /// documents on several threads has each on one of them, and then nobody
    /// waits for it.
    lookups: Mutex<Lookups>,
}

/// What lookups by pointer left behind: for a container, the children in
/// the order they are looked for.
#[derive(Debug, Default)]
struct Lookups {
    /// How many children were passed by so far.
    passed: usize,
    by_container: HashMap<NodeId, Vec<NodeId>>,
}

/// The text of a YAML block scalar, behind the line of its header, is a text
/// from its start on.
pub(crate) const BLOCK_SCALAR: InlineBaseline = InlineBaseline {
    byte_start: 0,
    line: 1,
    col: 1,
};

/// A container with fewer nodes is walked every time.
const INDEXED_FROM: u32 = 64;

/// An offset in a text no longer than [`NodeTable::MAX_LEN`]. That of a
/// longer one is wrong, and [`NodeTable::checked`] lets no table with it out.
pub(crate) fn offset(at: usize) -> u32 {
    u32::try_from(at).unwrap_or(u32::MAX)
}

impl Clone for NodeTable {
    fn clone(&self) -> Self {
        Self {
            nodes: self.nodes.clone(),
            syntax: self.syntax,
            texts: self.texts.clone(),
            lines: self.lines.clone(),
            baselines: self.baselines.clone(),
            yaml: self.yaml.clone(),
            astray: self.astray,
            lookups: Mutex::default(),
        }
    }
}

/// What was looked up in it says nothing about a table.
impl PartialEq for NodeTable {
    fn eq(&self, other: &Self) -> bool {
        self.nodes == other.nodes
            && self.syntax == other.syntax
            && self.texts == other.texts
            && self.lines == other.lines
            && self.baselines == other.baselines
            && self.yaml == other.yaml
            && self.astray == other.astray
    }
}

impl NodeTable {
    /// The longest text with a table: an offset takes 32 bits, and its last
    /// value stands for no text.
    const MAX_LEN: usize = u32::MAX as usize - 1;

    /// Refuses a text of `len` bytes that is too long for a table.
    ///
    /// # Errors
    ///
    /// [`Error::Parse`], with no place, for a text of 4 GB or more.
    pub(crate) fn check_len(len: usize) -> Result<(), Error> {
        if len <= Self::MAX_LEN {
            return Ok(());
        }
        Err(Error::parse_without_place(format!(
            "the file has {len} bytes; files of 4 GB and more cannot be read"
        )))
    }

    /// The table of the nodes at `places`, each given by the keys and
    /// indices that lead to it, in any order; of two places for one node the
    /// first counts. The nodes on the way are in it without a position.
    ///
    /// # Errors
    ///
    /// [`Error::Parse`], with no place, when they are too many.
    pub fn of_places(
        places: impl IntoIterator<Item = (Vec<String>, Place)>,
    ) -> Result<Self, Error> {
        let mut places: Vec<_> = places.into_iter().collect();
        // Stable, so the first place of a node stays the first; a node comes
        // before what is in it.
        places.sort_by(|(a, _), (b, _)| a.cmp(b));
        places.dedup_by(|(later, _), (first, _)| later == first);
        let mut table = Self::default();
        if places.is_empty() {
            return Ok(table);
        }
        let root = table.open(Kind::Object);
        let mut open: Vec<(NodeId, String)> = Vec::new();
        for (path, place) in places {
            let shared = open
                .iter()
                .zip(&path)
                .take_while(|((_, key), segment)| key == *segment)
                .count();
            for (id, _) in open.drain(shared..).rev() {
                table.close(id);
            }
            for segment in path.into_iter().skip(shared) {
                table.key(&segment);
                open.push((table.open(Kind::Object), segment));
            }
            table.place(open.last().map_or(root, |(id, _)| *id), place);
        }
        for (id, _) in open.into_iter().rev() {
            table.close(id);
        }
        table.close(root);
        table.checked()
    }

    /// The table, when its nodes and the keys it stores can be told apart by
    /// 32 bits. A reader that fills one hands it out through this: those of
    /// a text that [`check_len`](Self::check_len) lets pass can take more
    /// than the text, as the keys of the rows of a Dockerfile do.
    ///
    /// # Errors
    ///
    /// [`Error::Parse`], with no place, when they cannot.
    pub(crate) fn checked(self) -> Result<Self, Error> {
        if Self::fits(self.nodes.len(), self.texts.len()) {
            return Ok(self);
        }
        Err(Error::parse_without_place(
            "the file cannot be read: what is in it takes more than 4 GB to keep track of",
        ))
    }

    fn fits(nodes: usize, texts: usize) -> bool {
        nodes.max(texts) <= Self::MAX_LEN
    }

    /// Say that the nodes are not those of the value next to them: who read
    /// the value found another number of documents in the text than who
    /// placed the nodes. A pointer then may lead to a node of another
    /// document, so none tells where a value is. An edit still goes by them,
    /// as it checks that the edited text reads as the value it should.
    pub(crate) fn mark_astray(&mut self) {
        self.astray = true;
    }

    /// Whether the nodes say nothing about where the value is: see
    /// [`Self::mark_astray`].
    pub(crate) fn is_astray(&self) -> bool {
        self.astray
    }

    // ---- filling ---------------------------------------------------------

    fn push(&mut self, node: Node) -> NodeId {
        let id = offset(self.nodes.len());
        self.nodes.push(node);
        id
    }

    /// Puts a node behind the nodes there are, its place not known.
    pub(crate) fn leaf(&mut self, kind: Kind) -> NodeId {
        self.lines.push(Lines::default());
        self.push(Node {
            start: 0,
            end: 0,
            size: 1,
            kind,
            flags: UNPLACED,
        })
    }

    /// Puts a container there, to be [`close`](Self::close)d behind its
    /// last child.
    pub(crate) fn open(&mut self, kind: Kind) -> NodeId {
        self.leaf(kind)
    }

    /// Ends the container `id`: all the nodes behind it are in it.
    pub(crate) fn close(&mut self, id: NodeId) {
        let size = offset(self.nodes.len()) - id;
        self.nodes[id as usize].size = size;
    }

    /// Puts a key there, for the node that comes next.
    pub(crate) fn key(&mut self, text: &str) -> NodeId {
        self.lines.push(Lines::default());
        self.stored_key(text);
        offset(self.nodes.len() - 1)
    }

    /// Puts a key there that the source does not have as it reads.
    pub(crate) fn stored_key(&mut self, text: &str) {
        let start = offset(self.texts.len());
        self.texts.push_str(text);
        self.push(Node {
            start,
            end: offset(self.texts.len()),
            size: 1,
            kind: Kind::Key,
            flags: STORED,
        });
    }

    /// Puts a key there that no pointer names.
    pub(crate) fn nameless_key(&mut self) {
        let id = self.key("");
        self.nodes[id as usize].flags |= NAMELESS;
    }

    /// Says where the node `id` stands.
    pub(crate) fn place(&mut self, id: NodeId, Place { span, baseline }: Place) {
        if let Some(span) = span {
            let node = &mut self.nodes[id as usize];
            node.start = offset(span.value_range.start);
            node.end = offset(span.value_range.end);
            node.flags = match span.context {
                SpanContext::BlockMapValue => 0,
                SpanContext::BlockSeqItem => ITEM,
                SpanContext::FlowMapValue => FLOW,
                SpanContext::FlowSeqItem => FLOW | ITEM,
            };
            self.lines[id as usize] = Lines {
                start: offset(span.line_range.start),
                end: offset(span.line_range.end),
                indent: span.indent,
            };
        }
        if let Some(baseline) = baseline {
            let at = self.baselines.partition_point(|(other, _)| *other < id);
            self.baselines.insert(at, (id, baseline));
        }
    }

    /// Puts a node there whose text is the bytes `start..end` of the
    /// source, which tells its lines too.
    pub(crate) fn source_node(&mut self, kind: Kind, start: usize, end: usize, escaped: bool) {
        self.flagged_node(kind, start, end, if escaped { ESCAPED } else { 0 });
    }

    /// [`source_node`](Self::source_node), with what `flags` say about it.
    pub(crate) fn flagged_node(
        &mut self,
        kind: Kind,
        start: usize,
        end: usize,
        flags: u8,
    ) -> NodeId {
        self.push(Node {
            start: offset(start),
            end: offset(end),
            size: 1,
            kind,
            flags,
        })
    }

    /// Puts an array around all the nodes there are, to be
    /// [`close`](Self::close)d behind those to come.
    pub(crate) fn wrap(&mut self) {
        let root = Node {
            start: 0,
            end: 0,
            size: offset(self.nodes.len() + 1),
            kind: Kind::Array,
            flags: 0,
        };
        self.nodes.insert(0, root);
    }

    /// Adds what the reader of a YAML text noted.
    pub(crate) fn with_yaml_notes(mut self, notes: YamlNotes) -> Self {
        self.yaml = Some(Box::new(notes));
        self
    }

    /// Puts a container of a source there, its text from `start` on, to be
    /// ended with [`close_source`](Self::close_source).
    pub(crate) fn open_source(&mut self, kind: Kind, start: usize) -> NodeId {
        self.flagged_node(kind, start, start, 0)
    }

    /// Ends the container `id`, its text before byte `end`.
    pub(crate) fn close_source(&mut self, id: NodeId, end: usize) {
        self.nodes[id as usize].end = offset(end);
        self.close(id);
    }

    /// The table with room for `nodes` nodes.
    pub(crate) fn with_capacity(nodes: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(nodes),
            ..Self::default()
        }
    }

    /// The table of a source in `syntax`, with room for `nodes` nodes.
    pub(crate) fn with_syntax(syntax: Syntax, nodes: usize) -> Self {
        Self {
            syntax,
            ..Self::with_capacity(nodes)
        }
    }

    /// Puts a node there that starts at the byte `start` of the source, or
    /// has no position; a container is to be [`close`](Self::close)d behind
    /// its last child.
    pub(crate) fn open_at(&mut self, kind: Kind, start: Option<usize>) -> NodeId {
        match start {
            Some(start) => self.open_source(kind, start),
            None => self.flagged_node(kind, 0, 0, UNPLACED),
        }
    }

    /// Puts the nodes `ids` of `other`, a table of the same source, behind
    /// those there are. What is below one of them has to be among them. The
    /// texts of the keys `other` stores are not copied.
    fn copy_from(&mut self, other: &Self, ids: Range<NodeId>) {
        let to = self.len();
        let first = other.baselines.partition_point(|(id, _)| *id < ids.start);
        let within = other.baselines[first..]
            .iter()
            .take_while(|(id, _)| *id < ids.end);
        self.baselines
            .extend(within.map(|(id, baseline)| (id - ids.start + to, *baseline)));
        let ids = ids.start as usize..ids.end as usize;
        self.nodes.extend_from_slice(&other.nodes[ids]);
    }

    // ---- reading ---------------------------------------------------------

    /// How many nodes there are, keys too.
    pub(crate) fn len(&self) -> NodeId {
        offset(self.nodes.len())
    }

    pub(crate) fn syntax(&self) -> Syntax {
        self.syntax
    }

    /// The keys among the nodes `ids`, which are members one after another,
    /// but none of those inside a member.
    pub(crate) fn keys_within(&self, ids: Range<NodeId>) -> impl Iterator<Item = NodeId> + '_ {
        let first = (!ids.is_empty()).then_some(ids.start);
        std::iter::successors(first, move |&key| {
            let next = self.past(key + 1);
            (next < ids.end).then_some(next)
        })
    }

    /// Whether no node is known.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// What the reader of a YAML text noted beside the nodes: none when it
    /// was not dq's own, and then the table does not tell the values.
    pub(crate) fn yaml_notes(&self) -> Option<&YamlNotes> {
        self.yaml.as_deref()
    }

    /// See [`YamlNotes::has_respelled_keys`].
    pub(crate) fn has_respelled_keys(&self) -> bool {
        self.yaml_notes()
            .is_some_and(|notes| notes.has_respelled_keys)
    }

    pub(crate) fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    /// The node behind `id` and all that is below it.
    pub(crate) fn past(&self, id: NodeId) -> NodeId {
        id + self.nodes[id as usize].size
    }

    /// The children of the container `id` in order: items, or the values
    /// of an object each behind its key.
    pub(crate) fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + Clone + '_ {
        let end = self.past(id);
        let is_object = self.node(id).kind == Kind::Object;
        let has_any = self.node(id).kind.is_container() && end > id + 1;
        let first = has_any.then(|| id + 1 + u32::from(is_object));
        std::iter::successors(first, move |&child| {
            let next = self.past(child);
            (next < end).then(|| next + u32::from(is_object))
        })
    }

    /// Says that the text of the node put there last is one of another format
    /// that begins as `baseline` says.
    pub(crate) fn add_baseline(&mut self, baseline: InlineBaseline) {
        let id = self.len().saturating_sub(1);
        self.baselines.push((id, baseline));
    }

    /// The text of the key in front of the object member `value`, in the
    /// document `source`.
    pub(crate) fn key_of<'a>(&'a self, value: NodeId, source: &'a [u8]) -> Cow<'a, str> {
        let key = self.node(value - 1);
        if key.flags & STORED != 0 {
            return Cow::Borrowed(&self.texts[key.range()]);
        }
        self.string_at(key, source)
    }

    /// The text of the string or key `node`, which is in `source`.
    pub(crate) fn string_at<'a>(&self, node: &Node, source: &'a [u8]) -> Cow<'a, str> {
        match self.syntax {
            Syntax::Json => make::string_at(node, source),
            Syntax::Toml => toml_read::string_at(node, source),
            Syntax::Hcl => Cow::Borrowed(make::literal_of(node, source)),
        }
    }

    fn is_key(&self, value: NodeId, text: &str, source: &[u8]) -> bool {
        let key = self.node(value - 1);
        if key.flags & NAMELESS != 0 {
            return false;
        }
        if key.flags & (STORED | ESCAPED) != 0 || self.syntax != Syntax::Json {
            return self.key_of(value, source) == text;
        }
        if key.is_plain() {
            return source[key.range()] == *text.as_bytes();
        }
        // Between its quotes.
        source[key.start as usize + 1..key.end as usize - 1] == *text.as_bytes()
    }

    /// The item `at` of the array `id`.
    fn item(&self, id: NodeId, at: usize, source: &[u8]) -> Option<NodeId> {
        self.indexed(id, source, |items| items.get(at).copied())
            .unwrap_or_else(|| self.passing_by(self.children(id)).nth(at))
    }

    /// The value under `key` in the object `id`: the last one, when the key
    /// is there more than once.
    fn member(&self, id: NodeId, key: &str, source: &[u8]) -> Option<NodeId> {
        self.indexed(id, source, |members| {
            let behind = members.partition_point(|&member| *self.key_of(member, source) <= *key);
            let last = members[..behind].last().copied()?;
            self.is_key(last, key, source).then_some(last)
        })
        .unwrap_or_else(|| {
            self.passing_by(self.children(id))
                .filter(|&member| self.is_key(member, key, source))
                .last()
        })
    }

    /// `children`, counted as a lookup passes them by.
    fn passing_by(&self, children: impl Iterator<Item = NodeId>) -> impl Iterator<Item = NodeId> {
        struct Passing<'t>(&'t NodeTable, usize);
        impl Drop for Passing<'_> {
            fn drop(&mut self) {
                self.0.lookups().passed += self.1;
            }
        }
        let mut passing = Passing(self, 0);
        children.inspect(move |_| {
            let Passing(_, count) = &mut passing;
            *count += 1;
        })
    }

    /// What `find` makes of the index of the container `id`: its items, or
    /// its members by key, those of one key as they are in the source. None
    /// without an index.
    fn indexed<T>(
        &self,
        id: NodeId,
        source: &[u8],
        find: impl FnOnce(&[NodeId]) -> T,
    ) -> Option<T> {
        if self.node(id).size < INDEXED_FROM {
            return None;
        }
        let mut lookups = self.lookups();
        // An index costs about a walk over the container. Before lookups
        // have passed by as many nodes as there are, none is made.
        if lookups.passed < self.nodes.len() && !lookups.by_container.contains_key(&id) {
            return None;
        }
        let children = lookups.by_container.entry(id).or_insert_with(|| {
            let mut children: Vec<NodeId> = self.children(id).collect();
            if self.node(id).kind == Kind::Object {
                children.retain(|&child| self.node(child - 1).flags & NAMELESS == 0);
                children.sort_by(|&a, &b| self.key_of(a, source).cmp(&self.key_of(b, source)));
            }
            children
        });
        Some(find(children))
    }

    fn lookups(&self) -> MutexGuard<'_, Lookups> {
        self.lookups.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The child of `id` that the pointer segment `segment`, unescaped,
    /// names. An array index counts only in its canonical form.
    fn child(&self, id: NodeId, segment: &str, source: &[u8]) -> Option<NodeId> {
        match self.node(id).kind {
            Kind::Object => self.member(id, segment, source),
            Kind::Array => {
                let is_canonical = segment == "0" || !segment.starts_with(['0', '+']);
                let at = segment.parse().ok().filter(|_| is_canonical)?;
                self.item(id, at, source)
            }
            _ => None,
        }
    }

    /// The node `pointer` names below `root` in the document `source`.
    pub(crate) fn find(&self, root: NodeId, pointer: &Pointer, source: &[u8]) -> Option<NodeId> {
        if self.is_empty() {
            return None;
        }
        pointer
            .segments()
            .iter()
            .try_fold(root, |at, segment| match segment {
                Segment::Key(key) => self.child(at, key, source),
                Segment::Index(index) if self.node(at).kind == Kind::Array => {
                    self.item(at, *index, source)
                }
                Segment::Index(index) => self.child(at, &index.to_string(), source),
            })
    }

    /// The node at `canonical`, a pointer as
    /// [`Pointer::as_canonical`] spells it, or one with an empty segment.
    pub(crate) fn find_canonical(&self, canonical: &str, source: &[u8]) -> Option<NodeId> {
        if self.is_empty() {
            return None;
        }
        canonical.split('/').skip(1).try_fold(0, |at, segment| {
            if segment.contains('~') {
                let segment = segment.replace("~1", "/").replace("~0", "~");
                return self.child(at, &segment, source);
            }
            self.child(at, segment, source)
        })
    }

    /// Whether the node `id` has a place. None has a node nobody placed, nor,
    /// but in HCL, a container with something in it.
    fn has_place(&self, id: NodeId) -> bool {
        let node = self.node(id);
        let is_filled_source = self.lines.is_empty() && node.size > 1;
        node.flags & UNPLACED == 0 && (!is_filled_source || self.syntax == Syntax::Hcl)
    }

    /// Where the node `id` stands, when it [has a place](Self::has_place).
    pub(crate) fn span(&self, id: NodeId, source: &SourceBytes) -> Option<ValueSpan> {
        if !self.has_place(id) {
            return None;
        }
        let node = self.node(id);
        if self.yaml.is_some() {
            return Some(crate::parsers::yaml_spans::span_of_node(self, id, source));
        }
        let value_range = node.range();
        if let Some(lines) = self.lines.get(id as usize) {
            return Some(ValueSpan {
                value_range,
                line_range: lines.start as usize..lines.end as usize,
                indent: lines.indent,
                context: node.context(),
            });
        }
        match self.syntax {
            Syntax::Json => {}
            Syntax::Toml => return Some(self.toml_span(id, source)),
            Syntax::Hcl => return Some(self.hcl_span(id, source)),
        }
        let line_range = source.lines().lines_of(source, &value_range);
        let blanks = source[line_range.clone()]
            .iter()
            .take_while(|b| matches!(b, b' ' | b'\t'));
        Some(ValueSpan {
            indent: offset(blanks.count()),
            line_range,
            context: if self.is_item(id) {
                SpanContext::BlockSeqItem
            } else {
                SpanContext::BlockMapValue
            },
            value_range,
        })
    }

    /// [`Self::span`] in HCL: a position and nothing more. That of a heredoc
    /// covers its content, which starts behind the indent taken off its first
    /// line.
    fn hcl_span(&self, id: NodeId, source: &SourceBytes) -> ValueSpan {
        let value_range = self.node(id).range();
        let baseline = self.baseline(id);
        let start = match baseline {
            Some(_) => source.lines().lines_of(source, &value_range).start,
            None => value_range.start,
        };
        ValueSpan {
            line_range: start..value_range.end,
            value_range,
            indent: baseline.map_or(0, |baseline| baseline.col - 1),
            context: SpanContext::BlockMapValue,
        }
    }

    /// [`Self::span`] of a scalar or an empty inline collection of TOML.
    fn toml_span(&self, id: NodeId, source: &SourceBytes) -> ValueSpan {
        let node = self.node(id);
        let value_range = node.range();
        let mut lines = source.lines().lines_of(source, &value_range);
        if lines.start == 0 {
            // Who removes the first line leaves the byte order mark there.
            lines.start = bom_end(source).min(value_range.start);
        }
        let blanks = source[lines.start..value_range.start]
            .iter()
            .take_while(|b| matches!(b, b' ' | b'\t'));
        let in_flow = node.flags & FLOW != 0;
        // The context of an empty collection is its own, and its lines are
        // those of the entry it is the value of, so that the entry goes as a
        // whole.
        let context = match node.kind {
            Kind::Array => SpanContext::FlowSeqItem,
            Kind::Object => SpanContext::FlowMapValue,
            _ if in_flow && self.is_item(id) => SpanContext::FlowSeqItem,
            _ if in_flow => SpanContext::FlowMapValue,
            _ => SpanContext::BlockMapValue,
        };
        ValueSpan {
            indent: offset(blanks.count()),
            line_range: if in_flow { value_range.clone() } else { lines },
            context,
            value_range,
        }
    }

    /// The nodes from `id` on that are in it and have a place, with it.
    pub(crate) fn spans_within<'a>(
        &'a self,
        id: NodeId,
        source: &'a SourceBytes,
    ) -> impl Iterator<Item = (NodeId, ValueSpan)> + 'a {
        let nodes = if self.is_empty() {
            0..0
        } else {
            id..self.past(id)
        };
        source.lines().make(source);
        nodes
            .filter(|&id| self.node(id).kind != Kind::Key)
            .filter_map(|id| Some((id, self.span(id, source)?)))
    }

    /// The last node of `id` and all that is below it that is no empty
    /// container; `None` when there is none.
    pub(crate) fn last_within(&self, id: NodeId) -> Option<NodeId> {
        (id..self.past(id))
            .rev()
            .find(|&id| !self.node(id).kind.is_container())
    }

    /// Where the text of the node `id` starts, when it has a place.
    pub(crate) fn start(&self, id: NodeId) -> Option<usize> {
        self.has_place(id).then(|| self.node(id).start as usize)
    }

    /// The pointer segment, escaped, of `child`, the child `at` of `id`.
    pub(crate) fn segment(&self, id: NodeId, at: usize, child: NodeId, source: &[u8]) -> String {
        if self.node(id).kind == Kind::Array {
            return at.to_string();
        }
        if self.node(child - 1).flags & NAMELESS != 0 {
            return "~".to_owned();
        }
        crate::pointer::escape_segment(&self.key_of(child, source)).into_owned()
    }

    /// The place of every node that has one, by its canonical pointer.
    pub(crate) fn by_pointer(&self, source: &SourceBytes) -> SpanMap {
        source.lines().make(source);
        let mut spans = SpanMap::new();
        let mut open = vec![(0, String::new())];
        // A stack of what is left to do, the last child at the bottom.
        while let Some((id, pointer)) = open.pop() {
            if self.is_empty() {
                break;
            }
            let children: Vec<_> = self
                .children(id)
                .enumerate()
                .map(|(at, child)| {
                    let segment = self.segment(id, at, child, source);
                    (child, format!("{pointer}/{segment}"))
                })
                .collect();
            if let Some(span) = self.span(id, source) {
                spans.insert(pointer, span);
            }
            open.extend(children.into_iter().rev());
        }
        spans
    }

    /// Whether `id` is an item of an array: the root and the values of
    /// members are not.
    fn is_item(&self, id: NodeId) -> bool {
        id.checked_sub(1)
            .is_some_and(|before| self.node(before).kind != Kind::Key)
    }

    /// Where a text of another format begins in the node `id`.
    pub(crate) fn baseline(&self, id: NodeId) -> Option<InlineBaseline> {
        if self.node(id).kind == Kind::Block {
            return Some(BLOCK_SCALAR);
        }
        let at = self
            .baselines
            .binary_search_by_key(&id, |(node, _)| *node)
            .ok()?;
        Some(self.baselines[at].1)
    }
}

/// Where a node stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// Its text and lines.
    pub span: Option<ValueSpan>,
    /// Where a text of another format begins in it, for a node that is one.
    pub baseline: Option<InlineBaseline>,
}

impl From<ValueSpan> for Place {
    fn from(span: ValueSpan) -> Self {
        Self {
            span: Some(span),
            baseline: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Document;
    use crate::parsers::{parse_json_with_spans, parse_yaml_with_spans};

    fn json(text: &str) -> Document {
        parse_json_with_spans(text.as_bytes()).expect("parses")
    }

    fn text_at<'a>(doc: &'a Document, pointer: &str) -> Option<&'a str> {
        let id = doc.nodes.find_canonical(pointer, doc.original_bytes())?;
        let range = doc.nodes.node(id).range();
        Some(std::str::from_utf8(&doc.original_bytes()[range]).expect("on characters"))
    }

    #[test]
    fn a_node_is_sixteen_bytes() {
        assert_eq!(size_of::<Node>(), 16);
    }

    #[test]
    fn a_pointer_finds_the_text_of_its_node() {
        let doc = json(r#"{"a": [1, {"b/c": "x"}, []], "\u0061b": {"~": null}, "": 5}"#);
        for (pointer, text) in [
            ("/a", Some(r#"[1, {"b/c": "x"}, []]"#)),
            ("/a/0", Some("1")),
            ("/a/1/b~1c", Some(r#""x""#)),
            ("/a/2", Some("[]")),
            ("/ab/~0", Some("null")),
            ("/", Some("5")),
            ("/a/3", None),
            ("/a/01", None),
            ("/a/+1", None),
            ("/a/0/x", None),
            ("/c", None),
        ] {
            assert_eq!(text_at(&doc, pointer), text, "{pointer}");
        }
        assert_eq!(doc.nodes.find_canonical("", b""), Some(0));
        assert_eq!(NodeTable::default().find_canonical("", b""), None);
    }

    #[test]
    fn of_a_key_given_twice_the_last_value_counts() {
        let doc = json(r#"{"a": 1, "b": 2, "a": 3}"#);
        assert_eq!(text_at(&doc, "/a"), Some("3"));
        let spans: Vec<_> = doc.spans().into_iter().collect();
        let places: Vec<_> = spans
            .iter()
            .map(|(pointer, span)| (pointer.as_str(), span.value_range.clone()))
            .collect();
        assert_eq!(places, [("/a", 22..23), ("/b", 14..15)]);
    }

    #[test]
    fn many_lookups_find_what_one_does() {
        // Enough children for an index, and enough lookups to make it, with
        // a key given twice among them.
        let members: Vec<_> = (0..300).map(|i| format!("\"k{i}\": {i}")).collect();
        let text = format!(
            r#"{{"o": {{{}, "k7": 1007}}, "l": [{}]}}"#,
            members.join(", "),
            (0..300)
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        let doc = json(&text);
        for _ in 0..2 {
            for i in 0..300 {
                let n = i.to_string();
                let member = if i == 7 { "1007" } else { &n };
                assert_eq!(text_at(&doc, &format!("/o/k{i}")), Some(member));
                assert_eq!(text_at(&doc, &format!("/l/{i}")), Some(n.as_str()));
            }
            assert_eq!(text_at(&doc, "/o/k"), None);
            assert_eq!(text_at(&doc, "/l/300"), None);
        }
        // That of the root too.
        assert_eq!(doc.nodes.lookups().by_container.len(), 3);
    }

    #[test]
    fn a_key_no_pointer_can_name_is_found_by_none() {
        // The entry is there, and a key whose text is its stand-in is not
        // taken for it.
        let doc = parse_yaml_with_spans(b"? &x [1, 2]\n: a\n\"~\": b\n").expect("parses");
        let by_pointer = doc.spans();
        assert_eq!(by_pointer.len(), 2, "{by_pointer:?}");
        assert_eq!(text_at(&doc, "/~0"), Some("b"));
    }

    #[test]
    fn places_in_any_order_make_one_table() {
        let place = |at: usize| {
            Place::from(ValueSpan {
                value_range: at..at,
                line_range: at..at,
                indent: 0,
                context: SpanContext::BlockMapValue,
            })
        };
        let path = |path: &str| -> Vec<String> { path.split('/').map(str::to_owned).collect() };
        let table = NodeTable::of_places([
            (path("b/0/c"), place(1)),
            (path("a"), place(2)),
            (path("b/10"), place(3)),
            (path("b"), place(4)),
            (path("a"), place(5)),
            (path("b/0/a~"), place(6)),
        ])
        .expect("is small");
        let source = SourceBytes::default();
        let start = |pointer: &str| {
            let id = table.find_canonical(pointer, &source)?;
            Some(table.span(id, &source)?.value_range.start)
        };
        assert_eq!(start("/a"), Some(2), "the first place of a node counts");
        assert_eq!(start("/b"), Some(4));
        assert_eq!(start("/b/0/c"), Some(1));
        assert_eq!(start("/b/0/a~0"), Some(6));
        assert_eq!(start("/b/10"), Some(3));
        assert_eq!(start("/b/0"), None, "on the way, with no place of its own");
        assert_eq!(start(""), None);
        assert_eq!(start("/b/1"), None);
    }

    #[test]
    fn spans_are_those_of_the_lines_the_text_is_on() {
        let doc = json("{\n  \"a\": {},\n  \"b\": [true,\n    \"x\"]\n}\n");
        let span = |pointer: &str| doc.span_of(pointer);
        assert_eq!(
            span("/a"),
            Some(ValueSpan {
                value_range: 9..11,
                line_range: 2..13,
                indent: 2,
                context: SpanContext::BlockMapValue,
            })
        );
        assert_eq!(span("/b"), None, "a container with something in it");
        assert_eq!(
            span("/b/1").map(|span| (span.line_range, span.indent, span.context)),
            Some((27..36, 4, SpanContext::BlockSeqItem))
        );
    }

    #[test]
    fn a_text_of_four_gigabytes_is_refused_before_it_is_read() {
        assert_eq!(NodeTable::MAX_LEN, 4_294_967_294);
        assert!(NodeTable::check_len(NodeTable::MAX_LEN).is_ok());
        let err = NodeTable::check_len(NodeTable::MAX_LEN + 1).expect_err("too long");
        assert!(matches!(err, Error::Parse { file: None, .. }), "{err:?}");
        assert_eq!(err.place(), None);
        assert_eq!(
            err.to_string(),
            "parse error: the file has 4294967295 bytes; files of 4 GB and more cannot be read"
        );
    }

    #[test]
    fn a_table_that_outgrew_its_offsets_is_refused() {
        let most = NodeTable::MAX_LEN;
        assert!(NodeTable::fits(most, most));
        assert!(!NodeTable::fits(most + 1, 0));
        assert!(!NodeTable::fits(0, most + 1));
    }
}
