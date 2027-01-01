//! How many files each rule of `dq lint` and `dq check` checked: the counts
//! in the data formats and on stderr under `-v`, and `--require-used`, which
//! fails the run on a rule that checked none.

mod scratch;
mod stopping;

use pretty_assertions::assert_eq;
use scratch::{Run, Scratch};

/// A rule of the given `severity`, `match` and `check.jq`; its message is
/// `m`.
fn rule(id: &str, severity: &str, match_: &str, jq: &str) -> String {
    format!(
        "{{id: {id}, description: d, severity: {severity}, match: {{{match_}}}, \
         check: {{jq: '{jq}', message: m}}}}\n"
    )
}

/// A composite rule that runs `nested` on the items `extract` gives.
fn composite(id: &str, extract: &str, nested: &str) -> String {
    format!(
        "{{id: {id}, description: d, severity: error, match: {{format: yaml}}, \
         check: {{extract: '{extract}', nested: {}, message: outer}}}}\n",
        nested.trim_end()
    )
}

/// The rules, each in a file named after it:
///
/// - `all`, `fires`, `warns` check every YAML file; the last two report the
///   ones with `bad`, as an error and as a warning;
/// - `glob`, `filter`, `format` check none of [`scratch`]'s files: a typo in
///   the glob (`job/` for `jobs/`), one in the filter, an absent format;
/// - `raises` raises where `spec` is a string.
fn rules() -> Vec<(String, String)> {
    [
        ("all", "warn", "format: yaml", "empty"),
        ("fires", "error", "format: yaml", "select(.bad)"),
        ("warns", "warn", "format: yaml", "select(.bad)"),
        ("glob", "warn", "format: yaml, glob: \"job/*.yaml\"", "."),
        (
            "filter",
            "warn",
            "format: yaml, glob: \"jobs/*\", filter: .knd",
            ".",
        ),
        ("format", "warn", "format: [toml, hcl]", "."),
        ("raises", "warn", "format: yaml", ".spec.x | select(.)"),
    ]
    .into_iter()
    .map(|(name, severity, match_, jq)| {
        let id = format!("t.{name}");
        (format!("{name}.yml"), rule(&id, severity, match_, jq))
    })
    .collect()
}

/// [`rules`], three YAML files and a JSON one that are fine for every rule.
fn scratch() -> Scratch {
    let scratch = Scratch::new(&[
        ("a.yaml", "kind: A\n"),
        ("jobs/b.yaml", "kind: B\n"),
        ("jobs/c.yaml", "kind: C\n"),
        ("d.json", "{}\n"),
        ("bad.yaml", "bad: true\n"),
        ("string.yaml", "spec: x\n"),
        ("broken.yaml", "a: [\n"),
    ]);
    for (path, text) in rules() {
        scratch.write(&path, &text);
    }
    scratch
}

/// The four files of [`scratch`] no rule reports anything on.
const FINE: [&str; 4] = ["a.yaml", "jobs/b.yaml", "jobs/c.yaml", "d.json"];

/// `FLAGS lint --rules RULE… FILES`.
fn lint(scratch: &Scratch, flags: &[&str], rules: &[&str], files: &[&str]) -> Run {
    let mut args = [flags, &["lint"]].concat();
    for rule in rules {
        args.extend(["--rules", rule]);
    }
    args.extend(files);
    scratch.run(&args)
}

/// [`lint`] with `-F json` and `--require-used`.
fn lint_used(scratch: &Scratch, rules: &[&str], files: &[&str]) -> Run {
    let files = [&["--require-used"], files].concat();
    lint(scratch, &["-F", "json"], rules, &files)
}

fn report(run: &Run) -> serde_json::Value {
    serde_json::from_str(&run.stdout).unwrap_or_else(|err| panic!("{err}: {run:?}"))
}

/// `(id, files)` of every entry of `rules` in a `-F json` report.
fn counts(run: &Run) -> Vec<(String, u64)> {
    report(run)["rules"]
        .as_array()
        .unwrap_or_else(|| panic!("no rules: {run:?}"))
        .iter()
        .map(|rule| {
            let id = rule["id"].as_str().expect("id").to_owned();
            (id, rule["files"].as_u64().expect("files"))
        })
        .collect()
}

fn counted(expected: &[(&str, u64)]) -> Vec<(String, u64)> {
    let own = |(id, files): &(&str, u64)| ((*id).to_owned(), *files);
    expected.iter().map(own).collect()
}

