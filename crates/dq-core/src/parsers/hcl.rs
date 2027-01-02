//! HCL 2 (HashiCorp Configuration Language) parser and writer.
//!
//! M5 v1: read+best-effort write. Comments, operator spacing, and original
//! number-literal formatting are NOT preserved on the write path — see
//! design D1 / D11. Block syntax `block_type "label" { ... }` becomes
//! `Map { block_type: { label: { ... } } }` (one nesting level per label),
//! per the format-support spec scenario "HCL backend block parses to
//! nested map". Blocks repeated with the same type and labels become a
//! list of their bodies, in source order, under that same key:
//! `ingress { p = 1 }` twice is `{ ingress: [{ p: 1 }, { p: 2 }] }`. The
//! document records which keys were blocks, and the writer writes those
//! back as blocks; it records the source of every expression too
//! ([`HclLayout`]), and the writer writes an expression whose value is
//! still what it read as back as that source.
//!
//! Every node of the tree but the root and the node under an empty key
//! has a position in the file, for diagnostics: an attribute's value, and
//! each item inside it, the first byte of its expression, or of a
//! heredoc's content; a block body the block's type identifier — a
//! repeated block its own; a label level and the list of repeated blocks
//! the first block that makes it. These are the first bytes of the nodes
//! and not all of their text, so there are no textual edits:
//! `Document::set_at` / `del_at` against an HCL document change its value
//! tree and write it whole anew through [`Format::write`], blocks kept
//! blocks, comments and layout dropped (see
//! `Document::edits_by_rewrite`).

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, OnceLock};

use camino::Utf8PathBuf;
use hcl::edit::Span as _;
use hcl::edit::expr::{Expression as EditExpression, Object as EditObject, ObjectKey};
use hcl::edit::structure::{
    Block as EditBlock, BlockLabel as EditLabel, Body as EditBody, Structure as EditStructure,
};
use hcl::edit::template::HeredocTemplate as EditHeredoc;
use hcl::{Expression, Number, Value as HclValue};

use crate::Map;

use crate::Result;
use crate::document::make;
use crate::document::nodes::assembly::{Assembly, Content, GroupId, Placed};
use crate::document::nodes::{Kind, NodeId, NodeTable, Syntax};
use crate::document::{Document, FormatTag, Layout, Value};
use crate::error::Error;
use crate::format::Format;
use crate::ir::{InlineBaseline, cut_from_line};
use crate::pointer::{Pointer, Segment};

/// HCL format implementation.
#[derive(Debug, Clone, Copy)]
pub struct Hcl;

impl Format for Hcl {
    fn name(&self) -> &'static str {
        "hcl"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["hcl", "tf", "tfvars"]
    }

    fn parse(&self, bytes: &[u8]) -> Result<Document> {
        self.parse_owned(bytes.to_vec())
    }

    fn parse_owned(&self, bytes: Vec<u8>) -> Result<Document> {
        NodeTable::check_len(bytes.len())?;
        let text =
            std::str::from_utf8(&bytes).map_err(|e| Error::invalid_utf8(&bytes, e, "HCL"))?;
        // One parse, with `hcl-edit`, which keeps every number literal;
        // `hcl::parse` is the same parse turned into `hcl-rs` types.
        let body: EditBody = text.parse().map_err(|e| parse_error(text, &e))?;
        let (value, nodes, marks) = Reader::read(text, body)?;
        let doc = Document::value_only(value, FormatTag::Hcl).with_source(bytes, nodes);
        let (value, nodes) = doc.shared_tree();
        let layout = HclLayout::of(Read {
            value,
            nodes,
            marks,
        });
        Ok(doc.with_layout(Layout::Hcl(layout)))
    }

    fn write(&self, doc: &Document, w: &mut dyn Write) -> Result<()> {
        // Comments are not preserved (M5 v1). The `hcl-rs` `Number` type
        // cannot carry an arbitrary-precision literal: a big number past
        // `u64` / `f64` is refused rather than written as another value.
        let serialized = match doc.value() {
            Value::Map(map) => write_body(
                map,
                match doc.layout() {
                    Layout::Hcl(layout) => Some(layout),
                    _ => None,
                },
            )?,
            other => {
                return Err(Error::Format {
                    format: "hcl",
                    message: hcl_root_refusal(other),
                });
            }
        };
        w.write_all(serialized.as_bytes())
            .map_err(|source| Error::Io {
                path: Utf8PathBuf::from("<hcl-writer>"),
                source,
            })
    }
}

/// What the HCL reader saw of a file beyond its value tree, for the
/// writer to write back ([`Layout::Hcl`]): see [`Notes`]. They are made
/// when they are first asked for: who only reads a file has no use for them.
#[derive(Debug, Clone, Default)]
pub(crate) struct HclLayout {
    /// What they are made from.
    read: Option<Arc<Read>>,
    notes: OnceLock<Arc<Notes>>,
    /// Whether the tree written may have moved values since they were
    /// read (`set --jq`, `fix.jq`): an expression's value is then also
    /// looked for away from its place. A point edit moves nothing it does
    /// not account for ([`HclLayout::after_edit`]).
    moved: bool,
}

/// Whether the notes were made yet makes no difference.
impl PartialEq for HclLayout {
    fn eq(&self, other: &Self) -> bool {
        self.moved == other.moved && self.notes() == other.notes()
    }
}

/// Which keys of a tree are blocks, and the source of every expression.
#[derive(Debug, PartialEq, Default)]
struct Notes {
    /// Which keys were read as blocks, with how many labels.
    ///
    /// A key is addressed by its path from the root: the keys down to the
    /// body it is in — block types, labels and attribute names, but not
    /// the index of a repeated block, so every repeat shares one path —
    /// then the key itself. Bodies that share a path because their blocks
    /// repeat may disagree on a key's label count (`x { y "a" {} }`,
    /// `x { y {} }`); such a key is written as an attribute, which reads
    /// back as the same tree.
    blocks: HashMap<Vec<String>, Option<usize>>,
    /// Every value read from an expression a value cannot spell — a
    /// traversal, a function call, an operator, a conditional, a `for`, a
    /// template with an interpolation or a directive, a heredoc, a
    /// parenthesis — or from a string holding `${` or `%{`, by its exact
    /// path from the root (the index of a repeated block or of an array
    /// item included): what it read as, and its source text.
    exprs: HashMap<Vec<String>, Expr>,
    /// The source of every object key read from an expression
    /// (`(var.k) = 1`), by the exact path of its member — the key is the
    /// string it read as, the last segment. Written as a string, such a key
    /// would be a literal key, no longer the expression.
    keys: HashMap<Vec<String>, String>,
}

/// One expression the reader saw: what it read as, and its source.
#[derive(Debug, Clone, PartialEq)]
struct Expr {
    value: Value,
    source: String,
}

impl Notes {
    /// Note that the key `path` ends in is a block type with `labels`
    /// labels.
    fn record(&mut self, path: &[String], labels: usize) {
        if let Some(seen) = self.blocks.get_mut(path) {
            if *seen != Some(labels) {
                *seen = None;
            }
        } else {
            self.blocks.insert(path.to_vec(), Some(labels));
        }
    }
}

/// A tree as it was read, and what [`Notes`] are made of.
#[derive(Debug)]
struct Read {
    value: Arc<Value>,
    nodes: Arc<NodeTable>,
    marks: Marks,
}

/// What the reader marks nodes with, each list in the order of the nodes.
#[derive(Debug, Default)]
struct Marks {
    /// The values under a block type, with the labels of its blocks.
    blocks: Vec<(NodeId, usize)>,
    /// [`Notes::exprs`].
    exprs: Vec<Mark>,
    /// [`Notes::keys`].
    keys: Vec<Mark>,
    /// The sources of both, one after another.
    sources: String,
}

/// A node, and where its source is in [`Marks::sources`].
#[derive(Debug, Clone)]
struct Mark {
    node: NodeId,
    source: std::ops::Range<usize>,
}

impl Read {
    fn notes(&self) -> Notes {
        let mut noting = Noting {
            nodes: &self.nodes,
            sources: &self.marks.sources,
            blocks: &self.marks.blocks,
            exprs: &self.marks.exprs,
            keys: &self.marks.keys,
            notes: Notes::default(),
        };
        noting.node(make::ROOT, &self.value, &mut Vec::new(), &mut Vec::new());
        noting.notes
    }
}

/// One walk over the nodes, down to the marked ones.
struct Noting<'a> {
    nodes: &'a NodeTable,
    sources: &'a str,
    /// The marks of the nodes the walk did not come to yet.
    blocks: &'a [(NodeId, usize)],
    exprs: &'a [Mark],
    keys: &'a [Mark],
    notes: Notes,
}

impl Noting<'_> {
    /// Notes what the node `id`, which reads as `value`, and those below it
    /// are marked with: `exact` is its path as [`Notes::exprs`] addresses
    /// it, `keys` as [`Notes::blocks`] does.
    fn node(&mut self, id: NodeId, value: &Value, exact: &mut Vec<String>, keys: &mut Vec<String>) {
        if let Some((&(_, labels), rest)) = self.blocks.split_first().filter(|(b, _)| b.0 == id) {
            self.notes.record(keys, labels);
            self.blocks = rest;
        }
        if let Some((mark, rest)) = self.exprs.split_first().filter(|(e, _)| e.node == id) {
            let expr = Expr {
                value: value.clone(),
                source: self.sources[mark.source.clone()].to_owned(),
            };
            self.notes.exprs.insert(exact.clone(), expr);
            self.exprs = rest;
        }
        if let Some((mark, rest)) = self.keys.split_first().filter(|(k, _)| k.node == id) {
            let source = self.sources[mark.source.clone()].to_owned();
            self.notes.keys.insert(exact.clone(), source);
            self.keys = rest;
        }
        let nodes = self.nodes;
        for (at, child) in nodes.children(id).enumerate() {
            let next = self.next();
            if next >= nodes.past(id) {
                return;
            }
            if next >= nodes.past(child) {
                continue;
            }
            match value {
                Value::Array(items) => {
                    exact.push(at.to_string());
                    self.node(child, &items[at], exact, keys);
                }
                Value::Map(members) => {
                    // The nodes of a map are in its order.
                    let (key, member) = members.get_index(at).expect("a node has a value");
                    exact.push(key.clone());
                    keys.push(key.clone());
                    self.node(child, member, exact, keys);
                    keys.pop();
                }
                _ => return,
            }
            exact.pop();
        }
    }

    /// The next node with a mark.
    fn next(&self) -> NodeId {
        let marks = [self.exprs.first(), self.keys.first()];
        let marks = marks.into_iter().flatten().map(|mark| mark.node);
        let blocks = self.blocks.first().map(|(node, _)| *node);
        marks.chain(blocks).min().unwrap_or(NodeId::MAX)
    }
}

impl HclLayout {
    fn of(read: Read) -> Self {
        Self {
            read: Some(Arc::new(read)),
            ..Self::default()
        }
    }

