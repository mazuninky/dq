//! `override` of `.dq/config.yaml`: a single rule off, or at another severity.

use serde_json::Value;

use crate::repo::{BAD, BAD_RULE, BROKEN, GOOD, OWN_RULES, Repo, Run};

const WORKFLOW: &str = ".github/workflows/ci.yml";
/// A workflow with no `timeout-minutes` (info) and no `permissions` (warn).
const NO_TIMEOUT: &str =
    "on: [push]\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps: [{run: make}]\n";
const TIMEOUT: &str = "github-actions.has-timeout";
const PERMISSIONS: &str = "github-actions.has-permissions";

/// The rules of `.dq/rules` with `entries`, lines of `id: value`, overridden.
fn overriding(entries: &[&str]) -> String {
    let lines: String = entries.iter().map(|e| format!("  {e}\n")).collect();
    format!("{OWN_RULES}override:\n{lines}")
}

fn configure(repo: &Repo, config: &str) {
    repo.write(".dq/config.yaml", config);
}

/// [`BAD_RULE`] under another id.
fn bad_rule(id: &str) -> String {
    BAD_RULE.replace("t.bad", id)
}

/// `id severity` of each result, sorted.
fn severities(run: &Run) -> Vec<String> {
    let report = run.report();
    let mut all: Vec<String> = report["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|d| {
            format!(
                "{} {}",
                d["rule_id"].as_str().expect("rule_id"),
                d["severity"].as_str().expect("severity")
            )
        })
        .collect();
    all.sort();
    all
}

/// The ids in the counts of `rules`.
fn counted(run: &Run) -> Vec<String> {
    let mut ids: Vec<String> = run.report()["rules"]
        .as_array()
        .expect("counts")
        .iter()
        .map(|r| r["id"].as_str().expect("id").to_owned())
        .collect();
    ids.sort();
    ids
}

fn has(found: &[String], id: &str) -> bool {
    found.iter().any(|f| f.split(' ').next() == Some(id))
}

/// Exit 3 for something the config says, and not because `override` is a key
/// dq does not know.
#[track_caller]
fn rejected(run: &Run, words: &[&str]) {
    run.fails(3, words);
    assert!(
        !run.stderr.contains("unknown field"),
        "the key itself was refused: {}",
        run.stderr
    );
}

// --- off --------------------------------------------------------------------

#[test]
fn a_rule_that_is_off_has_no_finding_and_no_count() {
    for off in ["off", "'off'", "\"off\""] {
        let repo = Repo::standard(&[("a.yaml", BAD)]);
        repo.write(".dq/rules/other.yml", &bad_rule("t.other"));
        configure(&repo, &overriding(&[&format!("t.bad: {off}")]));

        let run = repo.lint(&[]);

        run.is(4, &["t.other a.yaml:1"]);
        assert_eq!(counted(&run), ["t.other"], "{off}");
        assert!(!run.stderr.contains("t.bad"), "{off}: {}", run.stderr);
    }
}

#[test]
fn a_rule_of_std_that_is_off_has_no_finding_and_no_count() {
    let repo = Repo::standard(&[(WORKFLOW, NO_TIMEOUT)]);
    let rules = "rules: [.dq/rules, '@std/github-actions']\n";
    configure(&repo, rules);
    let before = repo.lint(&[]);
    assert!(has(&before.found(), TIMEOUT), "{:?}", before.found());
    assert!(counted(&before).iter().any(|id| id == TIMEOUT));

    configure(&repo, &format!("{rules}override: {{{TIMEOUT}: off}}\n"));
    let run = repo.lint(&[]);

    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(!has(&run.found(), TIMEOUT), "{:?}", run.found());
    assert!(has(&run.found(), PERMISSIONS), "{:?}", run.found());
    assert!(!counted(&run).iter().any(|id| id == TIMEOUT));
    assert!(counted(&run).iter().any(|id| id == PERMISSIONS));
}