/// `(path, message)` of every `lint.unused_rule` result of a `-F json`
/// report; the path is `-` when there is none, and has `/` separators.
fn unused(run: &Run) -> Vec<(String, String)> {
    report(run)["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .filter(|found| found["rule_id"] == "lint.unused_rule")
        .map(|found| {
            let path = found.get("path").map_or("-", |p| p.as_str().expect("path"));
            let message = found["message"].as_str().expect("message");
            (path.replace('\\', "/"), message.to_owned())
        })
        .collect()
}

/// The results of [`unused`] for `expected`: `(path, rule id, reason)`.
fn unused_for(expected: &[(&str, &str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(path, id, reason)| {
            let message = format!("rule '{id}' checked no file: {reason}");
            ((*path).to_owned(), message)
        })
        .collect()
}

/// The line on stderr of a rule loaded from `source` that checked no file.
fn unused_line(id: &str, source: &str, reason: &str) -> String {
    format!("ERROR rule checked no file rule_id={id} source={source} reason={reason}\n")
}

/// The run's error for `count` such rules.
fn unused_summary(count: usize) -> String {
    format!("{count} rule(s) checked no file (--require-used)\n")
}

// ---------------------------------------------------------------------------
// The counts
// ---------------------------------------------------------------------------

#[test]
fn every_loaded_rule_is_counted_in_load_order_zeros_included() {
    let scratch = scratch();
    scratch.write(
        "jobs.yml",
        &rule("t.jobs", "warn", "format: yaml, glob: \"jobs/*\"", "empty"),
    );
    scratch.write("json.yml", &rule("t.json", "warn", "format: json", "empty"));
    scratch.write(
        "kind.yml",
        &rule(
            "t.kind",
            "warn",
            "format: yaml, filter: .kind != \"C\"",
            "empty",
        ),
    );
    // A rule that reports a file has checked it as well.
    scratch.write(
        "reports.yml",
        &rule("t.reports", "warn", "format: yaml", "."),
    );
    let expected = [
        ("glob.yml", ("t.glob", 0)),
        ("jobs.yml", ("t.jobs", 2)),
        ("json.yml", ("t.json", 1)),
        ("filter.yml", ("t.filter", 0)),
        ("all.yml", ("t.all", 3)),
        ("kind.yml", ("t.kind", 2)),
        ("reports.yml", ("t.reports", 3)),
        ("format.yml", ("t.format", 0)),
    ];
    let (mut rules, mut entries): (Vec<_>, Vec<_>) = expected.into_iter().unzip();
    for _ in ["as listed", "reversed"] {
        let run = lint(&scratch, &["-F", "json"], &rules, &FINE);
        assert_eq!(counts(&run), counted(&entries));
        assert_eq!((run.code, run.stderr.as_str()), (0, ""));
        rules.reverse();
        entries.reverse();
    }
}

#[test]
fn a_stream_is_one_file_and_doc_counts_the_document_it_keeps() {
    let scratch = scratch();
    scratch.write("stream.yaml", "kind: A\n---\nkind: B\n---\nkind: A\n");
    for kind in ["A", "B", "C"] {
        let filter = format!("format: yaml, filter: .kind == \"{kind}\"");
        scratch.write(
            &format!("{kind}.yml"),
            &rule(&format!("t.{kind}"), "warn", &filter, "empty"),
        );
    }
    let rules = ["all.yml", "A.yml", "B.yml", "C.yml"];
    for (flags, files, [all, a, b, c]) in [
        (&[][..], &["stream.yaml"][..], [1, 1, 1, 0]),
        (&["--doc", "0"], &["stream.yaml"], [1, 1, 0, 0]),
        (&["--doc", "1"], &["stream.yaml"], [1, 0, 1, 0]),
        (&[], &["stream.yaml", "a.yaml"], [2, 2, 1, 0]),
        // `a.yaml` has no document 1: it is skipped, and no file checked.
        (&["--doc", "1"], &["stream.yaml", "a.yaml"], [1, 0, 1, 0]),
    ] {
        let run = lint(&scratch, &[&["-F", "json"], flags].concat(), &rules, files);
        assert_eq!(run.code, 0, "{flags:?} {files:?} {run:?}");
        assert_eq!(
            counts(&run),
            counted(&[("t.all", all), ("t.A", a), ("t.B", b), ("t.C", c)]),
            "{flags:?} {files:?}"
        );
    }
}

/// One document that was checked makes the file checked, whatever the others
/// did; without one the file is not.
#[test]
fn a_stream_counts_when_a_document_beside_one_that_raised_is_checked() {
    let scratch = scratch();
    let (raises, fine) = ("spec: x\n", "spec: {}\n");
    for (documents, files) in [
        ([raises, fine], 1),
        ([fine, raises], 1),
        ([raises, raises], 0),
    ] {
        scratch.write("stream.yaml", &documents.join("---\n"));
        let run = lint(&scratch, &["-F", "json"], &["raises.yml"], &["stream.yaml"]);
        assert_eq!(run.code, 3, "{run:?}");
        assert_eq!(
            counts(&run),
            counted(&[("t.raises", files)]),
            "{documents:?}"
        );
    }
}

#[test]
fn a_file_named_twice_is_one_file() {
    let scratch = scratch();
    for files in [
        &["jobs/b.yaml", "jobs/b.yaml"][..],
        &["jobs/b.yaml", "a.yaml", "jobs/b.yaml"],
        &["jobs/*.yaml", "jobs/b.yaml"],
    ] {
        let run = lint_used(&scratch, &["all.yml", "filter.yml"], files);
        let jobs = if files[0].contains('*') { 2 } else { 1 };
        let all = if files.len() == 3 { 2 } else { jobs };
        assert_eq!(
            counts(&run),
            counted(&[("t.all", all), ("t.filter", 0)]),
            "{files:?}"
        );
        // The number in the message is of files too.
        let reason = format!("match.filter let none of {jobs} file(s) through");
        assert_eq!(
            unused(&run),
            unused_for(&[("filter.yml", "t.filter", &reason)])
        );
    }
}

/// Two spellings of one path are one file, and which comes first decides
/// nothing.
#[test]
fn a_file_under_two_spellings_is_one_file_in_either_order() {
    let scratch = scratch();
    let only = rule(
        "t.b",
        "warn",
        "format: yaml, glob: \"jobs/b.yaml\"",
        "empty",
    );
    scratch.write("b.yml", &only);
    let (mut found, mut expected) = (Vec::new(), Vec::new());
    for spelling in [
        "./jobs/b.yaml",
        "jobs/./b.yaml",
        "jobs//b.yaml",
        "././jobs/b.yaml",
    ] {
        for files in [[spelling, "jobs/b.yaml"], ["jobs/b.yaml", spelling]] {
            let run = lint_used(&scratch, &["b.yml", "all.yml"], &files);
            found.push((files, run.code, counts(&run)));
            expected.push((files, 0, counted(&[("t.b", 1), ("t.all", 1)])));
        }
    }
    assert_eq!(found, expected);
}

/// `match.glob` let the file through; it has no document 1 to check.
#[test]
fn a_file_without_the_document_of_doc_is_not_one_the_glob_missed() {
    let scratch = scratch();
    scratch.write("s.yaml", "kind: A\n---\nkind: B\n");
    let only = rule(
        "t.b",
        "warn",
        "format: yaml, glob: \"jobs/b.yaml\"",
        "empty",
    );
    scratch.write("b.yml", &only);
    for files in [["s.yaml", "jobs/b.yaml"], ["jobs/b.yaml", "s.yaml"]] {
        let args = [&["--doc", "1"], &files[..]].concat();
        let run = lint_used(&scratch, &["b.yml"], &args);
        assert_eq!(run.code, 3, "{files:?}");
        assert_eq!(counts(&run), counted(&[("t.b", 0)]), "{files:?}");
        let results = unused(&run);
        assert_eq!(results.len(), 1, "{files:?} {results:?}");
        let (path, message) = &results[0];
        assert_eq!(path, "b.yml", "{files:?}");
        assert!(
            message.starts_with("rule 't.b' checked no file: ")
                && message.contains("hold no document")
                && !message.contains("match.glob"),
            "{files:?} {message}"
        );
    }
}

/// Every order of `items`.
fn orders<'a>(items: &[&'a str]) -> Vec<Vec<&'a str>> {
    if items.is_empty() {
        return vec![Vec::new()];
    }
    let mut all = Vec::new();
    for (index, first) in items.iter().enumerate() {
        let rest = [&items[..index], &items[index + 1..]].concat();
        for mut order in orders(&rest) {
            order.insert(0, first);
            all.push(order);
        }
    }
    all
}

