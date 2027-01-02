//! `dq lint` and `dq check` on several threads (`--parallel`), which print what
//! one thread prints, and the limit of findings of one rule in one file. Runs
//! over a repository are in `lint_repository/parallel.rs`.

mod parallel_corpus;
mod scratch;

use parallel_corpus::{PARALLEL, RULES, UNREADABLE, files};
use pretty_assertions::assert_eq;
use scratch::{Run, Scratch};
use serde_json::Value;

// ---------------------------------------------------------------------------
// The same output on any number of threads
// ---------------------------------------------------------------------------

/// The rules in `rules/`, and the files of the corpus, one of which cannot be
/// read.
fn corpus() -> (Scratch, Vec<String>) {
    let scratch = Scratch::new(&[]);
    for (name, rule) in RULES {
        scratch.write(&format!("rules/{name}"), rule);
    }
    let mut names = Vec::new();
    for (path, text) in files() {
        scratch.write(&path, &text);
        names.push(path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let path = scratch.path(UNREADABLE);
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    }
    (scratch, names)
}

/// Run `FLAGS ARGS` with `--parallel 1`, assert that every other number of
/// threads gives the same, and return that run.
#[track_caller]
fn same_on_any_threads(scratch: &Scratch, flags: &[&str], args: &[&str]) -> Run {
    let run = |parallel: Option<&str>| {
        let parallel = parallel.map(|n| ["--parallel", n]);
        let parallel = parallel.as_ref().map_or(&[][..], |p| &p[..]);
        scratch.run(&[parallel, flags, args].concat())
    };
    let one = run(Some("1"));
    for parallel in PARALLEL {
        let other = run(parallel);
        let at = format!("{flags:?} {:?} --parallel {parallel:?}", args.first());
        assert_eq!(other.code, one.code, "{at}\n{}", other.stderr);
        assert_eq!(other.stdout, one.stdout, "{at}");
        assert_eq!(other.stderr, one.stderr, "{at}");
    }
    one
}

/// `lint --rules rules` and every file.
fn lint_all(names: &[String]) -> Vec<&str> {
    let mut args = vec!["lint", "--rules", "rules"];
    args.extend(names.iter().map(String::as_str));
    args
}

/// That a run over the corpus saw all it holds: without this the comparison
/// could be one of two empty reports.
#[track_caller]
fn saw_everything(run: &Run) {
    let all = format!("{}{}", run.stdout, run.stderr);
    let ids = [
        "t.bad",
        "t.warn",
        "t.raises",
        "t.cross",
        "t.text",
        "t.pod",
        "lint.parse",
        "lint.templated_file",
        "lint.unused_exception",
    ];
    for id in ids {
        assert!(all.contains(id), "no {id} in the run: {all:.2000}");
    }
    assert!(all.contains("f/299.yaml"), "the last file is not there");
    if cfg!(unix) {
        assert!(all.contains("lint.io"), "the unreadable file is not there");
        assert_eq!(run.code, 5, "{}", run.stderr);
    }
}

#[test]
fn every_format_is_the_same_on_any_number_of_threads() {
    let (scratch, names) = corpus();
    let args = lint_all(&names);
    for format in ["json", "sarif", "junit", "tap"] {
        saw_everything(&same_on_any_threads(&scratch, &["-F", format], &args));
    }
    let console = same_on_any_threads(&scratch, &[], &args);
    assert!(
        console.stdout.contains("f/299.yaml"),
        "{:.2000}",
        console.stdout
    );
}

#[test]
fn every_flag_is_the_same_on_any_number_of_threads() {
    let (scratch, names) = corpus();
    let args = lint_all(&names);
    let rows: [&[&str]; 4] = [
        &["-v"],
        &["-q", "--strict"],
        &["--doc", "1", "-F", "json"],
        &["--doc", "0", "-v"],
    ];
    for flags in rows {
        same_on_any_threads(&scratch, flags, &args);
    }
    // These two are flags of the subcommand.
    for flag in ["--require-used", "--allow-rule-errors"] {
        let args: Vec<&str> = args.iter().copied().chain([flag]).collect();
        same_on_any_threads(&scratch, &["-v"], &args);
        same_on_any_threads(&scratch, &["-F", "json"], &args);
    }
}

#[test]
fn a_glob_and_check_are_the_same_on_any_number_of_threads() {
    let (scratch, _) = corpus();
    let glob = ["lint", "--rules", "rules", "f/*.yaml"];
    saw_everything(&same_on_any_threads(&scratch, &["-F", "json"], &glob));
    let check = ["check", "--rule", "rules/bad.yml", "f/*.yaml"];
    let run = same_on_any_threads(&scratch, &["-F", "json"], &check);
    assert!(run.stdout.contains("f/299.yaml") || run.stdout.contains("f/298.yaml"));
}

#[test]
fn ten_runs_on_eight_threads_give_one_output() {
    let (scratch, names) = corpus();
    let args = lint_all(&names[..48]);
    let run = |parallel: &str| {
        let parallel: &[&str] = &["--parallel", parallel, "-v", "-F", "json"];
        scratch.run(&[parallel, &args].concat())
    };
    let one = run("1");
    assert!(one.stdout.contains("t.bad"), "nothing to compare: {one:?}");
    for round in 0..10 {
        assert_eq!(run("8"), one, "round {round}");
    }
}

/// A plugin runs on one thread, whatever `--parallel` says. Needs the
/// prebuilt `crates/dq-plugin/tests/fixtures/example_noop.wasm`, which is not
/// committed (see the README there); without it the test skips with a notice.
#[cfg(feature = "plugins")]
#[test]
fn with_a_plugin_the_output_is_that_of_one_thread() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dq-plugin/tests/fixtures/example_noop.wasm");
    if !fixture.exists() {
        eprintln!("SKIPPING: {} not built", fixture.display());
        return;
    }
    let (scratch, names) = corpus();
    std::fs::create_dir(scratch.path("plugins")).expect("mkdir");
    std::fs::copy(&fixture, scratch.path("plugins/example.wasm")).expect("copy");
    let args = lint_all(&names[..48]);
    let run = |parallel: &str| {
        let flags = ["--plugins", "plugins", "--parallel", parallel, "-F", "json"];
        scratch.run(&[&flags[..], &args].concat())
    };
    let one = run("1");
    assert!(one.stdout.contains("example.demo-lint"), "{}", one.stderr);
    assert_eq!(run("4"), one);
}

