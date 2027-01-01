//! A file that cannot be read is a fault of that file: the others are checked,
//! the run ends with exit 5, and nothing reads as clean. Files named one by
//! one are in `cli_rule_error_reports.rs`.
//!
//! Unix only: the file is made unreadable by its permissions. A run as root
//! reads everything, and then each test says so and stops.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use crate::repo::{BAD, BAD_RULE, BROKEN, GOOD, OWN_RULES, Repo, Run};

/// The message of `lint.io`.
const DENIED: &str = "cannot be read: Permission denied (os error 13)";

/// `needle` in any file below `data/`.
const TEXT_RULE: &str = r#"id: t.text
description: d
severity: error
match: {glob: "data/**"}
check: {pattern: 'needle', message: found}
"#;

/// [`TEXT_RULE`] turned round.
const ABSENT_RULE: &str = r#"id: t.text
description: d
severity: error
match: {glob: "data/**"}
check: {pattern: 'needle', message: missing, absent: true}
"#;

/// `bad: true` in a YAML file below `data/`.
const DATA_RULE: &str = r#"id: t.data
description: d
severity: error
match: {format: yaml, glob: "data/**/*.yaml"}
check: {jq: 'select(.bad == true)', message: bad}
"#;

/// A file [`DATA_RULE`] and [`TEXT_RULE`] both report.
const BOTH: &str = "bad: true # needle\n";

/// Every route of `routes.yaml` leads to the name of a file of `jobs/`.
const ROUTE_RULE: &str = r#"id: t.route
description: d
severity: error
check:
  collect:
    declared: {match: {format: yaml, glob: "jobs/*.yaml"}, jq: '.name // empty'}
    wanted: {match: {format: yaml, glob: "routes.yaml"}, jq: '.routes // [] | to_entries[] | {idx: .key, job: .value}', pointer: '"/routes/\(.idx)"'}
  jq: '([.declared[].value]) as $known | .wanted[] | select(.value.job as $job | $known | index($job) | not)'
  message: "no job '{{ .value.job }}'"
"#;

/// A path without permissions, which come back when this goes.
struct Denied {
    path: PathBuf,
    mode: u32,
}

impl Drop for Denied {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.path, Permissions::from_mode(self.mode));
    }
}

/// Take every permission from `relative`; `None` when it can be read anyway.
fn deny(repo: &Repo, relative: &str) -> Option<Denied> {
    let path = repo.path(relative);
    let before = std::fs::metadata(&path).expect("metadata");
    let denied = Denied {
        path: path.clone(),
        mode: before.permissions().mode(),
    };
    std::fs::set_permissions(&path, Permissions::from_mode(0o000)).expect("chmod");
    let readable = if before.is_dir() {
        std::fs::read_dir(&path).is_ok()
    } else {
        std::fs::read(&path).is_ok()
    };
    if readable {
        eprintln!("skipped: a path of mode 000 can be read (root)");
        return None;
    }
    Some(denied)
}

/// A repository whose rules are `rules`, with `files` committed.
fn ruled(rules: &[&str], files: &[(&str, &str)]) -> Repo {
    let repo = Repo::empty();
    for (number, rule) in rules.iter().enumerate() {
        repo.write(format!(".dq/rules/r{number}.yml"), rule);
    }
    repo.write(".dq/config.yaml", OWN_RULES);
    for (path, text) in files {
        repo.write(path, text);
    }
    repo.commit("base");
    repo
}

/// The lines of stderr that say `path` was not read.
fn unread<'a>(run: &'a Run, path: &str) -> Vec<&'a str> {
    let line = format!("I/O error reading '{path}': Permission denied (os error 13)");
    run.stderr.lines().filter(|l| l.ends_with(&line)).collect()
}

#[track_caller]
fn named_once_on_stderr(run: &Run, path: &str) {
    assert_eq!(unread(run, path).len(), 1, "{path}: {}", run.stderr);
}