/// Each of these rules says something on its own; off, it says nothing and
/// fails nothing.
#[test]
fn whatever_a_rule_would_say_it_says_nothing_when_off() {
    const RAISES: &str = "{id: t.x, description: d, severity: error, \
        match: {format: yaml, glob: 'data/**'}, check: {jq: 'error(\"boom\")', message: m}}\n";
    const STALE_EXCEPT: &str = "{id: t.x, description: d, severity: error, \
        match: {format: yaml, glob: 'data/**'}, check: {jq: 'select(.no)', message: m}, \
        except: [{path: data/a.yaml, reason: r}]}\n";
    const RAISING_WHERE: &str = "{id: t.x, description: d, severity: error, \
        match: {format: yaml, glob: 'data/**'}, check: {jq: ., message: m}, \
        except: [{path: data/a.yaml, where: 'error(\"boom\")', reason: r}]}\n";
    const OVER_FILES: &str = "{id: t.x, description: d, severity: error, check: \
        {collect: {all: {match: {format: yaml, glob: 'data/**'}, jq: '.a'}}, \
        jq: '.all[]', message: m}}\n";
    const SCHEMA: &str = "{id: t.x, description: d, severity: error, \
        match: {format: yaml, glob: 'data/**'}, check: {schema_file: s.json}}\n";
    const COMPOSITE: &str = r#"id: t.x
description: d
severity: error
match: {format: yaml, glob: 'data/**'}
check:
  extract: '[{value: .config, format: "json", anchor: "/config"}]'
  nested: {id: t.x.in, description: d, severity: error, match: {format: json}, check: {jq: 'select(.debug)', message: on}}
  message: cfg
"#;
    for (name, rule) in [
        ("raises", RAISES),
        ("an except that covers nothing", STALE_EXCEPT),
        ("a where that raises", RAISING_WHERE),
        ("over several files", OVER_FILES),
        ("a schema", SCHEMA),
        ("composite, parses", COMPOSITE),
    ] {
        let repo = Repo::standard(&[
            ("data/a.yaml", "a: 1\nconfig: '{\"debug\": true}'\n"),
            ("data/b.yaml", "a: 2\nconfig: '{'\n"),
        ]);
        repo.write(".dq/rules/x.yml", rule);
        repo.write(".dq/rules/s.json", r#"{"required": ["zz"]}"#);
        let before = repo.lint(&[]);
        assert!(!before.found().is_empty(), "{name}: {}", before.stderr);
        assert_ne!(before.code, 0, "{name}");

        configure(&repo, &overriding(&["t.x: off"]));
        let run = repo.lint(&[]);

        assert_eq!(run.code, 0, "{name}: {}", run.stderr);
        assert!(run.found().is_empty(), "{name}: {:?}", run.found());
        assert_eq!(counted(&run), ["t.bad"], "{name}");
        assert!(!run.stderr.contains("t.x"), "{name}: {}", run.stderr);
        let console = repo.dq(&["lint"]);
        assert_eq!(
            (console.code, console.stdout.as_str()),
            (0, "no findings\n"),
            "{name}: {}",
            console.stderr
        );
    }
}

/// `data/broken.yaml` is asked for by `t.data` alone: `.dq/rules/keep.yml`
/// keeps to `keep/`.
#[test]
fn a_file_only_a_rule_that_is_off_asks_for_is_not_opened() {
    const DOCUMENT: &str = "{id: t.data, description: d, severity: error, \
        match: {format: yaml, glob: 'data/**'}, check: {jq: 'select(.bad == true)', message: bad}}\n";
    const SOURCE: &str = "{id: t.data, description: d, severity: error, check: \
        {collect: {all: {match: {format: yaml, glob: 'data/**'}, jq: '.a'}}, \
        jq: '.all[]', message: m}}\n";
    for rule in [DOCUMENT, SOURCE] {
        let repo = Repo::standard(&[("data/broken.yaml", BROKEN), ("keep/a.yaml", GOOD)]);
        repo.remove(".dq/rules/bad.yml");
        repo.write(
            ".dq/rules/keep.yml",
            &bad_rule("t.keep").replace("**/*.yaml", "keep/**"),
        );
        repo.write(".dq/rules/data.yml", rule);
        let before = repo.lint(&[]);
        assert_eq!(before.code, 3, "{}", before.stderr);
        assert!(has(&before.found(), "lint.parse"), "{:?}", before.found());

        configure(&repo, &overriding(&["t.data: off"]));

        repo.lint(&[]).is(0, &[]);
    }
}

#[test]
fn require_used_does_not_ask_about_a_rule_that_is_off() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    repo.write(
        ".dq/rules/x.yml",
        &bad_rule("t.x").replace("**/*.yaml", "nowhere/**"),
    );
    repo.lint(&["--require-used"])
        .is(3, &["lint.unused_rule .dq/rules/x.yml:1"]);

    configure(&repo, &overriding(&["t.x: off"]));

    repo.lint(&["--require-used"]).is(0, &[]);
}

#[test]
fn with_every_rule_off_there_is_no_rule_at_all() {
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    configure(&repo, &overriding(&["t.bad: off"]));
    repo.commit("off");

    for args in [
        &[][..],
        &["--staged"],
        &["--changed", "HEAD"],
        &["--rules", ".dq/rules"],
        // Naming the very file of the rule does not bring it back.
        &["--rules", ".dq/rules/bad.yml"],
    ] {
        repo.lint(args).fails(6, &["rule"]);
    }
}

