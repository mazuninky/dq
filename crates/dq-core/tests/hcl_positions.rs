//! Where the values of an HCL document are in its file, through
//! `Document::as_ir().line_col_for`, and what the edits do to those places.
//!
//! Expected places are marked in the source text with `‸`; lines and columns
//! count from 1, the column in bytes.

use std::collections::{BTreeMap, BTreeSet};

use dq_core::{Document, Pointer, Segment, Value};
use pretty_assertions::assert_eq;

const MARK: char = '‸';

type Places = BTreeMap<String, Option<(u32, u32)>>;

fn parse(src: &[u8]) -> Document {
    dq_core::by_name("hcl")
        .expect("hcl format")
        .parse(src)
        .unwrap_or_else(|e| panic!("parse: {e}\n{}", String::from_utf8_lossy(src)))
}

fn pointer(text: &str) -> Pointer {
    Pointer::parse(text).expect("pointer")
}

fn place(doc: &Document, at: &str) -> Option<(u32, u32)> {
    doc.as_ir().line_col_for(&pointer(at))
}

/// The pointer of every node of the tree but the root.
fn nodes(value: &Value) -> Vec<String> {
    fn walk(value: &Value, path: &mut Vec<Segment>, out: &mut Vec<String>) {
        let children: Vec<(String, &Value)> = match value {
            Value::Map(map) => map.iter().map(|(k, v)| (k.clone(), v)).collect(),
            Value::Array(items) => items
                .iter()
                .enumerate()
                .map(|(i, v)| (i.to_string(), v))
                .collect(),
            _ => Vec::new(),
        };
        for (key, child) in children {
            path.push(Segment::Key(key));
            out.push(Pointer::new(path.clone()).as_canonical());
            walk(child, path, out);
            path.pop();
        }
    }
    let mut out = Vec::new();
    walk(value, &mut Vec::new(), &mut out);
    out
}

fn places(doc: &Document) -> Places {
    nodes(doc.value())
        .into_iter()
        .map(|at| {
            let found = place(doc, &at);
            (at, found)
        })
        .collect()
}

/// The line and column of the mark in `snippet`, which without it must occur
/// in `src` exactly once.
fn marked(src: &str, snippet: &str) -> (u32, u32) {
    let skip = snippet.find(MARK).expect("a mark");
    let needle = snippet.replace(MARK, "");
    let found: Vec<usize> = src.match_indices(&needle).map(|(i, _)| i).collect();
    assert_eq!(found.len(), 1, "{needle:?} must occur once");
    let before = &src[..found[0] + skip];
    let line = before.matches('\n').count() + 1;
    let col = before.len() - before.rfind('\n').map_or(0, |i| i + 1) + 1;
    (u32::try_from(line).unwrap(), u32::try_from(col).unwrap())
}

const MIXED: &str = r#"region = "eu"
neg = -2
not = !true
par = (1)
cond = var.x ? "a" : "b"
names = [for s in var.list : upper(s)]
call = max(1, 2)
tmpl = "a-${var.b}"
obj = {
  plain = 1
  "quo/ted" = [true, { "til~de" = null }]
  (var.k) = "dyn"
  nested = ({ m = [2.5, -3] })
}
first = <<EOT
alpha
EOT
second = <<-END
    beta
      gamma
    END
listed = [<<ONE
delta
ONE
, "z"]
wrapped = (<<-TWO
  eps
  TWO
)
locals {
  a = 1
}
provider "aws" {
  region = "r"
}
resource "aws_x" "a/b" {
  ami = "ami-1"
  ingress {
    port = 22
  }
  ingress {
    port = 443
    cidr = ["0.0.0.0/0"]
  }
}
resource "aws_x" "c~d" {
  ami = "ami-2"
}
  resource "aws_y" "e" {}
dup "l" {
  v = 3
}
dup "l" {
  v = 4
}
"#;