#[test]
fn the_order_of_the_files_changes_no_count_and_no_result() {
    let scratch = scratch();
    scratch.write("jobs/stream.yaml", "kind: A\n---\nspec: x\n");
    let files = ["jobs/stream.yaml", "string.yaml", "broken.yaml", "d.json"];
    let orders = orders(&files);
    assert_eq!(orders.len(), 24);
    for order in orders {
        let rules = [
            "all.yml",
            "raises.yml",
            "filter.yml",
            "glob.yml",
            "format.yml",
        ];
        let run = lint_used(&scratch, &rules, &order);
        assert_eq!(run.code, 3, "{order:?}");
        assert_eq!(
            counts(&run),
            counted(&[
                ("t.all", 2),
                ("t.raises", 1),
                ("t.filter", 0),
                ("t.glob", 0),
                ("t.format", 0),
            ]),
            "{order:?}"
        );
        assert_eq!(
            unused(&run),
            unused_for(&[
                (
                    "filter.yml",
                    "t.filter",
                    "match.filter let none of 1 file(s) through"
                ),
                (
                    "glob.yml",
                    "t.glob",
                    "match.glob 'job/*.yaml' matched none of the 3 file(s) of its format"
                ),
                (
                    "format.yml",
                    "t.format",
                    "none of the 4 file(s) is of its format (toml, hcl)"
                ),
            ]),
            "{order:?}"
        );
    }
}

/// A Deployment with a pinned image.
const DEPLOYMENT: &str = "kind: Deployment\nspec:\n  template:\n    spec:\n      containers:\n        \
                          - {name: a, image: 'nginx:1.27'}\n";

#[test]
fn std_rules_are_counted_beside_the_local_ones() {
    let scratch = scratch();
    scratch.write("deployment.yaml", DEPLOYMENT);
    let rules = ["all.yml", "@std/k8s", "glob.yml"];
    let run = lint(
        &scratch,
        &["-F", "json"],
        &rules,
        &["deployment.yaml", "a.yaml"],
    );
    let counts = counts(&run);
    let (first, rest) = counts.split_first().expect("rules");
    let (last, std) = rest.split_last().expect("rules");
    assert_eq!(
        [first.clone(), last.clone()].to_vec(),
        counted(&[("t.all", 2), ("t.glob", 0)])
    );
    assert!(std.iter().all(|(id, _)| id.starts_with("k8s.")), "{std:?}");
    for (id, files) in counted(&[("k8s.no-latest-tag", 1), ("k8s.service-no-selector", 0)]) {
        assert!(std.contains(&(id.clone(), files)), "{id} {files}: {std:?}");
    }
}

#[test]
fn a_composite_rule_is_counted_by_its_outer_rule() {
    let scratch = scratch();
    let item = |value: &str| format!("- {{value: \"{value}\", format: json, anchor: /items}}\n");
    let items = |values: &[&str]| {
        let items: String = values.iter().map(|value| item(value)).collect();
        format!("items:\n{items}")
    };
    scratch.write("fine.yaml", &items(&["{}", "{}"]));
    // The nested rule raises on the second item only.
    scratch.write("raises.yaml", &items(&["{}", "1", "{}"]));
    let nested = rule("t.nested", "warn", "format: json", ".x | select(.)");
    scratch.write("outer.yml", &composite("t.outer", ".items", &nested));

    let run = lint_used(&scratch, &["outer.yml"], &["fine.yaml"]);
    assert_eq!((run.code, counts(&run)), (0, counted(&[("t.outer", 1)])));

    let run = lint_used(&scratch, &["outer.yml"], &["raises.yaml"]);
    assert_eq!((run.code, counts(&run)), (3, counted(&[("t.outer", 0)])));
    assert_eq!(unused(&run), []);
    assert!(
        run.stderr.ends_with(
            "1 rule error(s): findings may be missing (--allow-rule-errors to accept)\n"
        )
    );

    let allowed = ["--allow-rule-errors", "raises.yaml"];
    let run = lint_used(&scratch, &["outer.yml"], &allowed);
    assert_eq!((run.code, counts(&run)), (3, counted(&[("t.outer", 0)])));
    assert_eq!(
        unused(&run),
        unused_for(&[(
            "outer.yml",
            "t.outer",
            "it raised on all 1 file(s) it ran on"
        )])
    );
}