#[test]
fn a_whole_set_of_std_and_the_own_rules_off_is_no_rule_at_all() {
    let repo = Repo::standard(&[(WORKFLOW, NO_TIMEOUT)]);
    configure(
        &repo,
        "rules: [.dq/rules, '@std/github-actions']\noverride:\n  \
         t.bad: off\n  github-actions.has-timeout: off\n  \
         github-actions.has-permissions: off\n  \
         github-actions.action-pinned-by-sha: off\n  \
         github-actions.no-pull-request-target-with-checkout: off\n",
    );

    repo.lint(&[]).fails(6, &["rule"]);
}

// --- another severity -------------------------------------------------------

/// The severity in every report of the one finding of `t.bad`.
#[track_caller]
fn reported_as(repo: &Repo, severity: &str, level: &str, code: i32, strict: i32) {
    let run = repo.lint(&[]);
    assert_eq!(run.code, code, "{severity}: {}", run.stderr);
    assert_eq!(severities(&run), [format!("t.bad {severity}")]);
    assert_eq!(repo.lint(&["--strict"]).code, strict, "{severity} --strict");

    let console = repo.dq(&["lint"]);
    assert_eq!(
        (console.code, console.stdout),
        (code, format!("a.yaml:1:6: {severity}: bad [t.bad]\n"))
    );

    let sarif = repo.dq(&["-F", "sarif", "lint"]);
    assert_eq!(sarif.code, code, "{}", sarif.stderr);
    let sarif: Value = serde_json::from_str(&sarif.stdout).expect("SARIF");
    assert_eq!(sarif["runs"][0]["results"][0]["level"], level);
    // A descriptor need not give a level; if it does, it is the same.
    let descriptor = &sarif["runs"][0]["tool"]["driver"]["rules"][0];
    assert_eq!(descriptor["id"], "t.bad");
    let default = &descriptor["defaultConfiguration"]["level"];
    assert!(default.is_null() || default == level, "{default}");

    let junit = repo.dq(&["-F", "junit", "lint"]);
    assert_eq!(junit.code, code, "{}", junit.stderr);
    let kind = if severity == "warn" {
        "warning"
    } else {
        severity
    };
    assert!(
        junit.stdout.contains(&format!("<failure type=\"{kind}\"")),
        "{}",
        junit.stdout
    );

    let tap = repo.dq(&["-F", "tap", "lint"]);
    assert_eq!(tap.code, code, "{}", tap.stderr);
    assert!(
        tap.stdout.contains(&format!("  severity: {severity}\n")),
        "{}",
        tap.stdout
    );
}

#[test]
fn a_severity_replaces_that_of_the_rule_in_every_report_and_exit_code() {
    for (of_rule, set, level, code, strict) in [
        ("error", "warn", "warning", 0, 1),
        ("error", "info", "note", 0, 0),
        ("warn", "error", "error", 4, 4),
        ("warn", "info", "note", 0, 0),
        ("info", "warn", "warning", 0, 1),
        ("info", "error", "error", 4, 4),
        ("error", "error", "error", 4, 4),
    ] {
        let repo = Repo::standard(&[("a.yaml", BAD)]);
        repo.write(
            ".dq/rules/bad.yml",
            &BAD_RULE.replace("severity: error", &format!("severity: {of_rule}")),
        );
        configure(&repo, &overriding(&[&format!("t.bad: {set}")]));

        reported_as(&repo, set, level, code, strict);
    }
}

#[test]
fn a_severity_of_one_rule_leaves_the_others() {
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    repo.write(".dq/rules/other.yml", &bad_rule("t.other"));
    configure(&repo, &overriding(&["t.bad: warn"]));

    let run = repo.lint(&[]);

    assert_eq!(run.code, 4, "{}", run.stderr);
    assert_eq!(severities(&run), ["t.bad warn", "t.other error"]);
}