    fn notes(&self) -> &Notes {
        self.notes.get_or_init(|| {
            let notes = self.read.as_ref().map(|read| read.notes());
            Arc::new(notes.unwrap_or_default())
        })
    }

    /// How many labels the blocks of the key `path` ends in carry, if that
    /// key was read as a block type with one label count.
    fn labels_at(&self, path: &[String]) -> Option<usize> {
        self.notes().blocks.get(path).copied().flatten()
    }

    /// This layout, for a tree a transform may have moved values in.
    pub(crate) fn moved(&self) -> Self {
        Self {
            moved: true,
            ..self.clone()
        }
    }

    /// This layout after the point edit `action` (`set`, `delete` or
    /// `insert`) at `path` — each segment a key or an array index as
    /// decimal digits — whose parent is an array when `in_array`: the
    /// expressions at and below a value set or deleted go, and those after
    /// an item deleted from or inserted into an array move with it.
    ///
    /// # Errors
    ///
    /// [`Error::Format`] when `path` runs through a value read from an
    /// expression: what it holds is the expression's to compute, and no
    /// value dq could write there would stay that expression.
    pub(crate) fn after_edit(&self, action: &str, path: &[String], in_array: bool) -> Result<Self> {
        let notes = self.notes();
        if let Some((at, expr)) = notes
            .exprs
            .iter()
            .filter(|(at, _)| at.len() < path.len() && path.starts_with(at))
            .min_by_key(|(at, _)| at.len())
        {
            return Err(Error::Format {
                format: "hcl",
                message: format!(
                    "cannot {action} {}: {} is the expression `{}`, whose value HCL computes; \
                     dq can replace the whole expression, not edit inside it",
                    pointer_text(path),
                    pointer_text(at),
                    expr.source,
                ),
            });
        }
        let shift = match (in_array, path.split_last()) {
            (true, Some((last, parent))) => last.parse::<usize>().ok().map(|i| (parent, i)),
            _ => None,
        };
        // Where the note at `at` is after the edit: gone with a value set or
        // deleted, moved with an array item shifted.
        let after = |at: &Vec<String>| -> Option<Vec<String>> {
            if action != "insert" && at.starts_with(path) {
                return None;
            }
            let mut at = at.clone();
            if let Some((parent, i)) = shift
                && at.len() > parent.len()
                && at.starts_with(parent)
                && let Ok(j) = at[parent.len()].parse::<usize>()
            {
                match action {
                    "delete" if j > i => at[parent.len()] = (j - 1).to_string(),
                    "insert" if j >= i => at[parent.len()] = (j + 1).to_string(),
                    _ => {}
                }
            }
            Some(at)
        };
        let notes = Notes {
            blocks: notes.blocks.clone(),
            exprs: notes
                .exprs
                .iter()
                .filter_map(|(at, expr)| Some((after(at)?, expr.clone())))
                .collect(),
            keys: notes
                .keys
                .iter()
                .filter_map(|(at, source)| Some((after(at)?, source.clone())))
                .collect(),
        };
        Ok(Self {
            read: None,
            notes: Arc::new(notes).into(),
            moved: false,
        })
    }

    /// Whether `other`, this layout after an edit, notes its expressions and
    /// expression keys elsewhere or not at all: the edit replaced, removed or
    /// moved one.
    pub(crate) fn notes_differ(&self, other: &Self) -> bool {
        let (before, after) = (self.notes(), other.notes());
        before.exprs != after.exprs || before.keys != after.keys
    }
}

/// `path` as a JSON Pointer, for a message.
fn pointer_text(path: &[String]) -> String {
    let pointer = Pointer::new(path.iter().cloned().map(Segment::Key).collect()).as_canonical();
    format!("'{pointer}'")
}

/// Whether a string read from HCL holds what an HCL template would read
/// as an interpolation or a directive, once written as a string.
fn has_template_marker(s: &str) -> bool {
    s.contains("${") || s.contains("%{")
}

/// How a key of one body was read.
enum Slot {
    Attribute,
    /// Blocks carrying this many labels.
    Blocks {
        labels: usize,
        level: Level,
    },
}

/// What is under a block type, or under a label of it: the next labels, or
/// the bodies.
struct Level {
    group: GroupId,
    /// The levels below, in the order of the labels.
    below: Vec<Level>,
}

impl Level {
    fn new(group: GroupId) -> Self {
        Self {
            group,
            below: Vec::new(),
        }
    }
}

/// One read of an HCL body tree into a [`Value`], and its nodes.
struct Reader<'a> {
    /// The source, for the line and column of an error.
    text: &'a str,
    parts: Assembly,
    /// The marks, with the numbers of the nodes and groups of `parts`.
    marks: Marks,
}

