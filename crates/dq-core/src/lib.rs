//! `dq-core` — data model, format trait, parsers, and JSON Pointer for the `dq` CLI.

pub mod atomic_write;
pub mod document;
pub mod edit_ops;
pub mod enumerate;
pub mod error;
pub mod format;
pub mod ir;
pub mod map;
pub mod parsers;
pub mod pointer;
pub mod template_guard;
pub mod textual_edit;
pub mod transform;
pub mod write_options;

pub use document::{
    Document, FormatTag, FrontmatterKind, FrontmatterPayload, Value, plain_float, shortest_float,
};
pub use edit_ops::{EditOp, EditScript};
pub use enumerate::enumerate_pointers;
pub use error::{Error, PathErrorKind, one_line};
pub use format::{Format, by_name, detect};
pub use ir::{InlineBaseline, Ir, OwnedIr, StreamDocument};
pub use map::Map;
pub use parsers::json_read::FromJson;
pub use parsers::{parse_json_with_spans, parse_yaml_stream_with_spans, parse_yaml_with_spans};
pub use pointer::{Pointer, Segment};
pub use transform::{PatchOp, apply_merge, apply_patch, apply_patch_edits, diff};
pub use write_options::{WriteOptions, canonicalize_keys};

/// Convenience alias used throughout `dq-core`.
pub type Result<T> = std::result::Result<T, Error>;