#[test]
fn a_severity_holds_for_every_kind_of_rule() {
    const SCHEMA: &str = "{id: t.x, description: d, severity: error, \
        match: {format: yaml, glob: 'data/**'}, check: {schema_file: s.json}}\n";
    const OVER_FILES: &str = "{id: t.x, description: d, severity: error, check: \
        {collect: {all: {match: {format: yaml, glob: 'data/**'}, jq: '.a'}}, \
        jq: '.all[]', message: m}}\n";
    const COMPOSITE: &str = r#"id: t.x
description: d
severity: error
match: {format: yaml, glob: 'data/**'}
check:
  extract: '[{value: .config, format: "json", anchor: "/config"}]'
  nested: {id: t.x.in, description: d, severity: error, match: {format: json}, check: {jq: 'select(.debug)', message: on}}
  message: cfg
"#;
    // A composite reports under the id of its nested rule.
    for (name, rule, id) in [
        ("a schema", SCHEMA, "t.x"),
        ("over several files", OVER_FILES, "t.x"),
        ("composite", COMPOSITE, "t.x.in"),
    ] {
        let repo = Repo::standard(&[("data/a.yaml", "a: 1\nconfig: '{\"debug\": true}'\n")]);
        repo.write(".dq/rules/x.yml", rule);
        repo.write(".dq/rules/s.json", r#"{"required": ["zz"]}"#);
        let before = repo.lint(&[]);
        assert_eq!(before.code, 4, "{name}: {}", before.stderr);
        assert_eq!(severities(&before), [format!("{id} error")], "{name}");

        configure(&repo, &overriding(&["t.x: warn"]));
        let run = repo.lint(&[]);

        assert_eq!(run.code, 0, "{name}: {}", run.stderr);
        assert_eq!(severities(&run), [format!("{id} warn")], "{name}");
        assert_eq!(repo.lint(&["--strict"]).code, 1, "{name}");
    }
}

/// The finding about a text that does not parse is an error whatever the rule
/// says of itself, until `override` says otherwise.
#[test]
fn a_severity_holds_for_a_text_a_composite_cannot_parse() {
    const COMPOSITE: &str = r#"id: t.x
description: d
severity: warn
match: {format: yaml, glob: 'data/**'}
check:
  extract: '[{value: .config, format: "json", anchor: "/config"}]'
  nested: {id: t.x.in, description: d, severity: warn, match: {format: json}, check: {jq: 'select(.debug)', message: on}}
  message: cfg
"#;
    let repo = Repo::standard(&[("data/a.yaml", "config: '{'\n")]);
    repo.write(".dq/rules/x.yml", COMPOSITE);
    let before = repo.lint(&[]);
    assert_eq!(before.code, 4, "{}", before.stderr);
    assert_eq!(severities(&before), ["t.x.parse-failed error"]);

    for (set, code) in [("info", 0), ("warn", 0), ("error", 4)] {
        configure(&repo, &overriding(&[&format!("t.x: {set}")]));
        let run = repo.lint(&[]);
        assert_eq!(run.code, code, "{set}: {}", run.stderr);
        assert_eq!(severities(&run), [format!("t.x.parse-failed {set}")]);
    }

    configure(&repo, &overriding(&["t.x: off"]));
    repo.lint(&[]).is(0, &[]);
}

// --- whatever loaded the rule -----------------------------------------------

/// A repository with a finding of `t.bad` and one of `@std`.
fn both() -> Repo {
    Repo::standard(&[("a.yaml", BAD), (WORKFLOW, NO_TIMEOUT)])
}

#[test]
fn override_holds_whatever_loaded_the_rule() {
    for (config, args, id) in [
        ("", &[][..], "t.bad"),
        ("", &[], TIMEOUT),
        ("rules: [.dq/rules]\n", &[], "t.bad"),
        ("rules: ['@std/github-actions']\n", &[], TIMEOUT),
        ("", &["--rules", "@std/github-actions"], TIMEOUT),
        ("", &["--rules", ".dq/rules"], "t.bad"),
        ("", &["--rules", ".dq/rules/bad.yml"], "t.bad"),
        ("", &[".github", "a.yaml", "."], TIMEOUT),
        ("", &[".github", "a.yaml", "."], "t.bad"),
    ] {
        let case = format!("{config:?} {args:?} {id}");
        let repo = both();
        // A second rule, so that one stays when `t.bad` is off.
        repo.write(".dq/rules/keep.yml", &bad_rule("t.keep"));
        let args: Vec<&str> = if args.last() == Some(&".dq/rules/bad.yml") {
            [args, &["--rules", ".dq/rules/keep.yml"]].concat()
        } else {
            args.to_vec()
        };
        configure(&repo, config);
        assert!(has(&repo.lint(&args).found(), id), "{case}");

        configure(&repo, &format!("{config}override: {{{id}: off}}\n"));
        let off = repo.lint(&args);
        assert!(!has(&off.found(), id), "{case}: {}", off.stderr);
        assert!(!counted(&off).iter().any(|c| c == id), "{case}");

        configure(&repo, &format!("{config}override: {{{id}: warn}}\n"));
        let warn = severities(&repo.lint(&args));
        assert!(warn.contains(&format!("{id} warn")), "{case}: {warn:?}");
    }
}

#[test]
fn a_severity_of_a_rule_of_std_counts_for_the_exit_code() {
    let repo = both();
    repo.remove("a.yaml");
    configure(
        &repo,
        &format!("rules: ['@std/github-actions']\noverride: {{{TIMEOUT}: error}}\n"),
    );

    let run = repo.lint(&[]);

    assert_eq!(run.code, 4, "{}", run.stderr);
    assert!(
        severities(&run).contains(&format!("{TIMEOUT} error")),
        "{:?}",
        severities(&run)
    );
}

// --- who does not read it ---------------------------------------------------

#[test]
fn named_files_and_check_do_not_read_override() {
    for entries in [
        &["t.bad: off"][..],
        &["t.bad: warn"],
        &["t.nobody: off"],
        &["t.bad: fatal"],
        &["lint.parse: off"],
    ] {
        let repo = Repo::standard(&[("a.yaml", BAD)]);
        configure(&repo, &overriding(entries));

        for run in [
            repo.lint(&["a.yaml"]),
            repo.lint(&["--rules", ".dq/rules", "a.yaml"]),
            repo.dq(&[
                "-F",
                "json",
                "check",
                "--rule",
                ".dq/rules/bad.yml",
                "a.yaml",
            ]),
        ] {
            assert_eq!(run.code, 4, "{entries:?}: {}", run.stderr);
            assert_eq!(severities(&run), ["t.bad error"], "{entries:?}");
        }
    }
}

#[test]
fn fix_does_not_read_override() {
    for entry in ["t.bad: off", "t.bad: fatal"] {
        for args in [
            &["-i", "fix", "a.yaml"][..],
            &["-i", "fix", "--rules", ".dq/rules", "a.yaml"],
        ] {
            let repo = Repo::standard(&[("a.yaml", BAD)]);
            repo.write(
                ".dq/rules/bad.yml",
                &format!("{BAD_RULE}fix: {{jq: '.bad = false'}}\n"),
            );
            configure(&repo, &overriding(&[entry]));

            let run = repo.dq(args);

            assert_eq!(run.code, 0, "{entry} {args:?}: {}", run.stderr);
            let fixed = std::fs::read_to_string(repo.path("a.yaml")).expect("read");
            assert_eq!(fixed, GOOD, "{entry} {args:?}");
        }
    }
}

// --- errors -----------------------------------------------------------------

#[test]
fn an_id_nobody_knows_is_exit_3_with_the_ids_that_are_close() {
    for (id, close) in [
        ("t.bda", "t.bad"),
        ("github-actions.has-timeot", TIMEOUT),
        ("markdown.no-inline-htm", "markdown.no-inline-html"),
        ("zzz.nothing-like-it", "zzz.nothing-like-it"),
    ] {
        for value in ["off", "warn"] {
            let repo = Repo::standard(&[("a.yaml", GOOD)]);
            configure(&repo, &overriding(&[&format!("{id}: {value}")]));
            repo.add();

            for args in [&[][..], &["--staged"], &["--changed", "HEAD"]] {
                rejected(&repo.lint(args), &[id, close]);
            }
        }
    }
}

/// The question is asked of the list, not of what a commit changes.
#[test]
fn an_id_nobody_knows_is_an_error_with_nothing_staged() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    configure(&repo, &overriding(&["t.bda: off"]));
    repo.commit("typo");

    rejected(&repo.lint(&["--staged"]), &["t.bda"]);
}