// ---------------------------------------------------------------------------
// The flag
// ---------------------------------------------------------------------------

#[test]
fn lint_and_check_take_a_number_of_threads() {
    let scratch = Scratch::new(&[("a.yaml", "items: [good]\n"), ("r.yml", RULES[0].1)]);
    for command in [
        &["lint", "--rules", "r.yml"][..],
        &["check", "--rule", "r.yml"],
    ] {
        for n in ["0", "1", "2", "64"] {
            let args = [&["--parallel", n], command, &["a.yaml"]].concat();
            let run = scratch.run(&args);
            assert_eq!(run.code, 0, "{args:?}: {}", run.stderr);
        }
    }
}

#[test]
fn what_is_no_number_of_threads_is_a_usage_error() {
    let scratch = Scratch::new(&[("a.yaml", "items: [bad]\n"), ("r.yml", RULES[0].1)]);
    for command in [
        &["lint", "--rules", "r.yml"][..],
        &["check", "--rule", "r.yml"],
    ] {
        for value in [
            &["--parallel", "many"][..],
            &["--parallel", "-1"],
            &["--parallel=-1"],
            &["--parallel=1.5"],
            &["--parallel="],
        ] {
            let args = [value, command, &["a.yaml"]].concat();
            let run = scratch.run(&args);
            assert_eq!(run.code, 2, "{args:?}: {}", run.stderr);
            assert_eq!(run.stdout, "", "{args:?}");
        }
    }
}