/// Every node of [`MIXED`] and the snippet marking where it is.
const MIXED_PLACES: &[(&str, &str)] = &[
    ("/region", "region = ‸\"eu\""),
    ("/neg", "neg = ‸-2"),
    ("/not", "not = ‸!true"),
    ("/par", "par = ‸(1)"),
    ("/cond", "cond = ‸var.x ?"),
    ("/names", "names = ‸[for s"),
    ("/call", "call = ‸max("),
    ("/tmpl", "tmpl = ‸\"a-"),
    ("/obj", "obj = ‸{\n"),
    ("/obj/plain", "plain = ‸1"),
    ("/obj/quo~1ted", "\"quo/ted\" = ‸[true"),
    ("/obj/quo~1ted/0", "[‸true, {"),
    ("/obj/quo~1ted/1", "true, ‸{ \"til~de\""),
    ("/obj/quo~1ted/1/til~0de", "\"til~de\" = ‸null"),
    ("/obj/(var.k)", "(var.k) = ‸\"dyn\""),
    ("/obj/nested", "nested = ‸({"),
    ("/obj/nested/m", "m = ‸[2.5"),
    ("/obj/nested/m/0", "[‸2.5"),
    ("/obj/nested/m/1", "2.5, ‸-3"),
    ("/first", "<<EOT\n‸alpha"),
    ("/second", "<<-END\n    ‸beta"),
    ("/listed", "listed = ‸["),
    ("/listed/0", "<<ONE\n‸delta"),
    ("/listed/1", ", ‸\"z\""),
    ("/wrapped", "<<-TWO\n  ‸eps"),
    ("/locals", "‸locals {"),
    ("/locals/a", "a = ‸1\n}"),
    ("/provider", "‸provider \"aws\""),
    ("/provider/aws", "‸provider \"aws\""),
    ("/provider/aws/region", "region = ‸\"r\""),
    ("/resource", "‸resource \"aws_x\" \"a/b\""),
    ("/resource/aws_x", "‸resource \"aws_x\" \"a/b\""),
    ("/resource/aws_x/a~1b", "‸resource \"aws_x\" \"a/b\""),
    ("/resource/aws_x/a~1b/ami", "ami = ‸\"ami-1\""),
    ("/resource/aws_x/a~1b/ingress", "‸ingress {\n    port = 22"),
    (
        "/resource/aws_x/a~1b/ingress/0",
        "‸ingress {\n    port = 22",
    ),
    ("/resource/aws_x/a~1b/ingress/0/port", "port = ‸22"),
    (
        "/resource/aws_x/a~1b/ingress/1",
        "‸ingress {\n    port = 443",
    ),
    ("/resource/aws_x/a~1b/ingress/1/port", "port = ‸443"),
    ("/resource/aws_x/a~1b/ingress/1/cidr", "cidr = ‸["),
    ("/resource/aws_x/a~1b/ingress/1/cidr/0", "cidr = [‸\"0"),
    ("/resource/aws_x/c~0d", "‸resource \"aws_x\" \"c~d\""),
    ("/resource/aws_x/c~0d/ami", "ami = ‸\"ami-2\""),
    ("/resource/aws_y", "‸resource \"aws_y\""),
    ("/resource/aws_y/e", "‸resource \"aws_y\""),
    ("/dup", "‸dup \"l\" {\n  v = 3"),
    ("/dup/l", "‸dup \"l\" {\n  v = 3"),
    ("/dup/l/0", "‸dup \"l\" {\n  v = 3"),
    ("/dup/l/0/v", "v = ‸3"),
    ("/dup/l/1", "‸dup \"l\" {\n  v = 4"),
    ("/dup/l/1/v", "v = ‸4"),
];

#[test]
fn every_node_of_a_mixed_document_is_placed_in_the_file() {
    let doc = parse(MIXED.as_bytes());
    let listed: BTreeSet<&str> = MIXED_PLACES.iter().map(|(at, _)| *at).collect();
    let found = nodes(doc.value());
    let found: BTreeSet<&str> = found.iter().map(String::as_str).collect();
    assert_eq!(found, listed, "the table lists every node");

    let lines: Vec<&str> = MIXED.lines().collect();
    for &(at, snippet) in MIXED_PLACES {
        let (line, col) = place(&doc, at).unwrap_or_else(|| panic!("{at} has no place"));
        let text = lines.get(line as usize - 1).expect("a line of the file");
        assert!(col >= 1 && col as usize <= text.len(), "{at}: {line}:{col}");
        assert_eq!((line, col), marked(MIXED, snippet), "{at}");
    }
    assert_eq!(place(&doc, ""), None, "the root has no place");
}

#[test]
fn crlf_line_breaks_keep_every_line_and_column() {
    let lf = places(&parse(MIXED.as_bytes()));
    assert_eq!(lf.len(), MIXED_PLACES.len());
    let crlf = places(&parse(MIXED.replace('\n', "\r\n").as_bytes()));
    assert_eq!(crlf, lf);
}

/// A column counts bytes, as in YAML: `é` before a value moves it one more
/// than `e`, and no line moves.
#[test]
fn a_multi_byte_character_moves_the_column_as_in_yaml() {
    let at = pointer("/v/1");
    let yaml = |src: &str| {
        dq_core::parse_yaml_with_spans(src.as_bytes())
            .expect("yaml")
            .as_ir()
            .line_col_for(&at)
            .expect("yaml place")
    };
    let hcl = |src: &str| place(&parse(src.as_bytes()), "/v/1").expect("hcl place");

    let plain = hcl("# e\nv = [\"e\", 7]\n");
    let wide = hcl("# é\nv = [\"é\", 7]\n");
    assert_eq!(plain, (2, 11));
    assert_eq!(wide, (2, 12));

    let yaml_plain = yaml("# e\nv: [\"e\", 7]\n");
    let yaml_wide = yaml("# é\nv: [\"é\", 7]\n");
    assert_eq!(wide.1 - plain.1, yaml_wide.1 - yaml_plain.1);
    assert_eq!(wide.0, yaml_wide.0);
}

