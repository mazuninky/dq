# Positions, IR and edit scripts

This page is for contributors working inside `dq-core`, `dq-exec` and
`dq-plugin`. It describes how dq knows where a node stands in its file (the
node table), the read-side view the lint engine works on (`Ir`), and the
write-side vocabulary fixes are expressed in (`EditScript`).

## Why positions

Findings need them, and composite rules need positions *inside* a scalar
(YAML embedded in a Markdown code block). Edits and fixes need to change a
value without touching the comments around it. Both are served by keeping,
next to the value, where each node's text begins and ends, and by expressing
fixes as pointer-addressed edits that go through the same textual-edit
machinery as `dq set`.

## The node table (`crates/dq-core/src/document/nodes.rs`)

One flat list of nodes in the order of the tree: a container, then
everything in it, each key in front of its value. A node is 16 bytes:

| Field | Meaning |
|---|---|
| start, end | the bytes of its text, 32 bits each, so a file of 4 GB or more is refused |
| size | how many nodes it is with everything below it: where its next sibling stands |
| kind, flags | what it is, and whether a string has an escape in it |

No node has a path. A pointer is looked up by going down the table, past
each sibling in one step; a container that is asked often gets an index.
Lines, and keys the text does not hold as they read, are in lists of their own
beside the nodes, where a format needs them.

**A JSON, YAML or TOML document is its table and its bytes**
(`parsers/json_read.rs`, `yaml_read.rs`, `toml_read.rs`). A reader of dq's own
goes over the text once and makes no value. `get`, `keys`, `len` and the like
make the one they print; `query` and rules go from the table to the values of
jq; a `Value` tree is made when something asks for it (`Document::value()`;
all three in `document/make.rs`). Readers of other formats make the tree and
fill the table beside it.

**The YAML and TOML readers give up** at what is rare or broken, and a library
reads the file from the start: `serde_norway` with `saphyr-parser` for the
places, `toml_edit`. So every error is the library's, and there is nothing a
file can hold that only a library knows. YAML gives up at anchors, aliases,
tags, merge keys, keys that are collections, tabs in the indentation,
directives, scalars over several lines and keys given twice. With
`RUST_LOG=dq_core=debug` dq says where and why.

Two things keep the readers honest:

- **A debug build reads every text both ways** and panics where value, places
  or documents differ, so each test of dq is a test of them.
- **An edit is read back by the library.** What dq writes was understood the
  same by two readers that share no code.

## Types (`crates/dq-core/src/ir/mod.rs`)

```rust
pub struct Ir<'a>  { /* value, format, and where its nodes stand, if known */ }
pub struct OwnedIr { /* a value a transformation made: nothing has a position */ }
pub struct InlineBaseline { pub byte_start: usize, pub line: u32, pub col: u32 }
```

- `Ir<'_>` is a cheap `Copy` view; `Document::as_ir()` builds it from a
  parsed document without cloning the value.
- `OwnedIr` has `to_borrowed()` and `into_parts()`. It is `PartialEq` but not
  `Eq` (floats).

Lookups:

- `span_for(&ptr)`, `inline_offset_for(&ptr)`: `None` for a pointer that names
  nothing and for a container that is not empty.
- `line_col_for(&ptr)` resolves a span to a 1-based `(line, col)` in the
  source bytes (`col` counts bytes since the last newline).
- `origin_line_col()` is where a diagnostic without a position lands: `(1,
  1)` for a whole file, or, for one document of a YAML stream, the first
  line of that document that holds a spanned value (its `---` line for an
  empty document).

### Which formats have positions

