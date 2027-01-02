//! Whether an edit changed what it should and nothing else, told from the
//! nodes of the text before it and after it. Values are made only of the
//! container the edit is in, not of the whole document.

use super::make::{ROOT, literal_of, string_at, value_of};
use super::nodes::{Kind, NodeId, NodeTable};
use super::{Value, first_difference};
use crate::Result;
use crate::parsers::yaml_read::block_text;
use crate::pointer::{Pointer, Segment};

/// A text and its nodes, which tell its value too.
#[derive(Clone, Copy)]
pub(super) struct Read<'a> {
    pub(super) nodes: &'a NodeTable,
    pub(super) source: &'a [u8],
}

impl Read<'_> {
    fn value(self, id: NodeId) -> Value {
        value_of(self.nodes, id, self.source)
    }
}

/// Whether the value of `after` is that of `before` once `apply` changed it
/// at `pointer`. `false` when `apply` fails.
pub(super) fn is_edit_of(
    before: Read<'_>,
    after: Read<'_>,
    pointer: &Pointer,
    apply: impl Fn(&mut Value, &Pointer) -> Result<()>,
) -> bool {
    let (mut old, mut new) = (ROOT, ROOT);
    let mut segments = pointer.segments();
    // A key that reads as another text than it is spelled with is found in
    // the value alone.
    let finds_keys = !before.nodes.has_respelled_keys() && !after.nodes.has_respelled_keys();
    // The edit changes the container its last segment is in, or one above
    // it. Goes down while nothing beside the path differs.
    while let [segment, _, ..] = segments
        && finds_keys
        && let Some(below) = only_change_below(before, old, after, new, segment)
    {
        (old, new) = below;
        segments = &segments[1..];
    }
    let mut expected = before.value(old);
    apply(&mut expected, &Pointer::new(segments.to_vec())).is_ok()
        && first_difference(&expected, &after.value(new), "").is_none()
}

/// The child that `segment` names of the containers `old` and `new`, when
/// it is a container of one kind in both and all beside it is the same.
fn only_change_below(
    before: Read<'_>,
    old: NodeId,
    after: Read<'_>,
    new: NodeId,
    segment: &Segment,
) -> Option<(NodeId, NodeId)> {
    let path = Pointer::new(vec![segment.clone()]);
    let below = (
        before.nodes.find(old, &path, before.source)?,
        after.nodes.find(new, &path, after.source)?,
    );
    let kind = before.nodes.node(below.0).kind;
    if !kind.is_container() || after.nodes.node(below.1).kind != kind {
        return None;
    }
    let has_keys = before.nodes.node(old).kind == Kind::Object;
    let mut olds = before.nodes.children(old);
    let mut news = after.nodes.children(new);
    loop {
        match (olds.next(), news.next()) {
            (None, None) => return Some(below),
            (Some(a), Some(b)) => {
                let is_on_path = (a == below.0, b == below.1);
                let is_same = (!has_keys || is_same_scalar(before, a - 1, after, b - 1))
                    && match is_on_path {
                        (true, true) => true,
                        (false, false) => is_same_tree(before, a, after, b),
                        _ => false,
                    };
                if !is_same {
                    return None;
                }
            }
            _ => return None,
        }
    }
}

/// Whether the nodes `a` of `before` and `b` of `after` hold the same, the
/// keys in one order.
fn is_same_tree(before: Read<'_>, a: NodeId, after: Read<'_>, b: NodeId) -> bool {
    let len = before.nodes.past(a) - a;
    len == after.nodes.past(b) - b
        && (0..len).all(|at| {
            let (a, b) = (a + at, b + at);
            let kind = before.nodes.node(a).kind;
            if kind.is_container() {
                // In one list of nodes, each with its size, the tree is
                // the same when every container has one size in both.
                return kind == after.nodes.node(b).kind
                    && before.nodes.past(a) - a == after.nodes.past(b) - b;
            }
            is_same_scalar(before, a, after, b)
        })
}