#[test]
fn a_rule_of_std_no_file_calls_for_is_no_unknown_id() {
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    configure(
        &repo,
        &overriding(&[
            "k8s.no-latest-tag: off",
            "markdown.no-inline-html: warn",
            "github-actions.has-timeout: error",
        ]),
    );

    repo.lint(&[]).is(4, &["t.bad a.yaml:1"]);
}

/// Other rules are loaded than the config is written for.
#[test]
fn with_rules_on_the_command_line_an_unknown_id_is_no_error() {
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    repo.write("other/other.yml", &bad_rule("t.other"));
    configure(&repo, &overriding(&["t.nobody: off", "t.other: warn"]));
    rejected(&repo.lint(&[]), &["t.nobody"]);

    let run = repo.lint(&["--rules", "other"]);

    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(severities(&run), ["t.other warn"]);
}

#[test]
fn the_results_of_dq_itself_cannot_be_overridden() {
    for id in [
        "lint.parse",
        "lint.rule_error",
        "lint.unused_rule",
        "lint.unused_exception",
        "lint.nothing_checked",
        "lint.templated_file",
    ] {
        for value in ["off", "warn"] {
            let repo = Repo::standard(&[("a.yaml", GOOD)]);
            configure(&repo, &overriding(&[&format!("{id}: {value}")]));

            for args in [&[][..], &["--rules", ".dq/rules"]] {
                rejected(&repo.lint(args), &[id, "override"]);
            }
        }
    }
}