/// The `lint.io` results as (path, severity, message, line).
fn io_results(report: &Value) -> Vec<(String, String, String, u64)> {
    let mut results: Vec<_> = report["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .filter(|d| d["rule_id"] == "lint.io")
        .map(|d| {
            let text = |key: &str| d[key].as_str().unwrap_or("-").to_owned();
            let line = d["line"].as_u64().unwrap_or(0);
            (text("path"), text("severity"), text("message"), line)
        })
        .collect();
    results.sort();
    results
}

fn io(path: &str) -> (String, String, String, u64) {
    (path.to_owned(), "error".to_owned(), DENIED.to_owned(), 1)
}

fn counts(run: &Run) -> Value {
    run.report()["rules"].clone()
}

/// `a.yaml`, `b.yaml` and `c.yaml`, each with a finding; `b.yaml` unreadable.
fn between_two_others() -> Option<(Repo, Denied)> {
    let repo = Repo::standard(&[("a.yaml", BAD), ("b.yaml", BAD), ("c.yaml", BAD)]);
    let denied = deny(&repo, "b.yaml")?;
    Some((repo, denied))
}

#[test]
fn the_files_around_it_are_checked_and_the_console_names_it() {
    let Some((repo, _denied)) = between_two_others() else {
        return;
    };

    let run = repo.dq(&["lint"]);

    assert_eq!(run.code, 5, "{}\n{}", run.stdout, run.stderr);
    for path in ["a.yaml", "c.yaml"] {
        let found = |l: &str| l.starts_with(&format!("{path}:1:")) && l.ends_with("[t.bad]");
        assert!(run.stdout.lines().any(found), "{path}: {}", run.stdout);
    }
    assert!(!run.stdout.contains("b.yaml"), "{}", run.stdout);
    named_once_on_stderr(&run, "b.yaml");
}

#[test]
fn json_has_a_lint_io_result_among_the_others() {
    let Some((repo, _denied)) = between_two_others() else {
        return;
    };

    let run = repo.lint(&[]);

    run.is(5, &["lint.io b.yaml:1", "t.bad a.yaml:1", "t.bad c.yaml:1"]);
    assert_eq!(io_results(&run.report()), [io("b.yaml")]);
}

#[test]
fn sarif_lists_lint_io_in_its_catalogue() {
    let Some((repo, _denied)) = between_two_others() else {
        return;
    };

    let run = repo.dq(&["-F", "sarif", "lint"]);

    assert_eq!(run.code, 5, "{}", run.stderr);
    let sarif: Value = serde_json::from_str(&run.stdout).expect("SARIF");
    let results = sarif["runs"][0]["results"].as_array().expect("results");
    let result = results
        .iter()
        .find(|r| r["ruleId"] == "lint.io")
        .unwrap_or_else(|| panic!("no lint.io: {}", run.stdout));
    assert_eq!(results.len(), 3, "{}", run.stdout);
    assert_eq!(result["level"], "error");
    assert_eq!(result["message"]["text"], DENIED);
    let location = &result["locations"][0]["physicalLocation"];
    assert_eq!(location["artifactLocation"]["uri"], "b.yaml");
    assert_eq!(location["region"]["startLine"], 1);
    let index = usize::try_from(result["ruleIndex"].as_u64().expect("ruleIndex")).expect("usize");
    let rule = &sarif["runs"][0]["tool"]["driver"]["rules"][index];
    assert_eq!(rule["id"], "lint.io", "{}", run.stdout);
    let description = rule["shortDescription"]["text"].as_str().unwrap_or("");
    assert!(!description.is_empty(), "{rule}");
}

#[test]
fn junit_tap_and_yaml_name_the_file() {
    let Some((repo, _denied)) = between_two_others() else {
        return;
    };

    for (format, words) in [
        (
            "junit",
            vec![
                "<testcase classname=\"b.yaml\" name=\"lint.io\">".to_owned(),
                format!("<failure type=\"error\" message=\"{DENIED}\">b.yaml:1:"),
            ],
        ),
        (
            "tap",
            vec![
                format!("- lint.io: {DENIED}\n"),
                "  severity: error\n  file: b.yaml\n  line: 1\n".to_owned(),
            ],
        ),
        (
            "yaml",
            vec!["lint.io".to_owned(), "b.yaml".to_owned(), DENIED.to_owned()],
        ),
    ] {
        let run = repo.dq(&["-F", format, "lint"]);
        assert_eq!(run.code, 5, "{format}: {}", run.stderr);
        for word in words {
            assert!(
                run.stdout.contains(&word),
                "{format} lacks {word:?}: {}",
                run.stdout
            );
        }
        for path in ["a.yaml", "c.yaml"] {
            assert!(run.stdout.contains(path), "{format}: {}", run.stdout);
        }
    }
}

#[test]
fn two_unreadable_files_are_both_named() {
    let repo = Repo::standard(&[("a.yaml", BAD), ("b.yaml", BAD), ("c.yaml", BAD)]);
    let (Some(_first), Some(_second)) = (deny(&repo, "a.yaml"), deny(&repo, "c.yaml")) else {
        return;
    };

    let console = repo.dq(&["lint"]);
    assert_eq!(console.code, 5, "{}", console.stderr);
    named_once_on_stderr(&console, "a.yaml");
    named_once_on_stderr(&console, "c.yaml");

    let run = repo.lint(&[]);
    run.is(
        5,
        &["lint.io a.yaml:1", "lint.io c.yaml:1", "t.bad b.yaml:1"],
    );
    assert_eq!(io_results(&run.report()), [io("a.yaml"), io("c.yaml")]);
}

/// As with files that do not parse: `-q` leaves the run's error alone, which
/// is that of the first file not read.
#[test]
fn quiet_prints_the_first_error_alone() {
    let repo = Repo::standard(&[
        ("0.yaml", BROKEN),
        ("a.yaml", BAD),
        ("b.yaml", BAD),
        ("c.yaml", BAD),
    ]);
    let (Some(_first), Some(_second)) = (deny(&repo, "a.yaml"), deny(&repo, "c.yaml")) else {
        return;
    };

    let loud = repo.dq(&["lint"]);
    for word in ["'a.yaml'", "'c.yaml'", "0.yaml"] {
        assert!(loud.stderr.contains(word), "{word}: {}", loud.stderr);
    }

    let quiet = repo.dq(&["-q", "lint"]);

    assert_eq!(quiet.code, 5, "{}", quiet.stderr);
    assert_eq!(
        quiet.stderr,
        "I/O error reading 'a.yaml': Permission denied (os error 13)\n"
    );
    assert_eq!(quiet.stdout, loud.stdout);
}

#[test]
fn one_result_for_a_file_two_kinds_of_rule_want() {
    let repo = ruled(&[DATA_RULE, TEXT_RULE], &[("data/x.yaml", BOTH)]);
    let Some(_denied) = deny(&repo, "data/x.yaml") else {
        return;
    };

    repo.lint(&[]).is(5, &["lint.io data/x.yaml:1"]);
    named_once_on_stderr(&repo.dq(&["lint"]), "data/x.yaml");
}

/// Tracked files whose directory cannot be entered are listed all the same.
#[test]
fn files_of_a_directory_without_permission_are_each_reported() {
    let repo = Repo::standard(&[("a.yaml", BAD), ("shut/x.yaml", BAD), ("shut/y.yaml", BAD)]);
    let Some(_denied) = deny(&repo, "shut") else {
        return;
    };

    repo.lint(&[]).is(
        5,
        &[
            "lint.io shut/x.yaml:1",
            "lint.io shut/y.yaml:1",
            "t.bad a.yaml:1",
        ],
    );
}

#[test]
fn exit_5_comes_before_findings_parse_errors_and_rule_errors() {
    let raises = BAD_RULE
        .replace("t.bad", "t.raises")
        .replace(r#"glob: "**/*.yaml""#, r#"glob: "raise.yaml""#)
        .replace(
            r#"'select(type == "object" and .bad == true)'"#,
            "'.bad.x | select(. != null)'",
        );
    let warns = BAD_RULE
        .replace("t.bad", "t.warns")
        .replace("severity: error", "severity: warn")
        .replace(r#"glob: "**/*.yaml""#, r#"glob: "warn.yaml""#);

    type Case<'a> = (
        &'a str,
        &'a [(&'a str, &'a str)],
        &'a [&'a str],
        &'a [&'a str],
    );
    let cases: [Case; 5] = [
        ("alone", &[("a.yaml", GOOD)], &[], &[]),
        (
            "with a finding",
            &[("a.yaml", BAD)],
            &[],
            &["t.bad a.yaml:1"],
        ),
        (
            "with a broken file",
            &[("broken.yaml", BROKEN)],
            &[],
            &["lint.parse broken.yaml:2"],
        ),
        (
            "with a rule error",
            &[("raise.yaml", "bad: text\n")],
            &[],
            &["lint.rule_error raise.yaml:1"],
        ),
        (
            "with --strict",
            &[("warn.yaml", BAD)],
            &["--strict"],
            &["t.bad warn.yaml:1", "t.warns warn.yaml:1"],
        ),
    ];
    for (name, files, flags, beside) in cases {
        let repo = Repo::standard(files);
        repo.write(".dq/rules/raises.yml", &raises);
        repo.write(".dq/rules/warns.yml", &warns);
        repo.write("x.yaml", GOOD);
        repo.write(
            "warn.yaml",
            if name == "with --strict" { BAD } else { GOOD },
        );
        repo.write("raise.yaml", "bad: {}\n");
        for (path, text) in files {
            repo.write(path, text);
        }
        repo.commit("the case");
        let Some(_denied) = deny(&repo, "x.yaml") else {
            return;
        };

        let mut expected = vec!["lint.io x.yaml:1"];
        expected.extend(beside);
        expected.sort_unstable();
        let run = repo.lint(flags);
        assert_eq!(run.code, 5, "{name}: {}", run.stderr);
        assert_eq!(run.found(), expected, "{name}: {}", run.stderr);

        let console = repo.dq(&[&["lint"], flags].concat());
        assert_eq!(console.code, 5, "{name}: {}", console.stderr);
        named_once_on_stderr(&console, "x.yaml");
        if name == "with a broken file" {
            assert!(
                console.stderr.contains("parse error in broken.yaml"),
                "{}",
                console.stderr
            );
        }
        if name == "with a rule error" {
            assert!(
                console.stderr.contains("t.raises"),
                "{name}: {}",
                console.stderr
            );
        }
    }
}

