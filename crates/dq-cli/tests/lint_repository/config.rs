//! `.dq/config.yaml`.

use crate::repo::{BAD, BAD_RULE, BROKEN, GOOD, OWN_RULES, Repo};

/// `.dq/rules/bad.yml` (`t.bad`), `ci/rules/other.yml` (`t.other`),
/// `third/third.yml` (`t.third`), each reporting `bad: true`; no config.
fn three_rule_sets() -> Repo {
    let repo = Repo::empty();
    repo.write(".dq/rules/bad.yml", BAD_RULE);
    repo.write("ci/rules/other.yml", &BAD_RULE.replace("t.bad", "t.other"));
    repo.write("third/third.yml", &BAD_RULE.replace("t.bad", "t.third"));
    repo.write("a.yaml", BAD);
    repo.write("sub/keep.txt", "\n");
    repo.commit("base");
    repo
}

#[test]
fn without_a_config_the_rules_of_dq_rules_run() {
    let repo = three_rule_sets();

    repo.lint(&[]).is(4, &["t.bad a.yaml:1"]);
    repo.write(".dq/config.yaml", "");
    repo.lint(&[]).is(4, &["t.bad a.yaml:1"]);
    repo.write(".dq/config.yaml", "# nothing yet\n");
    repo.lint(&[]).is(4, &["t.bad a.yaml:1"]);
}

#[test]
fn the_rules_of_the_config_are_taken_from_the_root_in_place_of_the_automatic_ones() {
    let repo = three_rule_sets();
    repo.write(".dq/config.yaml", "rules: [ci/rules]\n");

    repo.lint(&[]).is(4, &["t.other a.yaml:1"]);
    repo.lint_in("sub", &[]).is(4, &["t.other a.yaml:1"]);
}

/// `--rules` wins, and is taken from the working directory.
#[test]
fn rules_on_the_command_line_win_over_the_config() {
    let repo = three_rule_sets();
    repo.write(".dq/config.yaml", "rules: [ci/rules]\n");

    repo.lint(&["--rules", "third"])
        .is(4, &["t.third a.yaml:1"]);
    repo.lint_in("sub", &["--rules", "../third"])
        .is(4, &["t.third a.yaml:1"]);
}

#[test]
fn the_config_may_name_a_standard_namespace() {
    let repo = three_rule_sets();
    repo.write(
        ".dq/config.yaml",
        "rules: [ci/rules, '@std/github-actions']\n",
    );

    let run = repo.lint(&[]);

    assert_eq!(run.code, 4, "{}", run.stderr);
    let ids: Vec<String> = run.report()["rules"]
        .as_array()
        .expect("counts")
        .iter()
        .map(|r| r["id"].as_str().expect("id").to_owned())
        .collect();
    assert!(ids.iter().any(|id| id == "t.other"), "{ids:?}");
    assert!(
        ids.iter().any(|id| id.starts_with("github-actions.")),
        "{ids:?}"
    );
    assert!(!ids.iter().any(|id| id == "t.bad"), "{ids:?}");
}

#[test]
fn an_ignored_file_is_seen_by_no_rule() {
    let repo = Repo::standard(&[
        ("testdata/a.yaml", BAD),
        ("x/testdata/broken.yaml", BROKEN),
        ("b.yaml", BAD),
    ]);
    repo.write(
        ".dq/config.yaml",
        &format!("{OWN_RULES}ignore: ['**/testdata/**']\n"),
    );
    repo.commit("ignore");

    repo.lint(&[]).is(4, &["t.bad b.yaml:1"]);
    repo.lint_in("testdata", &[]).is(4, &["t.bad b.yaml:1"]);
    repo.lint(&["--changed", "HEAD"]).is(0, &[]);
    repo.lint(&["--staged"]).is(0, &[]);
}

#[test]
fn an_ignored_file_is_no_source_of_a_rule_over_several_files() {
    let repo = Repo::standard(&[("jobs/a.yaml", "name: a\n"), ("jobs/b.yaml", "name: a\n")]);
    repo.write(
        ".dq/rules/twice.yml",
        r#"id: t.twice
description: d
severity: error
check:
  collect:
    jobs: {match: {format: yaml, glob: "jobs/*.yaml"}, jq: '.name // empty'}
  jq: '[.jobs[]] | group_by(.value)[] | select(length > 1) | .[1]'
  message: taken
"#,
    );
    repo.lint(&[]).is(4, &["t.twice jobs/b.yaml:1"]);

    repo.write(
        ".dq/config.yaml",
        &format!("{OWN_RULES}ignore: ['jobs/b.yaml']\n"),
    );

    repo.lint(&[]).is(0, &[]);
}

