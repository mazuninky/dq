# Check kinds: jq, JSON Schema, composite, several files, text

A rule's `check:` holds exactly one of six kinds. The shape is decided when
the rule loads:

| Kind | Fields | Message |
|---|---|---|
| jq | `jq`, `message` (required) | the template, per violation |
| inline schema | `schema`, optional `message` prefix | generated from the validator |
| schema file | `schema_file`, optional `message` prefix | generated from the validator |
| composite | `extract`, `nested`, `message` (required) | `<outer message>: <inner message>` |
| several files | `collect`, `jq`, `message` (required) | the template, per violation |
| text | `pattern`, `message` (required), optional `absent`, `secret` | the template, per match |

Load-time errors (exit 3): more than one kind → `check_mutually_exclusive`
(naming the fields present); none → `check_missing`; `extract` without
`nested` or the reverse → `composite_incomplete`.

All compiled artefacts — jq programs, JSON Schema validators, nested
composite rules — are built once in `Evaluator::new` and reused for every
file. The evaluator is `Send + Sync + Clone` so bulk runs share it.

## `jq`

See [lint-engine.md](lint-engine.md#evaluation): every value the expression
emits is one violation, rendered through `message`, positioned by `loc`.

## JSON Schema (`schema`, `schema_file`)

JSON Schema **2020-12** through the `jsonschema` crate. Validation runs on
dq's own value of the document, not on a JSON rendering of it; each
validation error becomes one diagnostic:

- the error's `instancePath` is the diagnostic's pointer, and its position
  comes from the IR's spans (`line:col` on YAML / JSON / TOML /
  HCL / Dockerfile, line 1 elsewhere);