#[test]
fn with_no_finding_the_console_prints_the_error_alone() {
    // Beside a clean file, and as the only file the rule wants.
    for (files, unreadable) in [
        (&[("a.yaml", GOOD), ("b.yaml", GOOD)][..], "b.yaml"),
        (&[("b.yaml", GOOD), ("notes.txt", "a\n")], "b.yaml"),
    ] {
        let repo = Repo::standard(files);
        // The config is a YAML file too, which the rule would check.
        repo.write(
            ".dq/rules/bad.yml",
            &BAD_RULE.replace(r#"glob: "**/*.yaml""#, r#"glob: "*.yaml""#),
        );
        let Some(_denied) = deny(&repo, unreadable) else {
            return;
        };

        let run = repo.dq(&["lint"]);

        assert_eq!(
            (run.code, run.stdout.as_str()),
            (5, ""),
            "{files:?}: {}",
            run.stderr
        );
        named_once_on_stderr(&run, unreadable);
        let stderr = run.stderr.to_lowercase();
        for word in ["no findings", "nothing checked", "no rule checked"] {
            assert!(!stderr.contains(word), "{files:?}: {}", run.stderr);
        }
        repo.lint(&[]).is(5, &["lint.io b.yaml:1"]);
    }
}

/// A rule of each kind, its id, and the only file it wants.
const KINDS: [(&str, &str, &str); 2] = [
    (DATA_RULE, "t.data", "data/x.yaml"),
    (TEXT_RULE, "t.text", "data/x.yaml"),
];

#[test]
fn no_rule_counts_it_as_checked() {
    for (rule, id, path) in KINDS {
        let repo = ruled(&[rule], &[(path, BOTH), ("data/y.yaml", GOOD)]);
        assert_eq!(counts(&repo.lint(&[])), json!([{"id": id, "files": 2}]));
        let Some(_denied) = deny(&repo, path) else {
            return;
        };

        let run = repo.lint(&[]);

        assert_eq!(run.code, 5, "{id}: {}", run.stderr);
        assert_eq!(counts(&run), json!([{"id": id, "files": 1}]), "{id}");
    }
}

#[test]
fn a_rule_whose_only_file_it_was_is_not_unused_on_top() {
    for (rule, id, path) in KINDS {
        let repo = ruled(&[rule], &[(path, BOTH), ("notes.txt", "a\n")]);
        let Some(_denied) = deny(&repo, path) else {
            return;
        };

        for flags in [&[][..], &["--require-used"]] {
            let run = repo.lint(flags);
            run.is(5, &["lint.io data/x.yaml:1"]);
            assert_eq!(counts(&run), json!([{"id": id, "files": 0}]), "{id}");
            let console = repo.dq(&[&["lint"], flags].concat());
            assert_eq!(console.code, 5, "{id} {flags:?}: {}", console.stderr);
            assert!(!console.stderr.contains(id), "{id}: {}", console.stderr);
        }
    }
}

/// The unreadable file excuses the rules for it, and no other rule.
#[test]
fn a_rule_for_no_file_is_still_unused_beside_it() {
    let elsewhere = DATA_RULE
        .replace("t.data", "t.elsewhere")
        .replace("data/", "elsewhere/");
    let repo = ruled(&[DATA_RULE, &elsewhere], &[("data/x.yaml", BOTH)]);
    let Some(_denied) = deny(&repo, "data/x.yaml") else {
        return;
    };

    let run = repo.lint(&["--require-used"]);

    assert_eq!(run.code, 5, "{}", run.stderr);
    let found = run.found();
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!(found[0], "lint.io data/x.yaml:1");
    let message = run.stdout.contains("t.elsewhere");
    assert!(
        message && !run.stdout.contains("'t.data'"),
        "{}",
        run.stdout
    );
}

#[test]
fn an_except_entry_for_the_file_is_not_reported_as_unused() {
    for (rule, id, path) in KINDS {
        let excepting = format!("{rule}except:\n  - {{path: {path}, reason: accepted}}\n");
        let repo = ruled(&[&excepting], &[(path, BOTH), ("data/y.yaml", GOOD)]);
        // The entry covers the finding of a file that can be read.
        repo.lint(&[]).is(0, &[]);
        let Some(_denied) = deny(&repo, path) else {
            return;
        };

        repo.lint(&[]).is(5, &["lint.io data/x.yaml:1"]);
        let console = repo.dq(&["lint"]);
        assert_eq!(console.code, 5, "{id}: {}", console.stderr);
        assert!(
            !console.stderr.contains("except"),
            "{id}: {}",
            console.stderr
        );
    }
}

#[test]
fn an_except_entry_for_a_clean_file_is_still_unused_beside_it() {
    for (rule, id, path) in KINDS {
        let excepting = format!("{rule}except:\n  - {{path: data/y.yaml, reason: accepted}}\n");
        let repo = ruled(&[&excepting], &[(path, GOOD), ("data/y.yaml", GOOD)]);
        let Some(_denied) = deny(&repo, path) else {
            return;
        };

        let run = repo.lint(&[]);

        assert_eq!(run.code, 5, "{id}: {}", run.stderr);
        let found = run.found();
        assert!(
            found.len() == 2
                && found
                    .iter()
                    .any(|f| f.starts_with("lint.unused_exception ")),
            "{id}: {found:?}"
        );
    }
}

/// Routes that name a job no file declares.
const DANGLES: &str = "routes:\n  - db\n";
const WEB: &str = "name: web\n";

/// [`ROUTE_RULE`] alone, with a dangling route, one job, and a file of no
/// source.
fn routes() -> Repo {
    ruled(
        &[ROUTE_RULE],
        &[
            ("routes.yaml", DANGLES),
            ("jobs/web.yaml", WEB),
            ("other.yaml", "a: 1\n"),
        ],
    )
}

/// The lines of stderr about the rule `t.route` not running.
fn about_the_rule(run: &Run) -> Vec<&str> {
    let lines = run.stderr.lines();
    lines.filter(|l| l.contains("t.route")).collect()
}

#[test]
fn a_rule_over_several_files_does_not_run_without_one_of_them() {
    for source in ["jobs/web.yaml", "routes.yaml"] {
        let repo = routes();
        let Some(_denied) = deny(&repo, source) else {
            return;
        };

        for flags in [&[][..], &["--require-used"]] {
            let run = repo.lint(flags);
            let expected = format!("lint.io {source}:1");
            run.is(5, &[expected.as_str()]);
            let said = about_the_rule(&run);
            assert!(
                said.iter()
                    .any(|l| l.contains("did not run") && l.contains("read") && l.contains(source)),
                "{source}: {}",
                run.stderr
            );
            assert!(!run.stderr.contains("parse"), "{source}: {}", run.stderr);
        }
    }
}

#[test]
fn a_rule_over_several_files_runs_when_the_file_is_of_none_of_them() {
    let repo = routes();
    repo.write(".dq/rules/bad.yml", BAD_RULE);
    let Some(_denied) = deny(&repo, "other.yaml") else {
        return;
    };

    repo.lint(&[])
        .is(5, &["lint.io other.yaml:1", "t.route routes.yaml:2"]);
}

#[test]
fn a_source_that_does_not_parse_keeps_its_message() {
    let repo = routes();
    repo.write("jobs/web.yaml", BROKEN);

    let run = repo.lint(&[]);

    assert_eq!(run.code, 3, "{}", run.stderr);
    assert!(
        about_the_rule(&run)
            .iter()
            .any(|l| l.contains("did not run: a file it needs does not parse")),
        "{}",
        run.stderr
    );
}

#[test]
fn an_unchanged_source_that_cannot_be_read_stops_the_rule_of_a_change() {
    let repo = routes();
    repo.write("routes.yaml", "routes:\n  - db\n  - web\n");
    let Some(_denied) = deny(&repo, "jobs/web.yaml") else {
        return;
    };

    repo.lint(&["--changed", "HEAD"])
        .is(5, &["lint.io jobs/web.yaml:1"]);
}

#[test]
fn a_rule_on_text_says_nothing_about_it() {
    for rule in [TEXT_RULE, ABSENT_RULE] {
        let repo = ruled(
            &[rule],
            &[
                ("data/a.txt", "x\n"),
                ("data/b.txt", "needle\n"),
                ("data/c.txt", "x\n"),
            ],
        );
        let absent = rule == ABSENT_RULE;
        let Some(_denied) = deny(&repo, "data/c.txt") else {
            return;
        };

        let others = if absent {
            "t.text data/a.txt:1"
        } else {
            "t.text data/b.txt:1"
        };
        repo.lint(&[]).is(5, &["lint.io data/c.txt:1", others]);
    }
}

#[test]
fn a_file_no_rule_wants_is_not_opened() {
    let repo = Repo::standard(&[("a.yaml", BAD), ("notes.txt", "a\n")]);
    let Some(_denied) = deny(&repo, "notes.txt") else {
        return;
    };

    let run = repo.lint(&[]);

    run.is(4, &["t.bad a.yaml:1"]);
    assert_eq!(run.stderr.matches("notes.txt").count(), 0, "{}", run.stderr);
}

#[test]
fn what_takes_the_file_out_of_the_run_takes_the_error_with_it() {
    for (name, config, rule, args) in [
        (
            "ignore",
            format!("{OWN_RULES}ignore: ['sub/x.yaml']\n"),
            BAD_RULE.to_owned(),
            &[][..],
        ),
        (
            "match.not",
            OWN_RULES.to_owned(),
            BAD_RULE.replace(
                r#"glob: "**/*.yaml""#,
                r#"glob: "**/*.yaml", not: "sub/**""#,
            ),
            &[],
        ),
        (
            "a directory",
            OWN_RULES.to_owned(),
            BAD_RULE.to_owned(),
            &["other"],
        ),
    ] {
        let repo = Repo::standard(&[("sub/x.yaml", BAD), ("other/a.yaml", BAD)]);
        repo.write(".dq/config.yaml", &config);
        repo.write(".dq/rules/bad.yml", &rule);
        let Some(_denied) = deny(&repo, "sub/x.yaml") else {
            return;
        };

        let run = repo.lint(args);

        assert_eq!(run.code, 4, "{name}: {}", run.stderr);
        assert_eq!(run.found(), ["t.bad other/a.yaml:1"], "{name}");
    }
}

#[test]
fn staged_reads_the_index_whatever_the_disk_allows() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    repo.write("a.yaml", BAD);
    repo.add();
    let Some(_denied) = deny(&repo, "a.yaml") else {
        return;
    };

    let run = repo.lint(&["--staged"]);

    run.is(4, &["t.bad a.yaml:1"]);
    assert!(!run.stderr.contains("I/O"), "{}", run.stderr);
}