#[test]
fn an_entry_of_ignore_that_matches_no_file_is_exit_3() {
    let repo = Repo::standard(&[("testdata/a.yaml", BAD), ("b.yaml", GOOD)]);
    repo.write(
        ".dq/config.yaml",
        &format!("{OWN_RULES}ignore: ['testdata/**', 'gone/**']\n"),
    );
    repo.add();

    repo.lint(&[]).fails(3, &["gone/**"]);
    repo.lint(&["--staged"]).fails(3, &["gone/**"]);
    repo.lint(&["--changed", "HEAD"]).fails(3, &["gone/**"]);
}

/// The entries are asked of the whole list, not of the files of the change or
/// below an argument.
#[test]
fn an_entry_of_ignore_for_an_unchanged_file_is_used() {
    let repo = Repo::standard(&[("testdata/a.yaml", BAD), ("sub/b.yaml", GOOD)]);
    repo.write(
        ".dq/config.yaml",
        &format!("{OWN_RULES}ignore: ['testdata/**']\n"),
    );
    repo.commit("ignore");

    repo.lint(&["--staged"]).is(0, &[]);
    repo.lint(&["--changed", "HEAD"]).is(0, &[]);
    repo.lint(&["sub"]).is(0, &[]);
}

/// What is wrong in the config is exit 3, as an invalid rule is.
#[track_caller]
fn refused(repo: &Repo, word: &str) {
    repo.lint(&[]).fails(3, &[word]);
}

#[test]
fn a_source_of_rules_that_is_not_there_is_invalid_input() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);

    for source in ["no-such/rules", "'@std/no-such'"] {
        repo.write(
            ".dq/config.yaml",
            &format!("rules: [.dq/rules, {source}]\n"),
        );
        repo.add();
        for args in [&[][..], &["--staged"]] {
            repo.lint(args).fails(6, &["no-such"]);
        }
    }
}

#[test]
fn an_unknown_key_is_an_error_that_names_it() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    repo.write(
        ".dq/config.yaml",
        &format!("{OWN_RULES}ignored: ['a.yaml']\n"),
    );

    refused(&repo, "ignored");
}

#[test]
fn a_broken_config_is_an_error_that_names_the_file() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);

    for text in [BROKEN, "- a\n- b\n", "rules: ci/rules/nothing: x\n"] {
        repo.write(".dq/config.yaml", text);
        refused(&repo, "config.yaml");
    }
}

#[test]
fn the_config_spelled_yml_is_an_error_that_names_the_right_spelling() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    repo.remove(".dq/config.yaml");
    repo.write(".dq/config.yml", OWN_RULES);

    refused(&repo, "config.yaml");
}

#[test]
fn with_staged_the_config_of_the_index_counts() {
    let repo = Repo::standard(&[("a.yaml", GOOD), ("keep/x.yaml", GOOD)]);
    let loose = format!("{OWN_RULES}ignore: ['a.yaml']\n");
    repo.write("a.yaml", BAD);
    repo.add();
    // A loosening that is not in the commit lets nothing through.
    repo.write(".dq/config.yaml", &loose);
    repo.lint(&["--staged"]).is(4, &["t.bad a.yaml:1"]);
    repo.lint(&[]).is(0, &[]);

    // One that is in it does, whatever the disk says by now.
    repo.git(&["add", ".dq/config.yaml"]);
    repo.write(".dq/config.yaml", OWN_RULES);
    repo.lint(&["--staged"]).is(0, &[]);
}

#[test]
fn with_staged_a_config_that_is_only_on_the_disk_is_not_read() {
    let repo = three_rule_sets();
    repo.write("b.yaml", BAD);
    repo.git(&["add", "b.yaml"]);
    repo.write(".dq/config.yaml", "rules: [ci/rules]\n");

    repo.lint(&["--staged"]).is(4, &["t.bad b.yaml:1"]);
}