/// Whether the scalars or keys `a` of `before` and `b` of `after` are one
/// value. May say no of two spellings of one.
fn is_same_scalar(before: Read<'_>, a: NodeId, after: Read<'_>, b: NodeId) -> bool {
    let (old, new) = (before.nodes.node(a), after.nodes.node(b));
    if old.kind != new.kind {
        return false;
    }
    match old.kind {
        Kind::Null => true,
        Kind::Block => {
            block_text(before.nodes, a, before.source) == block_text(after.nodes, b, after.source)
        }
        Kind::String | Kind::Key => {
            string_at(old, before.source) == string_at(new, after.source)
                && (old.kind == Kind::String || old.is_plain() == new.is_plain())
        }
        _ => literal_of(old, before.source) == literal_of(new, after.source),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{delete_value_at, set_value_at};
    use crate::parsers::yaml_read::read;

    fn is_set(before: &str, after: &str, pointer: &str, value: impl Into<Value>) -> bool {
        let value = value.into();
        check(before, after, pointer, |tree, at| {
            set_value_at(tree, at, value.clone())
        })
    }

    fn check(
        before: &str,
        after: &str,
        pointer: &str,
        apply: impl Fn(&mut Value, &Pointer) -> Result<()>,
    ) -> bool {
        let tables = [before, after].map(|text| read(text.as_bytes()).expect("dq reads it"));
        is_edit_of(
            Read {
                nodes: &tables[0],
                source: before.as_bytes(),
            },
            Read {
                nodes: &tables[1],
                source: after.as_bytes(),
            },
            &Pointer::parse(pointer).expect("a pointer"),
            apply,
        )
    }

    const BEFORE: &str = "a:\n  - b: 1\n    c: |\n      x\n  - {d: '2', e: []}\nf: 3\n";

    #[test]
    fn an_edit_that_changed_its_value_alone_holds() {
        let after = BEFORE.replace("b: 1", "b: 5");
        assert!(is_set(BEFORE, &after, "/a/0/b", 5));
        assert!(!is_set(BEFORE, &after, "/a/0/b", 6));
        assert!(!is_set(BEFORE, BEFORE, "/a/0/b", 5));
        let after = BEFORE.replace("f: 3", "f: 3\ng: x");
        assert!(is_set(BEFORE, &after, "/g", "x"));
        let after = BEFORE.replace("e: []", "e: [], g: {h: 1}");
        assert!(is_set(BEFORE, &after, "/a/1/g/h", 1));
        let after = BEFORE.replace("    c: |\n      x\n", "");
        assert!(check(BEFORE, &after, "/a/0/c", delete_value_at));
        assert!(!check(BEFORE, BEFORE, "/a/0/c", delete_value_at));
    }

    #[test]
    fn a_change_beside_the_edited_value_is_found() {
        for (from, to) in [
            ("f: 3", "f: 4"),
            ("f: 3", "g: 3"),
            ("f: 3", "'f': 3"),
            ("f: 3\n", "f: 3\nh: 1\n"),
            ("f: 3\n", ""),
            ("      x", "      y"),
            ("'2'", "2"),
            ("e: []", "e: {}"),
            ("e: []", "e: [1]"),
            ("  - {d: '2', e: []}\n", ""),
        ] {
            let after = BEFORE.replace("b: 1", "b: 5").replace(from, to);
            // The one change that leaves the value as it is.
            let expected = to == "'f': 3";
            assert_eq!(is_set(BEFORE, &after, "/a/0/b", 5), expected, "{from}");
        }
    }

    #[test]
    fn keys_that_are_no_strings_are_compared_as_the_value_has_them() {
        let before = "1.50: {a: 1}\nb: 2\n";
        assert!(is_set(before, "1.50: {a: 3}\nb: 2\n", "/1.5/a", 3));
        assert!(!is_set(before, "1.50: {a: 3}\nb: 3\n", "/1.5/a", 3));
    }
}