const EDITED: &str = r#"# head

# about a
a = 1

l = [1, 2] # two
b {
  c = 2
}

# the second
b {
  c = 3
}
"#;

/// After `edit` of [`EDITED`], every node is where a fresh parse of the
/// written bytes has it, and not where it was.
fn assert_places_follow(edit: impl FnOnce(&mut Document)) {
    let mut doc = parse(EDITED.as_bytes());
    let before = places(&doc);
    edit(&mut doc);
    let after = places(&doc);
    assert!(!after.is_empty());
    for (at, found) in &after {
        assert!(found.is_some(), "{at} has no place");
    }
    assert_eq!(after, places(&parse(doc.original_bytes())));
    assert_ne!(after, before);
}

#[test]
fn set_leaves_the_places_of_the_written_text() {
    assert_places_follow(|doc| {
        doc.set_at(&pointer("/b/1/c"), Value::Int(30)).expect("set");
    });
}

#[test]
fn set_of_a_new_key_places_it() {
    assert_places_follow(|doc| {
        doc.set_at(&pointer("/z"), Value::String("new".into()))
            .expect("set");
        assert!(place(doc, "/z").is_some());
    });
}

#[test]
fn del_leaves_the_places_of_the_written_text() {
    assert_places_follow(|doc| {
        doc.del_at(&pointer("/a")).expect("del");
        assert_eq!(place(doc, "/a"), None);
    });
}

#[test]
fn insert_leaves_the_places_of_the_written_text() {
    assert_places_follow(|doc| {
        doc.insert_at(&pointer("/l/0"), Value::Int(0))
            .expect("insert");
    });
}

#[test]
fn a_batch_leaves_the_places_of_the_written_text() {
    assert_places_follow(|doc| {
        doc.edit_batch(|doc| {
            doc.del_at(&pointer("/a"))?;
            doc.insert_at(&pointer("/l/-"), Value::Int(3))?;
            doc.set_at(&pointer("/b/0/c"), Value::Int(20))
        })
        .expect("batch");
    });
}

#[test]
fn a_refused_batch_and_a_no_op_keep_the_old_places() {
    let mut doc = parse(EDITED.as_bytes());
    let before = places(&doc);
    assert_eq!(before["/a"], Some(marked(EDITED, "a = ‸1")));

    doc.set_at(&pointer("/a"), Value::Int(1)).expect("no-op");
    assert_eq!(places(&doc), before, "after a no-op");

    doc.edit_batch(|doc| {
        doc.del_at(&pointer("/a"))?;
        doc.insert_at(&pointer("/l/0"), Value::Int(0))?;
        doc.del_at(&pointer("/nope"))
    })
    .expect_err("the batch is refused");
    assert_eq!(places(&doc), before, "after a refused batch");
    assert_eq!(doc.original_bytes(), EDITED.as_bytes());

    doc.del_at(&pointer("/nope")).expect_err("refused");
    assert_eq!(places(&doc), before, "after a refused edit");
}

fn written(edit: impl FnOnce(&mut Document)) -> String {
    let mut doc = parse(EDITED.as_bytes());
    edit(&mut doc);
    String::from_utf8(doc.original_bytes().to_vec()).expect("UTF-8")
}

#[test]
fn set_writes_the_same_bytes_as_without_places() {
    let out = written(|doc| {
        doc.set_at(&pointer("/b/1/c"), Value::Int(30)).expect("set");
    });
    assert_eq!(
        out,
        "a = 1\nl = [\n  1,\n  2\n]\nb {\n  c = 2\n}\nb {\n  c = 30\n}\n"
    );
}

#[test]
fn del_writes_the_same_bytes_as_without_places() {
    let out = written(|doc| {
        doc.del_at(&pointer("/a")).expect("del");
    });
    assert_eq!(
        out,
        "l = [\n  1,\n  2\n]\nb {\n  c = 2\n}\nb {\n  c = 3\n}\n"
    );
}

/// The list stays a list of two, and the new item stands where it was put.
#[test]
fn insert_and_batch_write_the_same_bytes_as_without_places() {
    let out = written(|doc| {
        doc.edit_batch(|doc| {
            doc.del_at(&pointer("/a"))?;
            doc.insert_at(&pointer("/l/0"), Value::Int(0))
        })
        .expect("batch");
    });
    assert_eq!(
        out,
        "l = [\n  0,\n  1,\n  2\n]\nb {\n  c = 2\n}\nb {\n  c = 3\n}\n"
    );
}