YAML, JSON and TOML (the formats with textual edits) have one for every
scalar and every empty container. Markdown block nodes carry positions in the
tree itself (`position`), and the Markdown parser gives one
to the `value` leaf of every fenced code block: a span from the first
content line (the line after the opening fence, at the fence's column) to the
end of the block, and an inline offset, so a composite rule anchored at that
leaf projects into it. The Dockerfile parser, read-only, gives
one to every node of every instruction: the
record, `instruction` and `line` at the keyword on the line the instruction
starts on, `arguments` and everything inside it at the first argument on that
line; the root has none. The HCL parser gives one to every
node but the root and a node under an empty key
([formats.md](formats.md#hcl) says which position); it is a place and nothing
more, so HCL still has no textual edits. Every other format (JSONL,
INI, dotenv, CSV/TSV, ignore-list, XML, frontmatter body) has none:
diagnostics on them fall back to line 1.

Where a YAML file is left to the libraries, one reads the values and one the positions. Where they
count another number of documents in it (U+2028 in a comment is a line break to one of
them), the file has no positions: none is better than one of another node.

### Inline offsets

For content nested inside a scalar, `inline_offset` records where the
scalar's content starts so composite rules can project inner positions:

- YAML block scalars (`|`, `>`, `|-`, `>-`, with or without an indentation
  indicator): always `Some({byte_start: 0, line: 1, col: 1})`.
- Markdown fenced code blocks: `Some({byte_start: 0, line: 1, col})` with
  `col` the file column the content lines start at — the fence's column, 1
  for a top-level block, more inside a list item or a block quote (comrak
  takes that indentation off every content line). comrak takes at most that
  many blanks from a line: a content line indented less starts at its own
  first non-blank, and `Ir::inline_line_cols_for` gives that column line by
  line.
- HCL heredocs: `Some({byte_start: 0, line: 1, col})` with `col` the file
  column the content starts at: 1 for `<<EOT`, after the indent it takes off
  for `<<-EOT`. `Ir::inline_line_cols_for` gives the column line by line.
- JSON strings with `\n` escapes: best effort, may be `None`.
- Everything else: `None`; composite rules then fall back to the anchor's
  span.

`col` counts Unicode scalar values, not bytes, so multi-byte input projects
correctly.

### Streams

`Document::stream_documents()` yields one `StreamDocument` per document of a
YAML stream, whose root is `""`: a
rule's `loc.pointer`, a composite `anchor` or a plugin pointer addresses one
document the way it would address a single-document file, while resolved
positions are still positions in the whole file.

### After a transformation

What a jq program returns has no positions, also where it passes a node
through. Who needs one emits a pointer from the program (`loc.pointer`) and
looks it up in the **input**; see [jq.md](jq.md).

## Edit scripts (`crates/dq-core/src/edit_ops/mod.rs`)

```rust
pub enum EditOp {
    Add     { path: Pointer, value: Value },
    Replace { path: Pointer, value: Value },
    Remove  { path: Pointer },
}
pub struct EditScript(Vec<EditOp>); // new, push, ops, len, is_empty, is_noop, under, apply
```

- (De)serialises as an RFC 6902 JSON Patch array restricted to `add`,
  `replace`, `remove`. `copy`, `move` and `test` are rejected by name, and
  unknown fields are rejected, so extending the vocabulary stays a deliberate
  decision. (`dq patch` has its own full `PatchOp` engine in
  `crates/dq-core/src/transform/`.)
- `apply(&mut Document)` runs each op in order through `Document::set_at` /
  `del_at` — the textual-edit path on YAML, JSON and TOML, the rewrite through
  the writer on HCL, XML, INI, dotenv, CSV/TSV and JSON Lines (`Document::edits_by_rewrite`)
  — so comments and layout fare exactly as with `dq set`. A `Replace` built
  from the same pointer and value as a `set_at` produces identical bytes.
- Each op is atomic; the script is not. On failure the document is left
  partially applied; callers that need all-or-nothing clone the document
  first (the fixer does).
- `is_noop()` is true only for an empty script; it does not look at values.
- `under(&parent)` rebases every path below `parent`, turning a script written
  against one stream document (root `""`) into one for the whole stream
  (`/N/...`).

Rule `fix.ops` and plugin fixes produce edit scripts; see
[lint-engine.md](lint-engine.md#fixes) and [../plugin-abi.md](../plugin-abi.md).