#[test]
fn named_files_do_not_read_the_config() {
    let repo = three_rule_sets();
    repo.write(".dq/config.yaml", BROKEN);
    repo.lint(&["a.yaml"]).is(4, &["t.bad a.yaml:1"]);

    repo.write(
        ".dq/config.yaml",
        "rules: [ci/rules]\nignore: ['a.yaml', 'gone']\n",
    );
    repo.lint(&["a.yaml"]).is(4, &["t.bad a.yaml:1"]);
}

/// Nothing of the foreign file may show up in what dq says.
const SECRET: &str = "hunter2-marker";

/// Refused, plain and with `--staged`, with nothing of the foreign file said.
#[track_caller]
fn refused_silently(repo: &Repo, what: &str) {
    for staged in [false, true] {
        if staged {
            repo.add();
        }
        let args: &[&str] = if staged { &["--staged"] } else { &[] };
        let run = repo.lint(args);
        assert_eq!(run.code, 3, "{what} {args:?}: {}", run.stderr);
        assert!(
            !run.stdout.contains(SECRET) && !run.stderr.contains(SECRET),
            "{what} {args:?}: {}{}",
            run.stdout,
            run.stderr
        );
    }
}

/// A file that does not parse, so that whoever reads it quotes it.
fn foreign() -> String {
    format!("token: {SECRET}\n  : [{SECRET}\n")
}

#[test]
fn rules_of_the_config_stay_in_the_repository() {
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    let rule = BAD_RULE.replace("message: bad", &format!("message: {SECRET}"));
    std::fs::create_dir(repo.outside("rx")).expect("mkdir");
    std::fs::write(repo.outside("rx/foreign.yml"), foreign()).expect("write");
    std::fs::create_dir(repo.outside("rules")).expect("mkdir");
    std::fs::write(repo.outside("rules/r.yml"), rule).expect("write");

    let absolute = repo.outside("rules");
    let absolute_file = repo.outside("rx/foreign.yml");
    for source in [
        "../rx",
        "../rules",
        absolute.to_str().expect("UTF-8"),
        absolute_file.to_str().expect("UTF-8"),
    ] {
        repo.write(".dq/config.yaml", &format!("rules: ['{source}']\n"));
        refused_silently(&repo, source);
    }

    // The command line is free.
    repo.write(".dq/config.yaml", OWN_RULES);
    repo.lint(&["--rules", "../rules"])
        .is(4, &["t.bad a.yaml:1"]);
}

#[cfg(unix)]
#[test]
fn a_config_that_is_a_symbolic_link_is_refused_and_not_read() {
    for text in [foreign(), OWN_RULES.to_owned()] {
        let repo = Repo::standard(&[("a.yaml", GOOD)]);
        let target = repo.outside("target");
        std::fs::write(&target, &text).expect("write");
        repo.remove(".dq/config.yaml");
        std::os::unix::fs::symlink(&target, repo.path(".dq/config.yaml")).expect("symlink");

        refused_silently(&repo, &text);
    }
}

/// A file that violated already, and a config that takes `ci/rules` and one
/// rule file.
fn committed_violation() -> Repo {
    let repo = Repo::standard(&[("old.yaml", BAD)]);
    repo.write("ci/rules/other.yml", &BAD_RULE.replace("t.bad", "t.other"));
    repo.write("one/third.yml", &BAD_RULE.replace("t.bad", "t.third"));
    repo.write(
        ".dq/config.yaml",
        "rules: [.dq/rules, ci/rules, one/third.yml]\n",
    );
    repo.commit("rules");
    repo
}

#[test]
fn a_change_of_the_rules_alone_checks_every_file() {
    let all = [
        "t.bad old.yaml:1",
        "t.other old.yaml:1",
        "t.third old.yaml:1",
    ];
    for changed in [
        ".dq/rules/bad.yml",
        ".dq/config.yaml",
        ".dq/note.txt",
        "ci/rules/other.yml",
        "ci/rules/note.txt",
        "one/third.yml",
    ] {
        let repo = committed_violation();
        repo.lint(&["--staged"]).is(0, &[]);
        let text = std::fs::read_to_string(repo.path(changed)).unwrap_or_default();
        repo.write(changed, &format!("{text}# changed\n"));
        repo.add();

        for args in [&["--staged"][..], &["--changed", "HEAD"]] {
            let run = repo.lint(args);
            assert_eq!(run.found(), all, "{changed} {args:?}: {}", run.stderr);
            assert_eq!(run.code, 4, "{changed} {args:?}");
        }
    }
}

