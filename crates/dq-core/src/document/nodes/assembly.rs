//! Putting the nodes of a text into the order of the tree, when the text has
//! them in another one.
//!
//! In TOML and HCL what is in one table may lie in pieces, with others
//! between them. A reader puts the nodes of the entries it meets into
//! [`Assembly::nodes`], in the order of the text, and says which stretches of
//! them and which other groups make up each group. [`Assembly::into_table`]
//! then walks the tree once and copies the stretches: a node says how many
//! nodes are below it and not where they are, so it is copied as it is.

use std::ops::Range;

use super::{Kind, NodeId, NodeTable, Syntax, offset};
use crate::error::Error;

/// The number of a group of an [`Assembly`].
pub(crate) type GroupId = u32;
/// The number of a piece of a group.
pub(crate) type PieceId = u32;

/// No piece.
const NONE: u32 = u32::MAX;

/// See the [module docs](self).
#[derive(Debug)]
pub(crate) struct Assembly {
    /// The nodes of all entries, and the keys of the groups, in the order of
    /// the text.
    pub(crate) nodes: NodeTable,
    groups: Vec<Group>,
    pieces: Vec<Piece>,
}

/// A container whose content may be in pieces.
#[derive(Debug, Clone, Copy)]
struct Group {
    first: PieceId,
    last: PieceId,
    /// Where it starts, when that is known.
    start: Option<u32>,
    kind: Kind,
}

/// A part of a group, in a list with the others.
#[derive(Debug, Clone, Copy)]
struct Piece {
    next: PieceId,
    content: Content,
}

/// What a part of a group is.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Content {
    /// The nodes of entries, each a key and its value.
    Entries { start: NodeId, end: NodeId },
    /// A group, with the node of its key.
    Member { key: NodeId, id: GroupId },
    /// A group that is an item of an array.
    Item { id: GroupId },
    /// A group that is further on now.
    Moved,
}

/// What [`Assembly::into_table`] just put into the table, `to` being its
/// first node there.
#[derive(Debug)]
pub(crate) enum Placed {
    /// The nodes `from` of [`Assembly::nodes`].
    Nodes {
        from: Range<NodeId>,
        to: NodeId,
    },
    Group {
        id: GroupId,
        to: NodeId,
    },
}

impl Assembly {
    /// Of a text in `syntax`, with room for `nodes` nodes and no group yet.
    pub(crate) fn new(syntax: Syntax, nodes: usize) -> Self {
        Self {
            nodes: NodeTable::with_syntax(syntax, nodes),
            groups: Vec::new(),
            pieces: Vec::new(),
        }
    }

    /// Makes a group, which is nowhere in the tree yet; `start` is its first
    /// byte, when it is to have a position.
    pub(crate) fn group(&mut self, kind: Kind, start: Option<usize>) -> GroupId {
        self.groups.push(Group {
            first: NONE,
            last: NONE,
            start: start.map(offset),
            kind,
        });
        offset(self.groups.len() - 1)
    }

    /// Puts the nodes from `start` on, one or more entries, into `group`.
    pub(crate) fn add_entries(&mut self, group: GroupId, start: NodeId) {
        let end = self.nodes.len();
        let last = self.groups[group as usize].last;
        match self.pieces.get_mut(last as usize).map(|p| &mut p.content) {
            Some(Content::Entries { end: before, .. }) if *before == start => *before = end,
            _ => {
                self.add(group, Content::Entries { start, end });
            }
        }
    }

    /// Puts `content` into `group`, behind all that is there.
    pub(crate) fn add(&mut self, group: GroupId, content: Content) -> PieceId {
        let id = offset(self.pieces.len());
        self.pieces.push(Piece {
            next: NONE,
            content,
        });
        let group = &mut self.groups[group as usize];
        let last = std::mem::replace(&mut group.last, id);
        match self.pieces.get_mut(last as usize) {
            Some(last) => last.next = id,
            None => group.first = id,
        }
        id
    }

    /// Moves `piece` of `group` behind all that is there.
    pub(crate) fn move_to_end(&mut self, group: GroupId, piece: PieceId) -> PieceId {
        let content = &mut self.pieces[piece as usize].content;
        let content = std::mem::replace(content, Content::Moved);
        self.add(group, content)
    }

    /// Makes `group` an array that starts where it did, its only item what
    /// it was.
    pub(crate) fn wrap(&mut self, group: GroupId) {
        let item = self.groups[group as usize];
        self.groups.push(item);
        let id = offset(self.groups.len() - 1);
        self.groups[group as usize] = Group {
            first: NONE,
            last: NONE,
            kind: Kind::Array,
            ..item
        };
        self.add(group, Content::Item { id });
    }

    pub(crate) fn piece(&self, id: PieceId) -> Option<Content> {
        Some(self.pieces.get(id as usize)?.content)
    }

    /// The last piece of `group`.
    pub(crate) fn last(&self, group: GroupId) -> Option<Content> {
        self.piece(self.groups[group as usize].last)
    }

    /// The pieces of `group` in order.
    pub(crate) fn pieces_of(
        &self,
        group: GroupId,
    ) -> impl Iterator<Item = (PieceId, Content)> + '_ {
        let mut next = self.groups[group as usize].first;
        std::iter::from_fn(move || {
            let id = next;
            let piece = self.pieces.get(id as usize)?;
            next = piece.next;
            Some((id, piece.content))
        })
    }

    /// The table of the tree that `root` is the root of; `placed` is told of
    /// all that is put there, in the order of the tree.
    ///
    /// # Errors
    ///
    /// Those of [`NodeTable::checked`].
    pub(crate) fn into_table(
        mut self,
        root: GroupId,
        mut placed: impl FnMut(Placed),
    ) -> Result<NodeTable, Error> {
        let count = self.nodes.nodes.len() + self.groups.len();
        let mut table = NodeTable::with_syntax(self.nodes.syntax, count);
        // A key that is stored says where in all these texts it is.
        table.texts = std::mem::take(&mut self.nodes.texts);
        self.put(root, &mut table, &mut placed);
        table.checked()
    }

    /// Puts `group` and all that is in it behind the nodes of `table`. Goes
    /// as deep as the groups nest, as the reader that made them did.
    fn put(&self, group: GroupId, table: &mut NodeTable, placed: &mut impl FnMut(Placed)) {
        let Group { kind, start, .. } = self.groups[group as usize];
        let id = table.open_at(kind, start.map(|start| start as usize));
        placed(Placed::Group { id: group, to: id });
        for (_, content) in self.pieces_of(group) {
            match content {
                Content::Entries { start, end } => self.copy(start..end, table, placed),
                Content::Member { key, id } => {
                    self.copy(key..key + 1, table, placed);
                    self.put(id, table, placed);
                }
                Content::Item { id } => self.put(id, table, placed),
                Content::Moved => {}
            }
        }
        table.close(id);
    }

    fn copy(&self, from: Range<NodeId>, table: &mut NodeTable, placed: &mut impl FnMut(Placed)) {
        let to = table.len();
        table.copy_from(&self.nodes, from.clone());
        placed(Placed::Nodes { from, to });
    }
}