#[test]
fn a_value_that_is_no_severity_nor_off_is_exit_3() {
    for value in [
        "true",
        "false",
        "~",
        "",
        "fatal",
        "Off",
        "Error",
        "1",
        "[warn]",
        "{level: warn}",
    ] {
        let repo = Repo::standard(&[("a.yaml", GOOD)]);
        configure(&repo, &overriding(&[&format!("t.bad: {value}")]));

        // Also with other rules named, and whichever entry comes first.
        for args in [&[][..], &["--rules", ".dq/rules"]] {
            let run = repo.lint(args);
            rejected(&run, &["t.bad", "error", "warn", "info", "off"]);
        }
    }
}

#[test]
fn a_key_given_twice_is_exit_3() {
    for second in ["warn", "off"] {
        let repo = Repo::standard(&[("a.yaml", GOOD)]);
        configure(
            &repo,
            &overriding(&["t.bad: off", &format!("t.bad: {second}")]),
        );

        rejected(&repo.lint(&[]), &["t.bad"]);
    }
}

#[test]
fn an_override_that_is_no_mapping_is_exit_3() {
    for value in ["[t.bad]", "[]", "off", "1", "true", "\n  - t.bad: off"] {
        let repo = Repo::standard(&[("a.yaml", GOOD)]);
        configure(&repo, &format!("{OWN_RULES}override: {value}\n"));

        rejected(&repo.lint(&[]), &["config.yaml", "override"]);
    }
}

#[test]
fn an_empty_override_is_fine() {
    for value in [" {}", " ~", ""] {
        let repo = Repo::standard(&[("a.yaml", BAD)]);
        configure(&repo, &format!("{OWN_RULES}override:{value}\n"));

        let run = repo.lint(&[]);

        assert_eq!(run.code, 4, "override:{value}: {}", run.stderr);
        assert_eq!(run.found(), ["t.bad a.yaml:1"], "override:{value}");
    }
}

// --- --staged and --changed -------------------------------------------------

#[test]
fn with_staged_the_override_of_the_index_counts() {
    for (entry, code, staged) in [
        ("t.bad: off", 0, &[][..]),
        ("t.bad: warn", 0, &["t.bad warn"]),
    ] {
        let repo = Repo::standard(&[("a.yaml", GOOD)]);
        // `t.keep` stays when `t.bad` is off.
        repo.write(
            ".dq/rules/keep.yml",
            &bad_rule("t.keep").replace("**/*.yaml", "a.yaml"),
        );
        repo.commit("keep");
        repo.write("b.yaml", BAD);
        repo.git(&["add", "b.yaml"]);

        // On the disk alone: not read.
        configure(&repo, &overriding(&[entry]));
        let run = repo.lint(&["--staged"]);
        assert_eq!(run.code, 4, "{entry}: {}", run.stderr);
        assert_eq!(severities(&run), ["t.bad error"], "{entry}");

        // In the index: read, whatever the disk says by now.
        repo.git(&["add", ".dq/config.yaml"]);
        configure(&repo, OWN_RULES);
        let run = repo.lint(&["--staged"]);
        assert_eq!(run.code, code, "{entry}: {}", run.stderr);
        assert_eq!(severities(&run), staged, "{entry}");
    }
}

#[test]
fn a_change_of_override_alone_checks_every_file() {
    for (before, after, code, found) in [
        ("t.bad: off", None, 4, "t.bad error"),
        ("t.bad: warn", None, 4, "t.bad error"),
        ("t.bad: info", Some("t.bad: warn"), 0, "t.bad warn"),
    ] {
        let repo = Repo::standard(&[("old.yaml", BAD)]);
        repo.write(
            ".dq/rules/keep.yml",
            &bad_rule("t.keep").replace("**/*.yaml", ".dq/**"),
        );
        configure(&repo, &overriding(&[before]));
        repo.commit("override");
        repo.lint(&["--staged"]).is(0, &[]);

        let entries: Vec<&str> = after.into_iter().collect();
        let config = if entries.is_empty() {
            OWN_RULES.to_owned()
        } else {
            overriding(&entries)
        };
        configure(&repo, &config);
        repo.add();

        for args in [&["--staged"][..], &["--changed", "HEAD"]] {
            let run = repo.lint(args);
            assert_eq!(run.code, code, "{before} {args:?}: {}", run.stderr);
            assert_eq!(severities(&run), [found], "{before} {args:?}");
        }
    }
}

// --- two rules with one id --------------------------------------------------

