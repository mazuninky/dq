# Lint engine

dq's second job, next to editing data, is to be a platform for linters over
any format it reads: rules are YAML files with jq (or JSON Schema) checks,
optional autofixes, and fixture tests, with no Rust needed. The runtime is
the `dq-exec` crate (`crates/dq-exec/src/`); the standard library of rules is
`dq-lint` ([std-rules.md](std-rules.md)); the check kinds are detailed in
[rule-checks.md](rule-checks.md).

## Commands

| Command | Purpose |
|---|---|
| `dq lint [--rules SRC]… [--allow-rule-errors] [--require-used]` | Run rule sets over the git repository, see [below](#a-whole-repository). |
| `dq lint --staged`, `dq lint --changed BASE` | The same over what a commit or a branch changes. |
| `dq lint <files/globs>… [--rules SRC]… [--allow-rule-errors] [--require-used]` | Run rule sets over the files named. |
| `dq check (--rule ID-OR-PATH \| --inline YAML) <files>… [--allow-rule-errors] [--require-used]` | Run one rule. No auto-binding. |
| `dq fix <files/globs>… [--rules SRC]… [--allow-rule-errors]` | Apply rule fixes; write modes as in [write-commands.md](write-commands.md). |
| `dq test <dir \| @std/NS \| @std>` | Run every `*.test.yml` fixture under a directory, or the embedded fixtures of a standard namespace (`@std`: of every namespace). |
| `dq explain <rule-id>` | Description, severity, references of a rule (`console` or `json`). |
| `dq rules list [--namespace NS]` | List `@std` rules (id, namespace, severity, source). |
| `dq rules add <@std/NS \| path> [--force] [--symlink]` | Copy (or symlink, Unix) a rule set into `./.dq/rules/<ns>/` for local override or vendoring. |

`dq check` takes the rule through `--rule` (a rule file path or an id such as
`k8s.no-latest-tag`), not as a positional argument; with neither flag it
exits 6.

Exit status of `lint` / `check`: 4 if any diagnostic has severity `error`;
with `--strict`, 1 if there are `warn` findings and no errors; otherwise 0.
`info` never fails a run. Rule-loading problems exit 3 (bad rule), 5 (a rule
that cannot be read, a link that leads nowhere) or 6 (unknown rule / namespace,
no rules in a directory). A file that does not parse (or holds template
syntax with no escape hatch) does not stop the run: every other file is
linted and the report written, the file a result of its own under
`lint.parse` (`lint.templated_file`), severity `error`, at the error's line
and column — in every structured format, so a SARIF upload in CI gets the
full report — and the run then exits 3. A file that cannot be read is
`lint.io` in the same way, and the run exits 5, whatever else it found. The
console prints the other files' findings, and these errors on stderr. `dq fix` still
stops at such a file: it writes files.

A rule that raises a jq error did not run, and its findings may be missing, so
that run exits 3 as well; see [below](#a-rule-that-raises). So does a run under
`--require-used` in which a rule checked no file; see
[below](#a-rule-that-checks-nothing). A finding a rule accepts through
[`except`](#exceptions) does not count; an exception that covers nothing exits 3.

### Threads

`lint` and `check` read and check files on all cores. `--parallel N` sets the number of
threads, `1` is one file after another. What is printed does not depend on it: findings,
errors and log lines come in the order of the files, byte for byte as with one thread. A few
small files are not worth a second thread and are checked on one, and so is every file when
`--plugins` is given. Besides the findings, dq holds only the files being worked on, so
memory grows with the number of threads and the size of the files, not with their number.

### At most 1,000 findings of a rule in a file

Of one rule, 1,000 findings in a file are reported. In the place of the next one stands a
finding of the same rule:

```
data/all.yaml:5012:3: warn: more than 1000 findings in this file; the rest are not shown [org.no-tabs]
```

This is about what is shown and nothing else. The rule still runs to the end: an error it
raises, the [`except`](#exceptions) entries and the exit code are what they would be without
the limit. The line has the severity of the finding it replaces, and when a more severe one
comes later, there is a second such line. Findings of a composite rule count under the outer
one; those an entry of `except` covers do not count. Rules over several files, plugins,
`dq test` and `dq fix` have no limit.

## A whole repository

```sh
dq lint                      # every file git tracks, and new ones it does not ignore
dq lint docs crates/app      # the same, below these directories
dq lint --staged             # what the next commit changes, as it is in the index
dq lint --changed master     # what differs from the merge base with master, new files too
```

A run is one over the repository without arguments, with a directory among them, and
with `--staged` or `--changed`. Arguments then only narrow the list git gives: one that
names nothing on it is exit 6. Files named alone (`dq lint a.yaml 'k8s/**/*.yaml'`) are
linted as they are, ignored by git or not.

- **Paths are from the root of the repository**, wherever dq is started: for
  `match.glob`, `except` and the report. `.dq/rules` is the one at the root.
- **A file is opened only when a rule asks for it**, by format and glob. One that is
  asked for and does not parse is a finding and exit 3, one that cannot be read is a
  finding (`lint.io`) and exit 5, and the run goes on with the others; a file no rule
  wants may be broken. Files of a format dq does not know and symbolic links are checked by [rules
  on text](rule-checks.md#text-pattern) only. Submodules and repositories inside this
  one are passed over. Files a sparse checkout leaves out are not checked, and a
  warning says how many; a rule over several files still gathers from them.
- **`--staged` reads the index, never the disk**: a file staged in part is checked as it
  will be committed. That includes the temporary index of `git commit -- PATH` in a
  hook. In `git commit --amend` it is what differs from the commit to be amended. A file
  in Git LFS is its pointer there. An unresolved conflict is exit 6, and so is a rule
  file that the index has and the disk lacks.
- **`--changed BASE`** reads the disk. A BASE git does not know, or no merge base, as in a
  shallow clone, is exit 6.
- **A rule over [several files](rule-checks.md#several-files-collect--jq)** runs when a
  file of one of its sources is among those to check, or was deleted, and then gathers
  from the whole repository: a job that was deleted is missed by a route that did not
  change.
- **A change of the rules concerns every file.** When something under `.dq/`, or a file
  of another source of `rules`, is among the changes, `--staged` and `--changed` check
  all files.
- **Nothing checked is no success.** A run over all files in which none of your own rules
  checked one is exit 3 (`lint.nothing_checked`); where there are only rules of `@std`,
  none of those. `dq lint docs` is such a run too: it fails when your rules cover nothing
  in `docs`. A commit or a branch that changes nothing a rule asks for is a
  success. No rule at all is always exit 6.
- `--staged` excludes `--changed`; `--require-used` goes with neither, as it asks about
  all files; `--input-format` goes with no run over a repository. Each is exit 2.

git is run as a program, so it has to be on `PATH`. It runs no program a cloned
repository names, and fetches nothing.

### `.dq/config.yaml`

Optional, at the root of the repository, read by runs over the repository only:

```yaml
rules: [.dq/rules, "@std/github-actions"]   # in place of the automatic choice
ignore: ['**/testdata/**']                  # no rule sees these files
override:
  github-actions.has-timeout: off           # does not run
  org.no-debug: warn                        # error, warn or info
min_version: 2026.53.3                      # an older dq says what to install
```

`rules` takes what `--rules` takes, with paths from the root, but nothing outside the
repository: an absolute path or one with `..` is an error. `--rules` on the command line
wins over it and may name anything. `ignore` takes globs as `match.glob` does, where `*` crosses `/` too. An
unknown key, an entry of `ignore` that matches no file of the repository, an `ignore`
that leaves no file, a config that is a symbolic link, and the spelling `config.yml` are
errors (exit 3). With `--staged` the config is the one in the
index, so a loosening that is not in the commit lets nothing through; the rule files
themselves are read from the disk.

`override` holds for every loaded rule of that id, whatever loaded it, `--rules` included.
`off` takes the rule out before anything runs: it finds and counts nothing, and no file
is opened for it. If that leaves no rule, it is exit 6. A severity takes the place of the
rule's own in every format, for `--strict` and for the exit code. A composite rule passes
it on to the rule nested in it, whose id the report shows: name the outer one. An error
in the composite rule itself (`….composite-extract-malformed`) stays one.

An id that neither a loaded rule nor `@std` has is an error (exit 3), as is any other
value, an entry given twice, and a result of dq itself (`lint.parse`) or of a plugin.
With `--rules` unknown ids are allowed, since other rules are loaded then. `-v` says which
rules are off. Where all your own rules are off, "nothing checked" is asked of those of
`@std`. To accept single findings instead, use [`except`](#exceptions) in the rule.

`min_version` is a version `YYYY.WW.BUILD`, with or without `v`. An older dq ends with exit 6,
names the version asked for and how to get it; it looks at this key before the others, so
that a key it does not know yet does not hide the reason. Releases up to 2026.53.2 do not
know the key and end with exit 3.

Files named alone, `dq check` and `dq fix` do not read the config.

## Rule files

One rule per `*.yml` file by convention. A file may hold several: a list of
rules in one document, a `---` stream of documents, or both; the rules load in
the order they stand. A rule that does not parse is named as `#N`, its place
among all the rules of the file; an error in its `check` or `match.format` names
its `id` when it has one. An empty list is an error.

Fields are checked strictly (`deny_unknown_fields` on the rule and on `match`,
`check`, `loc`, `fix`, `except`): a typo is a parse error naming the field. The loader
stops at the first broken rule.

```yaml
id: org.no-debug-images          # required; <namespace>.<kebab-name> by convention
description: |                   # required; shown by `dq explain`
  Debug and nightly images must not reach the cluster.
severity: error                  # required; error | warn | info
match:                           # required, but for a rule over several files
  format: yaml                   # required, but for a rule on text; a format name or a list: [yaml, json]
  filter: '.kind == "Pod"'       # optional jq; the rule applies when the first output is truthy
  glob: 'k8s/**/*.yaml'          # optional; a glob or a list; matched against the path as the run names it
  not: 'k8s/dev/**'              # optional; a glob or a list: files left out
  segments: true                 # optional; `*` and `?` in both do not cross a `/`
check:                           # required; exactly one kind, see rule-checks.md
  jq: '.spec.containers[]? | select(.image | test("debug|nightly"))'
  message: "container '{{ .name }}' uses {{ .image }}"
loc:                             # optional; where to point the diagnostic
  pointer: '"/spec/containers/" + (.idx | tostring)'
fix:                             # optional; see "Fixes"
  ops: '[...]'
except:                          # optional; accepted findings, see "Exceptions"
  - path: k8s/dev/shell.yaml
    reason: a debug shell for the dev cluster
references:                      # optional; URLs shown by `dq explain`
  - https://example.org/policy
```

`match.format` uses the parser names from [formats.md](formats.md) (`yaml`,
`json`, `toml`, `markdown`, `dockerfile`, `hcl`, `xml`, …). A name dq does not
have, or an empty list, is an error (exit 3): such a rule would never apply.
All jq strings
(`filter`, `check.jq`, `extract`, `loc.*`, `fix.*`, `except.where`) and the globs
are compiled once when the evaluator is built; a compile error names the rule (exit 3).

In `glob` and `not`, `*` and `?` cross a `/`: `a/*.yaml` takes `a/b/c.yaml` too. With
`segments: true` they stay within a directory, as in the globs of the command line, and
`**` is the one that crosses. The setting belongs to the rule, so that it means the same in
`lint`, `check` and `test`. All three work in every `match`, those of `collect` and of a nested
rule included.

## Evaluation

`Evaluator::file(path, …)` starts the evaluation of one file: `text` runs the rules on its
text, `document` those on one of its documents, every rule in declaration order. All jq
expressions of a document run over one converted value, a `RuleInput`.
`Evaluator::evaluate_file(path, &Ir, format_name) -> Vec<Diagnostic>` is the same for a
single document:

1. **Format**: skip unless the file's format is in `match.format` (if set; only a rule
   on text may leave it out).
2. **Glob**: skip unless `match.glob` (if set) matches the path the run was
   given, and when `match.not` does. A leading `./` of either does not count: `./k8s/a.yaml` and
   `k8s/a.yaml` are one file.
3. **Filter**: run `match.filter` (if set); skip when there is no output or
   the first output is `false` or `null`.
4. **Check**: dispatch on the check kind. For `jq`, **every value the
   expression emits is one violation** — including `true`, `false` and
   `null`. Emit only failures (`select(...)`, `empty` when fine); an
   expression that returns a boolean fires on every file.
5. **Diagnostic**: render the message, resolve the position, attach
   severity, references and fix payload.

A rule over [several files](rule-checks.md#several-files-collect--jq) gathers its
facts during this pass and is checked once, after the last file; its findings come
after those of the other rules.

The result is deterministic: rule declaration order, then the order of the
violation stream (for composite rules: extract item order, then the nested
rule's own order).

### A rule that raises

A `match.filter` or `check.jq` that raises a runtime error on an input (a typo,
or a field of a type it did not expect) means the rule did not run on that
file. `lint`, `check` and `fix` then fail closed:

- Every other rule and file is still evaluated, the report is written and, in
  `fix`, the other fixes are applied.
- The rule error is a result under `lint.rule_error`, severity `error`, at 1:1
  of the file, in every structured format. One per rule, file, field and error
  text, however many documents of a stream raised it. The console lists
  findings only.
- stderr names each one, under `-q` too, and the run exits 3, ahead of findings
  (4) and `--strict` (1):

```
ERROR rule did not run rule_id=org.no-debug file=pod.yaml field=check.jq error=jq runtime error: cannot index "x" with "template"
1 rule error(s): findings may be missing (--allow-rule-errors to accept)
```

`--allow-rule-errors` accepts them: a `WARN` for each, per document, and the
exit code left as the findings make it. To make a rule tolerate a shape, guard it:
`type == "object" and .kind == "Pod"`, or `.kind? == "Pod"`. The `@std` rules
are written so, and a test feeds them wrong types.

A failed file outranks a rule error in `fix --continue-on-error` (exit 7). A
`loc.file` or `loc.line` that raises only moves a finding, to the file under
check or the document start: it stays a warning. `dq test` fails a case whose
rule raises. In the library, `Evaluator::evaluate` returns the errors beside the
diagnostics.

In a rule over [several files](rule-checks.md#several-files-collect--jq) a source that
raises is reported so, on its file, and the rule does not run at all. Its final
`check.jq` is about no single file: that result is placed at the rule file.

An [`except`](#exceptions) `where` that raises is reported the same way under
`except.where #N`, and accepted by the same flag, but the rule did run: only the
exception is in doubt, so that entry does not cover the finding it raised on. `fix`
does not apply the rule's fix to that document, not with the flag either.

### A rule that checks nothing

A typo in `match.glob` or `match.filter` keeps a rule off every file, and "no
findings" then means "not checked". dq counts, per loaded rule, the files it
**checked**: format, glob and filter let it through, and its check ran to the
end, on at least one document of the file. A stream is one file, and so is a file
named twice, `./a.yaml` and `a.yaml` included. A composite rule is counted by its
outer rule.

- **The report** in a data format (`json`, `yaml`, `toml`, `toon`, `jsonl`) has
  the counts beside the findings, one entry per loaded rule in load order, zeros
  included: `"rules": [{"id": "org.no-debug", "files": 112}]`. `-v` prints them on
  stderr. The console, SARIF, JUnit and TAP do not carry them.
- **`--require-used`** (`lint`, `check`) makes a rule that checked no file an
  error: a result under `lint.unused_rule`, severity `error`, at the rule file, a line on stderr, under `-q` too, and exit 3. The message names the
  gate that closed last:

```
ERROR rule checked no file rule_id=org.no-debug source=rules.yml reason=match.glob 'job/**' matched none of the 112 file(s) of its format
1 rule(s) checked no file (--require-used)
```

Use the flag where the run covers all the files the rules are for, as in CI. A
pre-commit hook passes only the changed files, and rules rightly match nothing
there. `dq lint` does not ask it of `@std` rules, since a namespace always has
rules for files a repository does not hold; `dq check` asks it of whatever rule
it was given. A `lint` with the flag that loads no rule but `@std` ones is refused
(exit 6): there is nothing to ask it of, as when the run starts in a directory
without `.dq/rules`. A plugin is no rule here. A copy made with `dq rules add
@std/k8s` is a set of your own rules, and the flag asks it of each of them.

A rule that raised, or that is for a file that does not parse, is not reported a
second time as unused: the run already fails and says why. Under
`--allow-rule-errors` a rule that raised on every file is. When several things
fail a run, its last line on stderr is about the first of: a file that does not
parse, a rule error, an unused rule, an unused exception. Each is named on stderr; under `-q` only the
first of several files that do not parse is.

The count sees the gates of the rule itself, not the check. A typo inside
`check.jq` (`.spec.contaners[]?`), or in the `match` of a composite's nested rule,
checks every file and finds nothing; a
[fixture](#fixture-tests-dq-test) catches it.

### Exceptions

A finding that is right in general and accepted in one place goes into the rule's
`except`, with the reason:

```yaml
except:
  - path: jobs/edge.hcl            # a glob, matched as match.glob is
    where: '.task == "proxy"'      # jq over the violation; the first output must be truthy
    reason: terminates TLS on 443  # required
```

An entry has `path`, `where` or both, and covers a finding when all it has holds.
`where` sees the value `loc.*` sees: the violation of a `jq` check, the value at
the error's place in a schema check, the nested rule's violation in a composite
one.

- **A covered finding is no failure, and is not hidden.** It leaves `diagnostics`
  and does not count for the exit code. The data formats (`json`, `yaml`, `toml`,
  `toon`, `jsonl`) list it under `suppressed`, the fields of a finding plus
  `reason`; the key is there when a loaded rule has `except`. SARIF keeps the
  result, with the reason as the `justification` of its `suppressions`; the other
  results of such a run have an empty list there, as the standard asks. `-v` prints
  the number on stderr. The console, JUnit and TAP do not list it.
- **An entry that covers nothing is an error**, so that an exception does not
  outlive its reason: a result under `lint.unused_exception`, severity `error`, at
  the rule file, a line on stderr, and exit 3. dq says so when `path`
  is a plain file name and the rule saw all of that file: no document left out by
  `--doc N`, none on which the check raised, no embedded text it could not read. In
  every other case (a glob, an entry with only `where`, a file outside the run) it
  cannot know that the entry is stale, and says so under `--require-used` alone.
  Never reported: an entry of a rule that checked no file, one whose file does not
  parse, and one whose `where` raised (unless `--allow-rule-errors` accepts that).
- **A `where` that raises** on a finding is a [rule error](#a-rule-that-raises):
  exit 3. The entry does not cover that finding, not under `--allow-rule-errors`
  either.
- **`dq fix`** does not apply the rule's fix to a document with a covered finding,
  since a fix is written for the whole document, and says so in a warning.
- **`dq test`** applies `except`. A case without `path` meets no entry that has one,
  and an entry no case uses is not an error.

A composite rule's `<id>.parse-failed` is covered by an entry without `where`. Its
findings about the rule itself (`composite-error`, `composite-extract-…`) are never
covered. A `nested` rule takes no `except`: it goes into the outer one. To except a
finding of an `@std` rule, copy the rule with `dq rules add`.

GitHub Code Scanning [does not read](https://docs.github.com/en/code-security/code-scanning/integrating-with-code-scanning/sarif-support-for-code-scanning)
`suppressions`: a covered finding in an uploaded SARIF file is a result like any
other there. To leave it out, drop the suppressed results before the upload:

```sh
dq lint -F sarif 'k8s/**/*.yaml' | jq 'del(.runs[].results[] | select(.suppressions | length > 0))' > lint.sarif
```

### Diagnostics

```rust
pub struct Diagnostic { rule_id, severity, message, file: Option<Utf8PathBuf>,
                        line: u32, col: u32, references: Vec<String> }
```

Serialised for reporters as `{path, line, col, message, severity, rule_id,
references}` inside `{"diagnostics": [...]}` — the shape the SARIF, JUnit
and TAP reporters consume ([cli.md](cli.md#output-formats--f)).

The console prints a line for each finding, the form compilers use, so editors and CI
find the place and `grep` finds the file:

```
k8s/web.yaml:12:5: error: image web:latest has no fixed tag [org.no-latest]
jobs/api.hcl:3:1: warn: no `kill_timeout` [org.kill-timeout]
```

`PATH:LINE:COL: SEVERITY: MESSAGE [RULE]`, whatever the message holds: line breaks and
control characters are escaped. References are left to `dq explain` and the data formats.
A run without findings prints `no findings` when some rule checked a file, and `nothing
checked` when none did, as with `--staged` and nothing staged; a run that fails for
another reason prints neither. A script should ask for `-F json`.

### Message templates

`message` supports a minimal mustache subset over the violation value:
`{{ . }}` (the whole value as compact JSON), `{{ .field }}`, `{{ .a.b }}`,
`{{ .arr.0 }}`. Whitespace inside the braces is ignored. A path that does
not resolve renders as `<missing>`. No conditionals, loops or helpers.

### Positions and `loc`

Without `loc`, a diagnostic lands at the start of the document (`1:1`, or the
first line of its document in a YAML stream). `loc` overrides it with jq
expressions evaluated against the violation value:

1. `loc.pointer` (preferred) must produce a JSON Pointer string; it is looked
   up among the nodes of the input and gives an exact `line:col` when the
   format has positions (YAML, JSON, TOML, HCL, Dockerfile).
2. `loc.line` (deprecated, kept for older rules) produces a positive integer
   line; used when `loc.pointer` is unset or does not resolve.
3. Otherwise the document's origin, as above.

`loc.file` independently overrides the reported file (for rules that check a
generated file but want to point at its source); an empty or non-string
result keeps the file under check. Schema and composite checks compute their
positions themselves ([rule-checks.md](rule-checks.md)).

Formats without positions (INI, dotenv, CSV, …) report line 1 even with
`loc.pointer`.

## Where rules come from

`RuleLoader::resolve` takes the `--rules` values, the working directory and
the set of formats present in the inputs:

- With `--rules`, each value is `@std/<namespace>`, a rule file, or a
  directory: every `*.yml` / `*.yaml` under it, in any case, except
  `*.test.yml`. Only those are used. A directory without a rule file is exit 6
  (`no rules in 'DIR'`).
- Without `--rules` (`lint`, `fix`) and without `rules` in
  [`.dq/config.yaml`](#dqconfigyaml), dq auto-binds every `@std` namespace that
  has a rule for one of the input formats, plus every rule under
  `./.dq/rules/` if that directory exists. Rules there need no namespace
  prefix.
- Symbolic links to rule files and directories are followed; a directory is
  walked once and a file loaded once however many links reach it. A link that
  leads nowhere (or to itself) is exit 5, as it may have been a rule (`.#name`,
  an editor's lock, is not); so is a special file named as a rule. In
  `dq test DIR` only links named as a rule or fixture count: any other link that
  cannot be followed, and a directory behind a link that cannot be read, is
  skipped with a warning.
- `./.dq/rules` that cannot be read or resolved is exit 5, and exit 6 when it
  is not a directory. It may be absent or empty.
- The same `--rules` value given twice is loaded twice.
- An unknown `@std/<name>` is exit 6 with up to three Levenshtein-2
  suggestions.

`dq rules add` checks everything before it writes. It refuses (exit 6) a source
that overlaps its destination, with or without `--force`, and a file or
directory whose name gives no directory name in `.dq/rules` (`...yml`).
`--force` replaces what is in the way, a link itself and never what it points
to. `--symlink` links to the real file, links on the way to it resolved. A rule
reached by several names is added once, under the first of them; a fixture of
a name that is left out is left out with a warning. Fixtures and JSON
schemas are added with their rules, those of `@std` too, so `dq test .dq/rules` tests
the copy. `--symlink` copies a schema, since a rule reads one from its own directory
only; add the set again when it changes.

Everything is staged beside its target and renamed at the end, so a failure
(exit 7 for writing) leaves each file old or new, never missing or cut short,
and says whether anything was replaced. The files are renamed one by one: when
a rule moved from one file to another, a failure between the two renames can
leave it in neither, until the command is run again. Files of the old set that
the new one does not have are kept. Names of the set that are one name on the
destination's file system are refused (exit 6), as is a file that appeared at a
target meanwhile without `--force`. An interrupted run can leave a
`.dq-XXXXXX` directory or file, or the replaced link under `.dq-old-XXXXXX`;
the first is never read as a rule (a warning names a directory) and may be
deleted, as may the second.

`dq explain` resolves `@std/<ns>.<rule>`, `<ns>.<rule>` for a known
namespace, or an exact id among loaded rules; an unknown id exits 6 with
suggestions.

## Fixture tests (`dq test`)

Next to every rule `foo.yml` sits `foo.test.yml`:

```yaml
tests:
  - name: latest tag fires
    input: |
      kind: Pod
      spec: { containers: [ { name: app, image: app:latest } ] }
    # path: k8s/pod.yaml  # optional; where the input pretends to be
    # format: yaml        # optional; see below
    expected:
      violations:
        - rule: k8s.no-latest-tag
          message_contains: "uses :latest"   # optional
          # message_equals: "…"              # optional
          # line: 3                          # optional
          # col: 14                          # optional
  - name: pinned tag is fine
    input: "kind: Pod\nspec: { containers: [ { image: app:1.2 } ] }\n"
    expected:
      violations: []
```

`dq test <dir>` finds every `*.test.yml` recursively, loads the sibling rule,
parses `input`, evaluates it, and compares order-insensitively: a case passes
when every expected violation matches an actual diagnostic (same rule id,
and `message_contains` / `message_equals` / `line` when given) and no actual
diagnostic is left unmatched and no rule raised a jq runtime error on the
input. `input` is read by the format's reader as a file would be, so a
`line` or `col` resolved through `loc.pointer` is the one `dq lint` reports where
that reader records positions. For a rule on text `input` is the text itself. Failures print the missing and the extra diagnostics
and each rule error as `raised: rule=<id> <field>: <jq error>` (a `raised`
list in `-F json` and `-F tap`), so a fixture case catches a rule that
raises even when it expects no violation.

`path` is the path the case is evaluated under: `match.glob` is matched against
it. It is relative, without `..`, and nothing is read there. Without it the
path is the fixture file's own.

```yaml
tests:
  - name: a manifest is checked
    path: k8s/app/pod.yaml
    input: 'kind: Pod'
    expected: { violations: [{ rule: org.pod }] }
  - name: a file outside k8s/ is left alone
    path: other/pod.yaml
    input: 'kind: Pod'
    expected: { violations: [] }
```

`files` takes the place of `input`, `path` and `format` for a rule over
[several files](rule-checks.md#several-files-collect--jq). An ordinary rule checks each
of them on its own. An expected violation may name the `path` it is in:

```yaml
tests:
  - name: a route to a job that is not there
    files:
      - { path: jobs/api.hcl, input: 'job "api" {}' }
      - { path: routes.yml, input: 'routes: [{ job: web }]' }
    expected:
      violations: [{ rule: org.route-has-job, path: routes.yml }]
```

The input is read as `format`, any format dq reads; without it, as the format the name of
`path` implies; else as the first of the rule's `match.format`. A case that would pass
without testing anything is an error (`ERROR`):

- it has no `path`, and a rule that takes its format has a `match.glob` or `match.not`,
  its own or a nested rule's;
- it has a `path`, and no rule of the file takes its format;
- it has neither `path` nor `files`, and a rule of the file is one over several files;
- a source of such a rule got none of the case's `files`.

**A rule nobody saw fire is an error**, `ERROR RULEFILE: rule <id> has no case that
expects a finding`: for every rule below the directory some case has to expect a finding
of it, by its id, or for a composite rule by that of a rule nested in it or
`<id>.parse-failed`. That holds for a rule file without a fixture and for each rule of a
file with several, also when two of them share an id. Below `.dq/rules` every YAML file is
a rule file, as for `lint`, and has to load. Elsewhere it is one whose top, a document or a
list item, is a mapping with `check` or `match` and one more of `id`, `description`,
`severity`, `match` and `check`. Any other YAML is passed over, so `dq test .` works in an
ordinary repository; a warning gives the number of files that do not parse.

The summary line reads `summary: N passed, F failed, E errored,
T total`. `dq test @std/<ns>` runs the fixtures embedded in the binary for one
standard namespace against the embedded rules (labelled
`@std/<ns>/<rule>.test.yml`), and `dq test @std` those of every namespace; an
unknown namespace is `unknown rule @std/<ns>` (exit 6). In a checkout,
`dq test crates/dq-lint/rules/` runs the same fixtures from the source tree;
the `cargo test -p dq-lint` suite runs both.

## Fixes

A rule may carry `fix:` with `ops`, `jq`, or both (at least one; `fix: {}` is
a parse error). `dq fix` applies, per file and in rule order, the fix of every
rule that matches and currently reports at least one violation.

### `fix.ops` (preferred)

A jq expression over the document that must produce **one** value: a JSON
Patch array limited to `add`, `replace`, `remove` (an `EditScript`, see
[ir-and-edit-ops.md](ir-and-edit-ops.md)).
It is applied as a textual edit, so comments and layout survive. On HCL,
XML, INI, dotenv, CSV/TSV and JSON Lines, which have no textual edits, the script changes
the value tree and the file is re-emitted through its writer, as `fix.jq`
does: comments go (XML keeps its own), and an op whose result the writer
cannot hold fails the rule with the writer's error (exit 3).

1. Zero or several outputs, a non-array, or an op outside the subset →
   `FixApply` error (exit 3).
2. An empty script → the rule is already satisfied; skipped.
3. The script is applied to a clone of the document.
4. Idempotency: the ops expression is evaluated again on the result; if it
   yields a non-empty script the rule is not idempotent — the clone is
   discarded and the rule is reported as skipped (non-idempotent).
5. If the bytes did not change, the rule is silently skipped; otherwise the
   result is kept and the rule counted as applied.

An edit the textual writer cannot make in place (`edit_rejected`) or one on a
document that a previous `fix.jq` turned read-only is logged and skipped,
leaving the finding in place.

### `fix.jq` (legacy)

A whole-document jq transform producing exactly one value, which replaces the
document. It is applied only if applying it twice gives the same result
(otherwise skipped with a warning). It re-emits through the format's writer,
so **comments in the re-emitted content are dropped**. On a YAML file the
directives, the `---` line and the comment lines around the content are kept.
After a `fix.jq` the document is value-only, so later `fix.ops` rules on the
same file are skipped (except in a YAML stream, see below). When a rule has
both, `ops` wins and a warning notes that `jq` was shadowed.

`dq fix` refuses `--allow-templates` and `--raw-template-strings` (exit 6)
and otherwise follows the write modes and the bulk driver of the other write
commands: `--check` (exit 1 if a fix would apply), `--diff`, `-i`,
`--backup`, `--parallel`, `--continue-on-error`.

## YAML streams

`lint`, `check` and `fix` treat every document of a multi-document YAML file
as a file of its own: rules match, check, locate and fix one document at a
time, and diagnostics carry the line in the file. A diagnostic with no
position lands at its document's first line; an empty document (`---` and
nothing) reports at its own `---` line. `--doc N` limits the run to one
document.

When fixing a stream:

- `fix.ops` scripts are rebased under `/N` and applied in place; every other
  document and every `---` keep their bytes.
- `fix.jq` re-emits only its own document's content (in the file's line
  ending, CRLF kept); the document's `---` line (with any `!tag` / `&anchor`
  on it, while they still fit), the comment and blank lines before the next
  `---`, and all other documents keep their bytes. The stream stays editable,
  so later `fix.ops` rules still apply.
- Whole-document ops (path `""`): `replace ""` / `add ""` rewrite the
  document through the YAML writer, keeping its `---` line and the comment
  lines around it, and apply like any other op. `remove ""` drops the
  document with its `---` line. It is a `FixApply` error (exit 3) in a
  single-document file, on the last document left in a stream, or when
  another op follows it in the same script.

Plugins run once per document of a stream as well; see
[../plugin-abi.md](../plugin-abi.md).

## Plugins

`--plugins <DIR>` adds sandboxed WASM lint/fix plugins next to the YAML
rules (experimental, behind the `plugins` cargo feature). The contract is in
[../plugin-abi.md](../plugin-abi.md).