impl Reader<'_> {
    /// The value of `body`, all of the file `text`; its nodes, and what
    /// they are marked with.
    fn read(text: &str, body: EditBody) -> Result<(Value, NodeTable, Marks)> {
        let mut reader = Reader {
            text,
            parts: Assembly::new(Syntax::Hcl, text.len() / 16 + 1),
            marks: Marks::default(),
        };
        let root = reader.parts.group(Kind::Object, None);
        let value = reader.body_to_value(body, root)?;
        let read = reader.marks;
        let mut marks = Marks {
            sources: read.sources,
            ..Marks::default()
        };
        // The marks of the nodes `from`, which are in the order of the text,
        // once these are at `to`.
        let moved = |marks: &[Mark], from: &std::ops::Range<NodeId>, to: NodeId| {
            let first = marks.partition_point(|mark| mark.node < from.start);
            let marks = &marks[first..];
            let end = marks.partition_point(|mark| mark.node < from.end);
            let moved = marks[..end].iter().map(|mark| Mark {
                node: mark.node - from.start + to,
                source: mark.source.clone(),
            });
            moved.collect::<Vec<_>>()
        };
        let nodes = reader.parts.into_table(root, |placed| match placed {
            Placed::Nodes { from, to } => {
                marks.exprs.extend(moved(&read.exprs, &from, to));
                marks.keys.extend(moved(&read.keys, &from, to));
            }
            Placed::Group { id, to } => {
                // Groups are marked as they are made, so in order.
                if let Ok(at) = read.blocks.binary_search_by_key(&id, |(group, _)| *group) {
                    marks.blocks.push((to, read.blocks[at].1));
                }
            }
        })?;
        Ok((value, nodes, marks))
    }

    /// Convert a body (top-level or nested block body), as `hcl-edit` reads
    /// it, into our `Value`, its nodes going into `group`. What is read goes
    /// at once, so that it and the value are not both there as a whole.
    ///
    /// Each attribute in the body becomes a `key → value` entry in the
    /// result map ([`Reader::expression`]). Each block is grouped under its
    /// identifier, one level of nesting per label (per the `HCL backend
    /// block parses to nested map` spec scenario); blocks repeated with the
    /// same type and labels become a list of their bodies
    /// ([`Reader::insert_block`]).
    ///
    /// # Errors
    ///
    /// [`Error::Parse`] from [`Reader::check_expression_keys`], and for a body
    /// whose keys one map cannot hold apart: an attribute and a block of
    /// one name, or blocks of one type with different label counts.
    fn body_to_value(&mut self, body: EditBody, group: GroupId) -> Result<Value> {
        let mut out: Map = Map::new();
        // How each key of `out` was read, in its order.
        let mut slots: Vec<Slot> = Vec::new();
        for structure in body {
            match structure {
                EditStructure::Attribute(attr) => {
                    let key = attr.key.as_str();
                    // `hcl-edit` refuses an attribute defined twice.
                    if out.contains_key(key) {
                        return Err(self.clash(
                            attr.span(),
                            &format!(
                                "attribute {key:?} has the name of a block of the same body; \
                                 dq reads both as the key {key:?} and would lose one"
                            ),
                        ));
                    }
                    let value = self.expression(&attr.value)?;
                    let start = self.key(key, attr.key.span());
                    self.place(&attr.value, &value, true);
                    self.parts.add_entries(group, start);
                    slots.push(Slot::Attribute);
                    out.insert(key.to_owned(), value);
                }
                EditStructure::Block(block) => {
                    self.insert_block(&mut out, &mut slots, group, block)?;
                }
            }
        }
        Ok(Value::Map(out))
    }

    /// Insert a block into `parent`, the body `group` with the keys `slots`,
    /// honouring the labels-as-keys nesting rule.
    ///
    /// `block_type "a" "b" {}` becomes `parent[block_type] → Map[a] →
    /// Map[b] → body_value`. A block whose type and labels an earlier block
    /// of this body had turns that body into a list of both, in source
    /// order; later repeats are appended. A body is always a map, so a list
    /// at that place is always a list of repeated blocks.
    ///
    /// # Errors
    ///
    /// [`Error::Parse`] when the block's type is an attribute of this body,
    /// or a type earlier blocks of this body carried a different number of
    /// labels for: a map level cannot hold both labels and a body.
    fn insert_block(
        &mut self,
        parent: &mut Map,
        slots: &mut Vec<Slot>,
        group: GroupId,
        block: EditBlock,
    ) -> Result<()> {
        let identifier = block.ident.as_str();
        let count = block.labels.len();
        let start = block.ident.span().map(|span| span.start);
        let (at, mut made, mut value) =
            self.member(parent, group, identifier, block.ident.span(), start);
        if let Some(id) = made {
            self.marks.blocks.push((id, count));
            slots.push(Slot::Blocks {
                labels: count,
                level: Level::new(id),
            });
        }
        let mut level = match &mut slots[at] {
            Slot::Attribute => {
                return Err(self.clash(
                    block.span(),
                    &format!(
                        "block {identifier:?} has the name of an attribute of the same body; \
                         dq reads both as the key {identifier:?} and would lose one"
                    ),
                ));
            }
            Slot::Blocks { labels, .. } if *labels != count => {
                return Err(self.clash(
                    block.span(),
                    &format!(
                        "block {identifier:?} has {} here and {} on an earlier {identifier:?} \
                         block of the same body; dq nests one map level per label and would \
                         lose one",
                        label_count(count),
                        label_count(*labels),
                    ),
                ));
            }
            Slot::Blocks { level, .. } => level,
        };
        for label in &block.labels {
            let (label, span) = match label {
                EditLabel::Ident(label) => (label.as_str(), label.span()),
                EditLabel::String(label) => (label.as_str(), label.span()),
            };
            // Label maps hold nothing but labels, as the check above keeps
            // every block of this type at one label count.
            let Value::Map(labels) = value else {
                unreachable!("a label level holds only labels");
            };
            let at;
            (at, made, value) = self.member(labels, level.group, label, span, start);
            level.below.extend(made.map(Level::new));
            level = &mut level.below[at];
        }
        if made.is_some() {
            *value = self.body_to_value(block.body, level.group)?;
            return Ok(());
        }
        if let Value::Map(_) = value {
            let first = std::mem::replace(value, Value::Null);
            *value = Value::Array(vec![first]);
            self.parts.wrap(level.group);
        }
        let id = self.parts.group(Kind::Object, start);
        self.parts.add(level.group, Content::Item { id });
        let body = self.body_to_value(block.body, id)?;
        if let Value::Array(bodies) = value {
            bodies.push(body);
        }
        Ok(())
    }

    /// The place of `key` in `map`, which is `group`, and its value. When it
    /// is not there it is put there, with an empty map and a group that
    /// starts at `start`: that group is given too.
    fn member<'m>(
        &mut self,
        map: &'m mut Map,
        group: GroupId,
        key: &str,
        span: Option<std::ops::Range<usize>>,
        start: Option<usize>,
    ) -> (usize, Option<GroupId>, &'m mut Value) {
        let (at, made) = match map.get_index_of(key) {
            Some(at) => (at, None),
            None => {
                let key_node = self.key(key, span);
                let id = self.parts.group(Kind::Object, start);
                self.parts.add(group, Content::Member { key: key_node, id });
                map.insert(key.to_owned(), Value::Map(Map::new()));
                (map.len() - 1, Some(id))
            }
        };
        let (_, value) = map
            .get_index_mut(at)
            .expect("a member was there or put there");
        (at, made, value)
    }

    /// Puts a node there for `key`, which is at `span`.
    fn key(&mut self, key: &str, span: Option<std::ops::Range<usize>>) -> NodeId {
        let nodes = &mut self.parts.nodes;
        // Of a string what is between its quotes, when it has no escape.
        let bare = span.and_then(|span| match self.text.get(span.clone())? {
            source if source == key => Some(span),
            source => {
                let inner = source.strip_prefix('"')?.strip_suffix('"')?;
                (inner == key).then_some(span.start + 1..span.end - 1)
            }
        });
        match bare {
            Some(span) => nodes.source_node(Kind::Key, span.start, span.end, false),
            None => nodes.stored_key(key),
        }
        nodes.len() - 1
    }

    /// What `expr` reads as: what `hcl::parse` and [`HclValue`] make of it,
    /// but with every number that is misread there put back
    /// ([`restore_in_expression`]).
    ///
    /// # Errors
    ///
    /// Those of [`Reader::check_expression_keys`].
    fn expression(&self, expr: &EditExpression) -> Result<Value> {
        // What most expressions are is made at once.
        match expr {
            EditExpression::Null(_) => return Ok(Value::Null),
            EditExpression::Bool(value) => return Ok(Value::Bool(*value.value())),
            EditExpression::String(text) => return Ok(Value::String(text.value().clone())),
            EditExpression::Number(number) => {
                let mut value = hcl_number_to_value(number.value());
                restore_in_expression(expr, &mut value);
                return Ok(value);
            }
            EditExpression::Array(items) => {
                let items = items.iter().map(|item| self.expression(item));
                return Ok(Value::Array(items.collect::<Result<_>>()?));
            }
            EditExpression::Object(object) => {
                if let Some(members) = self.plain_members(object)? {
                    return Ok(Value::Map(members));
                }
            }
            _ => {}
        }
        let read = Expression::from(expr.clone());
        self.check_expression_keys(&read, expr)?;
        let mut value = hcl_value_to_value(HclValue::from(read));
        restore_in_expression(expr, &mut value);
        Ok(value)
    }

    /// The members of an object whose keys are all names or plain strings,
    /// none twice; `None` for any other object.
    fn plain_members(&self, object: &EditObject) -> Result<Option<Map>> {
        if object.iter().any(|(key, _)| plain_key(key).is_none()) {
            return Ok(None);
        }
        let mut out = Map::with_capacity(object.len());
        for (key, member) in object.iter() {
            let Some(key) = plain_key(key).filter(|key| !out.contains_key(key)) else {
                return Ok(None);
            };
            out.insert(key.to_owned(), self.expression(member.expr())?);
        }
        Ok(Some(out))
    }

    /// Puts the nodes of `expr`, read as `value`, there: where it starts,
    /// and every item and member inside it. A value in parentheses is at
    /// the parenthesis, unless it is a heredoc; what is inside it, at its
    /// own place. `noting` says whether to mark the expressions.
    fn place(&mut self, expr: &EditExpression, value: &Value, noting: bool) {
        let noting = noting && self.mark(expr, value);
        let mut inner = expr;
        while let EditExpression::Parenthesis(outer) = inner {
            inner = outer.inner();
        }
        let start = expr.span().map(|span| span.start);
        match (inner, value) {
            (EditExpression::Array(items), Value::Array(values)) => {
                let id = self.parts.nodes.open_at(Kind::Array, start);
                for (item, value) in items.iter().zip(values) {
                    self.place(item, value, noting);
                }
                self.parts.nodes.close(id);
            }
            // The members of the map are those of the object, in its order:
            // an object whose keys repeat was refused.
            (EditExpression::Object(object), Value::Map(map)) => {
                let id = self.parts.nodes.open_at(Kind::Object, start);
                for ((object_key, member), (key, value)) in object.iter().zip(map) {
                    let key = self.key(key, object_key.span());
                    // A number key reads as the same key written as a string.
                    if noting
                        && let ObjectKey::Expression(read) = object_key
                        && !matches!(read, EditExpression::String(_) | EditExpression::Number(_))
                    {
                        let mark = self.source(key + 1, object_key.span());
                        self.marks.keys.extend(mark);
                    }
                    self.place(member.expr(), value, noting);
                }
                self.parts.nodes.close(id);
            }
            (EditExpression::HeredocTemplate(heredoc), Value::String(content))
                if !heredoc.template.is_empty() =>
            {
                self.place_heredoc(heredoc, content);
            }
            (EditExpression::HeredocTemplate(_), _) => {
                let start = inner.span().map(|span| span.start);
                self.parts.nodes.open_at(Kind::Scalar, start);
            }
            _ => {
                self.parts.nodes.open_at(Kind::Scalar, start);
            }
        }
    }

    /// Puts a node there for `heredoc`, which reads as `content`: it starts
    /// at its content, less the indent `<<-` takes off its first line.
    fn place_heredoc(&mut self, heredoc: &EditHeredoc, content: &str) {
        let range = heredoc.template.span();
        let Some((range, lines)) = range.and_then(|range| {
            let lines = self.text.get(range.clone())?;
            Some((range, lines))
        }) else {
            self.parts
                .nodes
                .open_at(Kind::Scalar, heredoc.span().map(|span| span.start));
            return;
        };
        let first = |text: &str| text.split('\n').next().unwrap_or_default().len();
        let cut = cut_from_line(
            &lines.as_bytes()[..first(lines)],
            &content.as_bytes()[..first(content)],
        );
        let indent = heredoc
            .indent()
            .map_or(0, |indent| u32::try_from(indent).unwrap_or(u32::MAX - 1));
        let nodes = &mut self.parts.nodes;
        nodes.source_node(
            Kind::Scalar,
            range.start + cut.unwrap_or(0),
            range.end,
            false,
        );
        nodes.add_baseline(InlineBaseline {
            byte_start: 0,
            line: 1,
            col: indent + 1,
        });
    }

    /// Marks the node that comes next, of `expr` read as `value`, when a
    /// value cannot spell it: an expression other than a literal, an array
    /// or an object of literal keys — and a string holding `${` or `%{`,
    /// which the writer would escape. Returns whether what is inside is to
    /// be marked too: the items of an array and the members of an object. An
    /// object with a key that is an expression is marked whole, so a point
    /// edit inside it is refused; its keys and members are marked as well,
    /// for a transform that edits the object to write each that stays as it
    /// was.
    fn mark(&mut self, expr: &EditExpression, value: &Value) -> bool {
        let (whole, inside) = match (expr, value) {
            (EditExpression::Null(_) | EditExpression::Bool(_) | EditExpression::Number(_), _) => {
                (false, false)
            }
            (EditExpression::String(_), Value::String(s)) => (has_template_marker(s), false),
            (EditExpression::Array(items), Value::Array(values)) if items.len() == values.len() => {
                (false, true)
            }
            (EditExpression::Object(object), Value::Map(map)) if object.len() == map.len() => (
                !object.iter().all(|(key, _)| plain_key(key).is_some()),
                true,
            ),
            _ => (true, false),
        };
        if whole {
            let mark = self.source(self.parts.nodes.len(), expr.span());
            self.marks.exprs.extend(mark);
        }
        inside
    }

    /// A mark of `node` with the source at `span`.
    fn source(&mut self, node: NodeId, span: Option<std::ops::Range<usize>>) -> Option<Mark> {
        let sources = &mut self.marks.sources;
        let start = sources.len();
        sources.push_str(self.text.get(span?)?);
        Some(Mark {
            node,
            source: start..sources.len(),
        })
    }

    /// Fail on an object whose keys repeat once they are the strings a
    /// [`Value::Map`] holds: `hcl-rs` rejects `{ a = 1, a = 2 }`, but `a`
    /// and `"a"` (or `1` and `"1"`) are two keys to it and one to the map,
    /// where the last would silently win. `source` is `expr` as `hcl-edit`
    /// read it, which says where a key is.
    ///
    /// # Errors
    ///
    /// [`Error::Parse`] naming the repeated key, at that key.
    fn check_expression_keys(&self, expr: &Expression, source: &EditExpression) -> Result<()> {
        match expr {
            Expression::Array(items) => {
                let mut sources = match source {
                    EditExpression::Array(array) => Some(array.iter()),
                    _ => None,
                };
                items.iter().try_for_each(|item| {
                    let at = sources.as_mut().and_then(Iterator::next);
                    self.check_expression_keys(item, at.unwrap_or(source))
                })
            }
            Expression::Parenthesis(inner) => {
                let at = match source {
                    EditExpression::Parenthesis(outer) => outer.inner(),
                    _ => source,
                };
                self.check_expression_keys(inner, at)
            }
            Expression::Object(object) => {
                let mut sources = match source {
                    EditExpression::Object(read) if read.len() == object.len() => Some(read.iter()),
                    _ => None,
                };
                let mut seen = std::collections::HashSet::with_capacity(object.len());
                for (key, value) in object.iter() {
                    let at = sources.as_mut().and_then(Iterator::next);
                    let key = key.to_string();
                    if !seen.insert(key.clone()) {
                        let span = at.and_then(|(key, _)| key.span()).or_else(|| source.span());
                        return Err(Error::parse_at(
                            self.text.as_bytes(),
                            span.unwrap_or(0..0),
                            format!(
                                "invalid object item; expected unique object key; found \
                                 redefined object key {key:?}"
                            ),
                        ));
                    }
                    let at = at.map_or(source, |(_, value)| value.expr());
                    self.check_expression_keys(value, at)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// An [`Error::Parse`] at `span`.
    fn clash(&self, span: Option<std::ops::Range<usize>>, message: &str) -> Error {
        Error::parse_at(
            self.text.as_bytes(),
            span.unwrap_or(0..0),
            format!("HCL error: {message}"),
        )
    }
}

/// The text of `key`, when it is a name or a plain string.
fn plain_key(key: &ObjectKey) -> Option<&str> {
    match key {
        ObjectKey::Ident(key) => Some(key.as_str()),
        ObjectKey::Expression(EditExpression::String(key)) => Some(key.as_str()),
        ObjectKey::Expression(_) => None,
    }
}

/// `1 label`, `0 labels`.
fn label_count(count: usize) -> String {
    if count == 1 {
        "1 label".to_owned()
    } else {
        format!("{count} labels")
    }
}

fn hcl_value_to_value(v: HclValue) -> Value {
    match v {
        HclValue::Null => Value::Null,
        HclValue::Bool(b) => Value::Bool(b),
        HclValue::Number(n) => hcl_number_to_value(&n),
        HclValue::String(s) => Value::String(s),
        HclValue::Array(items) => Value::Array(items.into_iter().map(hcl_value_to_value).collect()),
        HclValue::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k, hcl_value_to_value(v));
            }
            Value::Map(out)
        }
    }
}