#[test]
fn other_read_commands_go_on_refusing_the_number_of_threads() {
    let scratch = Scratch::new(&[("a.yaml", "a: [1]\n")]);
    let commands: [&[&str]; 8] = [
        &["get", "a.yaml", "/a"],
        &["exists", "a.yaml", "/a"],
        &["keys", "a.yaml", ""],
        &["len", "a.yaml", "/a"],
        &["type", "a.yaml", "/a"],
        &["paths", "a.yaml"],
        &["query", ".a", "a.yaml"],
        &["validate", "a.yaml"],
    ];
    for command in commands {
        let without = scratch.run(command);
        assert_eq!(without.code, 0, "{command:?}: {}", without.stderr);
        for n in ["0", "2"] {
            let run = scratch.run(&[&["--parallel", n], command].concat());
            assert_eq!(run.code, 6, "{command:?}: {}", run.stderr);
            assert!(
                run.stderr.contains("--parallel"),
                "{command:?}: {}",
                run.stderr
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The limit of findings of one rule in one file
// ---------------------------------------------------------------------------

const MORE: &str = "more than 1000 findings in this file; the rest are not shown";

/// A rule `id` that reports the items of `items` spelled `word`, as `n=INDEX`;
/// `more` are further lines of the rule.
fn item_rule(id: &str, severity: &str, word: &str, more: &str) -> String {
    format!(
        "id: {id}\ndescription: d\nseverity: {severity}\nmatch: {{format: yaml}}\n\
         check:\n  jq: '.items | to_entries[] | select(.value == \"{word}\") | {{n: .key}}'\n  \
         message: 'n={{{{.n}}}}'\n{more}"
    )
}

const TEXT_RULE: &str = "id: t.big\ndescription: d\nseverity: error\n\
                         check: {pattern: 'x[0-9]+', message: '{{ .match }}'}\n";

const SCHEMA_RULE: &str = "id: t.big\ndescription: d\nseverity: error\n\
    match: {format: yaml}\n\
    check: {schema: {type: object, properties: {items: {type: array, items: {type: integer}}}}}\n";

/// `items:` of `count` times `word`.
fn items(word: &str, count: usize) -> String {
    format!("items:\n{}", format!("- {word}\n").repeat(count))
}

fn report(run: &Run) -> Value {
    serde_json::from_str(&run.stdout)
        .unwrap_or_else(|e| panic!("no JSON report ({e}), exit {}: {}", run.code, run.stderr))
}

/// `(path, rule id, severity, message)` of each result under `key`.
fn results(run: &Run, key: &str) -> Vec<(String, String, String, String)> {
    let report = report(run);
    let list = report[key].as_array().cloned().unwrap_or_default();
    let text = |d: &Value, key: &str| d[key].as_str().unwrap_or("-").to_owned();
    list.iter()
        .map(|d| {
            (
                text(d, "path"),
                text(d, "rule_id"),
                text(d, "severity"),
                text(d, "message"),
            )
        })
        .collect()
}

fn messages(run: &Run) -> Vec<String> {
    results(run, "diagnostics")
        .into_iter()
        .map(|result| result.3)
        .collect()
}

/// `n=FROM` … `n=TO-1`, and [`MORE`] when there are more than are shown.
fn numbered(from: usize, to: usize, more: bool) -> Vec<String> {
    let mut all: Vec<String> = (from..to).map(|n| format!("n={n}")).collect();
    all.extend(more.then(|| MORE.to_owned()));
    all
}

#[test]
fn a_rule_shows_1000_findings_of_a_file_and_says_that_there_are_more() {
    let text: fn(usize) -> String = |n| (0..n).map(|i| format!("x{i}\n")).collect();
    let jq = item_rule("t.big", "error", "x", "");
    let yaml: fn(usize) -> String = |n| items("x", n);
    let kinds = [
        ("jq", jq.as_str(), yaml, "a.yaml"),
        ("text", TEXT_RULE, text, "a.txt"),
        ("schema", SCHEMA_RULE, yaml, "a.yaml"),
    ];
    for (kind, rule, input, name) in kinds {
        for (count, shown) in [(1000, 1000), (1001, 1001), (5000, 1001)] {
            let scratch = Scratch::new(&[("r.yml", rule), (name, &input(count))]);
            let run = scratch.run(&["-F", "json", "lint", "--rules", "r.yml", name]);
            let at = format!("{kind}, {count} findings");
            assert_eq!(run.code, 4, "{at}: {}", run.stderr);
            let found = results(&run, "diagnostics");
            assert_eq!(found.len(), shown, "{at}");
            for result in &found {
                assert_eq!(
                    (&*result.0, &*result.1, &*result.2),
                    (name, "t.big", "error"),
                    "{at}"
                );
            }
            let marked = found.iter().filter(|result| result.3 == MORE).count();
            assert_eq!(marked, usize::from(count > 1000), "{at}");
            if count > 1000 {
                assert_eq!(found[1000].3, MORE, "{at}: the line is not the last");
            }
            // The first 1000 are shown, in their order.
            match kind {
                "jq" => assert_eq!(messages(&run), numbered(0, 1000, count > 1000), "{at}"),
                "text" => assert_eq!((&*found[0].3, &*found[999].3), ("x0", "x999"), "{at}"),
                _ => {}
            }
        }
    }
}

#[test]
fn the_exit_code_is_that_of_the_severity_of_the_rule() {
    for (severity, plain, strict) in [("error", 4, 4), ("warn", 0, 1), ("info", 0, 0)] {
        let rule = item_rule("t.big", severity, "x", "");
        let scratch = Scratch::new(&[("r.yml", &rule), ("a.yaml", &items("x", 1001))]);
        for (flags, code) in [(&[][..], plain), (&["--strict"][..], strict)] {
            let args = [flags, &["lint", "--rules", "r.yml", "a.yaml"]].concat();
            let run = scratch.run(&args);
            assert_eq!(run.code, code, "{severity} {flags:?}: {}", run.stderr);
            let last = run.stdout.lines().last().unwrap_or_default();
            assert!(
                run.stdout.lines().count() == 1001
                    && last.starts_with("a.yaml:")
                    && last.ends_with(&format!("{severity}: {MORE} [t.big]")),
                "{severity} {flags:?}: {} lines, the last {last:?}",
                run.stdout.lines().count()
            );
        }
    }
}

#[test]
fn each_rule_and_each_file_has_a_count_of_its_own() {
    let many = format!(
        "items:\n{}{}{}",
        "- a\n".repeat(1001),
        "- b\n".repeat(5),
        "- c\n".repeat(1000)
    );
    let scratch = Scratch::new(&[
        ("r/1.yml", &item_rule("t.a", "error", "a", "")),
        ("r/2.yml", &item_rule("t.b", "warn", "b", "")),
        ("r/3.yml", &item_rule("t.c", "info", "c", "")),
        ("one.yaml", &many),
        ("two.yaml", &many),
    ]);
    let run = scratch.run(&["-F", "json", "lint", "--rules", "r", "one.yaml", "two.yaml"]);
    assert_eq!(run.code, 4, "{}", run.stderr);
    // The results as runs of (path, rule, severity, is the line about more).
    let mut runs: Vec<((String, String, String, bool), usize)> = Vec::new();
    for (path, rule, severity, message) in results(&run, "diagnostics") {
        let key = (path, rule, severity, message == MORE);
        match runs.last_mut() {
            Some((last, count)) if *last == key => *count += 1,
            _ => runs.push((key, 1)),
        }
    }
    let expected: Vec<_> = ["one.yaml", "two.yaml"]
        .into_iter()
        .flat_map(|path| {
            [
                ("t.a", "error", false, 1000),
                ("t.a", "error", true, 1),
                ("t.b", "warn", false, 5),
                ("t.c", "info", false, 1000),
            ]
            .map(|(rule, severity, more, count)| {
                let key = (path.to_owned(), rule.to_owned(), severity.to_owned(), more);
                (key, count)
            })
        })
        .collect();
    assert_eq!(runs, expected);
}

#[test]
fn the_documents_of_a_stream_are_one_file() {
    let rule = item_rule("t.big", "error", "x", "");
    for (second, shown) in [(400, 1000), (401, 1001)] {
        let stream = format!("{}---\n{}", items("x", 600), items("x", second));
        let scratch = Scratch::new(&[("r.yml", &rule), ("a.yaml", &stream)]);
        let run = scratch.run(&["-F", "json", "lint", "--rules", "r.yml", "a.yaml"]);
        assert_eq!(run.code, 4, "{}", run.stderr);
        let found = messages(&run);
        assert_eq!(found.len(), shown, "600 and {second}");
        assert_eq!(
            found.iter().filter(|message| *message == MORE).count(),
            usize::from(shown > 1000),
            "600 and {second}"
        );
    }
}

#[test]
fn check_stops_at_the_same_place() {
    let rule = item_rule("t.big", "error", "x", "");
    let scratch = Scratch::new(&[("r.yml", &rule), ("a.yaml", &items("x", 1001))]);
    let run = scratch.run(&["-F", "json", "check", "--rule", "r.yml", "a.yaml"]);
    assert_eq!(run.code, 4, "{}", run.stderr);
    assert_eq!(messages(&run), numbered(0, 1000, true));
}

/// `except:` with one entry, of `where`, for `a.yaml`.
fn except(condition: &str) -> String {
    format!("except: [{{path: a.yaml, where: '{condition}', reason: accepted}}]\n")
}

/// `-F json lint` of `a.yaml` with `count` items and an entry of `condition`.
fn lint_except(count: usize, condition: &str, flags: &[&str]) -> Run {
    let rule = item_rule("t.big", "error", "x", &except(condition));
    let scratch = Scratch::new(&[("r.yml", &rule), ("a.yaml", &items("x", count))]);
    let args = [&["-F", "json", "lint", "--rules", "r.yml", "a.yaml"], flags].concat();
    scratch.run(&args)
}

#[test]
fn findings_that_except_covers_do_not_count() {
    // (findings, covered by the entry, first and end of those shown, more)
    let rows = [
        (1001, ".n < 1", 1, 1001, false),
        (1500, ".n < 600", 600, 1500, false),
        (1600, ".n < 600", 600, 1600, false),
        (1601, ".n < 600", 600, 1600, true),
        (2000, ".n < 500", 500, 1500, true),
    ];
    for (count, condition, from, to, more) in rows {
        let run = lint_except(count, condition, &[]);
        let at = format!("{count} findings, {condition}");
        assert_eq!(run.code, 4, "{at}: {}", run.stderr);
        assert_eq!(messages(&run), numbered(from, to, more), "{at}");
        assert_eq!(results(&run, "suppressed").len(), from, "{at}");
    }
}

#[test]
fn an_entry_that_covers_a_finding_past_the_limit_lists_it_and_is_used() {
    for flags in [&[][..], &["--require-used"]] {
        let run = lint_except(2000, ".n == 1999", flags);
        assert_eq!(run.code, 4, "{flags:?}: {}", run.stderr);
        assert_eq!(messages(&run), numbered(0, 1000, true), "{flags:?}");
        let suppressed: Vec<String> = results(&run, "suppressed")
            .into_iter()
            .map(|result| result.3)
            .collect();
        assert_eq!(suppressed, ["n=1999"], "{flags:?}");
        assert!(!run.stderr.contains("unused"), "{flags:?}: {}", run.stderr);
        // Under the limit the same entry covers nothing, and is said to.
        let run = lint_except(900, ".n == 1999", flags);
        assert_eq!(run.code, 3, "{flags:?}: {}", run.stderr);
        let unused = results(&run, "diagnostics")
            .iter()
            .filter(|result| result.1 == "lint.unused_exception")
            .count();
        assert_eq!(unused, 1, "{flags:?}");
    }
}

#[test]
fn an_entry_of_a_rule_on_text_covers_a_finding_past_the_limit() {
    let rule = format!(
        "{TEXT_RULE}except: [{{path: a.txt, where: '.match == \"x1499\"', reason: accepted}}]\n"
    );
    let text: String = (0..1500).map(|i| format!("x{i}\n")).collect();
    let scratch = Scratch::new(&[("r.yml", &rule), ("a.txt", &text)]);
    for flags in [&[][..], &["--require-used"]] {
        let args = [&["-F", "json", "lint", "--rules", "r.yml", "a.txt"], flags].concat();
        let run = scratch.run(&args);
        assert_eq!(run.code, 4, "{flags:?}: {}", run.stderr);
        let mut shown: Vec<String> = (0..1000).map(|i| format!("x{i}")).collect();
        shown.push(MORE.to_owned());
        assert_eq!(messages(&run), shown, "{flags:?}");
        let suppressed: Vec<String> = results(&run, "suppressed")
            .into_iter()
            .map(|result| result.3)
            .collect();
        assert_eq!(suppressed, ["x1499"], "{flags:?}");
        assert!(!run.stderr.contains("unused"), "{flags:?}: {}", run.stderr);
    }
}

/// A composite rule that warns of each item of the YAML in `blocks`; a block
/// that does not parse is an error of the same rule.
const COMPOSITE_RULE: &str = r#"id: t.big
description: d
severity: warn
match: {format: yaml}
check:
  extract: '[.blocks | keys[] as $i | {value: .[$i], format: "yaml", anchor: "/blocks/\($i)"}]'
  nested:
    id: t.big.item
    description: d
    severity: warn
    match: {format: yaml}
    check: {jq: '.[]', message: item}
  message: block
"#;

#[test]
fn a_worse_finding_past_the_limit_has_a_line_of_its_own_and_sets_the_exit_code() {
    let block = |text: &str| format!("  - |\n{text}");
    let many = block(&"    - x\n".repeat(1001));
    let broken = block("    a: [1,\n");
    for (blocks, severities, code) in [
        (many.clone(), &["warn"][..], 0),
        (format!("{many}{broken}{broken}"), &["warn", "error"], 4),
    ] {
        let document = format!("blocks:\n{blocks}");
        let scratch = Scratch::new(&[("r.yml", COMPOSITE_RULE), ("a.yaml", &document)]);
        let args = ["-F", "json", "lint", "--rules", "r.yml", "a.yaml"];
        let run = same_on_any_threads(&scratch, &[], &args);
        assert_eq!(run.code, code, "{severities:?}: {}", run.stderr);
        let found = results(&run, "diagnostics");
        assert_eq!(found.len(), 1000 + severities.len(), "{severities:?}");
        let more: Vec<_> = found[1000..]
            .iter()
            .map(|result| (&*result.1, &*result.2, &*result.3))
            .collect();
        let expected: Vec<_> = severities.iter().map(|s| ("t.big", *s, MORE)).collect();
        assert_eq!(more, expected);
    }
}

#[test]
fn a_rule_past_its_limit_still_reports_what_it_raises_later() {
    let rule = |filter: &str, jq: &str| {
        format!(
            "id: t.big\ndescription: d\nseverity: warn\nmatch: {{format: yaml{filter}}}\n\
             check: {{jq: '{jq}', message: item}}\n"
        )
    };
    let two_documents = format!("{}---\nbad: true\n", items("x", 1200));
    let rows = [
        (
            "check.jq",
            rule("", "if .bad then error(\"boom\") else .items[] end"),
            two_documents.clone(),
        ),
        (
            "match.filter",
            rule(
                ", filter: 'if .bad then error(\"boom\") else true end'",
                ".items[]?",
            ),
            two_documents,
        ),
        (
            "except.where",
            item_rule(
                "t.big",
                "warn",
                "x",
                "except: [{where: 'if .n == 1500 then error(\"boom\") else false end', \
                 reason: accepted}]\n",
            ),
            items("x", 2000),
        ),
    ];
    for (field, rule, document) in rows {
        let scratch = Scratch::new(&[("r.yml", &rule), ("a.yaml", &document)]);
        let args = ["-F", "json", "lint", "--rules", "r.yml", "a.yaml"];
        let run = same_on_any_threads(&scratch, &[], &args);
        assert_eq!(run.code, 3, "{field}: {}", run.stderr);
        let found = results(&run, "diagnostics");
        let errors: Vec<_> = found
            .iter()
            .filter(|result| result.1 == "lint.rule_error")
            .collect();
        assert_eq!(errors.len(), 1, "{field}: {}", run.stderr);
        let message = &errors[0].3;
        assert!(
            message.contains("t.big") && message.contains("boom"),
            "{field}: {message}"
        );
        let more = found.iter().filter(|result| result.3 == MORE).count();
        assert_eq!((found.len(), more), (1002, 1), "{field}");
        assert!(
            run.stderr.contains("rule_id=t.big") && run.stderr.contains(field),
            "{field}: {}",
            run.stderr
        );
    }
}

#[test]
fn dq_test_counts_every_finding() {
    let expected = "      - {rule: t.big, message_contains: 'n='}\n".repeat(1001);
    let input = format!("      items:\n{}", "      - x\n".repeat(1001));
    let cases = format!(
        "tests:\n  - name: all\n    input: |\n{input}    expected:\n      violations:\n{}",
        expected.replace("      - ", "        - ")
    );
    let scratch = Scratch::new(&[
        ("r/big.yml", &item_rule("t.big", "error", "x", "")),
        ("r/big.test.yml", &cases),
    ]);
    let run = scratch.run(&["test", "r"]);
    assert_eq!(run.code, 0, "{:.2000}{}", run.stdout, run.stderr);
    assert!(
        run.stdout
            .contains("summary: 1 passed, 0 failed, 0 errored, 1 total"),
        "{:.2000}",
        run.stdout
    );
}

#[test]
fn dq_fix_fixes_every_finding() {
    let rule = item_rule(
        "t.big",
        "error",
        "x",
        "fix: {jq: '.items |= map(\"ok\")'}\n",
    );
    let scratch = Scratch::new(&[("r.yml", &rule), ("a.yaml", &items("x", 1500))]);
    let run = scratch.run(&["-i", "fix", "--rules", "r.yml", "a.yaml"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let written = std::fs::read_to_string(scratch.path("a.yaml")).expect("read");
    assert_eq!(written.matches("ok").count(), 1500);
    assert_eq!(written.matches('x').count(), 0);
}
