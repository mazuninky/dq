//! The value of a document, which may be made when it is first asked for.

use std::sync::{Arc, OnceLock};

use super::make;
use super::nodes::NodeTable;
use super::source::SourceBytes;
use crate::Value;

/// The value tree of a document: one that is there, or the nodes that tell
/// it with the text they are of.
///
/// That text is its own: a document whose bytes change shares it no longer
/// ([`SourceBytes`]), so the value is the same whenever it is asked for.
#[derive(Debug, Clone)]
pub(super) enum Tree {
    Made(Arc<Value>),
    Told {
        nodes: Arc<NodeTable>,
        text: SourceBytes,
        made: OnceLock<Arc<Value>>,
    },
}

impl Tree {
    /// The value `nodes` tell, those of `text`.
    pub(super) fn told(nodes: Arc<NodeTable>, text: SourceBytes) -> Self {
        Self::Told {
            nodes,
            text,
            made: OnceLock::new(),
        }
    }

    /// The value, made now when it was not yet.
    pub(super) fn get(&self) -> &Arc<Value> {
        match self {
            Self::Made(value) => value,
            Self::Told { nodes, text, made } => made.get_or_init(|| whole(nodes, text)),
        }
    }

    /// The value to change, made now when it was not yet.
    pub(super) fn get_mut(&mut self) -> &mut Value {
        let value = match self {
            Self::Made(value) => value,
            Self::Told { nodes, text, made } => {
                made.get_or_init(|| whole(nodes, text));
                made.get_mut().expect("the value was just made")
            }
        };
        Arc::make_mut(value)
    }

    /// The value, with `null` left in its place.
    pub(super) fn take(&mut self) -> Value {
        let taken = Arc::clone(self.get());
        *self = Value::Null.into();
        Arc::unwrap_or_clone(taken)
    }

    /// What tells the value while it is not made: the nodes, and the text
    /// they are of.
    pub(super) fn not_made(&self) -> Option<(&NodeTable, &SourceBytes)> {
        match self {
            Self::Told { nodes, text, made } if made.get().is_none() => Some((nodes, text)),
            _ => None,
        }
    }
}

fn whole(nodes: &NodeTable, text: &SourceBytes) -> Arc<Value> {
    Arc::new(make::value_of(nodes, make::ROOT, text))
}

impl From<Arc<Value>> for Tree {
    fn from(value: Arc<Value>) -> Self {
        Self::Made(value)
    }
}

impl From<Value> for Tree {
    fn from(value: Value) -> Self {
        Self::Made(Arc::new(value))
    }
}