/// Put back the exact value of every number literal in `expr` that
/// `hcl-rs` read, into `value`, as the `f64` nearest it: an integer past
/// 64 bits (`18446744073709551617`, `-9223372036854775809`) or a decimal
/// with more digits than an `f64` holds — and the float-ness of a whole
/// float literal (`3.0`, `1e16`), which `hcl-rs` reads as an integer.
/// `hcl-rs` keeps no literal; `hcl-edit`, which `value` was read with,
/// does.
fn restore_in_expression(expr: &hcl::edit::expr::Expression, value: &mut Value) {
    use hcl::edit::expr::Expression as EditExpression;
    match (expr, value) {
        (EditExpression::Number(number), value @ (Value::Float(_) | Value::Int(_))) => {
            let Some(repr) = number.as_repr() else {
                return;
            };
            // An integer literal that fits `i64` is what `hcl-rs` read.
            if matches!(value, Value::Int(_))
                && repr
                    .strip_prefix('-')
                    .unwrap_or(repr)
                    .bytes()
                    .all(|b| b.is_ascii_digit())
            {
                return;
            }
            // `- 5` is a number too.
            let literal: std::borrow::Cow<'_, str> = if repr.contains(char::is_whitespace) {
                repr.chars().filter(|c| !c.is_whitespace()).collect()
            } else {
                std::borrow::Cow::Borrowed(repr)
            };
            // Only the number `hcl-rs` read from this very literal, which
            // reads a whole float (`3.0`, `-0.0`) as an integer.
            let Ok(parsed) = literal.parse::<f64>() else {
                return;
            };
            let read_from_literal = match value {
                Value::Float(f) => parsed.to_bits() == f.to_bits(),
                Value::Int(i) => parsed == *i as f64,
                _ => false,
            };
            if !read_from_literal {
                return;
            }
            match Value::from_number_literal(&literal) {
                Some(Value::Int(_)) | None => {}
                Some(exact) => *value = exact,
            }
        }
        (EditExpression::Array(items), Value::Array(values)) if items.len() == values.len() => {
            for (item, value) in items.iter().zip(values) {
                restore_in_expression(item, value);
            }
        }
        (EditExpression::Object(object), Value::Map(map)) if object.len() == map.len() => {
            for ((_, member), value) in object.iter().zip(map.values_mut()) {
                restore_in_expression(member.expr(), value);
            }
        }
        (EditExpression::Parenthesis(inner), value) => restore_in_expression(inner.inner(), value),
        _ => {}
    }
}

/// Map an `hcl_primitives::Number` into our `Value` numeric variants.
///
/// Integer-shaped numbers go to `Value::Int` when they fit `i64`, otherwise
/// `Value::BigInt(stringified)`. Float-shaped numbers go to `Value::Float`;
/// non-finite floats are not produced by the parser (HCL grammar rejects
/// them) so we don't need a `BigFloat` fallback here.
fn hcl_number_to_value(n: &Number) -> Value {
    if let Some(i) = n.as_i64() {
        return Value::Int(i);
    }
    if n.is_u64()
        && let Some(u) = n.as_u64()
    {
        // u64 that doesn't fit i64 — preserve as BigInt literal so callers
        // don't lose precision.
        return Value::BigInt(u.to_string());
    }
    if let Some(f) = n.as_f64() {
        return Value::Float(f);
    }
    // Fallback: stringify the number's textual form. The `Number` type
    // implements Display so this is non-lossy in practice.
    Value::BigFloat(n.to_string())
}

fn serialize_error(e: hcl::Error) -> Error {
    Error::Format {
        format: "hcl",
        message: format!("failed to serialize HCL: {e}"),
    }
}

/// `map` as an HCL body, laid out as `hcl::to_string` lays out an
/// `hcl::Value` — two-space indents, one array item or object member per
/// line, object keys quoted — with each float spelled by
/// [`shortest_float`](crate::document::shortest_float) and strings and keys
/// quoted by `hcl-rs` itself. Each key `blocks` says the reader read as a
/// block type is written as blocks, `type "label" { … }`, one per body —
/// a list of two or more bodies is a block repeated — as long as its value
/// still has that shape; every other key is an attribute.
///
/// Written here rather than by `hcl-rs` because it writes a whole `f64`
/// that fits 64 bits as an integer (`3.0` → `3`), which reads back as an
/// int, and keeps objects in a map whose every insert scans the keys
/// before it, which takes minutes for an object of 100,000 members.
///
/// # Errors
///
/// [`Error::Format`] naming the first big number, NaN or infinity HCL
/// cannot hold, else the first key that is no HCL identifier.
fn write_body(map: &Map, layout: Option<&HclLayout>) -> Result<String> {
    // Where a transform may have moved values, an expression is also
    // looked for by the string it read as: each such string, with the one
    // source it was read from, or `None` when two sources read as it.
    let mut by_string: HashMap<&str, Option<&str>> = HashMap::new();
    // The same for an object key read from an expression, by the string
    // it read as.
    let mut by_key: HashMap<&str, Option<&str>> = HashMap::new();
    // The strings two sources read as that are no longer each at a place
    // one of them was read at.
    let mut unsettled = std::collections::HashSet::new();
    if let Some(layout) = layout.filter(|layout| layout.moved) {
        let one_source = |seen: &mut Option<&str>, source: &str| {
            if *seen != Some(source) {
                *seen = None;
            }
        };
        for expr in layout.notes().exprs.values() {
            if let Value::String(s) = &expr.value
                && has_template_marker(s)
            {
                by_string
                    .entry(s.as_str())
                    .and_modify(|seen| one_source(seen, &expr.source))
                    .or_insert(Some(expr.source.as_str()));
            }
        }
        for (at, source) in &layout.notes().keys {
            if let Some(key) = at.last() {
                by_key
                    .entry(key.as_str())
                    .and_modify(|seen| one_source(seen, source))
                    .or_insert(Some(source.as_str()));
            }
        }
        unsettled = unsettled_strings(map, layout, &by_string);
    }
    let mut writer = BodyWriter {
        out: String::new(),
        layout,
        by_string,
        by_key,
        unsettled,
        path: Vec::new(),
        exact: Vec::new(),
        bad_key: None,
    };
    writer.body(map, 0)?;
    match writer.bad_key {
        Some(e) => Err(serialize_error(e)),
        None => Ok(writer.out),
    }
}

/// Of the strings more than one source read as (`None` in `by_string`),
/// those a transform may have moved: the places `map` holds one at are not
/// the very places the layout read one at. Where they are, each holds what
/// was read there — or two equal strings swapped, which reads as the same
/// file — and the source read at a place is the one to write there.
fn unsettled_strings<'a>(
    map: &Map,
    layout: &HclLayout,
    by_string: &HashMap<&'a str, Option<&'a str>>,
) -> std::collections::HashSet<&'a str> {
    let mut read_at: HashMap<&str, Vec<&[String]>> = HashMap::new();
    for (at, expr) in &layout.notes().exprs {
        if let Value::String(s) = &expr.value
            && let Some((&key, None)) = by_string.get_key_value(s.as_str())
        {
            read_at.entry(key).or_default().push(at.as_slice());
        }
    }
    if read_at.is_empty() {
        return std::collections::HashSet::new();
    }
    let mut now_at: HashMap<&str, Vec<Vec<String>>> = HashMap::new();
    let mut path = Vec::new();
    for (key, value) in map {
        path.push(key.clone());
        strings_at(value, &mut path, &read_at, &mut now_at);
        path.pop();
    }
    read_at
        .into_iter()
        .filter(|(s, read)| {
            let mut read: Vec<&[String]> = read.clone();
            let mut now: Vec<&[String]> = now_at
                .get(s)
                .map(|places| places.iter().map(Vec::as_slice).collect())
                .unwrap_or_default();
            read.sort_unstable();
            now.sort_unstable();
            read != now
        })
        .map(|(s, _)| s)
        .collect()
}

/// Note in `now_at` the path of every string of `value` (at `path`) that
/// `read_at` has.
fn strings_at<'a>(
    value: &Value,
    path: &mut Vec<String>,
    read_at: &HashMap<&'a str, Vec<&[String]>>,
    now_at: &mut HashMap<&'a str, Vec<Vec<String>>>,
) {
    match value {
        Value::String(s) => {
            if let Some((&key, _)) = read_at.get_key_value(s.as_str()) {
                now_at.entry(key).or_default().push(path.clone());
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                path.push(index.to_string());
                strings_at(item, path, read_at, now_at);
                path.pop();
            }
        }
        Value::Map(members) => {
            for (key, member) in members {
                path.push(key.clone());
                strings_at(member, path, read_at, now_at);
                path.pop();
            }
        }
        _ => {}
    }
}

/// One write of a body tree (see [`write_body`]).
struct BodyWriter<'a> {
    out: String,
    layout: Option<&'a HclLayout>,
    /// See [`write_body`].
    by_string: HashMap<&'a str, Option<&'a str>>,
    /// See [`write_body`].
    by_key: HashMap<&'a str, Option<&'a str>>,
    /// See [`unsettled_strings`].
    unsettled: std::collections::HashSet<&'a str>,
    /// The keys from the root down to the key being written, as
    /// [`HclLayout::blocks`] addresses them.
    path: Vec<String>,
    /// The path from the root of the value being written, as
    /// [`HclLayout::exprs`] addresses it.
    exact: Vec<String>,
    /// The first key that is no HCL identifier, reported once every number
    /// has been checked.
    bad_key: Option<hcl::Error>,
}

impl<'a> BodyWriter<'a> {
    /// Append the attributes and blocks of `map`, `depth` indents deep.
    fn body(&mut self, map: &Map, depth: usize) -> Result<()> {
        for (key, value) in map {
            self.path.push(key.clone());
            self.exact.push(key.clone());
            let written = match self.layout.and_then(|l| l.labels_at(&self.path)) {
                Some(labels) if has_block_shape(value, labels) => {
                    self.blocks_of(key, value, labels, &mut Vec::new(), depth)
                }
                _ => self.attribute(key, value, depth),
            };
            self.exact.pop();
            self.path.pop();
            written?;
        }
        Ok(())
    }

    /// Append `key = value`.
    fn attribute(&mut self, key: &str, value: &Value, depth: usize) -> Result<()> {
        indent(&mut self.out, depth);
        self.identifier(key);
        self.out.push_str(" = ");
        self.expression(value, depth + 1)?;
        self.out.push('\n');
        Ok(())
    }

