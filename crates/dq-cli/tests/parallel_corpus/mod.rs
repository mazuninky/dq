//! Files and rules for the tests that compare a run on one thread with runs on
//! several: a few hundred files with a little of everything in them, of very
//! different sizes, so that a later one is often ready before an earlier one.
//! Used by `cli_lint_parallel.rs` and `lint_repository/parallel.rs`.

/// How many files of each run are generated.
pub const FILES: usize = 300;

/// The values of `--parallel` that must print what `--parallel 1` prints;
/// `None` is the flag left out.
pub const PARALLEL: [Option<&str>; 4] = [Some("2"), Some("8"), Some("0"), None];

/// Every rule: path below the rules directory, and text.
pub const RULES: [(&str, &str); 6] = [
    (
        "bad.yml",
        r#"id: t.bad
description: d
severity: error
match: {format: yaml, glob: "**/*.yaml"}
check: {jq: '.items? // [] | to_entries[] | select(.value == "bad") | {n: .key}', message: 'bad {{.n}}'}
loc: {pointer: '"/items/\(.n)"'}
"#,
    ),
    (
        "warn.yml",
        r#"id: t.warn
description: d
severity: warn
match: {format: yaml, glob: "**/*.yaml"}
check: {jq: '.items? // [] | .[] | select(. == "odd")', message: odd}
except:
  - {path: "f/002.yaml", reason: used}
  - {path: "f/000.yaml", reason: never used}
  - {path: "f/**/zz*", reason: a glob that covers nothing}
"#,
    ),
    (
        "raises.yml",
        r#"id: t.raises
description: d
severity: error
match: {format: yaml, glob: "**/*.yaml", filter: 'has("boom")'}
check: {jq: '.boom.x', message: boom}
"#,
    ),
    (
        "cross.yml",
        r#"id: t.cross
description: d
severity: warn
check:
  collect:
    names: {match: {format: yaml}, jq: '.name? // empty'}
  jq: '[.names[]] | group_by(.value)[] | select(length > 1) | .[1]'
  message: 'taken {{ .value }}'
"#,
    ),
    (
        "text.yml",
        r#"id: t.text
description: d
severity: info
check: {pattern: 'TODO[0-9]*', message: 'todo {{ .match }}'}
"#,
    ),
    (
        "stream.yml",
        r#"id: t.pod
description: d
severity: warn
match: {format: yaml, filter: '.kind == "Pod"'}
check: {jq: '.', message: pod}
"#,
    ),
];

/// The text of file `i`.
fn text(i: usize) -> String {
    let body = match i % 12 {
        0 => "items: [good]\n".to_owned(),
        1 => "items: [bad, good, bad]\n".to_owned(),
        2 => "items: [odd]\n".to_owned(),
        3 => "items: [odd, bad]\n# TODO1 TODO2\n".to_owned(),
        4 => "a: [1,\n".to_owned(),
        5 => "boom: text\n".to_owned(),
        6 => format!("name: n{}\n", i % 5),
        7 => "---\nitems: [bad]\n---\nkind: Pod\n---\nitems: [odd]\n".to_owned(),
        8 => "a: {{ .Values.a }}\n".to_owned(),
        9 => "kind: Pod\nname: pod\n".to_owned(),
        10 => "boom: {x: 1}\nitems: [bad]\n".to_owned(),
        _ => format!("items: [good]\n# TODO{i}\n"),
    };
    // A few files are thousands of times the size of the others, and come
    // before many small ones.
    if i % 60 == 13 {
        let filler = "# filler filler filler filler filler filler filler filler\n";
        return format!("{body}{}", filler.repeat(4000));
    }
    body
}

/// The paths and texts of the files, in the order a run takes them.
pub fn files() -> Vec<(String, String)> {
    (0..FILES)
        .map(|i| (format!("f/{i:03}.yaml"), text(i)))
        .collect()
}

/// A file of [`files`] no run can read, where the system lets a file be so.
pub const UNREADABLE: &str = "f/100.yaml";
