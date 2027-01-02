//! Holds what [`super::toml_read`] makes of a text against what `toml_edit`
//! makes of it. A build with debug assertions does so for every text that
//! reader takes, so each test that reads TOML tests it.

use super::toml::parse_by_toml_edit;
use crate::document::nodes::NodeTable;
use crate::document::{Document, FormatTag};

/// Checks `nodes`, the table of [`super::toml_read`] for `bytes`.
///
/// # Panics
///
/// When `toml_edit` refuses the text or reads another value there, its keys
/// in another order, or has a value at another place.
pub(super) fn check(bytes: &[u8], nodes: &NodeTable) {
    let text = String::from_utf8_lossy(bytes);
    let own = Document::lazy(bytes.to_vec(), nodes.clone(), FormatTag::Toml);
    let other = parse_by_toml_edit(bytes)
        .unwrap_or_else(|err| panic!("taken, but at fault: {err}\n{text}"));
    // As text: NaN is not equal to itself, and a map with its keys in another
    // order is.
    let shown = |doc: &Document| format!("{:?}\n{:?}", doc.value(), doc.spans());
    assert_eq!(shown(&own), shown(&other), "{text}");
}
