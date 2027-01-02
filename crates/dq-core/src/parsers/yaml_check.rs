//! Holds what [`super::yaml_read`] makes of a text against what the YAML
//! libraries make of it. A build with debug assertions does so for every
//! text that reader takes, so each test that reads YAML tests it.

use std::fmt::Debug;

use super::yaml_spans::{document_extents, walked_extents, walked_nodes};
use crate::Value;
use crate::document::make::{ROOT, value_of};
use crate::document::nodes::{Kind, NodeId, NodeTable};
use crate::document::source::SourceBytes;

/// Checks `nodes`, the table of [`super::yaml_read`] for `bytes`.
///
/// # Panics
///
/// When a library refuses the text or reads it as anything else.
pub(super) fn check(bytes: &[u8], nodes: &NodeTable) {
    let text = String::from_utf8_lossy(bytes);
    let fail = |what: &str| -> ! { panic!("dq's own YAML reader took {text:?}, but {what}") };

    let read = match super::yaml::read_by_library(bytes) {
        Ok(read) => read,
        Err(error) => fail(&format!("serde_norway does not: {error}")),
    };
    let documents = nodes.yaml_notes().map_or(0, |notes| notes.documents.len());
    let stream = read.values().map_or(1, <[Value]>::len);
    if documents.max(1) != stream {
        fail(&format!("found {documents} documents for {stream}"));
    }
    // By their text, which tells `-0.0` from `0.0` and has the order of keys.
    let value: Value = value_of(nodes, ROOT, bytes);
    let (ours, theirs) = (format!("{value:?}"), format!("{:?}", read.value()));
    if ours != theirs {
        fail(&format!("made of it\n{ours}\nfor\n{theirs}"));
    }

    let walked = match walked_nodes(bytes, stream) {
        Ok(walked) => walked,
        Err(error) => fail(&format!("saphyr-parser does not: {error}")),
    };
    if walked.is_astray() {
        fail("the libraries disagree on its documents");
    }
    if nodes.len() != walked.len() {
        fail(&format!("has {} nodes for {}", nodes.len(), walked.len()));
    }
    let source = SourceBytes::from(bytes.to_vec());
    for id in 0..nodes.len() {
        let (ours, theirs) = (seen(nodes, id, &source), seen(&walked, id, &source));
        if ours != theirs {
            fail(&format!("has as node {id}\n{ours}\nfor\n{theirs}"));
        }
    }
    let (ours, theirs) = (document_extents(bytes, nodes), walked_extents(bytes));
    if ours.as_deref().is_some_and(<[_]>::is_empty) && theirs.is_none() {
        return;
    }
    if ours != theirs {
        fail(&format!("has the documents\n{ours:?}\nfor\n{theirs:?}"));
    }
}

/// All that a table says about the node `id`.
fn seen(nodes: &NodeTable, id: NodeId, source: &SourceBytes) -> String {
    let show = |what: &dyn Debug| format!("{what:?}");
    let node = nodes.node(id);
    match node.kind {
        // Where a key is, a table of the walk does not know.
        Kind::Key => show(&("key", nodes.key_of(id + 1, source))),
        Kind::Array | Kind::Object => show(&(
            node.kind,
            nodes.children(id).collect::<Vec<_>>(),
            nodes.span(id, source).filter(|_| !is_filled(nodes, id)),
        )),
        _ => show(&("scalar", nodes.span(id, source), nodes.baseline(id))),
    }
}

/// Whether the container `id` has something in it: its walk says where it
/// stands by an empty place.
fn is_filled(nodes: &NodeTable, id: NodeId) -> bool {
    nodes.children(id).next().is_some()
}
