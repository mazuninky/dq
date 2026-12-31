//! Lint rules over several files: `check.collect` gathers facts from every
//! document, `check.jq` runs once over all of them. What such a rule reports
//! and where, when it does not run, what its schema refuses, and how the
//! other commands treat it.

mod over_files;
mod scratch;

use over_files::{DANGLING, DANGLING_MESSAGE, over, plain, report, text};
use pretty_assertions::assert_eq;
use scratch::{Run, Scratch};

// ---------------------------------------------------------------------------
// Rules
// ---------------------------------------------------------------------------

/// The names of the jobs that HCL files define.
const JOBS: (&str, &str) = (
    "declared",
    r#"match: {format: hcl, glob: "jobs/**"}, jq: '.job // {} | keys[]', pointer: '"/job/" + .'"#,
);

/// The routes of `routes.yml`, each with the job it leads to.
const ROUTES: (&str, &str) = (
    "wanted",
    r#"match: {format: yaml, glob: "routes.yml"}, jq: '.routes // [] | to_entries[] | {idx: .key, job: .value.job}', pointer: '"/routes/\(.idx)/job"'"#,
);

fn dangling(severity: &str) -> String {
    over(
        "t.cross",
        severity,
        &[JOBS, ROUTES],
        DANGLING,
        DANGLING_MESSAGE,
    )
}

/// The `n` of every YAML document.
const EACH_N: &str = r#"match: {format: yaml}, jq: '.n // empty'"#;

/// A rule that reports every `n` of every YAML file.
fn every_n(severity: &str) -> String {
    over(
        "t.cross",
        severity,
        &[("wanted", EACH_N)],
        ".wanted[]",
        "{{ .value }}",
    )
}

/// The rule that reports a name in the `names` of two documents, on the
/// second.
fn taken() -> String {
    over(
        "t.cross",
        "error",
        &[(
            "wanted",
            r#"match: {format: yaml}, jq: '.names // [] | to_entries[] | {i: .key, name: .value}', pointer: '"/names/\(.i)"'"#,
        )],
        "[.wanted[]] | group_by(.value.name)[] | select(length > 1) | .[1]",
        "'{{ .value.name }}' is taken",
    )
}

// ---------------------------------------------------------------------------
// Runs and reports
// ---------------------------------------------------------------------------

/// `FLAGS lint --rules RULE… FILES`.
fn lint(scratch: &Scratch, flags: &[&str], rules: &[&str], files: &[&str]) -> Run {
    let mut args = [flags, &["lint"]].concat();
    for rule in rules {
        args.extend(["--rules", rule]);
    }
    args.extend(files);
    scratch.run(&args)
}

/// [`lint`] with `-F json`.
fn lint_json(scratch: &Scratch, rules: &[&str], files: &[&str]) -> Run {
    lint(scratch, &["-F", "json"], rules, files)
}

/// One diagnostic: `(rule id, path, line, col, message)`.
type Found = (String, String, u64, u64, String);

fn found(run: &Run) -> Vec<Found> {
    report(run)["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            (
                text(&d["rule_id"]),
                text(&d["path"]),
                d["line"].as_u64().unwrap_or(0),
                d["col"].as_u64().unwrap_or(0),
                d["message"].as_str().unwrap_or("-").to_owned(),
            )
        })
        .collect()
}

/// The [`found`] of rule `id`.
fn found_of(run: &Run, id: &str) -> Vec<Found> {
    found(run).into_iter().filter(|f| f.0 == id).collect()
}

fn at(rule: &str, path: &str, line: u64, col: u64, message: &str) -> Found {
    (
        rule.to_owned(),
        path.to_owned(),
        line,
        col,
        message.to_owned(),
    )
}