#[test]
fn changed_reports_it_among_the_other_changed_files() {
    let repo = Repo::standard(&[]);
    repo.write("a.yaml", BAD);
    repo.write("b.yaml", BAD);
    let Some(_denied) = deny(&repo, "b.yaml") else {
        return;
    };

    repo.lint(&["--changed", "HEAD"])
        .is(5, &["lint.io b.yaml:1", "t.bad a.yaml:1"]);
}

#[test]
fn a_sparse_checkout_reports_it_as_any_other_does() {
    let repo = Repo::standard(&[("a.yaml", BAD), ("b.yaml", BAD), ("hidden/h.yaml", GOOD)]);
    repo.git(&["sparse-checkout", "set", "--no-cone", "/*", "!/hidden/"]);
    assert!(!repo.path("hidden/h.yaml").exists());
    let Some(_denied) = deny(&repo, "b.yaml") else {
        return;
    };

    repo.lint(&[])
        .is(5, &["lint.io b.yaml:1", "t.bad a.yaml:1"]);
}

/// A link is read as its target's name, which needs nothing of the target.
#[test]
fn a_link_to_an_unreadable_file_is_still_a_text_of_one_line() {
    let repo = ruled(&[TEXT_RULE], &[("needle.txt", "x\n")]);
    std::fs::create_dir(repo.path("data")).expect("mkdir");
    std::os::unix::fs::symlink("../needle.txt", repo.path("data/l")).expect("symlink");
    let Some(_denied) = deny(&repo, "needle.txt") else {
        return;
    };

    repo.lint(&[]).is(4, &["t.text data/l:1"]);
}

