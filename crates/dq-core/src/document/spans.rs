//! Span model used by the textual-edit write path (M2).
//!
//! A [`ValueSpan`] records *where in the original source* a `Value` lives —
//! its byte range, its enclosing line range (used by `del_at` to remove the
//! whole physical line), the indentation of its parent container, and the
//! syntactic context (block-vs-flow, mapping-vs-sequence) which the renderer
//! needs to decide quote style and separators when replacing the value.
//!
//! [`super::nodes::NodeTable`] keeps them, a node each; a [`SpanMap`] lists
//! them by pointer.

use std::ops::Range;

use indexmap::IndexMap;

/// Where a [`crate::Value`] lives in the original source bytes.
///
/// `value_range` is the byte range of the value's textual representation
/// **including any surrounding quotes** (so `"hello"` covers the quotes too).
/// The saphyr-parser spike confirmed this: events report the quoted span as a
/// single unit, not the inner string. The renderer takes that into account
/// when reproducing or replacing the scalar.
///
/// `line_range` is the byte range of the entire physical line(s) the value
/// occupies — `del_at` uses this to remove the trailing newline along with
/// the value. For block-style values that span multiple lines, the range
/// covers all of them.
///
/// `indent` is the leading-whitespace count of the parent container. New
/// inserted siblings inherit this so output formatting matches the source.
///
/// `context` distinguishes block-vs-flow and mapping-vs-sequence, which
/// affects rendering: e.g. a flow-style sequence item needs `, ` separation
/// where a block-style sequence item needs `\n  - ` indentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueSpan {
    /// Byte range of the value's textual form (inclusive of quotes).
    pub value_range: Range<usize>,
    /// Byte range of the whole physical line(s) the value occupies.
    pub line_range: Range<usize>,
    /// Indentation (in source bytes) of the parent container.
    pub indent: u32,
    /// Syntactic context — affects renderer choices for quote style and
    /// separators.
    pub context: SpanContext,
}

/// Syntactic context of a span — block-vs-flow and mapping-vs-sequence.
///
/// The saphyr-parser events do not carry an explicit block-vs-flow flag,
/// but the spike confirmed it can be derived from event sequences and
/// preceding source bytes. We materialize the result here so the renderer
/// does not re-derive it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanContext {
    /// Value of a block-style mapping (`key: value` on its own line).
    BlockMapValue,
    /// Item of a block-style sequence (`- value` on its own line).
    BlockSeqItem,
    /// Value of a flow-style mapping (`{key: value, ...}`).
    FlowMapValue,
    /// Item of a flow-style sequence (`[value, ...]`).
    FlowSeqItem,
}

/// The spans of a document by canonical RFC 6901 pointer, as
/// [`crate::Pointer::as_canonical`] spells it, in the order of the tree.
pub type SpanMap = IndexMap<String, ValueSpan>;