#[test]
fn an_id_two_loaded_rules_have_stands_for_both() {
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    repo.write(
        "more/again.yml",
        &BAD_RULE.replace("message: bad", "message: again"),
    );
    let rules = "rules: [.dq/rules, more]\n";
    configure(&repo, rules);
    let before = repo.lint(&[]);
    assert_eq!(severities(&before), ["t.bad error", "t.bad error"]);

    configure(&repo, &format!("{rules}override: {{t.bad: warn}}\n"));
    let run = repo.lint(&[]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(severities(&run), ["t.bad warn", "t.bad warn"]);

    configure(&repo, &format!("{rules}override: {{t.bad: off}}\n"));
    repo.lint(&[]).fails(6, &["rule"]);
}

// --- -v ---------------------------------------------------------------------

/// A line of stderr that names `id` and says it is off.
fn says_off(stderr: &str, id: &str) -> bool {
    stderr.lines().any(|line| {
        line.contains(id)
            && line
                .split(|c: char| !c.is_ascii_alphabetic())
                .any(|word| word.eq_ignore_ascii_case("off"))
    })
}

#[test]
fn verbose_names_the_rules_that_are_off_and_no_other() {
    let repo = both();
    repo.write(".dq/rules/keep.yml", &bad_rule("t.keep"));
    configure(
        &repo,
        &format!(
            "rules: [.dq/rules, '@std/github-actions']\n\
             override: {{t.bad: off, {TIMEOUT}: off, {PERMISSIONS}: info}}\n"
        ),
    );

    let run = repo.dq(&["-v", "lint"]);

    assert_eq!(run.code, 4, "{}", run.stderr);
    for id in ["t.bad", TIMEOUT] {
        assert!(says_off(&run.stderr, id), "{id}: {}", run.stderr);
        assert!(!run.stdout.contains(id), "{id}: {}", run.stdout);
    }
    for id in ["t.keep", PERMISSIONS] {
        assert!(!says_off(&run.stderr, id), "{id}: {}", run.stderr);
    }
    let quiet = repo.dq(&["lint"]);
    assert!(!quiet.stderr.contains("t.bad"), "{}", quiet.stderr);
}

#[test]
fn off_silences_a_rule_that_loads_and_does_not_compile() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    repo.write(
        ".dq/rules/x.yml",
        "{id: t.x, description: d, severity: error, match: {format: yaml}, \
         check: {jq: '.a.[', message: m}}\n",
    );
    repo.lint(&[]).fails(3, &["t.x", "compile"]);

    configure(&repo, &overriding(&["t.x: off"]));

    repo.lint(&[]).is(0, &[]);
}

// --- what a message quotes ---------------------------------------------------

/// A line break, ESC and a right-to-left override, as a double-quoted YAML
/// scalar spells them.
const HOSTILE: &str = r"\nerror: forged\x1b[2K\u202E";

/// One line on stderr, with none of the characters of [`HOSTILE`] as they are.
#[track_caller]
fn one_clean_line(repo: &Repo, code: i32, config: &str) {
    configure(repo, config);
    let run = repo.lint(&[]);
    assert_eq!(run.code, code, "{config}: {:?}", run.stderr);
    assert_eq!(run.stderr.lines().count(), 1, "{config}: {:?}", run.stderr);
    for raw in ['\x1b', '\r', '\u{202e}'] {
        assert!(
            !run.stderr.contains(raw),
            "{config}: {raw:?} in {:?}",
            run.stderr
        );
    }
    // The text is quoted, so the line is about it.
    assert!(run.stderr.contains("forged"), "{config}: {:?}", run.stderr);
}

#[test]
fn a_text_of_the_config_never_adds_a_line_or_a_control_character_to_stderr() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    for (code, config) in [
        (3, overriding(&[&format!("\"t.x{HOSTILE}\": off")])),
        (3, overriding(&[&format!("\"t.x{HOSTILE}\": fatal")])),
        (3, overriding(&[&format!("\"lint.x{HOSTILE}\": off")])),
        (3, overriding(&[&format!("t.bad: \"x{HOSTILE}\"")])),
        (3, format!("{OWN_RULES}ignore: [\"gone{HOSTILE}\"]\n")),
        (3, format!("{OWN_RULES}ignore: [\"[{HOSTILE}\"]\n")),
        (6, format!("rules: [\"gone{HOSTILE}\"]\n")),
        (3, format!("rules: [\"../gone{HOSTILE}\"]\n")),
    ] {
        one_clean_line(&repo, code, &config);
    }
}