/// The log lines of `-v`, one per rule, after the report; and none without
/// it, in any kind of format.
#[test]
fn verbose_prints_the_counts_on_stderr() {
    let scratch = scratch();
    let rules = ["glob.yml", "all.yml"];
    for format in ["console", "json", "sarif", "junit", "tap"] {
        let quiet = lint(&scratch, &["-F", format], &rules, &FINE);
        assert_eq!((quiet.code, quiet.stderr.as_str()), (0, ""), "{format}");
        let verbose = lint(&scratch, &["-v", "-F", format], &rules, &FINE);
        assert_eq!(
            verbose,
            Run {
                stderr: "INFO files checked by rule rule_id=t.glob files=0\n\
                         INFO files checked by rule rule_id=t.all files=3\n"
                    .to_owned(),
                ..quiet
            },
            "{format}"
        );
    }
}

// ---------------------------------------------------------------------------
// Without the flag
// ---------------------------------------------------------------------------

/// A SARIF log with `results`, whose descriptors are `rules`.
fn sarif(rules: &serde_json::Value, results: &serde_json::Value) -> String {
    let log = serde_json::json!({
        "$schema": "https://schemastore.azurewebsites.net/schemas/json/sarif-2.1.0-rtm.5.json",
        "version": "2.1.0",
        "runs": [{
            "tool": { "driver": {
                "name": "dq",
                "version": env!("CARGO_PKG_VERSION"),
                "informationUri": "https://github.com/mazuninky/dq",
                "rules": rules,
            } },
            "results": results,
        }],
    });
    format!("{log:#}\n")
}

#[test]
fn the_formats_that_are_no_data_say_nothing_of_a_rule_that_checked_no_file() {
    let scratch = scratch();
    let none = serde_json::json!([]);
    for (format, stdout) in [
        ("console", "no findings\n".to_owned()),
        ("sarif", sarif(&none, &none)),
        (
            "junit",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites>\n  <testsuite \
             name=\"dq-lint\" tests=\"0\" failures=\"0\" errors=\"0\" skipped=\"0\">\n  \
             </testsuite>\n</testsuites>\n"
                .to_owned(),
        ),
        (
            "tap",
            "TAP version 13\n1..0\n# 0 tests, 0 failures\n".to_owned(),
        ),
    ] {
        let run = lint(&scratch, &["-F", format], &["glob.yml", "all.yml"], &FINE);
        let stderr = String::new();
        assert_eq!(
            run,
            Run {
                code: 0,
                stdout,
                stderr
            },
            "{format}"
        );
    }
}