/// What ends the run: nothing is linted, and no report is written. A config
/// that cannot be read is exit 3, as any other fault of the config.
#[test]
fn an_unreadable_rule_file_or_config_still_ends_the_run() {
    for (unreadable, code) in [(".dq/rules/bad.yml", 5), (".dq/config.yaml", 3)] {
        let repo = Repo::standard(&[("a.yaml", BAD)]);
        let Some(_denied) = deny(&repo, unreadable) else {
            return;
        };

        for format in ["console", "json"] {
            let run = repo.dq(&["-F", format, "lint"]);
            assert_eq!(
                (run.code, run.stdout.as_str()),
                (code, ""),
                "{unreadable} {format}: {}",
                run.stderr
            );
            let name = unreadable.rsplit('/').next().expect("a name");
            assert!(run.stderr.contains(name), "{}", run.stderr);
        }
    }
}

/// `--doc N` that the readable file has no document for: the unreadable one
/// is still reported, whatever kind of rule wants it.
#[test]
fn doc_does_not_hide_a_file_that_cannot_be_read() {
    for (unreadable, rules) in [
        ("data/s.txt", &[TEXT_RULE, DATA_RULE][..]),
        ("data/u.yaml", &[DATA_RULE]),
    ] {
        let repo = ruled(rules, &[(unreadable, BOTH), ("data/a.yaml", GOOD)]);
        let Some(_denied) = deny(&repo, unreadable) else {
            return;
        };

        let run = repo.dq(&["--doc", "5", "-F", "json", "lint", "data"]);

        assert_eq!(run.code, 5, "{unreadable}: {}", run.stderr);
        assert_eq!(io_results(&run.report()), [io(unreadable)]);
    }
}
