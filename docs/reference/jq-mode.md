# `dq jq`: in place of jq

`dq jq ARGS…` takes jq's arguments and gives jq's output and exit codes, byte
for byte those of jq 1.8.2 but for the differences below. It also reads files
of the other formats dq knows. The same happens when the program is called
under the name `jq`:

```sh
dq jq -r '.items[].name' list.json
dq jq '.spec.replicas' deploy.yaml
curl -s "$URL" | dq jq -c '.data[] | {id, name}'

ln -s "$(command -v dq)" ~/bin/jq     # scripts that call jq now run dq
```

A shell alias would do for your own prompt only: scripts do not see it.

## The short call

`dq EXPR [FILE…]` is `dq jq EXPR [FILE…]`:

```sh
dq '.spec.replicas' deploy.yaml
dq -r --arg n web '.services[$n].image' compose.yaml
curl -s "$URL" | dq '.data | length'
```

The words are read from the left:

| Word | The line is |
|---|---|
| An option of jq that dq does not have (`-r`, `-c`, `-n`, `--arg`, …), or `--` | jq's |
| `--indent N`, `--sort-keys`, which both have | decided by the next word |
| Another option of dq (`-F`, `-i`, `-v`, `--help`, …) | dq's |
| The name of a command | that command |
| A word with a character other than letters, digits and `-` | jq's |
| Any other word | a usage error, with a tip |

So a line that begins with one plain word is never a program: `dq keys` is the
[command](read-commands.md), `dq jq keys f.json` the program, and
`dq length f.json` is refused with a tip. dq's own options go with
[`dq query`](jq.md): `dq query '.spec' deploy.yaml -F yaml`.

## What it takes

- **Arguments** are read by jq's rules, not by dq's: short options joined
  (`-rc`), options after the program and the files, `--args`, `--jsonargs`,
  `--` . `dq jq --help` prints jq's help. None of dq's global options (`-F`,
  `--input-format`, `--doc`, …) exists here, also not in front: `dq -q jq` is a
  usage error. No log, no update of the skill, no colour settings of dq:
  `JQ_COLORS` and `NO_COLOR` count.
- **JSON** is read as a stream of values, one at a time, so a file of lines
  takes a few megabytes of memory whatever its size.
- **Other formats** go by the file name, as elsewhere in dq
  ([formats.md](formats.md)). Each document of a YAML stream is one input. A
  YAML file that is empty or holds comments only is one `null`, as in yq; an
  empty JSON file is no input, as in jq. Standard input is JSON.
  `--slurpfile` reads by the file name too. Output is always JSON.
- **Modules**: `import`, `include`, `-L`, `~/.jq`.
- **`--version`** prints `jq-1.8.2-dq`: scripts read the number, and the suffix
  tells the two apart.

## Exit codes

jq's, not dq's ([cli.md](cli.md#exit-codes)):

| Code | Meaning |
|---|---|
| 0 | Done. |
| 1 | `-e`, and the last output is `false` or `null`. |
| 2 | A usage error; a file that cannot be opened (the others are still read). |
| 3 | The program does not compile. |
| 4 | `-e`, and there was no output. |
| 5 | The program raised an error; the input does not parse, a templated YAML file included; `halt_error`. |

## Differences from jq

- `?//` in a pattern is not known: exit 3.
- A number at the end of one file is not joined with the start of the next:
  files `1` and `2` are two values, where jq reads `12`.
- **Regular expressions** run on another engine, with Unicode as in jq.
  Refused by name, exit 5: calls of a group (`\g<1>`), conditions (`(?(1)…)`),
  `(?~…)`, `\X`, a repeated group with a branch that can be empty before others
  (`(a*|b)+`), and a search that goes back too often. A group in a last, empty
  round keeps its earlier text: `"ab" | match("(a|b|)+")`. An empty match
  after a character beyond ASCII comes once; jq gives it twice.
- Dates before 1900 are computed, on every system alike. jq asks the C library,
  which may refuse them.
- `reduce` and `foreach` with several steps can be a path:
  `(reduce ("a", "b") as $k (.; .[$k])) |= 5` sets `.a.b`. jq refuses it, or on
  `null` replaces the whole value.
- `reduce` with several start values goes through its source for each of them:
  `reduce .a[] as $x ((0, 10); . + $x)` gives two sums, where jq fails in the
  second round.
- A chain of comparisons, `1 < 2 < 3`, is read from the left; jq refuses it.
- Two slices of one array, `.[1:] == .[:1]`, compare by their items. jq 1.8.2
  takes slices of the same length for equal.
- Comparing values nested more than 10,000 levels deep works.
- A program that itself recurses deeper than about 100,000 levels, not
  counting tail calls, ends the process.
- The text of some syntax errors.

The tests run jq's own test files and calls recorded from jq 1.8.2
(`calls.json`, made by `record.py`, both in `crates/dq-cli/tests/jq/`). Where dq
differs in one of them, `differences.txt` there has the case, the reason and
dq's answer. That list is exact: a difference that is not in it fails the tests,
and so does an entry that no longer differs.

## How it differs from `dq query`

`query` is a read command of dq: its output formats, exit codes, `--doc` and
`--input-format`, and jaq's dialect with the corrections in [jq.md](jq.md).
Rules, `set --jq` and `fix` use that dialect too. `dq jq` runs on a second
layer over the same parser (`crates/dq-transform/src/compat.rs`), which knows
more of jq and may read files, the environment and further inputs.

jq's help text (`crates/dq-cli/src/jq/help.txt`) and test files are part of jq,
Copyright (C) 2012 Stephen Dolan, under the MIT licence
(`crates/dq-cli/tests/jq/upstream/COPYING`).