#[test]
fn a_rule_that_checked_no_file_changes_no_exit_code_without_the_flag() {
    let scratch = scratch();
    let unused = ["glob.yml", "filter.yml", "format.yml"];
    for (rule, flags, code, stderr) in [
        ("all.yml", &[][..], 0, ""),
        (
            "fires.yml",
            &[],
            4,
            "lint reported 1 error-severity diagnostic(s)\n",
        ),
        ("warns.yml", &[], 0, ""),
        (
            "warns.yml",
            &["--strict"],
            1,
            "lint reported 1 warning(s) under --strict\n",
        ),
    ] {
        let rules = [&unused[..], &[rule]].concat();
        for format in ["console", "json", "sarif"] {
            let flags = [flags, &["-F", format]].concat();
            let run = lint(&scratch, &flags, &rules, &["bad.yaml"]);
            assert_eq!(
                (run.code, run.stderr.as_str()),
                (code, stderr),
                "{rule} {flags:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// --require-used
// ---------------------------------------------------------------------------

const GLOB_REASON: &str = "match.glob 'job/*.yaml' matched none of the 3 file(s) of its format";
const FILTER_REASON: &str = "match.filter let none of 2 file(s) through";
const FORMAT_REASON: &str = "none of the 4 file(s) is of its format (toml, hcl)";

#[test]
fn a_rule_that_checked_no_file_fails_the_run_with_the_gate_that_closed_last() {
    let scratch = scratch();
    let rules = ["glob.yml", "all.yml", "filter.yml", "format.yml"];
    let stderr = unused_line("t.glob", "glob.yml", GLOB_REASON)
        + &unused_line("t.filter", "filter.yml", FILTER_REASON)
        + &unused_line("t.format", "format.yml", FORMAT_REASON)
        + &unused_summary(3);
    let files = [&["--require-used"], &FINE[..]].concat();
    let run = lint(&scratch, &["-F", "json"], &rules, &files);
    assert_eq!((run.code, &run.stderr), (3, &stderr));
    assert_eq!(
        unused(&run),
        unused_for(&[
            ("glob.yml", "t.glob", GLOB_REASON),
            ("filter.yml", "t.filter", FILTER_REASON),
            ("format.yml", "t.format", FORMAT_REASON),
        ])
    );
    // The console prints the errors alone: `no findings` would read as
    // "all clear".
    for flags in [&[][..], &["-q"], &["--strict"]] {
        let run = lint(&scratch, flags, &rules, &files);
        let expected = Run {
            code: 3,
            stdout: String::new(),
            stderr: stderr.clone(),
        };
        assert_eq!(run, expected, "{flags:?}");
    }
    // With a finding it prints the finding.
    let files = ["--require-used", "bad.yaml"];
    let run = lint(&scratch, &[], &["fires.yml", "format.yml"], &files);
    assert_eq!(
        run,
        Run {
            code: 3,
            stdout: "bad.yaml:1:1: error: m [t.fires]\n".to_owned(),
            stderr: unused_line(
                "t.format",
                "format.yml",
                "none of the 1 file(s) is of its format (toml, hcl)"
            ) + &unused_summary(1),
        }
    );
}

#[test]
fn a_run_whose_rules_all_checked_a_file_passes_with_the_flag() {
    let scratch = scratch();
    let rules = ["all.yml", "warns.yml"];
    for format in ["console", "json", "sarif", "junit", "tap"] {
        // One of the files is enough.
        let without = lint(&scratch, &["-F", format], &rules, &["d.json", "a.yaml"]);
        let files = ["--require-used", "d.json", "a.yaml"];
        let run = lint(&scratch, &["-F", format], &rules, &files);
        assert_eq!((run.code, run.stderr.as_str()), (0, ""), "{format}");
        assert_eq!(run, without, "{format}");
    }
}

/// What each structured format prints for `format.yml`, which checked no
/// file, beside `all.yml`, which checked one.
#[test]
fn every_structured_format_has_one_result_for_an_unused_rule() {
    let scratch = scratch();
    let reason = "none of the 1 file(s) is of its format (toml, hcl)";
    let message = format!("rule 't.format' checked no file: {reason}");
    let xml = message.replace('\'', "&apos;");
    let printed = [
        (
            "json",
            format!(
                r#"{{
  "diagnostics": [
    {{
      "path": "format.yml",
      "line": 1,
      "col": 1,
      "message": "{message}",
      "severity": "error",
      "rule_id": "lint.unused_rule",
      "references": []
    }}
  ],
  "rules": [
    {{
      "id": "t.all",
      "files": 1
    }},
    {{
      "id": "t.format",
      "files": 0
    }}
  ]
}}
"#
            ),
        ),
        (
            "jsonl",
            format!(
                "{{\"diagnostics\":[{{\"path\":\"format.yml\",\"line\":1,\"col\":1,\
                 \"message\":\"{message}\",\"severity\":\"error\",\
                 \"rule_id\":\"lint.unused_rule\",\"references\":[]}}],\
                 \"rules\":[{{\"id\":\"t.all\",\"files\":1}},{{\"id\":\"t.format\",\"files\":0}}]}}\n"
            ),
        ),
        (
            "yaml",
            format!(
                "diagnostics:\n- path: format.yml\n  line: 1\n  col: 1\n  message: '{}'\n  \
                 severity: error\n  rule_id: lint.unused_rule\n  references: []\nrules:\n\
                 - id: t.all\n  files: 1\n- id: t.format\n  files: 0\n",
                message.replace('\'', "''")
            ),
        ),
        (
            "toml",
            format!(
                "[[diagnostics]]\npath = \"format.yml\"\nline = 1\ncol = 1\nmessage = \"{message}\"\n\
                 severity = \"error\"\nrule_id = \"lint.unused_rule\"\nreferences = []\n\n\
                 [[rules]]\nid = \"t.all\"\nfiles = 1\n\n[[rules]]\nid = \"t.format\"\nfiles = 0\n"
            ),
        ),
        (
            "toon",
            format!(
                "diagnostics[1]:\n  - path: format.yml\n    line: 1\n    col: 1\n    \
                 message: \"{message}\"\n    severity: error\n    rule_id: lint.unused_rule\n    \
                 references: []\nrules[2]{{id,files}}:\n  t.all,1\n  t.format,0\n"
            ),
        ),
        (
            "sarif",
            sarif(
                &serde_json::json!([{
                    "id": "lint.unused_rule",
                    "shortDescription": { "text": "A rule checked no file: its format, glob or \
                        filter let none through, or it raised on every one." },
                }]),
                &serde_json::json!([{
                    "ruleId": "lint.unused_rule",
                    "ruleIndex": 0,
                    "level": "error",
                    "message": { "text": message },
                    "locations": [{ "physicalLocation": {
                        "artifactLocation": { "uri": "format.yml" },
                        "region": { "startLine": 1, "startColumn": 1 },
                    } }],
                }]),
            ),
        ),
        (
            "junit",
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites>\n  <testsuite \
                 name=\"dq-lint\" tests=\"1\" failures=\"1\" errors=\"0\" skipped=\"0\">\n    \
                 <testcase classname=\"format.yml\" name=\"lint.unused_rule\">\n      \
                 <failure type=\"error\" message=\"{xml}\">format.yml:1:1\n{message}</failure>\n    \
                 </testcase>\n  </testsuite>\n</testsuites>\n"
            ),
        ),
        (
            "tap",
            format!(
                "TAP version 13\n1..1\nnot ok 1 - lint.unused_rule: {message}\n  ---\n  \
                 severity: error\n  file: format.yml\n  line: 1\n  col: 1\n  \
                 message: \"{message}\"\n  ...\n# 1 test, 1 failure\n"
            ),
        ),
    ];
    for (format, stdout) in printed {
        for flags in [&[][..], &["-q"], &["--strict"]] {
            let flags = [flags, &["-F", format]].concat();
            let files = ["--require-used", "a.yaml"];
            let run = lint(&scratch, &flags, &["all.yml", "format.yml"], &files);
            assert_eq!(
                run,
                Run {
                    code: 3,
                    stdout: stdout.clone(),
                    stderr: unused_line("t.format", "format.yml", reason) + &unused_summary(1),
                },
                "{flags:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// One reason, one result
// ---------------------------------------------------------------------------

/// The line on stderr of `raises.yml` on `string.yaml`, and the run's error.
const RAISED: &str = "ERROR rule did not run rule_id=t.raises file=string.yaml field=check.jq \
                      error=jq runtime error: cannot index \"x\" with \"x\"\n";
const RAISED_SUMMARY: &str =
    "1 rule error(s): findings may be missing (--allow-rule-errors to accept)\n";

#[test]
fn a_rule_that_raised_is_not_unused_as_well() {
    let scratch = scratch();
    // In the check, and in the filter; alone, and beside a file that the
    // filter keeps out.
    scratch.write(
        "in-filter.yml",
        &rule("t.in-filter", "warn", "format: yaml, filter: .spec.x", "."),
    );
    for (rule, files) in [
        ("raises.yml", &["string.yaml"][..]),
        ("in-filter.yml", &["string.yaml"]),
        ("in-filter.yml", &["string.yaml", "a.yaml"]),
        ("in-filter.yml", &["a.yaml", "string.yaml"]),
    ] {
        let run = lint_used(&scratch, &[rule], files);
        assert_eq!(run.code, 3, "{rule} {files:?}");
        assert_eq!(unused(&run), [], "{rule} {files:?}");
        assert_eq!(counts(&run)[0].1, 0, "{rule} {files:?}");
        assert!(run.stderr.ends_with(RAISED_SUMMARY), "{run:?}");
        assert!(!run.stderr.contains("checked no file"), "{run:?}");
    }
}

#[test]
fn a_rule_that_raised_on_every_file_is_unused_when_rule_errors_are_allowed() {
    let scratch = scratch();
    scratch.write("string2.yaml", "spec: y\n");
    let run = |files: &[&str]| {
        let files = [&["--allow-rule-errors"], files].concat();
        lint_used(&scratch, &["raises.yml"], &files)
    };
    let every = run(&["string.yaml", "d.json", "string2.yaml"]);
    let reason = "it raised on all 2 file(s) it ran on";
    assert_eq!(every.code, 3);
    assert_eq!(
        unused(&every),
        unused_for(&[("raises.yml", "t.raises", reason)])
    );
    let end = unused_line("t.raises", "raises.yml", reason) + &unused_summary(1);
    assert!(every.stderr.ends_with(&end), "{every:?}");

    // It checked the other one.
    let some = run(&["string.yaml", "a.yaml"]);
    assert_eq!((some.code, unused(&some)), (0, Vec::new()));
    assert_eq!(counts(&some), counted(&[("t.raises", 1)]));
}

#[test]
fn a_file_that_does_not_parse_excuses_the_rules_that_are_for_it() {
    let scratch = scratch();
    scratch.write("jobs/broken.yaml", "a: [\n");
    scratch.write("jobs/template.yaml", "a: {{ .x }}\n");
    let rules = ["all.yml", "filter.yml", "glob.yml", "format.yml"];
    let glob = |files: usize| {
        format!("match.glob 'job/*.yaml' matched none of the {files} file(s) of its format")
    };
    let format = |files: usize| format!("none of the {files} file(s) is of its format (toml, hcl)");
    for file in ["jobs/broken.yaml", "jobs/template.yaml"] {
        // `all` and `filter` are for it: whether they check it is not known.
        let run = lint_used(&scratch, &rules, &[file]);
        assert_eq!(run.code, 3, "{file}");
        assert_eq!(counts(&run).iter().map(|c| c.1).sum::<u64>(), 0, "{file}");
        assert_eq!(
            unused(&run),
            unused_for(&[
                ("glob.yml", "t.glob", &glob(1)),
                ("format.yml", "t.format", &format(1)),
            ]),
            "{file}"
        );
        // The filter kept another file out; that says nothing of this one.
        for files in [["jobs/b.yaml", file], [file, "jobs/b.yaml"]] {
            let run = lint_used(&scratch, &["filter.yml"], &files);
            assert_eq!((run.code, unused(&run)), (3, Vec::new()), "{files:?}");
        }
    }
    // One the glob keeps `filter` off does not excuse it.
    for files in [
        ["jobs/b.yaml", "broken.yaml"],
        ["broken.yaml", "jobs/b.yaml"],
    ] {
        let run = lint_used(&scratch, &["filter.yml"], &files);
        let reason = "match.filter let none of 1 file(s) through";
        assert_eq!(run.code, 3, "{files:?}");
        assert_eq!(
            unused(&run),
            unused_for(&[("filter.yml", "t.filter", reason)]),
            "{files:?}"
        );
    }
}

/// The composite's own error is a finding: the run fails on it with exit 4.
#[test]
fn a_composite_rule_whose_extract_failed_is_not_unused_as_well() {
    let scratch = scratch();
    let nested = rule("t.nested", "warn", "format: json", ".");
    for (extract, kind) in [
        (".kind", "composite-extract-not-array"),
        ("empty", "composite-extract-not-array"),
        ("[], []", "composite-extract-not-array"),
        (".kind.x", "composite-error"),
    ] {
        scratch.write("outer.yml", &composite("t.outer", extract, &nested));
        for flags in [&["a.yaml"][..], &["--allow-rule-errors", "a.yaml"]] {
            let run = lint_used(&scratch, &["outer.yml"], flags);
            assert_eq!(
                (run.code, unused(&run)),
                (4, Vec::new()),
                "{extract} {run:?}"
            );
            assert_eq!(counts(&run), counted(&[("t.outer", 0)]), "{extract}");
            let found = &report(&run)["diagnostics"][0]["rule_id"];
            assert_eq!(found, &format!("t.outer.{kind}"), "{extract}");
        }
    }
}

#[test]
fn a_run_that_stopped_before_the_last_file_calls_no_rule_unused() {
    let scratch = scratch();
    // A rule over several files reads the file a sparse checkout left out.
    scratch.write(
        "over.yml",
        "{id: t.over, description: d, severity: error, check: {collect: {all: {match: \
         {format: yaml, glob: 'z/*.yaml'}, jq: .kind}}, jq: empty, message: m}}\n",
    );
    scratch.write("z/z.yaml", "kind: Z\n");
    let dir = scratch.path("");
    stopping::stage(&dir);
    stopping::git(&dir, &["commit", "-q", "-m", "base"]);
    stopping::git(&dir, &["sparse-checkout", "set", "--no-cone", "/*", "!/z/"]);
    let rules = ["glob.yml", "over.yml"];
    let whole = lint_used(&scratch, &rules, &[]);
    assert!(whole.stderr.contains("checked no file"), "{whole:?}");

    stopping::lose(&scratch.path(""), "z/z.yaml");
    let run = lint_used(&scratch, &rules, &[]);

    assert_eq!((run.code, run.stdout.as_str()), (6, ""), "{run:?}");
    assert!(run.stderr.contains("z/z.yaml"), "{run:?}");
    assert!(!run.stderr.contains("checked no file"), "{run:?}");
}

// ---------------------------------------------------------------------------
// Which rules must be used
// ---------------------------------------------------------------------------

#[test]
fn lint_does_not_require_the_std_rules() {
    let scratch = scratch();
    let run = lint_used(&scratch, &["@std/k8s", "all.yml"], &["a.yaml"]);
    assert_eq!((run.code, run.stderr.as_str()), (0, ""));
    assert!(counts(&run).iter().any(|(_, files)| *files == 0), "{run:?}");
    // Nor the ones it loads by itself.
    let all = rule("t.all", "warn", "format: yaml", "empty");
    scratch.write(".dq/rules/all.yml", &all);
    let run = lint_used(&scratch, &[], &["a.yaml"]);
    assert_eq!((run.code, unused(&run)), (0, Vec::new()));
    assert!(counts(&run).iter().any(|(_, files)| *files == 0), "{run:?}");

    // The local rule beside them it does.
    let run = lint_used(&scratch, &["@std/k8s", "glob.yml"], &["a.yaml"]);
    let reason = "match.glob 'job/*.yaml' matched none of the 1 file(s) of its format";
    assert_eq!(run.code, 3);
    assert_eq!(unused(&run), unused_for(&[("glob.yml", "t.glob", reason)]));
}

/// `--require-used` asks for nothing when every rule is of `@std`: the run
/// would pass whatever happened to the user's own rules.
#[test]
fn lint_refuses_the_flag_when_no_rule_outside_std_was_loaded() {
    let scratch = scratch();
    scratch.write("settings.ini", "a = 1\n");
    for (rules, file) in [
        (&[][..], "a.yaml"),
        // No `@std` rule is for this format either.
        (&[], "settings.ini"),
        (&["@std/k8s"], "a.yaml"),
        // Refused before the file is read: it does not parse.
        (&["@std/k8s"], "broken.yaml"),
    ] {
        for flags in [&[][..], &["-q"], &["-F", "json"], &["-F", "sarif"]] {
            let run = lint(&scratch, flags, rules, &["--require-used", file]);
            let what = format!("{flags:?} {rules:?} {file} {run:?}");
            assert_eq!((run.code, run.stdout.as_str()), (6, ""), "{what}");
            for part in ["--require-used", "no rule", "@std"] {
                assert!(run.stderr.contains(part), "{part}: {what}");
            }
            assert!(!run.stderr.contains("parse error"), "{what}");
        }
    }
    // Without the flag such a run is as good as any.
    for (rules, file) in [(&[][..], "settings.ini"), (&["@std/k8s"], "a.yaml")] {
        let run = lint(&scratch, &[], rules, &[file]);
        assert_eq!((run.code, run.stderr.as_str()), (0, ""), "{rules:?} {file}");
    }
}

#[test]
fn check_requires_the_std_rule_the_user_named() {
    let scratch = scratch();
    scratch.write("deployment.yaml", DEPLOYMENT);
    for rule in ["k8s.no-latest-tag", "@std/k8s.no-latest-tag"] {
        let check =
            |rest: &[&str]| scratch.run(&[&["-F", "json", "check", "--rule", rule], rest].concat());
        let run = check(&["--require-used", "a.yaml"]);
        let reason = "match.filter let none of 1 file(s) through";
        assert_eq!(run.code, 3, "{rule}");
        assert_eq!(
            unused(&run),
            unused_for(&[("-", "k8s.no-latest-tag", reason)])
        );
        assert_eq!(counts(&run), counted(&[("k8s.no-latest-tag", 0)]));
        assert_eq!(
            run.stderr,
            format!("ERROR rule checked no file rule_id=k8s.no-latest-tag reason={reason}\n")
                + &unused_summary(1)
        );

        let run = check(&["--require-used", "a.yaml", "deployment.yaml"]);
        assert_eq!((run.code, unused(&run)), (0, Vec::new()), "{rule}");
        assert_eq!(counts(&run), counted(&[("k8s.no-latest-tag", 1)]));
        assert_eq!(check(&["a.yaml"]).code, 0, "{rule}");
    }
}

#[test]
fn fix_has_no_such_flag() {
    let scratch = scratch();
    let run = scratch.run(&["fix", "--require-used", "--rules", "glob.yml", "a.yaml"]);
    assert_eq!((run.code, run.stdout.as_str()), (2, ""));
    let error = "error: unexpected argument '--require-used' found\n";
    assert!(run.stderr.starts_with(error), "{run:?}");
}

// ---------------------------------------------------------------------------
// The run's error
// ---------------------------------------------------------------------------

#[test]
fn the_first_of_parse_error_rule_error_and_unused_rule_is_the_runs_error() {
    let scratch = scratch();
    let parse_error = concat!(
        "parse error in broken.yaml: did not find expected node content, while parsing a flow node\n",
        "  --> broken.yaml:2:1\n",
        "   |\n",
        " 2 |\n",
        "   | ^\n",
    );
    let unused = |files: usize| {
        let reason =
            format!("match.glob 'job/*.yaml' matched none of the {files} file(s) of its format");
        unused_line("t.glob", "glob.yml", &reason)
    };
    let found = "lint reported 1 error-severity diagnostic(s)\n";
    let warned = "lint reported 1 warning(s) under --strict\n";
    let fires = "fires.yml";
    let warns = "warns.yml";
    // Each step leaves out what won the one before it; everything that went
    // wrong is on stderr every time.
    for (rules, files, code, stderr) in [
        (
            &[fires, "raises.yml", "glob.yml"][..],
            &["bad.yaml", "string.yaml", "broken.yaml"][..],
            3,
            RAISED.to_owned() + &unused(3) + parse_error,
        ),
        (
            &[fires, "raises.yml", "glob.yml"],
            &["bad.yaml", "string.yaml"],
            3,
            RAISED.to_owned() + &unused(2) + RAISED_SUMMARY,
        ),
        (
            &[fires, "glob.yml"],
            &["bad.yaml", "string.yaml", "broken.yaml"],
            3,
            unused(3) + parse_error,
        ),
        (
            &[fires, "glob.yml"],
            &["bad.yaml"],
            3,
            unused(1) + &unused_summary(1),
        ),
        (&[fires], &["bad.yaml"], 4, found.to_owned()),
        (
            &[warns, "glob.yml"],
            &["bad.yaml"],
            3,
            unused(1) + &unused_summary(1),
        ),
        (&[warns], &["bad.yaml"], 1, warned.to_owned()),
    ] {
        for flags in [
            &["--strict"][..],
            &["--strict", "-q"],
            &["--strict", "-F", "json"],
        ] {
            let args = [&["--require-used"], files].concat();
            let run = lint(&scratch, flags, rules, &args);
            assert_eq!(
                (run.code, run.stderr),
                (code, stderr.clone()),
                "{flags:?} {rules:?} {files:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Where the result points
// ---------------------------------------------------------------------------

#[test]
fn the_result_is_on_the_rule_file_as_the_run_knows_it() {
    let scratch = scratch();
    let elsewhere = Scratch::new(&[("set/glob.yml", ""), ("one.yml", "")]);
    let glob = rule("t.glob", "warn", "format: yaml, glob: \"job/*.yaml\"", ".");
    scratch.write("set/glob.yml", &glob);
    elsewhere.write("set/glob.yml", &glob);
    elsewhere.write("one.yml", &glob);
    let absolute = |path: &str| {
        elsewhere
            .path(path)
            .to_str()
            .expect("UTF-8 path")
            .to_owned()
    };
    let (file, dir) = (absolute("one.yml"), absolute("set"));
    let reason = "match.glob 'job/*.yaml' matched none of the 1 file(s) of its format";
    let in_dir = absolute("set/glob.yml");
    for (source, at) in [
        ("glob.yml", "glob.yml"),
        ("set/glob.yml", "set/glob.yml"),
        ("set", "set/glob.yml"),
        (&file, &file),
        (&dir, &in_dir),
    ] {
        let path = at.replace('\\', "/");
        let expected = unused_for(&[(&path, "t.glob", reason)]);
        let run = lint_used(&scratch, &[source], &["a.yaml"]);
        assert_eq!((run.code, unused(&run)), (3, expected.clone()), "{source}");
        let args = [
            "-F",
            "json",
            "check",
            "--require-used",
            "--rule",
            source,
            "a.yaml",
        ];
        let run = scratch.run(&args);
        assert_eq!((run.code, unused(&run)), (3, expected), "{source}");
    }
    // The project's own directory, which nobody named.
    scratch.write(".dq/rules/glob.yml", &glob);
    let run = lint_used(&scratch, &[], &["a.yaml"]);
    assert_eq!(
        unused(&run),
        unused_for(&[(".dq/rules/glob.yml", "t.glob", reason)])
    );
}

/// The current directory as the rule source is no part of the path.
#[test]
fn the_result_of_a_rule_from_the_current_directory_is_on_its_file() {
    // The rule is the only YAML file: `--rules .` loads every one as a rule.
    let glob = rule("t.glob", "warn", "format: json, glob: \"job/*.json\"", ".");
    let scratch = Scratch::new(&[("glob.yml", &glob), ("d.json", "{}\n")]);
    let reason = "match.glob 'job/*.json' matched none of the 1 file(s) of its format";
    let (mut found, mut expected) = (Vec::new(), Vec::new());
    for source in [".", "./"] {
        let run = lint_used(&scratch, &[source], &["d.json"]);
        assert_eq!(run.code, 3, "{source}");
        let files = ["--require-used", "d.json"];
        let sarif = lint(&scratch, &["-F", "sarif"], &[source], &files);
        let place = &report(&sarif)["runs"][0]["results"][0]["locations"][0]["physicalLocation"];
        found.push((
            source,
            unused(&run),
            place["artifactLocation"]["uri"].clone(),
        ));
        let result = unused_for(&[("glob.yml", "t.glob", reason)]);
        expected.push((source, result, serde_json::json!("glob.yml")));
    }
    assert_eq!(found, expected);
}

/// `check --inline` with a rule whose glob matches nothing.
fn check_inline(scratch: &Scratch, format: &str) -> Run {
    let inline = rule("t.glob", "warn", "format: yaml, glob: \"job/*.yaml\"", ".");
    let args = ["-F", format, "check", "--require-used", "--inline"];
    scratch.run(&[&args[..], &[&inline, "a.yaml"]].concat())
}

#[test]
fn the_result_of_an_inline_rule_has_no_path() {
    let run = check_inline(&scratch(), "json");
    let reason = "match.glob 'job/*.yaml' matched none of the 1 file(s) of its format";
    assert_eq!(run.code, 3);
    assert_eq!(unused(&run), unused_for(&[("-", "t.glob", reason)]));
    let line = format!("ERROR rule checked no file rule_id=t.glob reason={reason}\n");
    assert_eq!(run.stderr, line + &unused_summary(1));
}

/// An empty `uri` is a reference to the log itself: a result that is in no
/// file has no location.
#[test]
fn the_sarif_result_of_an_inline_rule_has_no_location() {
    let run = check_inline(&scratch(), "sarif");
    let results = &report(&run)["runs"][0]["results"];
    assert_eq!(run.code, 3);
    assert_eq!(results.as_array().map(Vec::len), Some(1), "{results:#}");
    assert_eq!(results[0]["ruleId"], "lint.unused_rule");
    let locations = results[0]["locations"].as_array();
    assert!(locations.is_none_or(Vec::is_empty), "{results:#}");
}