- the message is the optional `message` prefix, the `keywordLocation`, and the
  validator's text, joined with `: `: `/properties/age/type: "twelve" is
  not of type "integer"`, or with `message: shape`, `shape:
  /properties/age/type: …` — the separator a composite puts between its
  `message` and a nested message. Trailing spaces and one trailing colon of
  the prefix are dropped first, so `shape`, `shape:` and `"shape: "` read
  alike; a blank prefix is no prefix. Values are spelled as the document
  spells them (`.nan is not of type "string"`), and a limit as the rule or
  the schema file writes it (`the maximum of 1E2`). That holds wherever the
  limit sits: behind a YAML alias (`x: *lim`), or in a place a `$ref`
  reaches outside the schema keywords (`$ref: '#/x-limits/a'`).

Numbers a JSON document cannot hold follow these rules:

- A NaN or an infinity (`.nan`, `-.inf`, TOML `nan`) is a `number`, never a
  `string` or an `integer`.
- An infinity is past every bound on its side; a NaN fails every bound
  (`minimum`, `maximum`, the exclusive ones) and every `multipleOf`, and so
  does a number past the `f64` range.
- `integer`, `enum` and `const` read a big number by its exact value
  (`18446744073709551616` and `1e400` are integers, `1e-400` is not).
- Two NaNs equal nothing, though `uniqueItems` counts them as one item.

`schema` holds the schema inline, as YAML. `schema_file` names a JSON file
**relative to the rule's directory**. Absolute paths
(`schema_file_absolute_path`) and paths that leave the rule directory through
`..` (`schema_file_escapes_rule_dir`) are refused at load time, exit 3. For
the embedded `@std` rules the sidecar schemas are compiled into the binary
(`dq_lint::std_schema`), so no file system access is needed.

### `$ref` stays local

Schemas validate in isolation: no network and no file reads beyond the
rule's own sidecar. Three layers enforce it: the validator is built offline
(any resource outside the schema's own registry fails the build with
`external $ref is not supported: <uri>`); a pre-scan names the external
`$ref`s it can see, for a clearer message; and the crate's `resolve-http` /
`resolve-file` features are off. A schema with an unresolvable `$ref` fails
with `schema_compile` (exit 3).

A `$ref` is internal when it resolves inside the schema document. That
is a fragment (`#/$defs/x`, `#anchor`), or a reference that names the root
or a schema's `$id` once it is resolved against the base of the schema it
sits in (that schema's own `$id`, else the nearest enclosing one). Both of
these resolve:

```yaml
$id: https://example.com/root.json
$defs:
  inner: { $id: inner.json, maximum: 5 }   # https://example.com/inner.json
  x: { minimum: 0 }
properties:
  a: { $ref: inner.json }                  # the embedded $id, relative
  b: { $ref: 'https://example.com/root.json#/$defs/x' }   # the schema's own $id
```

Everything else is external and refused, even when it looks close: a URI
no `$id` names (`other.json`, `https://example.com/other.json`), a `file:`
path, a `$id` inside data (`const`, `default`, an unknown keyword), which
names no resource, a `$dynamicRef` outside the document, and a `$schema` that
names a meta-schema dq does not bundle. Nothing is fetched to decide: dq
never opens a connection or reads a file for a reference.

Not supported, by decision: XSD, RelaxNG, Schematron, and OpenAPI request /
response validation. OpenAPI documents are checked for shape only
(`@std/openapi`, `@std/jsonschema/openapi-3.1-shape`).

## Composite (`extract` + `nested`)

A composite rule lints one format embedded in another — YAML in a Markdown
code block, JSON in a YAML block scalar or an HCL heredoc — and reports findings
at their position in the outer file. An inner document that does not parse is
reported at the line of the error. A finding of the nested rule is as exact as
the reader of the inner format: the YAML reader used here records no positions,
so such a finding lands where the embedded document starts.

```yaml
id: markdown.code-blocks-yaml-valid
description: YAML code blocks must parse.
severity: error
match: { format: markdown }
check:
  extract: |
    [paths(objects | select(.type == "code_block" and .fenced == true and .lang == "yaml")) as $p |
     getpath($p) as $node |
     {value: $node.value, format: "yaml", anchor: (($p + ["value"]) | map("/" + tostring) | add)}]
  nested:
    id: markdown.code-blocks-yaml-valid.inner
    description: Parse-only; the outer rule's parse-failed branch is the finding.
    severity: error
    match: { format: yaml }
    check: { jq: 'empty', message: 'never fires' }
  message: "YAML code block invalid"
```

(Abridged from `crates/dq-lint/rules/markdown/code-blocks-yaml-valid.yml`.)

### The `extract` contract

`extract` runs on the outer document and must produce one array of objects,
each with three string fields:

- `value` — the text to re-parse;
- `format` — a parser name (`yaml`, `json`, `toml`, `markdown`, `xml`, …);
- `anchor` — the RFC 6901 pointer of the scalar in the outer document that
  holds the text.

Shape errors carry stable kinds: a non-array result
(`composite_extract_not_array`), an item without one of the fields
(`composite_extract_malformed`, naming it), an unknown format
(`composite_extract_unknown_format`). In the current runtime these surface as
diagnostics on the file and evaluation continues with the next file (the
original design made them errors with exit 1).

### Per item

1. The `value` is parsed with the named parser. If that fails, one
   diagnostic `<outer-id>.parse-failed` (severity error, unless
   [`override`](lint-engine.md#dqconfigyaml) says otherwise, message
   `<format> parse failed: <error>`) is placed at the parse error, projected
   as below (at the anchor when the error has no position), `nested` is not
   run for that item, and the remaining items are still processed.
2. Otherwise the `nested` rule — a full rule with its own `match`, `check`,
   and possibly another composite — runs on the parsed value.
3. Each nested diagnostic is projected onto the outer file and its message is
   prefixed with the outer `message`.

The outer `message` is put ahead of a nested message and of a parse failure
the way a schema rule's prefix is: trailing blanks and one trailing colon
are dropped, then `: ` joins it to the rest, so `cfg`, `cfg:` and `"cfg: "`
all give `cfg: debug is on`; a blank one is no prefix.

### Projection

With the anchor's position (`line`, `col`) and the anchor's inline offset
(where the scalar's content starts, see
[ir-and-edit-ops.md](ir-and-edit-ops.md#inline-offsets)):

```
line = anchor.line + inner.line - 1
col  = inline.col + inner.col - 1                 (with an inline offset)
col  = inner.line == 1 ? anchor.col + inner.col - 1 : inner.col   (without)
```

So a YAML block starting at line 10 with an inner finding at 3:7 lands on
12:7, and a Markdown YAML block inside a list item, whose content lines start
at column 3, puts an error at its 1:4 on file column 6. A content line
indented less than the fence starts at its own first non-blank, and `inline.col`
is that column on that line: under a fence at column 3, an error at 1:5 of an
unindented line lands on file column 5. Without an anchor
position the inner line is kept and a warning is logged. The anchor of
`markdown.code-blocks-yaml-valid` is the block's `value` leaf, which has
both; the code-block node itself has no span.

### Depth bound

Composites can nest, but at most `MAX_EXTRACT_DEPTH = 4` levels (the outer
rule is depth 0); deeper chains fail with `composite_depth_exceeded`. The
bound is fixed — rule YAML cannot change it; `Evaluator::with_max_extract_depth`
exists for unit tests.

The one composite rule shipped today is `@std/markdown/code-blocks-yaml-valid`
(README also calls the `@std/jsonschema` rules composite; they are schema
rules — see [std-rules.md](std-rules.md)). Plugins do not see inline offsets
(the plugin ABI does not carry them).

## Several files (`collect` + `jq`)

The other kinds see one document. This one compares files: a name taken twice, a
reference that leads nowhere, a directory that lacks something. It works in two
steps: every source under `collect` gathers facts from each document it matches,
and `jq` runs once, after the last file, over all the facts.

```yaml
id: org.route-has-job
description: Every route leads to a job that exists.
severity: error
check:
  collect:
    jobs:
      match: { format: hcl, glob: 'jobs/**' }
      jq: '.job // {} | keys[]'
      pointer: '"/job/" + .'
    routes:
      match: { format: yaml, glob: routes.yml }
      jq: '.routes // [] | to_entries[] | {idx: .key, job: .value.job}'
      pointer: '"/routes/\(.idx)/job"'
  jq: |
    [.jobs[].value] as $known
    | .routes[] | select(.value.job as $job | $known | index([$job]) | not)
  message: "route leads to '{{ .value.job }}', which no job file defines"
```

### Sources

A source has its own `match` (`format`, and optionally `glob` and `filter`, as at
the top of an ordinary rule) and a `jq`; every value it emits is one fact.
`pointer` is jq over the fact and says where it stands, as `loc.pointer` does for a
violation; without it, the start of the document. The rule itself has no `match`,
`loc` or `fix`.

### The check

Its input is an object with an array for every source. An item is

| Field | What |
|---|---|
| `file` | the path, without a leading `./` |
| `dir` | its directory, `.` for a bare name: `group_by(.dir)` gives a check per directory |
| `line`, `col` | where the fact stands |
| `value` | the fact |

The items are sorted by path, then in the order of the documents and of the
source's output, so the findings do not depend on the order in which the files were
named. A file named twice, as `a.yaml` and `./a.yaml`, counts once; under an absolute
path or through `..` it is another file, so name the files one way.

Every value the `jq` emits is a violation, reported at its `file`, `line` and
`col`: pass an item on, with fields added if the message needs them. One without
`line` is at 1:1, and a `col` on a line where no fact stands is taken for column 1.
One that is no object, that has no `file` of this run, or whose place is past the end
of the file is a [rule error](lint-engine.md#a-rule-that-raises), and the rule then
reports none of its findings. Where dq has no text to count lines in (an empty file, an
ignore list, frontmatter) the place is not checked.

### When it does not run

The rule never reports from a part of what it needs:

- **A source got no file**: format, glob and filter let no document through. The
  rule counts as having checked no file, which is an error under
  [`--require-used`](lint-engine.md#a-rule-that-checks-nothing). Where "none" is a
  fair answer, test for it in `jq`, not in `filter`.
- **A file a source matches does not parse or cannot be read, or the source raises on
  it.** The run exits 3, or 5 for the unread file, for that reason already; where it has other files too, stderr also says
  that the rule did not run. Under `--allow-rule-errors` it does not run either.

dq cannot know of a file the run was not given. **Run such a rule over the
repository**, `dq lint` or `dq lint --staged`, which [gathers from all of
it](lint-engine.md#a-whole-repository), and not over files named one by one: in
pre-commit, `pass_filenames: false`.

### With the rest

`except` takes the finding's file and the violation value. `--doc N` asks for a part,
and the rule is checked on that part: facts come from document N alone, and a file
without it gives none, so a name defined elsewhere counts as missing. `dq fix`
ignores the rule. Without `--rules` it is bound by
the formats of all its sources. `collect` cannot be nested in a composite rule. A
fixture gives it several files, see
[lint-engine.md](lint-engine.md#fixture-tests-dq-test). In the library,
`Evaluator::evaluate_file` sees one document and does not run it.

## Text (`pattern`)

A regular expression on the lines of any file, whatever its format or none:

```yaml
id: org.no-local-paths
description: A path that exists on one machine only.
severity: error
match:
  glob: '**'
  not: ['docs/examples/**']
check:
  pattern: '/home/(?<user>[A-Za-z0-9_.-]+)/'
  message: "'{{ .match }}' exists on the machine of {{ .user }} only"
```

- **`match.format` is optional** here and narrows the rule to files of these formats.
  Without `match` the rule takes every file. `match.filter`, `loc` and `fix` are errors,
  since there is no document.
- **Line by line**, as grep works, in the syntax of the
  [`regex`](https://docs.rs/regex/latest/regex/#syntax) crate with Unicode classes: no
  look-around and no back-references. `^` and `$` are the ends of the line, and a match
  never goes over a line break. `(?i)` at the start ignores case. Every match is a finding
  at its line and column, several on a line from left to right. A byte order mark is part
  of the text.
- **Line ends**: a `\r` before the line break belongs to the break, so `foo$` works in a
  CRLF file too. A pattern that names `\r` itself sees it as the last character of the
  line: `\r$` finds CRLF.
- **The message** has `{{ .match }}` and the named groups; `except.where` gets the same as
  an object.
- **`absent: true`** turns the rule round: one finding at 1:1 for a file in which no line
  matches, such as one without its licence header.
- **`secret: true`**: the match and the groups are `***` in the message and for
  `except.where`, so the finding names the place and not the value. It covers what the
  rule says; a parse error that another rule brings up may still quote the line.
- **Binary files**, with a NUL in the first 8,000 bytes, are passed over and do not count
  as checked; UTF-16 is among them. Other text that is not UTF-8 is matched as it is.
- A pattern that does not compile or could never give a finding is an error of the rule:
  one that matches only the empty text or always prefers it (`|x`), holds a line break, or
  has an anchor in the wrong place (`a$b`).

A file only such a rule asks for is not parsed, so it may be broken or a template, and
`dq lint main.swift` works when a rule on text takes it. In a run [over the
repository](lint-engine.md#a-whole-repository) a symbolic link is a text of one line, its
target, as git stores it. Such a rule cannot be nested in a composite one, and `dq fix`
passes it over.
