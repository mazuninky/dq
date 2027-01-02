//! [`Ir`] — a borrowed view of a parsed [`crate::Document`]: its value and,
//! for a pointer, where the node stands in the source.
//!
//! The lint pipeline works on it: a finding names a pointer, and
//! [`Ir::line_col_for`] says where that is. The positions are those of the
//! document's [`NodeTable`]; a value that came out of a transformation has
//! none ([`OwnedIr`]).

use crate::document::make::FromNodes;
use crate::document::nodes::{NodeId, NodeTable};
use crate::document::source::SourceBytes;
use crate::document::spans::ValueSpan;
use crate::document::{Document, FormatTag, Value};
use crate::pointer::Pointer;

/// Position of a node's content relative to the start of its parent multiline
/// scalar.
///
/// Populated by parsers for scalars whose body is meant to be re-parsed by
/// another format (YAML block scalars `|` / `>` / `|-` / `>-`, markdown fenced
/// code blocks, HCL heredocs). `None` everywhere else.
///
/// It lets composite-rule evaluation ([`data-query-composite-rules`]) project inner-document line / column
/// coordinates back to the outer source-file with sub-line precision: given an
/// inner diagnostic at `(inner_line, inner_col)` and a parent block scalar
/// whose anchor is at `(anchor_line, anchor_col)`, the projection is
/// `final_line = anchor_line + inner_line - 1` and (when `inner_line == 1`)
/// `final_col = inline_offset.col + inner_col - 1`. For YAML block scalars
/// and markdown fenced code blocks the body always starts at line 1 col 1 of
/// its own content — the fields are still carried explicitly so future
/// formats with non-zero offsets (e.g. JSON strings consumed by a composite
/// extract) can populate them without changing the type shape.
///
/// [`data-query-composite-rules`]: ../../../../docs/reference/rule-checks.md
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineBaseline {
    /// Byte offset within the parent scalar's content where this node's
    /// content begins (0-based). For YAML block scalars the body starts at
    /// offset `0` after the indicator + newline; markdown fenced code blocks
    /// likewise start at offset `0` after the opening fence + newline.
    pub byte_start: usize,
    /// Line number within the parent scalar's content (1-based).
    pub line: u32,
    /// Column number within the parent scalar's content (1-based).
    pub col: u32,
}

/// Borrowed view of a parsed document: see the [module docs](self).
///
/// `Copy`, so callers can pass it into helpers without re-borrowing.
#[derive(Debug, Clone, Copy)]
pub struct Ir<'a> {
    content: Content<'a>,
    format: FormatTag,
    /// The document the value is of; `None` for a value without one.
    source: Option<Source<'a>>,
    /// Byte offset in the source where the document this IR views begins —
    /// `Some` only for one document of a multi-document stream (see
    /// [`crate::Document::stream_documents`]). See [`Ir::origin_line_col`].
    origin: Option<usize>,
}