#[test]
fn a_suggested_id_never_adds_a_line_or_a_control_character_to_stderr() {
    for raw in [r"\n", r"\x1b", r"\u202E"] {
        let repo = Repo::standard(&[("a.yaml", GOOD)]);
        repo.write(
            ".dq/rules/x.yml",
            &bad_rule(&format!("\"t.forged{raw}name\"")),
        );
        let config = overriding(&["t.forgedname: off"]);
        one_clean_line(&repo, 3, &config);
        let run = repo.lint(&[]);
        assert!(run.stderr.contains("did you mean"), "{:?}", run.stderr);
    }
}

#[test]
fn an_unknown_id_with_nothing_close_says_to_correct_or_remove_it() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    configure(&repo, &overriding(&["zzz.nothing-like-it: off"]));

    rejected(
        &repo.lint(&[]),
        &["zzz.nothing-like-it", "correct", "remove"],
    );
}

// --- what off leaves --------------------------------------------------------

#[test]
fn require_used_with_every_own_rule_off_names_override() {
    let repo = Repo::standard(&[("a.yaml", GOOD), (WORKFLOW, NO_TIMEOUT)]);
    let rules = "rules: [.dq/rules, '@std/github-actions']\n";
    configure(&repo, rules);
    assert_eq!(repo.lint(&["--require-used"]).code, 0);

    configure(&repo, &format!("{rules}override: {{t.bad: off}}\n"));

    repo.lint(&["--require-used"]).fails(6, &["override"]);
}

#[test]
fn nothing_checked_names_override_when_a_rule_is_off() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    repo.write(
        ".dq/rules/x.yml",
        &bad_rule("t.x").replace("**/*.yaml", "nowhere/**"),
    );
    repo.lint(&[]).is(0, &[]);

    configure(&repo, &overriding(&["t.bad: off"]));

    let run = repo.lint(&[]);
    assert_eq!(run.code, 3, "{}", run.stderr);
    let report = run.report();
    let result = &report["diagnostics"][0];
    assert_eq!(result["rule_id"], "lint.nothing_checked");
    let message = result["message"].as_str().expect("message");
    assert!(message.contains("override"), "{message}");
    repo.dq(&["lint"]).fails(3, &["override"]);

    // With no rule off there is nothing to say of `override`.
    repo.remove(".dq/rules/bad.yml");
    configure(&repo, OWN_RULES);
    let run = repo.dq(&["lint"]);
    run.fails(3, &["check"]);
    assert!(!run.stderr.contains("override"), "{}", run.stderr);
}

/// A composite whose nested rule is `t.bad`, as the rule of `.dq/rules` is.
const NESTING: &str = r#"id: t.outer
description: d
severity: error
match: {format: yaml, glob: 'data/**'}
check:
  extract: '[{value: .config, format: "json", anchor: "/config"}]'
  nested: {id: t.bad, description: d, severity: error, match: {format: json}, check: {jq: 'select(.debug)', message: on}}
  message: cfg
"#;

#[test]
fn an_id_that_a_nested_rule_has_too_is_a_warning_that_names_the_outer_rule() {
    for value in ["off", "info"] {
        let repo = Repo::standard(&[("a.yaml", GOOD)]);
        configure(&repo, &overriding(&[&format!("t.bad: {value}")]));
        repo.write(".dq/rules/keep.yml", &bad_rule("t.keep"));

        let alone = repo.lint(&[]);
        assert_eq!(alone.code, 0, "{value}: {}", alone.stderr);
        assert!(!alone.stderr.contains("WARN"), "{value}: {}", alone.stderr);

        repo.write(".dq/rules/outer.yml", NESTING);
        let run = repo.lint(&[]);

        assert_eq!(run.code, 0, "{value}: {}", run.stderr);
        assert!(
            run.stderr
                .lines()
                .any(|l| l.contains("WARN") && l.contains("t.bad") && l.contains("t.outer")),
            "{value}: {}",
            run.stderr
        );
    }
}

/// The prefix of dq's own results does not take a rule of one's own out of
/// reach.
#[test]
fn a_rule_of_ones_own_with_the_prefix_of_dq_can_be_overridden() {
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    repo.write(".dq/rules/bad.yml", &bad_rule("lint.mine"));
    repo.write(".dq/rules/keep.yml", &bad_rule("t.keep"));
    repo.lint(&[])
        .is(4, &["lint.mine a.yaml:1", "t.keep a.yaml:1"]);

    configure(&repo, &overriding(&["lint.mine: off"]));
    repo.lint(&[]).is(4, &["t.keep a.yaml:1"]);

    configure(&repo, &overriding(&["lint.mine: warn"]));
    let run = repo.lint(&[]);
    assert_eq!(severities(&run), ["lint.mine warn", "t.keep error"]);

    configure(&repo, &overriding(&["lint.parse: off"]));
    rejected(&repo.lint(&[]), &["lint.parse", "override"]);
}