/// `rules` of a `-F json` report as `(id, files)`.
fn counts(run: &Run) -> Vec<(String, u64)> {
    report(run)["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| (text(&r["id"]), r["files"].as_u64().unwrap_or(u64::MAX)))
        .collect()
}

fn counted(expected: &[(&str, u64)]) -> Vec<(String, u64)> {
    expected
        .iter()
        .map(|(id, files)| ((*id).to_owned(), *files))
        .collect()
}

/// Whether a line of stderr holds every one of `parts`.
fn has_line(run: &Run, parts: &[&str]) -> bool {
    run.stderr
        .lines()
        .any(|line| parts.iter().all(|part| line.contains(part)))
}

// ---------------------------------------------------------------------------
// What is reported, and where
// ---------------------------------------------------------------------------

/// Jobs `build` and `test` in HCL, and routes in YAML.
fn jobs_and_routes(second_route: &str) -> Scratch {
    let routes = format!("routes:\n  - job: build\n  - path: /x\n    job: {second_route}\n");
    Scratch::new(&[
        ("r.yml", &dangling("error")),
        ("jobs/a.hcl", "job \"build\" {\n  image = \"a\"\n}\n"),
        ("jobs/b.hcl", "job \"test\" {}\n"),
        ("routes.yml", &routes),
    ])
}

#[test]
fn a_reference_that_leads_nowhere_is_reported_where_it_stands() {
    let files = ["jobs/a.hcl", "jobs/b.hcl", "routes.yml"];
    let message = "route leads to 'deploy', which no job file defines";

    let run = lint_json(&jobs_and_routes("deploy"), &["r.yml"], &files);
    assert_eq!(
        (run.code, found(&run)),
        (4, vec![at("t.cross", "routes.yml", 4, 10, message)]),
        "{run:?}"
    );

    let run = lint_json(&jobs_and_routes("test"), &["r.yml"], &files);
    assert_eq!(
        (run.code, found(&run), counts(&run)),
        (0, vec![], counted(&[("t.cross", 3)])),
        "{run:?}"
    );
}

#[test]
fn the_report_depends_on_neither_the_order_of_the_files_nor_one_named_twice() {
    let scratch = Scratch::new(&[
        ("r.yml", &taken()),
        ("a.yaml", "names:\n  - x\n  - only-a\n"),
        ("b.yaml", "names:\n  - y\n  - x\n"),
        ("c.yaml", "names:\n  - z\n  - y\n"),
    ]);
    let expected = vec![
        at("t.cross", "b.yaml", 3, 5, "'x' is taken"),
        at("t.cross", "c.yaml", 3, 5, "'y' is taken"),
    ];
    let first = lint_json(&scratch, &["r.yml"], &["a.yaml", "b.yaml", "c.yaml"]);
    assert_eq!((first.code, found(&first)), (4, expected), "{first:?}");
    for files in [
        ["a.yaml", "c.yaml", "b.yaml"],
        ["b.yaml", "a.yaml", "c.yaml"],
        ["b.yaml", "c.yaml", "a.yaml"],
        ["c.yaml", "a.yaml", "b.yaml"],
        ["c.yaml", "b.yaml", "a.yaml"],
    ] {
        let run = lint_json(&scratch, &["r.yml"], &files);
        assert_eq!(run, first, "{files:?}");
    }

    // The paths are ordered without their leading `./`, and the finding is
    // under the name the run used.
    let run = lint_json(&scratch, &["r.yml"], &["./b.yaml", "a.yaml"]);
    assert_eq!(
        (run.code, found(&run)),
        (4, vec![at("t.cross", "./b.yaml", 3, 5, "'x' is taken")]),
        "{run:?}"
    );

    // One file under two names gives its facts once.
    let run = lint_json(&scratch, &["r.yml"], &["a.yaml", "./a.yaml"]);
    assert_eq!(
        (run.code, found(&run), counts(&run)),
        (0, vec![], counted(&[("t.cross", 1)])),
        "{run:?}"
    );
    let run = lint_json(&scratch, &["r.yml"], &["a.yaml", "./a.yaml", "b.yaml"]);
    assert_eq!(
        (run.code, found(&run)),
        (4, vec![at("t.cross", "b.yaml", 3, 5, "'x' is taken")]),
        "{run:?}"
    );
}

#[test]
fn dir_groups_the_facts_of_a_directory() {
    let rule = over(
        "t.cross",
        "error",
        &[("wanted", EACH_N)],
        "[.wanted[]] | group_by(.dir)[] | {file: .[0].file, dir: .[0].dir, \
         first: .[0].file, n: length}",
        "{{ .dir }} holds {{ .n }}, first {{ .first }}",
    );
    let scratch = Scratch::new(&[
        ("r.yml", &rule),
        ("a.yaml", "n: 1\n"),
        ("x/a.yaml", "n: 2\n"),
        ("x/b.yaml", "n: 3\n"),
        ("y/z/c.yaml", "n: 4\n"),
    ]);
    let files = ["y/z/c.yaml", "x/b.yaml", "a.yaml", "./x/a.yaml"];
    let run = lint_json(&scratch, &["r.yml"], &files);
    assert_eq!(
        (run.code, found(&run)),
        (
            4,
            vec![
                at("t.cross", "a.yaml", 1, 1, ". holds 1, first a.yaml"),
                at("t.cross", "./x/a.yaml", 1, 1, "x holds 2, first x/a.yaml"),
                at(
                    "t.cross",
                    "y/z/c.yaml",
                    1,
                    1,
                    "y/z holds 1, first y/z/c.yaml"
                ),
            ]
        ),
        "{run:?}"
    );
}

#[test]
fn a_fact_without_a_pointer_stands_at_the_start_of_its_document() {
    let scratch = Scratch::new(&[
        ("r.yml", &every_n("error")),
        ("s.yaml", "# c\nn: a\n---\n# c\n\nn: b\n"),
    ]);
    let run = lint_json(&scratch, &["r.yml"], &["s.yaml"]);
    assert_eq!(
        (run.code, found(&run)),
        (
            4,
            vec![
                at("t.cross", "s.yaml", 2, 1, "a"),
                at("t.cross", "s.yaml", 6, 1, "b"),
            ]
        ),
        "{run:?}"
    );
}

#[test]
fn a_pointer_that_raises_leaves_the_finding_at_the_start_of_its_document() {
    let source = format!("{EACH_N}, pointer: 'error(\"boom\")'");
    let rule = over(
        "t.cross",
        "error",
        &[("wanted", &source)],
        ".wanted[]",
        "{{ .value }}",
    );
    let scratch = Scratch::new(&[("r.yml", &rule), ("a.yaml", "# c\nn: a\n")]);
    let run = lint_json(&scratch, &["r.yml"], &["a.yaml"]);
    assert_eq!(
        (run.code, found(&run)),
        (4, vec![at("t.cross", "a.yaml", 1, 1, "a")]),
        "{run:?}"
    );
}

#[test]
fn a_violation_with_only_a_file_stands_at_its_start() {
    let rule = over(
        "t.cross",
        "error",
        &[("wanted", r#"match: {format: yaml, glob: "in/*"}, jq: '.n'"#)],
        r#"{file: .wanted[0].file}, {file: "other/o.yaml"}"#,
        "m",
    );
    // `other/o.yaml` is a file of the run that gives the rule no fact.
    let scratch = Scratch::new(&[
        ("r.yml", &rule),
        ("in/a.yaml", "# c\n\nn: a\n"),
        ("other/o.yaml", "# c\nk: 1\n"),
    ]);
    let run = lint_json(&scratch, &["r.yml"], &["in/a.yaml", "other/o.yaml"]);
    assert_eq!(
        (run.code, found(&run)),
        (
            4,
            vec![
                at("t.cross", "in/a.yaml", 1, 1, "m"),
                at("t.cross", "other/o.yaml", 1, 1, "m"),
            ]
        ),
        "{run:?}"
    );
}

#[test]
fn a_violation_that_points_nowhere_and_a_check_that_raises_are_rule_errors() {
    // `other.yaml` is there, but the run does not name it.
    for (jq, needle) in [
        (r#""text""#, "check.jq"),
        ("[.wanted[0]]", "check.jq"),
        ("{}", "check.jq"),
        ("{line: 1, col: 1}", "check.jq"),
        (r#"{file: "nope.yaml"}"#, "check.jq"),
        (r#"{file: "other.yaml"}"#, "check.jq"),
        (r#"error("boom")"#, "boom"),
    ] {
        let rule = over("t.cross", "warn", &[("wanted", EACH_N)], jq, "m");
        let scratch = Scratch::new(&[
            ("r.yml", &rule),
            ("a.yaml", "n: a\n"),
            ("other.yaml", "n: b\n"),
        ]);
        let run = lint_json(&scratch, &["r.yml"], &["a.yaml"]);
        let found = found(&run);
        let ids: Vec<&str> = found.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(
            (run.code, ids),
            (3, vec!["lint.rule_error"]),
            "{jq} {run:?}"
        );
        let message = &found[0].4;
        assert!(
            message.contains("t.cross") && message.contains(needle),
            "{jq} {message}"
        );
        assert!(has_line(&run, &["t.cross", needle]), "{jq} {run:?}");
    }
}

#[test]
fn a_raise_of_the_check_is_placed_at_the_rule_file() {
    let rule = over(
        "t.cross",
        "warn",
        &[("wanted", EACH_N)],
        r#"error("boom")"#,
        "m",
    );
    let scratch = Scratch::new(&[("r.yml", &rule), ("a.yaml", "n: a\n")]);
    let run = lint_json(&scratch, &["r.yml"], &["a.yaml"]);
    let places: Vec<(String, String, u64, u64)> = found(&run)
        .into_iter()
        .map(|f| (f.0, f.1, f.2, f.3))
        .collect();
    assert_eq!(
        (run.code, places),
        (
            3,
            vec![("lint.rule_error".to_owned(), "r.yml".to_owned(), 1, 1)]
        ),
        "{run:?}"
    );
}

// ---------------------------------------------------------------------------
// When the rule does not run
// ---------------------------------------------------------------------------

#[test]
fn a_rule_with_a_source_that_got_no_file_does_not_run() {
    let wanted = ("wanted", r#"match: {format: yaml}, jq: '.n'"#);
    for (declared, gate) in [
        (r#"match: {format: hcl}, jq: '.'"#, "format"),
        (
            r#"match: {format: yaml, glob: "defz/*"}, jq: '.'"#,
            "match.glob",
        ),
        (
            r#"match: {format: yaml, filter: '.nope'}, jq: '.'"#,
            "match.filter",
        ),
    ] {
        let rule = over(
            "t.cross",
            "warn",
            &[("declared", declared), wanted],
            ".wanted[]",
            "m",
        );
        let scratch = Scratch::new(&[("r.yml", &rule), ("defs/a.yaml", "n: a\n")]);
        let files = ["defs/a.yaml"];

        let run = lint_json(&scratch, &["r.yml"], &files);
        assert_eq!(
            (run.code, found(&run), counts(&run), run.stderr.as_str()),
            (0, vec![], counted(&[("t.cross", 0)]), ""),
            "{gate} {run:?}"
        );

        let run = lint(&scratch, &["-v", "-F", "json"], &["r.yml"], &files);
        assert_eq!(run.code, 0, "{gate} {run:?}");
        // The reason is printed as it is, not as a quoted string.
        let parts = ["INFO", "t.cross", "reason=source 'declared': ", gate];
        assert!(has_line(&run, &parts), "{gate} {run:?}");

        let args = ["--require-used", "defs/a.yaml"];
        let run = lint_json(&scratch, &["r.yml"], &args);
        let found = found(&run);
        let places: Vec<(&str, &str)> =
            found.iter().map(|f| (f.0.as_str(), f.1.as_str())).collect();
        assert_eq!(
            (run.code, places),
            (3, vec![("lint.unused_rule", "r.yml")]),
            "{gate} {run:?}"
        );
        let message = &found[0].4;
        assert!(
            message.contains("t.cross")
                && message.contains("source 'declared'")
                && message.contains(gate)
                && !message.contains("'wanted'"),
            "{gate} {message}"
        );
        assert_eq!(
            message.contains("match."),
            gate.starts_with("match."),
            "{gate} {message}"
        );
    }
}

#[test]
fn require_used_passes_a_rule_whose_sources_all_got_a_file() {
    let scratch = jobs_and_routes("test");
    let args = ["--require-used", "jobs/a.hcl", "jobs/b.hcl", "routes.yml"];
    let run = lint_json(&scratch, &["r.yml"], &args);
    assert_eq!(
        (run.code, found(&run), counts(&run)),
        (0, vec![], counted(&[("t.cross", 3)])),
        "{run:?}"
    );
}

/// A rule with the source `declared` of `good.yaml` and `bad.yaml`, keys
/// added by `extra`, beside `wanted`; and an ordinary rule that reports
/// `o.yaml`. Its `check.jq` reports every `wanted` fact.
fn partial(declared: &str, bad: &str) -> Scratch {
    let declared = format!("match: {{format: yaml, glob: 'def/*'{declared}");
    let rule = over(
        "t.cross",
        "warn",
        &[
            ("declared", &declared),
            (
                "wanted",
                r#"match: {format: yaml, glob: "use/*"}, jq: '.n'"#,
            ),
        ],
        ".wanted[]",
        "m",
    );
    Scratch::new(&[
        ("r.yml", &rule),
        ("plain.yml", &plain("t.plain", "warn", "select(.ordinary)")),
        ("def/good.yaml", "n: good\n"),
        ("def/bad.yaml", bad),
        ("use/u.yaml", "n: a\n"),
        ("o.yaml", "ordinary: true\n"),
    ])
}

const PARTIAL_FILES: [&str; 4] = ["def/good.yaml", "def/bad.yaml", "use/u.yaml", "o.yaml"];

#[test]
fn a_rule_does_not_report_from_a_part_of_its_facts() {
    let ordinary = at("t.plain", "o.yaml", 1, 1, "m");

    // A file that does not parse.
    let scratch = partial("}, jq: '.n'", "n: [\n");
    for flags in [&[][..], &["--allow-rule-errors"]] {
        let files = [flags, &PARTIAL_FILES].concat();
        let run = lint_json(&scratch, &["r.yml", "plain.yml"], &files);
        // The file that does not parse has a result of its own.
        let mut places: Vec<(String, String)> =
            found(&run).into_iter().map(|f| (f.0, f.1)).collect();
        places.sort_by(|a, b| b.0.cmp(&a.0));
        let expected = [("t.plain", "o.yaml"), ("lint.parse", "def/bad.yaml")]
            .map(|(id, path)| (id.to_owned(), path.to_owned()));
        assert_eq!(
            (run.code, places, counts(&run)),
            (
                3,
                expected.to_vec(),
                counted(&[("t.cross", 0), ("t.plain", 3)])
            ),
            "{run:?}"
        );
        let warning = [
            "WARN",
            "did not run: a file it needs does not parse",
            "t.cross",
            "def/bad.yaml",
        ];
        assert!(has_line(&run, &warning), "{flags:?} {run:?}");
    }

    // A source whose `jq`, or whose `filter`, raises on a file. The error line
    // of the run names the file; only without one does a warning.
    let made_it_raise = "a file it needs made it raise";
    for declared in ["}, jq: '.n.x'", ", filter: '.n.x'}, jq: '.n'"] {
        let scratch = partial(declared, "n: text\n");
        // `good.yaml` has an `n` the expression can index.
        scratch.write("def/good.yaml", "n: {x: good}\n");
        let run = lint_json(&scratch, &["r.yml", "plain.yml"], &PARTIAL_FILES);
        let ids: Vec<(String, String)> = found(&run).into_iter().map(|f| (f.0, f.1)).collect();
        let expected = [("t.plain", "o.yaml"), ("lint.rule_error", "def/bad.yaml")]
            .map(|(id, path)| (id.to_owned(), path.to_owned()));
        let mut sorted = ids.clone();
        sorted.sort_by(|a, b| b.0.cmp(&a.0));
        assert_eq!(
            (run.code, sorted),
            (3, expected.to_vec()),
            "{declared} {run:?}"
        );
        let error = ["ERROR", "t.cross", "def/bad.yaml"];
        assert!(has_line(&run, &error), "{declared} {run:?}");
        assert!(!run.stderr.contains(made_it_raise), "{declared} {run:?}");

        let args = ["--allow-rule-errors", "def/good.yaml", "def/bad.yaml"];
        let args = [&args[..], &["use/u.yaml", "o.yaml"]].concat();
        let run = lint_json(&scratch, &["r.yml", "plain.yml"], &args);
        assert_eq!(
            (run.code, found(&run)),
            (0, vec![ordinary.clone()]),
            "{declared} {run:?}"
        );
        assert_eq!(counts(&run)[0], ("t.cross".to_owned(), 0), "{declared}");
        let warning = ["WARN", made_it_raise, "t.cross", "def/bad.yaml"];
        assert!(has_line(&run, &warning), "{declared} {run:?}");
    }
}

/// The pair of the test above: a file no source asks for takes nothing from
/// the rule.
#[test]
fn a_broken_file_outside_every_glob_leaves_the_rule_running() {
    let scratch = partial("}, jq: '.n'", "n: b\n");
    scratch.write("else/broken.yaml", "n: [\n");
    let files = [&PARTIAL_FILES[..], &["else/broken.yaml"]].concat();
    let run = lint_json(&scratch, &["r.yml", "plain.yml"], &files);
    assert_eq!(
        (run.code, found_of(&run, "t.cross")),
        (3, vec![at("t.cross", "use/u.yaml", 1, 1, "m")]),
        "{run:?}"
    );
}

// ---------------------------------------------------------------------------
// The counter, the order, streams
// ---------------------------------------------------------------------------

#[test]
fn a_rule_counts_each_file_that_gave_a_document_to_a_source_once() {
    let rule = over(
        "t.cross",
        "warn",
        &[
            (
                "declared",
                r#"match: {format: yaml, glob: "*.yaml"}, jq: 'empty'"#,
            ),
            (
                "wanted",
                r#"match: {format: yaml, glob: "a*"}, jq: 'empty'"#,
            ),
        ],
        "empty",
        "m",
    );
    let scratch = Scratch::new(&[
        ("r.yml", &rule),
        // Both sources, two documents.
        ("a.yaml", "k: 1\n---\nk: 2\n"),
        // One source.
        ("b.yaml", "k: 1\n"),
        // None.
        ("c.json", "{}\n"),
    ]);
    let files = ["a.yaml", "b.yaml", "c.json", "./a.yaml"];
    let run = lint_json(&scratch, &["r.yml"], &files);
    assert_eq!(
        (run.code, found(&run), counts(&run)),
        (0, vec![], counted(&[("t.cross", 2)])),
        "{run:?}"
    );
}

#[test]
fn findings_over_files_follow_the_ordinary_ones_in_rule_order_and_jq_order() {
    let cross = |id: &str| {
        over(
            id,
            "warn",
            &[("wanted", EACH_N)],
            ".wanted | reverse | .[]",
            "{{ .value }}",
        )
    };
    let scratch = Scratch::new(&[
        ("x.yml", &cross("t.x")),
        ("b.yml", &plain("t.b", "warn", ".")),
        ("a.yml", &cross("t.a")),
        ("d.yml", &plain("t.d", "warn", ".")),
        ("1.yaml", "n: one\n"),
        ("2.yaml", "n: two\n"),
    ]);
    let rules = ["x.yml", "b.yml", "a.yml", "d.yml"];
    let run = lint_json(&scratch, &rules, &["1.yaml", "2.yaml"]);
    let got: Vec<(String, String)> = found(&run).into_iter().map(|f| (f.0, f.1)).collect();
    let expected = [
        ("t.b", "1.yaml"),
        ("t.d", "1.yaml"),
        ("t.b", "2.yaml"),
        ("t.d", "2.yaml"),
        ("t.x", "2.yaml"),
        ("t.x", "1.yaml"),
        ("t.a", "2.yaml"),
        ("t.a", "1.yaml"),
    ]
    .map(|(id, path)| (id.to_owned(), path.to_owned()));
    assert_eq!((run.code, got), (0, expected.to_vec()), "{run:?}");
}

#[test]
fn a_stream_gives_the_facts_of_every_document_and_doc_those_of_one() {
    let scratch = Scratch::new(&[
        ("r.yml", &every_n("error")),
        ("a.yaml", "n: a\n---\nn: b\n"),
        ("b.yaml", "n: c\n---\nn: d\n"),
    ]);
    let all = [
        ("a.yaml", 1, "a"),
        ("a.yaml", 3, "b"),
        ("b.yaml", 1, "c"),
        ("b.yaml", 3, "d"),
    ];
    for (flags, expected) in [(&[][..], &all[..]), (&["--doc", "0"], &[all[0], all[2]])] {
        let flags = [&["-F", "json"], flags].concat();
        let run = lint(&scratch, &flags, &["r.yml"], &["b.yaml", "a.yaml"]);
        let expected: Vec<Found> = expected
            .iter()
            .map(|(path, line, message)| at("t.cross", path, *line, 1, message))
            .collect();
        assert_eq!((run.code, found(&run)), (4, expected), "{flags:?} {run:?}");
    }
}

#[test]
fn doc_keeps_one_document_of_a_stream_and_of_a_file_beside_it() {
    let scratch = Scratch::new(&[
        ("r.yml", &every_n("error")),
        ("s.yaml", "n: a\n---\nn: b\n"),
        ("o.yaml", "n: c\n"),
    ]);
    // `o.yaml` has no document 1.
    for (doc, expected, files) in [
        (
            "0",
            vec![
                at("t.cross", "o.yaml", 1, 1, "c"),
                at("t.cross", "s.yaml", 1, 1, "a"),
            ],
            2,
        ),
        ("1", vec![at("t.cross", "s.yaml", 3, 1, "b")], 1),
    ] {
        let flags = ["--doc", doc, "-F", "json"];
        let run = lint(&scratch, &flags, &["r.yml"], &["s.yaml", "o.yaml"]);
        assert_eq!(
            (run.code, found(&run), counts(&run)),
            (4, expected, counted(&[("t.cross", files)])),
            "--doc {doc} {run:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// `except`
// ---------------------------------------------------------------------------

/// `rule` with `entries` as its `except` list.
fn excepting(rule: &str, entries: &str) -> String {
    format!("{rule}except: [{entries}]\n")
}

/// The findings under `suppressed`, each with its reason.
fn suppressed(run: &Run) -> Vec<(Found, String)> {
    report(run)["suppressed"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let finding = at(
                &text(&d["rule_id"]),
                &text(&d["path"]),
                d["line"].as_u64().unwrap_or(0),
                d["col"].as_u64().unwrap_or(0),
                d["message"].as_str().unwrap_or("-"),
            );
            (finding, text(&d["reason"]))
        })
        .collect()
}

#[test]
fn except_covers_a_finding_by_its_file_and_by_its_violation_value() {
    let a = at("t.cross", "a.yaml", 1, 1, "a");
    let b = at("t.cross", "b.yaml", 1, 1, "b");
    for (entry, code, kept, covered) in [
        ("{path: a.yaml, reason: r}", 4, vec![&b], vec![&a]),
        (
            "{where: '.value == \"b\"', reason: r}",
            4,
            vec![&a],
            vec![&b],
        ),
        (
            "{where: '.file == \"b.yaml\" and .line == 1', reason: r}",
            4,
            vec![&a],
            vec![&b],
        ),
        ("{path: '*.yaml', reason: r}", 0, vec![], vec![&a, &b]),
    ] {
        let rule = excepting(&every_n("error"), entry);
        let scratch = Scratch::new(&[("r.yml", &rule), ("a.yaml", "n: a\n"), ("b.yaml", "n: b\n")]);
        let run = lint_json(&scratch, &["r.yml"], &["a.yaml", "b.yaml"]);
        let kept: Vec<Found> = kept.into_iter().cloned().collect();
        let covered: Vec<(Found, String)> = covered
            .into_iter()
            .map(|finding| (finding.clone(), "r".to_owned()))
            .collect();
        assert_eq!(
            (run.code, found(&run), suppressed(&run)),
            (code, kept, covered),
            "{entry} {run:?}"
        );
    }
}

#[test]
fn an_except_path_that_covers_nothing_is_unused_only_when_the_rule_saw_the_file() {
    let entry = "{path: a.yaml, reason: long gone}";
    let files = [("a.yaml", "k: 1\n"), ("b.yaml", "n: b\n")];

    // The rule ran, and `a.yaml` gave it a document without a finding.
    let scratch = Scratch::new(&files);
    scratch.write("r.yml", &excepting(&every_n("warn"), entry));
    let run = lint_json(&scratch, &["r.yml"], &["a.yaml", "b.yaml"]);
    let results = found(&run);
    let places: Vec<(&str, &str)> = results
        .iter()
        .map(|f| (f.0.as_str(), f.1.as_str()))
        .collect();
    assert_eq!(
        (run.code, places),
        (
            3,
            vec![("t.cross", "b.yaml"), ("lint.unused_exception", "r.yml")]
        ),
        "{run:?}"
    );
    for word in ["t.cross", "#1", "a.yaml", "long gone"] {
        assert!(results[1].4.contains(word), "no {word:?}: {run:?}");
    }

    // The run does not name the file.
    let run = lint_json(&scratch, &["r.yml"], &["b.yaml"]);
    assert_eq!(
        (run.code, found(&run)),
        (0, vec![at("t.cross", "b.yaml", 1, 1, "b")]),
        "{run:?}"
    );

    // The rule did not run: its source `declared` got no file.
    let rule = over(
        "t.cross",
        "warn",
        &[
            ("declared", "match: {format: hcl}, jq: 'empty'"),
            ("wanted", EACH_N),
        ],
        ".wanted[]",
        "{{ .value }}",
    );
    scratch.write("r.yml", &excepting(&rule, entry));
    let run = lint_json(&scratch, &["r.yml"], &["a.yaml", "b.yaml"]);
    assert_eq!(
        (run.code, found(&run), counts(&run)),
        (0, vec![], counted(&[("t.cross", 0)])),
        "{run:?}"
    );
}

#[test]
fn a_rule_that_did_not_run_leaves_a_clean_report_in_every_format() {
    let rule = over(
        "t.cross",
        "error",
        &[
            ("declared", "match: {format: hcl}, jq: 'empty'"),
            ("wanted", EACH_N),
        ],
        ".wanted[]",
        "name {{ .value }}",
    );
    // An ordinary rule that finds nothing prints the report to expect. The
    // console alone tells that no rule checked a file.
    let clean = plain("t.cross", "error", "empty");
    let scratch = Scratch::new(&[
        ("r.yml", &rule),
        ("clean.yml", &clean),
        ("a.yaml", "n: a\n"),
        ("job.hcl", "k = 1\n"),
    ]);
    for format in [None, Some("sarif"), Some("junit"), Some("tap")] {
        let flags: Vec<&str> = format.into_iter().flat_map(|f| ["-F", f]).collect();
        let mut expected = lint(&scratch, &flags, &["clean.yml"], &["a.yaml"]);
        assert_eq!(expected.code, 0, "{format:?} {expected:?}");
        if format.is_none() {
            assert_eq!(expected.stdout, "no findings\n");
            expected.stdout = "nothing checked\n".to_owned();
        }
        let run = lint(&scratch, &flags, &["r.yml"], &["a.yaml"]);
        assert_eq!(run, expected, "{format:?}");

        // With its source fed the same rule reports.
        let ran = lint(&scratch, &flags, &["r.yml"], &["a.yaml", "job.hcl"]);
        assert!(
            ran.code == 4 && ran.stdout.contains("name a"),
            "{format:?} {ran:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// The other commands and formats
// ---------------------------------------------------------------------------

#[test]
fn check_takes_the_rule_from_a_file_and_inline() {
    let scratch = jobs_and_routes("deploy");
    let inline = dangling("error");
    let message = "route leads to 'deploy', which no job file defines";
    let files = ["jobs/a.hcl", "jobs/b.hcl", "routes.yml"];
    for rule in [["--rule", "r.yml"], ["--inline", &inline]] {
        let args = [&["-F", "json", "check"][..], &rule, &files].concat();
        let run = scratch.run(&args);
        assert_eq!(
            (run.code, found(&run)),
            (4, vec![at("t.cross", "routes.yml", 4, 10, message)]),
            "{rule:?} {run:?}"
        );
    }
}

#[test]
fn a_rule_in_dot_dq_rules_is_found_and_so_is_one_that_rules_add_copied() {
    let message = "route leads to 'deploy', which no job file defines";
    let expected = vec![at("t.cross", "routes.yml", 4, 10, message)];
    let args = [
        "-F",
        "json",
        "lint",
        "jobs/a.hcl",
        "jobs/b.hcl",
        "routes.yml",
    ];

    let scratch = jobs_and_routes("deploy");
    scratch.write(".dq/rules/r.yml", &dangling("error"));
    let run = scratch.run(&args);
    assert_eq!(
        (run.code, found_of(&run, "t.cross")),
        (4, expected.clone()),
        "{run:?}"
    );

    let scratch = jobs_and_routes("deploy");
    scratch.write("dir/r.yml", &dangling("error"));
    let added = scratch.run(&["rules", "add", "dir"]);
    assert_eq!(added.code, 0, "{added:?}");
    let copy = std::fs::read_to_string(scratch.path(".dq/rules/dir/r.yml")).unwrap_or_default();
    assert_eq!(copy, dangling("error"), "{added:?}");
    let run = scratch.run(&args);
    assert_eq!(
        (run.code, found_of(&run, "t.cross")),
        (4, expected),
        "{run:?}"
    );
}

/// The same finding from a rule over files and from an ordinary rule prints
/// the same report.
#[test]
fn every_format_prints_the_finding_as_that_of_any_rule() {
    let cross = over(
        "t.cross",
        "error",
        &[(
            "wanted",
            r#"match: {format: yaml}, jq: '.names // empty | .[0]', pointer: '"/names/0"'"#,
        )],
        ".wanted[]",
        "name {{ .value }}",
    );
    let ordinary = "{id: t.cross, description: d, severity: error, match: {format: yaml}, \
                    check: {jq: '.names // empty | .[0] | {value: .}', \
                    message: 'name {{ .value }}'}, loc: {pointer: '\"/names/0\"'}}\n";
    let scratch = Scratch::new(&[
        ("cross.yml", &cross),
        ("ordinary.yml", ordinary),
        ("a.yaml", "k: 1\nnames:\n  - x\n"),
        ("b.yaml", "k: 2\n"),
    ]);
    for format in [
        None,
        Some("json"),
        Some("jsonl"),
        Some("yaml"),
        Some("toml"),
    ]
    .into_iter()
    .chain([Some("sarif"), Some("junit"), Some("tap")])
    {
        let flags: Vec<&str> = format.into_iter().flat_map(|f| ["-F", f]).collect();
        let files = ["a.yaml", "b.yaml"];
        let expected = lint(&scratch, &flags, &["ordinary.yml"], &files);
        assert!(
            expected.code == 4 && expected.stdout.contains("name x"),
            "{format:?} {expected:?}"
        );
        let run = lint(&scratch, &flags, &["cross.yml"], &files);
        assert_eq!(run, expected, "{format:?}");
    }
}

#[test]
fn fix_changes_what_it_would_without_the_rule() {
    let fixes = "{id: t.fix, description: d, severity: warn, match: {format: yaml}, \
                 check: {jq: 'select(.fixed != true)', message: m}, \
                 fix: {ops: 'if .fixed == true then [] else \
                 [{\"op\":\"add\",\"path\":\"/fixed\",\"value\":true}] end'}}\n";
    let before = "# kept\nn: a\n";
    let scratch = Scratch::new(&[
        ("fix.yml", fixes),
        ("cross.yml", &every_n("error")),
        ("a.yaml", before),
    ]);
    let without = scratch.run(&["fix", "--rules", "fix.yml", "a.yaml"]);
    assert!(
        without.code == 0 && without.stdout.contains("fixed: true"),
        "{without:?}"
    );
    let both = ["--rules", "cross.yml", "--rules", "fix.yml", "a.yaml"];
    let with = scratch.run(&[&["fix"][..], &both].concat());
    assert_eq!(with, without);

    let in_place = scratch.run(&[&["-i", "fix"][..], &both].concat());
    assert_eq!(in_place.code, 0, "{in_place:?}");
    let after = std::fs::read_to_string(scratch.path("a.yaml")).expect("read");
    assert_eq!(after, without.stdout);
}

// ---------------------------------------------------------------------------
// What the schema refuses
// ---------------------------------------------------------------------------

/// A rule that reports the `n` of `a.yaml`, and the text to change in it.
const BASE: &str = r#"id: t.cross
description: d
severity: error
check:
  collect:
    wanted:
      match: {format: yaml}
      jq: '.n'
  jq: '.wanted[]'
  message: m
"#;

/// [`BASE`] with `from` replaced by `to`.
fn changed(from: &str, to: &str) -> String {
    assert!(BASE.contains(from), "{from:?}");
    BASE.replacen(from, to, 1)
}

/// The run of the rule `rule` over `a.yaml`.
fn load(rule: &str) -> Run {
    let scratch = Scratch::new(&[("r.yml", rule), ("a.yaml", "n: a\n")]);
    lint_json(&scratch, &["r.yml"], &["a.yaml"])
}

/// The control of the test below: the rule its rows are made from runs.
#[test]
fn the_rule_the_refusals_are_made_from_reports() {
    let base = load(BASE);
    assert_eq!(
        (base.code, found(&base)),
        (4, vec![at("t.cross", "a.yaml", 1, 1, "m")]),
        "{base:?}"
    );
}

#[test]
fn a_rule_over_files_that_is_not_one_is_refused() {
    let source = "    wanted:\n      match: {format: yaml}\n      jq: '.n'\n";
    let matched = "match: {format: yaml}\n      jq";
    let with = |to: &str| changed("jq: '.n'\n", to);
    let top = |line: &str| changed("check:\n", &format!("{line}\ncheck:\n"));
    let nested = "id: t.outer\ndescription: d\nseverity: error\nmatch: {format: yaml}\n\
                  check:\n  extract: '.'\n  message: outer\n  nested:\n    "
        .to_owned()
        + &changed("check:\n", "match: {format: yaml}\ncheck:\n").replace('\n', "\n    ");
    for (case, rule, needles) in [
        (
            "no jq beside collect",
            changed("  jq: '.wanted[]'\n", ""),
            &["collect", "jq"][..],
        ),
        (
            "no source",
            changed(&format!("collect:\n{source}"), "collect: {}\n"),
            &["source"],
        ),
        ("a source without match", changed(matched, "jq"), &["match"]),
        (
            "a source without format",
            changed(matched, "match: {glob: '*'}\n      jq"),
            &["format"],
        ),
        (
            "a source without jq",
            changed("      jq: '.n'\n", ""),
            &["jq"],
        ),
        (
            "an unknown field in a source",
            with("jq: '.n'\n      bogus: 1\n"),
            &["bogus"],
        ),
        (
            "collect with schema",
            changed("  message: m\n", "  message: m\n  schema: {type: object}\n"),
            &["collect", "schema"],
        ),
        (
            "collect with extract",
            changed(
                "  message: m\n",
                "  message: m\n  extract: '.'\n  nested: {id: t.n, description: d, \
                 severity: error, match: {format: yaml}, check: {jq: '.', message: m}}\n",
            ),
            &["collect", "extract"],
        ),
        ("match at the top", top("match: {format: yaml}"), &["match"]),
        ("loc at the top", top("loc: {pointer: '\"/n\"'}"), &["loc"]),
        ("fix at the top", top("fix: {jq: '.'}"), &["fix"]),
        ("collect in nested", nested, &["collect"]),
        (
            "a jq that does not compile",
            with("jq: '.n |'\n"),
            &["t.cross", "compile"],
        ),
        (
            "a pointer that does not compile",
            with("jq: '.n'\n      pointer: '.n |'\n"),
            &["t.cross", "compile"],
        ),
        (
            "a glob that does not compile",
            changed(matched, "match: {format: yaml, glob: '['}\n      jq"),
            &["glob"],
        ),
    ] {
        let run = load(&rule);
        assert_eq!((run.code, run.stdout.as_str()), (3, ""), "{case} {run:?}");
        assert!(
            !run.stderr.contains("unknown field `collect`"),
            "{case}: {}",
            run.stderr
        );
        for needle in needles {
            assert!(
                run.stderr.contains(needle),
                "{case}, no {needle:?}: {}",
                run.stderr
            );
        }
    }
}

#[test]
fn an_ordinary_rule_without_match_is_still_refused() {
    let run = load("{id: t.plain, description: d, severity: error, check: {jq: ., message: m}}\n");
    assert_eq!((run.code, run.stdout.as_str()), (3, ""), "{run:?}");
    assert!(run.stderr.contains("match"), "{run:?}");
}