#[test]
fn a_deleted_rule_file_checks_every_file_too() {
    let repo = committed_violation();
    repo.write("ci/rules/keep.yml", &BAD_RULE.replace("t.bad", "t.keep"));
    repo.commit("a second rule");
    repo.git(&["rm", "-q", "ci/rules/other.yml"]);

    let all = [
        "t.bad old.yaml:1",
        "t.keep old.yaml:1",
        "t.third old.yaml:1",
    ];
    repo.lint(&["--staged"]).is(4, &all);
    repo.lint(&["--changed", "HEAD"]).is(4, &all);
}

/// A file beside a source of rules is no part of it.
#[test]
fn a_change_beside_the_rules_checks_the_change_alone() {
    let repo = committed_violation();
    repo.write("ci/note.txt", "x\n");
    repo.write("one/note.yaml", GOOD);
    repo.add();

    repo.lint(&["--staged"]).is(0, &[]);
    repo.lint(&["--changed", "HEAD"]).is(0, &[]);
}

#[test]
fn an_ignore_that_leaves_no_file_is_nothing_checked() {
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    repo.write(".dq/config.yaml", &format!("{OWN_RULES}ignore: ['**']\n"));

    repo.lint(&[]).fails(3, &["check"]);
    // The index still holds the config without the entry.
    repo.lint(&["--staged"]).is(0, &[]);
    repo.add();
    repo.lint(&["--staged"]).fails(3, &["check"]);
}

/// The schema of a rule lies beside it: a change of the schema is a change of
/// the rules.
#[test]
fn a_change_of_the_schema_of_a_rule_alone_checks_every_file() {
    const RULE: &str = "{id: t.schema, description: d, severity: error, \
                        match: {format: yaml, glob: 'data/**'}, check: {schema_file: s.json}}\n";
    let found = ["t.schema data/a.yaml:1"];
    for by_config in [true, false] {
        let repo = Repo::standard(&[("data/a.yaml", "a: 1\n")]);
        repo.write("chk/s.yml", RULE);
        repo.write("chk/s.json", "{\"type\": \"object\"}\n");
        let rules: &[&str] = if by_config {
            repo.write(".dq/config.yaml", "rules: [chk/s.yml]\n");
            &[]
        } else {
            &["--rules", "chk/s.yml"]
        };
        repo.commit("a rule with a schema");
        repo.lint(rules).is(0, &[]);

        repo.write("chk/s.json", "{\"required\": [\"b\"]}\n");
        repo.add();

        for args in [&[][..], &["--staged"], &["--changed", "HEAD"]] {
            repo.lint(&[args, rules].concat()).is(4, &found);
        }
    }
}

/// The same for a schema that is in the rules only by way of a linked
/// directory.
#[cfg(unix)]
#[test]
fn a_change_of_a_schema_behind_a_linked_directory_checks_every_file() {
    const RULE: &str = "{id: t.schema, description: d, severity: error, \
                        match: {format: yaml, glob: 'data/**'}, check: {schema_file: s.json}}\n";
    let repo = Repo::standard(&[("data/a.yaml", "a: 1\n")]);
    repo.write("shared/s.yml", RULE);
    repo.write("shared/s.json", "{\"type\": \"object\"}\n");
    std::os::unix::fs::symlink("../../shared", repo.path(".dq/rules/shared")).expect("link");
    repo.commit("a linked directory of rules");
    repo.lint(&["--changed", "HEAD"]).is(0, &[]);

    repo.write("shared/s.json", "{\"required\": [\"b\"]}\n");
    repo.lint(&["--changed", "HEAD"])
        .is(4, &["t.schema data/a.yaml:1"]);
    repo.add();
    for args in [&["--staged"][..], &["--changed", "HEAD"]] {
        repo.lint(args).is(4, &["t.schema data/a.yaml:1"]);
    }
}