    /// Append the blocks of type `key` that `value` holds below `labels`,
    /// `remaining` label levels deep: a body is one block, a list of them
    /// one block each.
    fn blocks_of<'v>(
        &mut self,
        key: &str,
        value: &'v Value,
        remaining: usize,
        labels: &mut Vec<&'v str>,
        depth: usize,
    ) -> Result<()> {
        match value {
            Value::Map(map) if remaining > 0 => {
                for (label, inner) in map {
                    self.path.push(label.clone());
                    self.exact.push(label.clone());
                    labels.push(label);
                    let written = self.blocks_of(key, inner, remaining - 1, labels, depth);
                    labels.pop();
                    self.exact.pop();
                    self.path.pop();
                    written?;
                }
            }
            Value::Map(body) => self.block(key, labels, body, depth)?,
            Value::Array(bodies) => {
                for (index, body) in bodies.iter().enumerate() {
                    if let Value::Map(body) = body {
                        self.exact.push(index.to_string());
                        let written = self.block(key, labels, body, depth);
                        self.exact.pop();
                        written?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Append `key "label" … { body }`.
    fn block(&mut self, key: &str, labels: &[&str], body: &Map, depth: usize) -> Result<()> {
        indent(&mut self.out, depth);
        self.identifier(key);
        for label in labels {
            self.out.push(' ');
            self.out
                .push_str(&hcl_text(&hcl::Expression::String((*label).to_owned()))?);
        }
        self.out.push_str(" {\n");
        let start = self.out.len();
        self.body(body, depth + 1)?;
        // A body whose keys all wrote nothing (block types with no body
        // left) is an empty block.
        if self.out.len() == start {
            self.out.truncate(start - " {\n".len());
            self.out.push_str(" {}\n");
            return Ok(());
        }
        indent(&mut self.out, depth);
        self.out.push_str("}\n");
        Ok(())
    }

    /// Append `key` if it is an HCL identifier, else remember it.
    fn identifier(&mut self, key: &str) {
        match hcl::Identifier::new(key) {
            Ok(ident) => self.out.push_str(ident.as_str()),
            Err(e) => {
                self.bad_key.get_or_insert(e);
            }
        }
    }

    /// The source to write for `value`, at [`BodyWriter::exact`], if it is
    /// an expression the reader saw: the one read there, when `value` is
    /// still what it read as — unless a transform may have moved it, and
    /// another source read as it too — else, where a transform may have
    /// moved values, the one the string `value` was read from anywhere.
    ///
    /// # Errors
    ///
    /// [`Error::Format`] when the string `value` holds `${` or `%{` and is
    /// what two expressions of different source read as, and a transform
    /// may have moved it, or replaces an expression it does not read as:
    /// written as a string it would turn what was an expression into a
    /// string, and dq cannot tell an edited expression from a new string.
    fn source_of(&self, value: &Value) -> Result<Option<&'a str>> {
        let Some(layout) = self.layout else {
            return Ok(None);
        };
        let here = layout.notes().exprs.get(&self.exact);
        if let Some(expr) = here
            && expr.value.same_data(value)
            && !matches!(value, Value::String(s) if self.unsettled.contains(s.as_str()))
        {
            return Ok(Some(expr.source.as_str()));
        }
        let Value::String(s) = value else {
            return Ok(None);
        };
        if !layout.moved || !has_template_marker(s) {
            return Ok(None);
        }
        match (self.by_string.get(s.as_str()), here) {
            (Some(Some(source)), _) => Ok(Some(source)),
            (Some(None), _) => Err(Error::Format {
                format: "hcl",
                message: format!(
                    "{}: the string {s:?} is what more than one expression of the file reads \
                     as, and the edit moved it; dq cannot tell which expression to write there",
                    pointer_text(&self.exact),
                ),
            }),
            (None, Some(expr)) => Err(Error::Format {
                format: "hcl",
                message: format!(
                    "{}: the edit turned the expression `{}` into the string {s:?}; dq would \
                     write that as a string, no longer an expression, so it refuses: edit the \
                     expression in the file itself, or set a value that holds no `${{` or `%{{`",
                    pointer_text(&self.exact),
                    expr.source,
                ),
            }),
            (None, None) => Ok(None),
        }
    }

    /// Append the object key `key`, at [`BodyWriter::exact`] and a member
    /// of it: the source of the expression key read there, else — where a
    /// transform may have moved values — the one expression key read as
    /// `key` anywhere, else `key` as a string.
    ///
    /// # Errors
    ///
    /// [`Error::Format`] when a transform may have moved the key, and
    /// expression keys of different source read as it: written as a string
    /// it would be a literal key, no longer the expression.
    fn object_key(&mut self, key: &str) -> Result<()> {
        if let Some(layout) = self.layout {
            self.exact.push(key.to_owned());
            let here = layout.notes().keys.get(&self.exact);
            self.exact.pop();
            let source = match (here, layout.moved, self.by_key.get(key)) {
                (Some(source), _, _) => Some(source.as_str()),
                (None, true, Some(Some(source))) => Some(*source),
                (None, true, Some(None)) => {
                    return Err(Error::Format {
                        format: "hcl",
                        message: format!(
                            "{}: the key {key:?} is what more than one expression key of the \
                             file reads as, and the edit moved it; dq cannot tell which \
                             expression to write there",
                            pointer_text(&self.exact),
                        ),
                    });
                }
                _ => None,
            };
            if let Some(source) = source {
                self.out.push_str(source);
                return Ok(());
            }
        }
        self.out.push_str(&hcl_text(&hcl::ObjectKey::from(key))?);
        Ok(())
    }

    /// Append `value`, whose members go `depth` indents deep: the source
    /// of the expression it was read from ([`BodyWriter::source_of`]), else
    /// the value.
    ///
    /// # Errors
    ///
    /// [`Error::Format`] from [`BodyWriter::source_of`], and naming the
    /// first big number, NaN or infinity of `value`: HCL has no literal for
    /// any of them.
    fn expression(&mut self, value: &Value, depth: usize) -> Result<()> {
        if let Some(source) = self.source_of(value)? {
            self.out.push_str(source);
            return Ok(());
        }
        // A NaN or an infinity, held as a float or as its literal (`.nan`
        // read from YAML): HCL has no literal for one, so writing `null` or
        // the string `".nan"` would change the value without a word.
        if let Some(spelling) = value.non_finite_spelling() {
            return Err(non_finite_error(spelling));
        }
        match value {
            Value::Null => self.out.push_str("null"),
            Value::Bool(b) => self.out.push_str(if *b { "true" } else { "false" }),
            Value::Int(i) => self.out.push_str(&i.to_string()),
            Value::Float(f) => self.out.push_str(&crate::document::shortest_float(*f)),
            Value::BigInt(s) => match s.parse::<u64>() {
                Ok(u) if u.to_string() == *s => self.out.push_str(s),
                _ => return Err(big_number_error(s)),
            },
            Value::BigFloat(s) => return Err(big_number_error(s)),
            Value::String(s) => self
                .out
                .push_str(&hcl_text(&hcl::Expression::String(s.clone()))?),
            Value::Array(items) if items.is_empty() => self.out.push_str("[]"),
            Value::Array(items) => {
                self.out.push('[');
                // A heredoc's closing marker stands on a line of its own,
                // so the comma after one goes on the next line.
                let mut after_heredoc = false;
                for (at, item) in items.iter().enumerate() {
                    if after_heredoc {
                        self.out.push('\n');
                        indent(&mut self.out, depth);
                    }
                    self.out.push_str(if at == 0 { "\n" } else { ",\n" });
                    indent(&mut self.out, depth);
                    self.exact.push(at.to_string());
                    let start = self.out.len();
                    let written = self.expression(item, depth + 1);
                    self.exact.pop();
                    written?;
                    after_heredoc = self.out[start..].starts_with("<<");
                }
                self.out.push('\n');
                indent(&mut self.out, depth - 1);
                self.out.push(']');
            }
            Value::Map(map) if map.is_empty() => self.out.push_str("{}"),
            Value::Map(map) => {
                self.out.push('{');
                for (key, member) in map {
                    self.out.push('\n');
                    indent(&mut self.out, depth);
                    self.object_key(key)?;
                    self.out.push_str(" = ");
                    self.exact.push(key.clone());
                    let written = self.expression(member, depth + 1);
                    self.exact.pop();
                    written?;
                }
                self.out.push('\n');
                indent(&mut self.out, depth - 1);
                self.out.push('}');
            }
        }
        Ok(())
    }
}

/// `body` as [`write_body`] writes it with `layout` reads back: a key it
/// writes as blocks ([`has_block_shape`]) as their bodies — a list of one
/// as the body alone, a label with no body left, and a key with none, gone.
/// Every other value is written as what it reads back as.
pub(crate) fn read_back_form(body: &Map, layout: &HclLayout) -> Value {
    Value::Map(body_form(body, layout, &mut Vec::new()))
}

/// See [`read_back_form`]: `path` is [`BodyWriter::path`] of `body`.
fn body_form(body: &Map, layout: &HclLayout, path: &mut Vec<String>) -> Map {
    let mut out = Map::with_capacity(body.len());
    for (key, value) in body {
        path.push(key.clone());
        let form = match layout.labels_at(path) {
            Some(labels) if has_block_shape(value, labels) => {
                blocks_form(value, labels, layout, path)
            }
            _ => Some(value.clone()),
        };
        path.pop();
        if let Some(form) = form {
            out.insert(key.clone(), form);
        }
    }
    out
}

/// The blocks `value` holds `remaining` label levels deep, as they read
/// back; `None` when there are none.
fn blocks_form(
    value: &Value,
    remaining: usize,
    layout: &HclLayout,
    path: &mut Vec<String>,
) -> Option<Value> {
    match value {
        Value::Map(labels) if remaining > 0 => {
            let mut out = Map::with_capacity(labels.len());
            for (label, inner) in labels {
                path.push(label.clone());
                let form = blocks_form(inner, remaining - 1, layout, path);
                path.pop();
                if let Some(form) = form {
                    out.insert(label.clone(), form);
                }
            }
            (!out.is_empty()).then_some(Value::Map(out))
        }
        Value::Map(body) => Some(Value::Map(body_form(body, layout, path))),
        Value::Array(bodies) => {
            let mut forms: Vec<Value> = bodies
                .iter()
                .filter_map(|body| match body {
                    Value::Map(body) => Some(Value::Map(body_form(body, layout, path))),
                    _ => None,
                })
                .collect();
            match forms.len() {
                0 => None,
                1 => forms.pop(),
                _ => Some(Value::Array(forms)),
            }
        }
        _ => None,
    }
}

/// Whether `value` can be written as the blocks of a type with `labels`
/// labels: `labels` levels of maps, then a body (a map) or a list of
/// bodies. A key read as a block stays one with any number of bodies left:
/// a list of one is written as one block, which reads back as the body
/// alone, and an empty list or label map as no block, which removes the
/// key.
fn has_block_shape(value: &Value, labels: usize) -> bool {
    match value {
        Value::Map(map) if labels > 0 => map.values().all(|v| has_block_shape(v, labels - 1)),
        Value::Map(_) => true,
        Value::Array(bodies) if labels == 0 => bodies.iter().all(|b| matches!(b, Value::Map(_))),
        _ => false,
    }
}

/// Append `depth` two-space indents to `out`.
fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

/// `value` as `hcl-rs` formats it.
fn hcl_text<T: hcl::format::Format>(value: &T) -> Result<String> {
    hcl::format::to_string(value).map_err(serialize_error)
}

/// Why `value`, which is no map, cannot be the root of an HCL document: a
/// file is a body of attributes and blocks, which only a map holds.
/// `hcl-rs` would refuse it in words that change with the value's type
/// (`serialize_u64 not supported`).
fn hcl_root_refusal(value: &Value) -> String {
    format!(
        "an HCL document is a body of attributes, so its root is a map, not {}",
        value.kind_with_article()
    )
}

/// HCL numbers are `u64` / `i64` / `f64`.
fn big_number_error(literal: &str) -> Error {
    Error::Format {
        format: "hcl",
        message: format!("HCL cannot represent arbitrary-precision number {literal}"),
    }
}

/// HCL has no literal for a NaN or an infinity. `spelling` is the one dq
/// gives it everywhere (`.nan`, `.inf`, `-.inf`).
fn non_finite_error(spelling: &str) -> Error {
    Error::Format {
        format: "hcl",
        message: format!("HCL cannot represent non-finite number {spelling}"),
    }
}

/// `err`, which `hcl-edit` raised on `text`, as an [`Error::Parse`] where
/// it stopped, with its message but not the rendering of the source line
/// its `Display` puts around it.
fn parse_error(text: &str, err: &hcl::edit::parser::Error) -> Error {
    let location = err.location();
    // The offset never goes past the last byte; at the end of the input
    // the column — the characters of the line up to the offset, the one
    // there included, or its bytes when the offset cuts a character — is
    // one more.
    let last = location.offset();
    let line = text
        .as_bytes()
        .get(..=last)
        .map(|read| {
            let before = &read[..last];
            let start = before
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |i| i + 1);
            &read[start..]
        })
        .unwrap_or_default();
    let col = std::str::from_utf8(line).map_or(line.len(), |line| line.chars().count());
    let at = last + location.column().saturating_sub(col);
    Error::parse_at(text.as_bytes(), at..at, err.message())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Convert our `Value` back into `hcl::Value`: the oracle [`write_body`]
    /// lays its output out against, `hcl-rs`'s own writer.
    ///
    /// A [`Value::BigInt`] that fits `u64` becomes that number. Any other
    /// finite big number (`Value::BigInt` / `Value::BigFloat`) has no `hcl-rs`
    /// `Number` — written as a string or the nearest `f64` it would come back
    /// another value — and fails, and so does a NaN or an infinity.
    ///
    /// # Errors
    ///
    /// [`Error::Format`] naming the first big number HCL cannot hold.
    fn value_to_hcl_value(v: &Value) -> Result<HclValue> {
        Ok(match v {
            Value::Null => HclValue::Null,
            Value::Bool(b) => HclValue::Bool(*b),
            Value::Int(n) => HclValue::Number(Number::from(*n)),
            Value::Float(n) => match Number::from_f64(*n) {
                Some(n) => HclValue::Number(n),
                None => return Err(non_finite_error(v.non_finite_spelling().unwrap_or("NaN"))),
            },
            Value::BigInt(s) => match s.parse::<u64>() {
                Ok(u) if u.to_string() == *s => HclValue::Number(Number::from(u)),
                _ => return Err(big_number_error(s)),
            },
            Value::BigFloat(_) if v.non_finite_float().is_some() => {
                return Err(non_finite_error(v.non_finite_spelling().unwrap_or("NaN")));
            }
            Value::BigFloat(s) => return Err(big_number_error(s)),
            Value::String(s) => HclValue::String(s.clone()),
            Value::Array(items) => HclValue::Array(
                items
                    .iter()
                    .map(value_to_hcl_value)
                    .collect::<Result<_>>()?,
            ),
            Value::Map(map) => {
                let mut out = hcl::Map::with_capacity(map.len());
                for (k, val) in map {
                    out.insert(k.clone(), value_to_hcl_value(val)?);
                }
                HclValue::Object(out)
            }
        })
    }

    #[test]
    fn parse_keeps_numbers_an_f64_misreads_exact() {
        let text = "x = 18446744073709551617\nn = - 9223372036854775809\n\
                    f = 0.10000000000000000001\nl = [1, (18446744073709551616)]\n\
                    o = { k = 18446744073709551618 }\nu = 18446744073709551615\n\
                    h = 1.5\nb \"lbl\" {\n  y = 36893488147419103232\n}\n";
        let doc = Hcl.parse(text.as_bytes()).expect("parse");
        let Value::Map(map) = doc.value() else {
            panic!("{:?}", doc.value());
        };
        let int = |s: &str| Value::BigInt(s.to_owned());
        assert_eq!(map["x"], int("18446744073709551617"));
        assert_eq!(map["n"], int("-9223372036854775809"));
        assert_eq!(map["f"], Value::BigFloat("0.10000000000000000001".into()));
        assert_eq!(
            map["l"],
            Value::Array(vec![Value::Int(1), int("18446744073709551616")])
        );
        assert_eq!(
            map["o"],
            Value::Map(
                [("k".to_owned(), int("18446744073709551618"))]
                    .into_iter()
                    .collect()
            )
        );
        assert_eq!(map["u"], int("18446744073709551615"));
        assert_eq!(map["h"], Value::Float(1.5));
        let Value::Map(b) = &map["b"] else {
            panic!("{:?}", map["b"]);
        };
        let Value::Map(lbl) = &b["lbl"] else {
            panic!("{:?}", b["lbl"]);
        };
        assert_eq!(lbl["y"], int("36893488147419103232"));
        // Each of two blocks of one type keeps its own number, also when
        // the two literals read as the same `f64`, or both are big.
        let one = |x: Value| Value::Map([("x".to_owned(), x)].into_iter().collect());
        for (text, path, first, second) in [
            (
                "b {\n  x = 18446744073709551617\n}\nb {\n  x = 2.5\n}\n",
                &["b"][..],
                one(int("18446744073709551617")),
                one(Value::Float(2.5)),
            ),
            (
                "b {\n x = 18446744073709551617\n}\nb {\n x = 18446744073709551616\n}\n",
                &["b"],
                one(int("18446744073709551617")),
                one(int("18446744073709551616")),
            ),
            (
                "b {x = 18446744073709551617}\nb {x = 1.8446744073709552e19}\n",
                &["b"],
                one(int("18446744073709551617")),
                one(Value::Float(1.844_674_407_370_955_2e19)),
            ),
            (
                "p \"a\" {\n x = 0.10000000000000000001\n}\np \"a\" {\n x = 0.1\n}\n",
                &["p", "a"],
                one(Value::BigFloat("0.10000000000000000001".into())),
                one(Value::Float(0.1)),
            ),
        ] {
            let doc = Hcl.parse(text.as_bytes()).expect("parse");
            let found = path.iter().try_fold(doc.value(), |value, key| match value {
                Value::Map(map) => map.get(key),
                _ => None,
            });
            assert_eq!(found, Some(&Value::Array(vec![first, second])), "{text}");
        }
    }

    #[test]
    fn parse_fails_on_object_keys_that_repeat_as_strings() {
        for text in [
            "x = { a = 1, \"a\" = 2 }\n",
            "x = [{ 1 = 1, \"1\" = 2 }]\n",
            "b {\n  x = ({ k = 1, \"k\" = 2 })\n}\n",
        ] {
            let err = Hcl.parse(text.as_bytes()).expect_err(text);
            let Error::Parse { message, .. } = err else {
                panic!("{err:?}")
            };
            assert!(message.contains("found redefined object key"), "{message}");
        }
        assert!(Hcl.parse(b"x = { a = 1, \"b\" = 2 }\n").is_ok());
    }

    #[test]
    fn parse_simple_attribute() {
        let doc = Hcl.parse(b"key = \"value\"\n").expect("parse simple");
        match doc.value() {
            Value::Map(m) => assert_eq!(m.get("key"), Some(&Value::String("value".into()))),
            other => panic!("expected map, got: {other:?}"),
        }
    }

    #[test]
    fn parse_block_with_label_nests() {
        let doc = Hcl
            .parse(b"backend \"s3\" { region = \"us-east-1\" }\n")
            .expect("parse block");
        let Value::Map(top) = doc.value() else {
            panic!("expected top map")
        };
        let Some(Value::Map(backend)) = top.get("backend") else {
            panic!("expected backend map")
        };
        let Some(Value::Map(s3)) = backend.get("s3") else {
            panic!("expected s3 map")
        };
        assert_eq!(s3.get("region"), Some(&Value::String("us-east-1".into())));
    }

    /// `(line, col, span, snippet, message)` of the error `bytes` fail with.
    fn parse_error(bytes: &[u8]) -> (u32, u32, std::ops::Range<usize>, String, String) {
        match Hcl.parse(bytes).expect_err("must fail") {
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
    fn a_parse_error_is_where_hcl_edit_stops() {
        for (text, line, col, span, snippet, message) in [
            (
                "this = =\n",
                1,
                8,
                7..7,
                "this = =",
                "invalid expression; expected `\"`, `[`, `{`, `-`, `!`, `(`, `_`, `<`, letter or digit",
            ),
            // Byte columns, the character at fault multi-byte or past some.
            (
                "a = \"я\" я\n",
                1,
                10,
                9..9,
                "a = \"я\" я",
                "expected newline or eof",
            ),
            (
                "a = \"я\"\nb = [1, 2\nc = 3\n",
                3,
                1,
                19..19,
                "c = 3",
                "expected `]`",
            ),
            // At the end of the input, after a line break, a multi-byte
            // character and neither.
            ("a = [1\n", 2, 1, 7..7, "", "expected `]`"),
            ("a = [1, я", 1, 11, 10..10, "a = [1, я", "expected `]`"),
            ("a = [1", 1, 7, 6..6, "a = [1", "expected `]`"),
        ] {
            assert_eq!(
                parse_error(text.as_bytes()),
                (line, col, span, snippet.to_owned(), message.to_owned()),
                "{text}"
            );
        }
    }

    #[test]
    fn a_repeated_object_key_is_placed_at_the_repeat() {
        for (text, line, col, span) in [
            ("x = { a = 1, \"a\" = 2 }\n", 1, 14, 13..16),
            (
                "y = 1\nx = [{ \"я\" = 1 }, ({ k = { 1 = 1, \"1\" = 2 } })]\n",
                2,
                36,
                41..44,
            ),
        ] {
            let (got_line, got_col, got_span, ..) = parse_error(text.as_bytes());
            assert_eq!((got_line, got_col, got_span), (line, col, span), "{text}");
        }
    }

    fn write(value: Value) -> Result<String> {
        let mut out = Vec::new();
        Hcl.write(&Document::single(value), &mut out)?;
        Ok(String::from_utf8(out).expect("UTF-8"))
    }

    #[test]
    fn a_whole_float_stays_a_float_written_and_read() {
        let value = Value::Map(
            [
                ("e".to_owned(), Value::Float(3.0)),
                ("n".to_owned(), Value::Float(-3.0)),
                ("h".to_owned(), Value::Float(1e16)),
                ("i".to_owned(), Value::Int(4)),
            ]
            .into_iter()
            .collect(),
        );
        let text = write(value.clone()).expect("writes");
        assert_eq!(text, "e = 3.0\nn = -3.0\nh = 1e16\ni = 4\n");
        let back = Hcl.parse(text.as_bytes()).expect("reads back");
        assert_eq!(back.value(), &value);
    }

    #[test]
    fn write_lays_out_a_body_as_hcl_rs_does() {
        // No floats: `hcl-rs` writes these as dq does.
        let strings = [
            "plain",
            "",
            "quote \" back \\ tab \t nl \n cr \r bell \u{7}",
            "${var.x} templated \"raw\"",
            "$${escaped} and %%{ also }",
            "dollar ${ alone",
            "\u{E000} private use, \u{fc}n\u{ef}code",
        ];
        let map = |members: Vec<(&str, Value)>| {
            Value::Map(
                members
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v))
                    .collect(),
            )
        };
        let value = map(vec![
            (
                "s",
                Value::Array(strings.iter().map(|s| Value::String((*s).into())).collect()),
            ),
            ("e", Value::Array(vec![])),
            ("o", map(vec![])),
            ("n", Value::Null),
            ("b", Value::Bool(true)),
            ("i", Value::Int(-7)),
            ("u", Value::BigInt("18446744073709551615".into())),
            (
                "deep",
                map(vec![
                    (
                        "a b",
                        Value::Array(vec![Value::Array(vec![Value::Int(1)]), map(vec![])]),
                    ),
                    (
                        "${k}",
                        map(vec![(
                            "x",
                            Value::Array(vec![Value::Int(2), Value::Int(3)]),
                        )]),
                    ),
                ]),
            ),
        ]);
        let Value::Map(body) = &value else {
            unreachable!()
        };
        let expected = hcl::to_string(&value_to_hcl_value(&value).unwrap()).unwrap();
        assert_eq!(write_body(body, None).unwrap(), expected);
    }

    #[test]
    fn write_spells_every_float_with_shortest_float() {
        let value = Value::Map(
            [
                ("w".to_owned(), Value::Float(2.0)),
                (
                    "a".to_owned(),
                    Value::Array(vec![
                        Value::Float(1_658_206_780_088_562.2),
                        Value::Map([("k".to_owned(), Value::Float(-0.5))].into_iter().collect()),
                    ]),
                ),
            ]
            .into_iter()
            .collect(),
        );
        let text = write(value).expect("writes");
        assert_eq!(
            text,
            "w = 2.0\na = [\n  1658206780088562.2,\n  {\n    \"k\" = -0.5\n  }\n]\n"
        );
    }

    #[test]
    fn write_refuses_a_root_that_is_no_map() {
        for (value, kind) in [
            (Value::Array(vec![Value::Int(1)]), "an array"),
            (Value::Array(vec![Value::Float(1.5)]), "an array"),
            (Value::String("s".into()), "a string"),
            (Value::BigInt("18446744073709551617".into()), "an integer"),
            (Value::Bool(true), "a boolean"),
            (Value::Null, "null"),
        ] {
            assert_eq!(
                write(value).unwrap_err().to_string(),
                format!(
                    "hcl format error: an HCL document is a body of attributes, so its root is \
                     a map, not {kind}"
                )
            );
        }
    }

    #[test]
    fn write_names_a_big_number_before_a_key_that_is_no_identifier() {
        let value = Value::Map(
            [
                ("a b".to_owned(), Value::Int(1)),
                ("x".to_owned(), Value::BigFloat("1e400".into())),
            ]
            .into_iter()
            .collect(),
        );
        assert_eq!(
            write(value).unwrap_err().to_string(),
            "hcl format error: HCL cannot represent arbitrary-precision number 1e400"
        );
        let value = Value::Map([("a b".to_owned(), Value::Int(1))].into_iter().collect());
        assert_eq!(
            write(value).unwrap_err().to_string(),
            "hcl format error: failed to serialize HCL: invalid identifier `a b`"
        );
    }

    #[test]
    fn write_refuses_a_big_number_hcl_cannot_hold() {
        for big in [
            Value::BigInt("18446744073709551616".into()),
            Value::BigInt("-9223372036854775809".into()),
            Value::BigFloat("1e400".into()),
        ] {
            let mut map = crate::Map::new();
            map.insert("a".to_owned(), Value::Array(vec![big.clone()]));
            let err = write(Value::Map(map)).expect_err("big number refused");
            assert_eq!(
                err.to_string(),
                format!("hcl format error: HCL cannot represent arbitrary-precision number {big}")
            );
        }
    }

    #[test]
    fn write_refuses_nan_and_infinities_as_float_or_literal() {
        for (value, spelling) in [
            (Value::Float(f64::NAN), ".nan"),
            (Value::Float(f64::INFINITY), ".inf"),
            (Value::Float(f64::NEG_INFINITY), "-.inf"),
            (Value::BigFloat(".nan".into()), ".nan"),
            (Value::BigFloat(".Inf".into()), ".inf"),
            (Value::BigFloat("-.inf".into()), "-.inf"),
        ] {
            let mut map = crate::Map::new();
            map.insert("a".to_owned(), Value::Array(vec![value.clone()]));
            let err = write(Value::Map(map)).expect_err("non-finite refused");
            assert_eq!(
                err.to_string(),
                format!("hcl format error: HCL cannot represent non-finite number {spelling}"),
                "{value:?}"
            );
        }
    }

    fn layout_of(text: &str) -> HclLayout {
        match Hcl.parse(text.as_bytes()).expect("parse").layout() {
            Layout::Hcl(layout) => layout.clone(),
            other => panic!("{other:?}"),
        }
    }

    fn path(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| (*s).to_owned()).collect()
    }

    fn sources(layout: &HclLayout) -> Vec<(Vec<String>, String)> {
        let mut found: Vec<(Vec<String>, String)> = layout
            .notes()
            .exprs
            .iter()
            .map(|(at, expr)| (at.clone(), expr.source.clone()))
            .collect();
        found.sort();
        found
    }

    #[test]
    fn the_reader_notes_each_expression_by_its_exact_path() {
        let layout = layout_of(
            "a = var.x\nb = [1, f(2)]\nc = { k = \"$${l}\", n = 1 }\n\
             r \"t\" {\n  e = x.y\n}\nr \"t\" {\n  e = 3\n}\nq {\n  e = z\n}\n",
        );
        assert_eq!(
            sources(&layout),
            vec![
                (path(&["a"]), "var.x".to_owned()),
                (path(&["b", "1"]), "f(2)".to_owned()),
                (path(&["c", "k"]), "\"$${l}\"".to_owned()),
                (path(&["q", "e"]), "z".to_owned()),
                (path(&["r", "t", "0", "e"]), "x.y".to_owned()),
            ]
        );
    }

    #[test]
    fn the_reader_notes_an_expression_key_and_the_object_it_is_in() {
        let layout = layout_of("t = { (var.k) = var.v, 1 = 2, \"s\" = 3, b = 4 }\n");
        assert_eq!(
            sources(&layout),
            vec![
                (
                    path(&["t"]),
                    "{ (var.k) = var.v, 1 = 2, \"s\" = 3, b = 4 }".to_owned()
                ),
                (path(&["t", "(var.k)"]), "var.v".to_owned()),
            ]
        );
        // A number or string key reads as what it writes as.
        let keys: Vec<_> = layout.notes().keys.iter().collect();
        assert_eq!(
            keys,
            vec![(&path(&["t", "(var.k)"]), &"(var.k)".to_owned())]
        );
        // Gone with the object replaced.
        let set = layout.after_edit("set", &path(&["t"]), false).unwrap();
        assert!(set.notes().keys.is_empty() && layout.notes_differ(&set));
        assert!(!layout.notes_differ(&layout.moved()));
    }

    /// The line and column `pointer` resolves to in `doc`.
    fn place(doc: &Document, pointer: &str) -> Option<(u32, u32)> {
        doc.as_ir().line_col_for(&Pointer::parse(pointer).unwrap())
    }

    #[test]
    fn each_node_is_placed_at_its_expression_or_its_block() {
        let src = "a = 1\n\
                   r \"t\" \"x/y\" {\n  o = {\n    k = [1, f(2)]\n  }\n\
                   \x20 in { p = 1 }\n  in { p = 2 }\n}\n\
                   r \"t\" \"z\" {\n  h = <<EOT\ntext\nEOT\n  g = ({ m = -2 })\n}\n";
        let doc = Hcl.parse(src.as_bytes()).expect("parse");
        for (pointer, want) in [
            ("", None),
            ("/a", Some((1, 5))),
            ("/r", Some((2, 1))),
            ("/r/t", Some((2, 1))),
            ("/r/t/x~1y", Some((2, 1))),
            ("/r/t/x~1y/o", Some((3, 7))),
            ("/r/t/x~1y/o/k", Some((4, 9))),
            ("/r/t/x~1y/o/k/0", Some((4, 10))),
            ("/r/t/x~1y/o/k/1", Some((4, 13))),
            ("/r/t/x~1y/in", Some((6, 3))),
            ("/r/t/x~1y/in/0", Some((6, 3))),
            ("/r/t/x~1y/in/1", Some((7, 3))),
            ("/r/t/x~1y/in/1/p", Some((7, 12))),
            ("/r/t/z", Some((9, 1))),
            ("/r/t/z/h", Some((11, 1))),
            ("/r/t/z/g", Some((13, 7))),
            ("/r/t/z/g/m", Some((13, 14))),
            ("/nope", None),
        ] {
            assert_eq!(place(&doc, pointer), want, "{pointer}");
        }
        assert!(doc.spans().is_empty() && !doc.is_write_aware() && doc.edits_by_rewrite());
    }

    #[test]
    fn blocks_in_pieces_are_one_tree_with_its_places_and_notes() {
        let src = "r \"a\" \"x\" {\n  n = f(1)\n}\n\
                   v = [var.w]\n\
                   r \"b\" \"x\" {\n  n = f(2)\n}\n\
                   r \"a\" \"y\" {\n  n = f(3)\n}\n\
                   q {}\n\
                   r \"a\" \"x\" {\n  n = f(4)\n  s { n = f(5) }\n}\n";
        let doc = Hcl.parse(src.as_bytes()).expect("parse");
        for (pointer, want) in [
            ("/r/a/x", (1, 1)),
            ("/r/a/x/0", (1, 1)),
            ("/r/a/x/0/n", (2, 7)),
            ("/r/a/x/1", (12, 1)),
            ("/r/a/x/1/n", (13, 7)),
            ("/r/a/x/1/s", (14, 3)),
            ("/r/a/x/1/s/n", (14, 11)),
            ("/r/a/y/n", (9, 7)),
            ("/r/b/x/n", (6, 7)),
            ("/v/0", (4, 6)),
            ("/q", (11, 1)),
        ] {
            assert_eq!(place(&doc, pointer), Some(want), "{pointer}");
        }
        let layout = layout_of(src);
        let notes = [
            (&["r", "a", "x", "0", "n"][..], "f(1)"),
            (&["r", "a", "x", "1", "n"], "f(4)"),
            (&["r", "a", "x", "1", "s", "n"], "f(5)"),
            (&["r", "a", "y", "n"], "f(3)"),
            (&["r", "b", "x", "n"], "f(2)"),
            (&["v", "0"], "var.w"),
        ];
        assert_eq!(
            sources(&layout),
            notes.map(|(at, source)| (path(at), source.to_owned()))
        );
        for (at, labels) in [
            (&["r"][..], Some(2)),
            (&["q"], Some(0)),
            (&["r", "a", "x", "s"], Some(0)),
            (&["v"], None),
            (&["r", "a"], None),
        ] {
            assert_eq!(layout.labels_at(&path(at)), labels, "{at:?}");
        }
    }

    /// Heredocs and expression keys in blocks that repeat and lie apart, their
    /// labels in another order in the text than in the tree.
    #[test]
    fn what_is_noted_in_blocks_in_pieces_goes_with_them() {
        let src = "s \"b\" \"x\" {\n  h = <<-E\n    one\n  E\n}\n\
                   s \"a\" \"y\" {\n  o = { (v.k) = v.a }\n}\n\
                   w {\n  n = f(0)\n}\n\
                   s \"a\" \"x\" {\n  h = <<-E\n      two\n    E\n}\n\
                   w {\n  o = { (v.k) = v.b, c = <<E\nthree\nE\n }\n}\n\
                   s \"b\" \"x\" {\n  o = { (v.k) = v.c }\n}\n\
                   w {}\n\
                   s \"b\" \"x\" {\n  h = <<-E\n  last\n  E\n}\n";
        let doc = Hcl.parse(src.as_bytes()).expect("parse");
        let shown = serde_json::to_string(doc.value()).expect("is JSON");
        assert_eq!(
            shown,
            r#"{"s":{"b":{"x":[{"h":"one\n"},{"o":{"(v.k)":"${v.c}"}},{"h":"last\n"}]},"a":{"y":{"o":{"(v.k)":"${v.a}"}},"x":{"h":"two\n"}}},"w":[{"n":"${f(0)}"},{"o":{"(v.k)":"${v.b}","c":"three\n"}},{}]}"#
        );
        for (pointer, want, baseline) in [
            ("/s/b/x/0/h", (3, 5), Some(5)),
            ("/s/b/x/1", (23, 1), None),
            ("/s/b/x/1/o/(v.k)", (24, 17), None),
            ("/s/b/x/2/h", (29, 3), Some(3)),
            ("/s/a/y/o/(v.k)", (7, 17), None),
            ("/s/a/x/h", (14, 7), Some(7)),
            ("/w/0/n", (10, 7), None),
            ("/w/1/o/c", (19, 1), Some(1)),
            ("/w/2", (26, 1), None),
        ] {
            assert_eq!(place(&doc, pointer), Some(want), "{pointer}");
            let at = Pointer::parse(pointer).unwrap();
            let col = doc.as_ir().inline_offset_for(&at).map(|from| from.col);
            assert_eq!(col, baseline, "{pointer}");
        }
        let layout = layout_of(src);
        let mut keys: Vec<_> = layout.notes().keys.keys().cloned().collect();
        keys.sort();
        let want = [
            &["s", "a", "y", "o", "(v.k)"][..],
            &["s", "b", "x", "1", "o", "(v.k)"],
            &["w", "1", "o", "(v.k)"],
        ];
        assert_eq!(keys, want.map(path));
        for (at, labels) in [(&["s"][..], Some(2)), (&["w"], Some(0))] {
            assert_eq!(layout.labels_at(&path(at)), labels, "{at:?}");
        }
    }

    #[test]
    fn an_expression_reads_as_hcl_rs_reads_it() {
        for expr in [
            "null",
            "-3",
            "1.50",
            "\"a\\n$${b}\"",
            "[]",
            "{}",
            "[1, [true, {}], \"s\"]",
            "{ a = 1, \"b c\" = { d = [x.y] }, e = null }",
            "{ 1 = 2, (v.k) = { a = 1 }, \"${t}\" = 3 }",
            "({ a = (1) })",
            "a ? [1] : { b = 2 }",
        ] {
            let text = format!("a = {expr}\n");
            let body = HclValue::from(hcl::parse(&text).expect("hcl-rs reads it"));
            let doc = Hcl.parse(text.as_bytes()).expect("parse");
            let shown = |value: &Value| format!("{value:?}");
            assert_eq!(shown(doc.value()), shown(&hcl_value_to_value(body)));
        }
    }

    #[test]
    fn a_heredoc_is_placed_at_its_content() {
        let src = "a = <<-E\n\t\tx\n\n\t\t\ty\n\tE\nb = [<<E\n  x\nE\n]\nc = <<N\nN\n\
                   d = <<-E\n\n    x\n  E\ne = (<<-E\n  x\n  E\n)\n";
        for src in [src.to_owned(), src.replace('\n', "\r\n")] {
            let doc = Hcl.parse(src.as_bytes()).expect("parse");
            for (pointer, want, baseline, cols) in [
                ("/a", (2, 3), Some(3), Some(vec![3, 1, 3, 1])),
                ("/b/0", (7, 1), Some(1), Some(vec![])),
                // Nothing in it: at its marker.
                ("/c", (10, 5), None, None),
                // Its first line is blank, and has no indent to take off.
                ("/d", (13, 1), Some(5), Some(vec![1, 5, 1])),
                ("/e", (17, 3), Some(3), Some(vec![3, 1])),
            ] {
                assert_eq!(place(&doc, pointer), Some(want), "{pointer}");
                let ir = doc.as_ir();
                let at = Pointer::parse(pointer).unwrap();
                let col = ir.inline_offset_for(&at).map(|baseline| baseline.col);
                assert_eq!(col, baseline, "{pointer}");
                assert_eq!(ir.inline_line_cols_for(&at), cols, "{pointer}");
            }
        }
    }

    #[test]
    fn after_an_edit_the_places_are_those_of_the_new_text() {
        let src = "# note\n\na = 1\nb { c = 2 }\nb { c = 3 }\n";
        let pointer = |p: &str| Pointer::parse(p).unwrap();
        let mut doc = Hcl.parse(src.as_bytes()).expect("parse");
        // Nothing to change, and a refused batch: the bytes stay, and so do
        // the places in them.
        doc.set_at(&pointer("/a"), Value::Int(1)).expect("no-op");
        doc.edit_batch(|doc| {
            doc.del_at(&pointer("/a"))?;
            doc.del_at(&pointer("/nope"))
        })
        .expect_err("refused");
        assert_eq!(place(&doc, "/b/1/c"), Some((5, 9)));

        doc.del_at(&pointer("/b/0")).expect("del");
        assert_eq!(place(&doc, "/b/1/c"), None);
        let fresh = Hcl.parse(doc.original_bytes()).expect("parse");
        for at in ["/a", "/b", "/b/c"] {
            assert!(place(&doc, at).is_some(), "{at}");
            assert_eq!(place(&doc, at), place(&fresh, at), "{at}");
        }
    }

    #[test]
    fn after_edit_drops_replaced_expressions_and_moves_shifted_ones() {
        let layout = layout_of("l = [a, b, c]\nm = d\n");
        let deleted = layout
            .after_edit("delete", &path(&["l", "1"]), true)
            .unwrap();
        assert_eq!(
            sources(&deleted),
            vec![
                (path(&["l", "0"]), "a".to_owned()),
                (path(&["l", "1"]), "c".to_owned()),
                (path(&["m"]), "d".to_owned()),
            ]
        );
        let inserted = layout
            .after_edit("insert", &path(&["l", "1"]), true)
            .unwrap();
        assert_eq!(
            sources(&inserted),
            vec![
                (path(&["l", "0"]), "a".to_owned()),
                (path(&["l", "2"]), "b".to_owned()),
                (path(&["l", "3"]), "c".to_owned()),
                (path(&["m"]), "d".to_owned()),
            ]
        );
        let set = layout.after_edit("set", &path(&["m"]), false).unwrap();
        assert_eq!(sources(&set).len(), 3);
        assert!(!set.moved && layout.moved().moved);
        let err = layout
            .after_edit("set", &path(&["m", "k"]), false)
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "hcl format error: cannot set '/m/k': '/m' is the expression `d`, whose value HCL \
             computes; dq can replace the whole expression, not edit inside it"
        );
    }

    #[test]
    fn a_block_type_stays_blocks_with_one_body_left_and_goes_with_none() {
        let pointer = |p: &str| crate::pointer::Pointer::parse(p).unwrap();
        let src =
            "r \"sg\" \"app\" {\n  ingress {\n    p = 80\n  }\n  ingress {\n    p = 443\n  }\n}\n";
        let mut doc = Hcl.parse(src.as_bytes()).expect("parse");
        doc.del_at(&pointer("/r/sg/app/ingress/0")).expect("del");
        assert_eq!(
            String::from_utf8(doc.original_bytes().to_vec()).unwrap(),
            "r \"sg\" \"app\" {\n  ingress {\n    p = 443\n  }\n}\n"
        );
        // A transform that leaves one body in a list, or none, or no label.
        let doc = Hcl.parse(src.as_bytes()).expect("parse");
        for (filter, want) in [
            (
                &["r", "sg", "app", "ingress"][..],
                "r \"sg\" \"app\" {\n  ingress {\n    p = 80\n  }\n}\n",
            ),
            (&["r", "sg", "app"], "r \"sg\" \"app\" {}\n"),
            (&["r", "sg"], ""),
        ] {
            let mut tree = doc.value().clone();
            let mut at = &mut tree;
            for key in filter {
                let Value::Map(map) = at else { panic!() };
                at = map.get_mut(key).unwrap();
            }
            *at = match at {
                Value::Array(bodies) => Value::Array(bodies[..1].to_vec()),
                Value::Map(_) if filter.len() == 3 => {
                    Value::Map([("ingress".to_owned(), Value::Array(vec![]))].into())
                }
                _ => Value::Map(Map::new()),
            };
            let mut out = Vec::new();
            Hcl.write(
                &Document::value_only(tree, FormatTag::Hcl).with_layout_of(&doc),
                &mut out,
            )
            .expect("write");
            assert_eq!(String::from_utf8(out).unwrap(), want, "{filter:?}");
        }
    }

    #[test]
    fn write_keeps_a_big_integer_in_u64_a_number() {
        let mut map = crate::Map::new();
        map.insert("a".to_owned(), Value::BigInt("18446744073709551615".into()));
        assert_eq!(
            write(Value::Map(map)).unwrap(),
            "a = 18446744073709551615\n"
        );
    }
}