/// What an [`Ir`] has its value from.
#[derive(Debug, Clone, Copy)]
enum Content<'a> {
    Value(&'a Value),
    /// A whole document, which makes its value when it is asked for.
    Document(&'a Document),
    /// A document of a stream: the stream, its index in it and, when the
    /// nodes are known, its own one.
    OfStream(&'a Document, usize, Option<NodeId>),
}

/// Where the nodes of a value stand.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Source<'a> {
    pub(crate) bytes: &'a SourceBytes,
    pub(crate) nodes: &'a NodeTable,
    /// The node of the value itself.
    pub(crate) root: NodeId,
}

impl<'a> Ir<'a> {
    /// A value that stands in no source: no pointer into it has a position.
    /// That of a parsed document is [`crate::Document::as_ir`].
    #[must_use]
    pub fn new(value: &'a Value, format: FormatTag) -> Self {
        Self {
            content: Content::Value(value),
            format,
            source: None,
            origin: None,
        }
    }

    /// `document`, whose nodes stand in `source`; `None` where that is not
    /// known.
    pub(crate) fn of_document(document: &'a Document, source: Option<Source<'a>>) -> Self {
        Self {
            content: Content::Document(document),
            format: document.format(),
            source,
            origin: None,
        }
    }

    /// Borrow the underlying [`Value`] tree. That of a JSON document, and of
    /// most YAML and TOML ones, is made by the first call, for all that borrow
    /// the document.
    #[must_use]
    pub fn value(&self) -> &'a Value {
        match self.content {
            Content::Value(value) => value,
            Content::Document(document) => document.value(),
            Content::OfStream(stream, index, _) => stream
                .values()
                .and_then(|documents| documents.get(index))
                .unwrap_or(&Value::Null),
        }
    }

    /// The value as a `T`, made from the text at once. `None` when there is
    /// a [`Value`] already, which is then what to convert: in every format
    /// but JSON, YAML and TOML, and once [`Self::value`] was called.
    #[must_use]
    pub fn read_as<T: FromNodes>(&self) -> Option<T> {
        match self.content {
            Content::Value(_) => None,
            Content::Document(document) => document.read_as(),
            Content::OfStream(stream, _, root) => stream.read_document_as(root?),
        }
    }

    /// The format the value was read from.
    #[must_use]
    pub fn format(&self) -> FormatTag {
        self.format
    }

    /// The bytes the value was read from: all of the file, for one document
    /// of a stream too. Empty when they are not known.
    #[must_use]
    pub fn bytes(&self) -> &'a [u8] {
        self.source.map_or(&[], |source| source.bytes)
    }

    /// The node `pointer` names, and where it stands.
    fn node(&self, pointer: &Pointer) -> Option<(Source<'a>, NodeId)> {
        let source = self.source?;
        let id = source.nodes.find(source.root, pointer, source.bytes)?;
        Some((source, id))
    }

    /// Where the node at `pointer` stands in the source. `None` for a
    /// pointer that names nothing, a container that is not empty, and a
    /// format whose reader records no positions.
    #[must_use]
    pub fn span_for(&self, pointer: &Pointer) -> Option<ValueSpan> {
        let (source, id) = self.node(pointer)?;
        source.nodes.span(id, source.bytes)
    }

    /// The [`InlineBaseline`] of the node at `pointer`: `None` unless it is
    /// a multiline scalar whose text may be read in a format of its own.
    #[must_use]
    pub fn inline_offset_for(&self, pointer: &Pointer) -> Option<InlineBaseline> {
        let (source, id) = self.node(pointer)?;
        source.nodes.baseline(id)
    }

    /// The column in the source each line of the content at `pointer`
    /// starts at — `[n]` for content line `n + 1` — when a line may start
    /// left of the [`InlineBaseline::col`]: a Markdown fence indented by
    /// `col - 1` blanks takes at most that many from each content line, so
    /// a line indented less starts at its first non-blank; an HCL `<<-`
    /// heredoc takes the same indent off every line but an empty one, and
    /// none off a line an interpolation runs on to. Empty when every
    /// line starts at the baseline's column (a baseline at column 1, or no
    /// span or source bytes to look the lines up in); `None` without a
    /// baseline.
    #[must_use]
    pub fn inline_line_cols_for(&self, pointer: &Pointer) -> Option<Vec<u32>> {
        let baseline = self.inline_offset_for(pointer)?;
        let bytes = self.bytes();
        let Some(span) = self.span_for(pointer) else {
            return Some(Vec::new());
        };
        if baseline.col <= 1 || bytes.is_empty() {
            return Some(Vec::new());
        }
        let end = span.value_range.end.min(bytes.len());
        let start = span.line_range.start.min(end);
        let strip = baseline.col - 1;
        // The content of a heredoc says what was taken off each line.
        let content = (self.format == FormatTag::Hcl).then(|| pointer.resolve(self.value()));
        let mut content = match content {
            Some(Ok(Value::String(content))) => Some(content.as_bytes().split(|&b| b == b'\n')),
            _ => None,
        };
        let cols = bytes[start..end]
            .split(|&b| b == b'\n')
            .map(|line| {
                let read = content.as_mut().and_then(Iterator::next);
                if let Some(cut) = read.and_then(|read| cut_from_line(line, read)) {
                    return u32::try_from(cut + 1).unwrap_or(u32::MAX);
                }
                let blanks = line.iter().take_while(|&&b| b == b' ').count();
                1 + u32::try_from(blanks).unwrap_or(u32::MAX).min(strip)
            })
            .collect();
        Some(cols)
    }

    /// The 1-indexed `(line, col)` the value at `pointer` starts at in the
    /// source: `None` when [`Ir::span_for`] is, or without source bytes.
    ///
    /// Unlike a parse error's ([`crate::Error::parse_at`]), a lone `\r`
    /// ends no line and a byte order mark counts into the columns of the
    /// first one.
    #[must_use]
    pub fn line_col_for(&self, pointer: &Pointer) -> Option<(u32, u32)> {
        let (source, id) = self.node(pointer)?;
        self.line_col_at(source.nodes.start(id)?)
    }

    /// The `(line, col)` a diagnostic falls back to when nothing about it
    /// resolves to a position: `(1, 1)` — the top of the file — unless this
    /// IR views one document of a stream, where it is the start of the
    /// document's first line that holds a spanned value (spans cover
    /// scalars and empty containers, so for `b:\n  c: 2` that is the
    /// `c: 2` line) — or its `---` line, for an empty document — so the
    /// finding still lands in the document it is about.
    #[must_use]
    pub fn origin_line_col(&self) -> (u32, u32) {
        self.origin
            .and_then(|origin| self.line_col_at(origin))
            .unwrap_or((1, 1))
    }

    /// The 1-indexed `(line, col)` of the byte offset `at` in the source.
    fn line_col_at(&self, at: usize) -> Option<(u32, u32)> {
        let bytes = self.source?.bytes;
        (!bytes.is_empty()).then(|| bytes.lines().line_col(bytes, at))
    }
}

/// How many bytes a reader took off the start of the source line `line`
/// to read it as `content`, neither with its `\n`; `None` when `content`
/// is not the rest of `line`. A `\r` at the end of either does not count.
pub(crate) fn cut_from_line(line: &[u8], content: &[u8]) -> Option<usize> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let content = content.strip_suffix(b"\r").unwrap_or(content);
    line.strip_suffix(content).map(<[u8]>::len)
}

/// An [`Ir`] that owns its value, which a transformation made: nothing in
/// it has a position.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnedIr {
    value: Value,
    format: FormatTag,
}

impl OwnedIr {
    /// Construct an `OwnedIr` from its parts.
    #[must_use]
    pub fn new(value: Value, format: FormatTag) -> Self {
        Self { value, format }
    }

    /// Borrow this `OwnedIr` as an [`Ir<'_>`].
    #[must_use]
    pub fn to_borrowed(&self) -> Ir<'_> {
        Ir::new(&self.value, self.format)
    }

    /// The value and the format.
    #[must_use]
    pub fn into_parts(self) -> (Value, FormatTag) {
        (self.value, self.format)
    }
}

/// One document of a multi-document stream, viewed as a document of its
/// own — the unit the lint pipeline and `dq fix` work on.
///
/// A pointer starts at the document's root, so a rule's `loc.pointer`, a
/// composite `anchor` or a plugin's pointer addresses the document the way
/// it would address a single-document file. The source bytes stay the whole
/// file's, so a resolved `(line, col)` is a position in the file, inside
/// this document. Build them with [`crate::Document::stream_documents`].
#[derive(Debug, Clone)]
pub struct StreamDocument<'a> {
    index: usize,
    ir: Ir<'a>,
}

impl<'a> StreamDocument<'a> {
    /// Position of this document in the stream (0-based) — the `N` of the
    /// stream's `/N/...` pointers and of `--doc N`.
    #[must_use]
    pub fn index(&self) -> usize {
        self.index
    }

    /// The document's value.
    #[must_use]
    pub fn value(&self) -> &'a Value {
        self.ir.value()
    }

    /// The document as an [`Ir`], with its start as the fallback position
    /// of a diagnostic ([`Ir::origin_line_col`]).
    #[must_use]
    pub fn as_ir(&self) -> Ir<'a> {
        self.ir
    }
}

/// One [`StreamDocument`] for each of the `len` documents of `stream`, whose
/// nodes stand in `source`.
///
/// `bounds`, when known, is each document's byte range in the source — from
/// the start of its `---` line (its first line, for an implicit document)
/// to where the next document begins. A document's origin is the first
/// line holding one of its spans, but only when that line lies inside the
/// document: the empty node of an empty document is spanned at the next
/// event — the next `---`, or the end of the file — so such a document
/// starts at its own `---` line instead.
///
/// Nothing has a position without a `source`.
pub(crate) fn split_stream<'a>(
    stream: &'a Document,
    len: usize,
    source: Option<Source<'a>>,
    bounds: Option<&[std::ops::Range<usize>]>,
) -> Vec<StreamDocument<'a>> {
    let mut roots = source
        .filter(|source| !source.nodes.is_empty())
        .map(|source| {
            source
                .nodes
                .children(0)
                .map(move |root| Source { root, ..source })
        })
        .into_iter()
        .flatten();
    (0..len)
        .map(|index| {
            let source = roots.next();
            let mut ir = Ir {
                content: Content::OfStream(stream, index, source.map(|source| source.root)),
                format: stream.format(),
                source,
                origin: None,
            };
            if let Some(Source { bytes, nodes, root }) = source {
                // Not that of the first node: in a flow list a pair has the
                // whole line for its lines, the items before it do not.
                ir.origin = nodes
                    .spans_within(root, bytes)
                    .map(|(_, span)| span.line_range.start)
                    .min();
            }
            if let Some(bound) = bounds.and_then(|bounds| bounds.get(index))
                && !ir.origin.is_some_and(|origin| bound.contains(&origin))
            {
                ir.origin = Some(bound.start);
            }
            StreamDocument { index, ir }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsers::{parse_yaml_stream_with_spans, parse_yaml_with_spans};

    fn pointer(text: &str) -> Pointer {
        Pointer::parse(text).expect("pointer parses")
    }

    /// To the reader of the values the U+2028 ends the line, and `b: 1` is a
    /// document of its own; to the walk of the nodes it is of the comment.
    /// The second file has as many items in its list as it has documents.
    #[test]
    fn documents_the_nodes_tell_apart_otherwise_have_no_positions() {
        for (text, pointers) in [
            (
                "# a\u{2028}b: 1\n---\nk: {c: 1}\nm:\n  c: 2\nc: 3\n",
                ["/b", "/c", "/k/c", "/m/c"],
            ),
            (
                "# a\u{2028}b: 1\n---\n- c: 1\n- c: 2\n",
                ["", "/b", "/c", "/0/c"],
            ),
        ] {
            let doc = parse_yaml_stream_with_spans(text.as_bytes()).expect("parses");
            let documents = doc.stream_documents().expect("a stream");
            assert_eq!(documents.len(), 2, "{text:?}");
            for document in &documents {
                let ir = document.as_ir();
                for at in pointers {
                    assert_eq!(ir.line_col_for(&pointer(at)), None, "{at} of {text:?}");
                }
                assert_eq!(ir.origin_line_col(), (1, 1), "{text:?}");
            }
            for at in pointers.into_iter().chain(["/0/c", "/1/c"]) {
                let at = pointer(at);
                assert_eq!(doc.as_ir().line_col_for(&at), None, "{at:?} of {text:?}");
                assert_eq!(doc.span_at(&at), None, "{at:?} of {text:?}");
            }
        }
    }

    #[test]
    fn a_value_without_a_source_has_no_positions() {
        let value = Value::from(vec![Value::Int(1)]);
        let owned = OwnedIr::new(value.clone(), FormatTag::Json);
        let ir = owned.to_borrowed();
        assert_eq!(ir.value(), &value);
        assert_eq!(ir.format(), FormatTag::Json);
        assert!(ir.bytes().is_empty());
        assert_eq!(ir.span_for(&pointer("/0")), None);
        assert_eq!(ir.inline_offset_for(&pointer("/0")), None);
        assert_eq!(ir.line_col_for(&pointer("/0")), None);
        assert_eq!(ir.origin_line_col(), (1, 1));
        assert_eq!(owned.into_parts(), (value, FormatTag::Json));
    }

    #[test]
    fn a_json_document_is_read_without_its_value() {
        let text = br#"{"a": [1, 2], "b": {"c": "x"}, "a": 3}"#;
        let doc = crate::parsers::parse_json_with_spans(text).expect("parses");
        let ir = doc.as_ir();
        // Where a node stands is known without the value too.
        assert_eq!(ir.line_col_for(&pointer("/b/c")), Some((1, 26)));
        let read: Value = ir.read_as().expect("no value is there yet");
        assert_eq!(&read, ir.value());
        assert_eq!(ir.read_as::<Value>(), None, "the value is there now");

        // The value of a YAML text with an anchor the libraries made.
        let yaml = parse_yaml_with_spans(b"a: &x 1\n").expect("parses");
        assert_eq!(yaml.as_ir().read_as::<Value>(), None);
    }

    #[test]
    fn positions_follow_an_edit() {
        let mut doc = parse_yaml_with_spans(b"a: 1\nb: {c: 2}\n").expect("parses");
        assert_eq!(doc.as_ir().line_col_for(&pointer("/b/c")), Some((2, 8)));
        doc.set_at(&pointer("/a"), Value::from("x y"))
            .expect("is set");
        let ir = doc.as_ir();
        assert_eq!(ir.span_for(&pointer("/a")).unwrap().value_range, 3..6);
        assert_eq!(ir.line_col_for(&pointer("/b/c")), Some((2, 8)));
        assert_eq!(ir.line_col_for(&pointer("/b")), None);
        assert_eq!(ir.line_col_for(&pointer("/missing")), None);
    }

    #[test]
    fn a_block_scalar_has_a_baseline() {
        let doc = parse_yaml_with_spans(b"s: |\n  x\np: y\n").expect("parses");
        let baseline = InlineBaseline {
            byte_start: 0,
            line: 1,
            col: 1,
        };
        let ir = doc.as_ir();
        assert_eq!(ir.inline_offset_for(&pointer("/s")), Some(baseline));
        assert_eq!(ir.inline_offset_for(&pointer("/p")), None);
        assert_eq!(ir.inline_offset_for(&pointer("/q")), None);
    }

    #[test]
    fn each_document_of_a_stream_is_a_root() {
        let doc =
            parse_yaml_stream_with_spans(b"a: 1\n---\n# c\nb:\n  a: 2\n---\n").expect("parses");
        let documents = doc.stream_documents().expect("is a stream");
        let at = |index: usize, path: &str| {
            let ir = documents[index].as_ir();
            (ir.line_col_for(&pointer(path)), ir.origin_line_col())
        };
        assert_eq!(at(0, "/a"), (Some((1, 4)), (1, 1)));
        assert_eq!(at(1, "/b/a"), (Some((5, 6)), (5, 1)));
        assert_eq!(at(1, "/a"), (None, (5, 1)));
        // An empty document begins at its marker.
        assert_eq!(at(2, "/a"), (None, (6, 1)));
        assert_eq!(documents[2].index(), 2);
        assert_eq!(documents[2].value(), &Value::Null);
    }

    #[test]
    fn a_document_begins_at_its_first_value_also_under_an_empty_key() {
        let doc = parse_yaml_stream_with_spans(b"a: 1\n---\n\"\": 5\nb:\n  c: 1\n");
        let doc = doc.expect("parses");
        let ir = doc.stream_documents().expect("is a stream")[1].as_ir();
        assert_eq!(ir.line_col_for(&pointer("/b")), None);
        assert_eq!(ir.origin_line_col(), (3, 1));
    }

    /// A pair in a flow list has the whole line for its lines, the items in
    /// front of it only themselves.
    #[test]
    fn a_document_begins_at_the_line_of_its_first_value_also_in_a_flow_list() {
        for (first, origin) in [
            ("---\nk: [a, b: 1]\n", (2, 1)),
            ("---\n- [a, b: 1]\n", (2, 1)),
            ("---\n  [a, [c, b: 1]]\n", (2, 1)),
            ("---\nk: [a,\n  b: 1]\n", (2, 5)),
            ("---\nk: [a, b]\n", (2, 5)),
        ] {
            let text = format!("{first}---\nx: 1\n");
            let doc = parse_yaml_stream_with_spans(text.as_bytes()).expect("parses");
            let documents = doc.stream_documents().expect("is a stream");
            assert_eq!(documents[0].as_ir().origin_line_col(), origin, "{text:?}");
        }
    }
}
