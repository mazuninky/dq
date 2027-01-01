//! Pattern rules, and `match.not`, over a repository: which files are opened,
//! the text of the index, symbolic links, counts, "nothing checked" and
//! `override`.

use serde_json::{Value, json};

use crate::repo::{BAD, BAD_RULE, BROKEN, OWN_RULES, Repo};

/// `.dq/rules/text.yml`: `needle` in any file outside `.dq/`.
const TEXT: &str = r#"id: t.text
description: d
severity: error
match: {not: ".dq/**"}
check: {pattern: 'needle', message: found}
"#;

/// A repository whose only rule is `rule`, with `files` committed.
fn repo(rule: &str, files: &[(&str, &str)]) -> Repo {
    let repo = Repo::empty();
    repo.write(".dq/rules/text.yml", rule);
    repo.write(".dq/config.yaml", OWN_RULES);
    for (path, text) in files {
        repo.write(path, text);
    }
    repo.commit("base");
    repo
}

fn write_bytes(repo: &Repo, path: &str, bytes: &[u8]) {
    std::fs::write(repo.path(path), bytes).expect("write");
}

#[test]
fn a_file_of_any_name_is_checked() {
    let repo = repo(
        TEXT,
        &[
            ("main.swift", "needle\n"),
            ("Makefile", "needle\n"),
            ("bin/run", "x\nneedle\n"),
            (".env", "needle\n"),
            ("clean.rs", "x\n"),
        ],
    );

    repo.lint(&[]).is(
        4,
        &[
            "t.text .env:1",
            "t.text Makefile:1",
            "t.text bin/run:2",
            "t.text main.swift:1",
        ],
    );
}

#[test]
fn a_file_only_a_pattern_rule_wants_is_not_parsed() {
    let template = "{{ if .x }}\nkind: Pod # needle\n{{ end }}\n";
    let repo = repo(
        TEXT,
        &[("broken.yaml", BROKEN), ("templated.yaml", template)],
    );

    repo.lint(&[]).is(4, &["t.text templated.yaml:2"]);
}

#[test]
fn a_jq_rule_beside_it_still_wants_the_file_parsed() {
    let repo = repo(TEXT, &[("a.yaml", "needle: [1,\n")]);
    repo.write(".dq/rules/bad.yml", BAD_RULE);

    let run = repo.lint(&[]);

    run.is(3, &["lint.parse a.yaml:2", "t.text a.yaml:1"]);
}

/// A file named alone is no run over the repository: the rules of `.dq/rules`
/// apply to it as to any.
#[test]
fn a_file_named_alone_is_taken_by_the_rules_of_the_repository() {
    let repo = repo(TEXT, &[("main.swift", "needle\n")]);

    let run = repo.lint(&["main.swift"]);

    run.is(4, &["t.text main.swift:1"]);
}

#[test]
fn staged_reads_the_text_of_the_index() {
    let repo = repo(TEXT, &[("a.txt", "x\n"), ("b.txt", "x\n")]);
    repo.write("a.txt", "x\nneedle\n");
    repo.write("b.txt", "y\n");
    repo.add();
    repo.write("a.txt", "x\n");
    repo.write("b.txt", "needle\n");

    repo.lint(&["--staged"]).is(4, &["t.text a.txt:2"]);
}

#[test]
fn counts_are_of_the_text_files_the_rule_checked() {
    let repo = repo(TEXT, &[("a.txt", "x\n"), ("b.swift", "x\n")]);
    write_bytes(&repo, "c.bin", b"needle\0\n");
    repo.commit("a binary");

    let run = repo.lint(&[]);

    run.is(0, &[]);
    assert_eq!(run.report()["rules"], json!([{"id": "t.text", "files": 2}]));
}

#[test]
fn nothing_checked_is_said_of_binaries_and_of_a_glob_that_takes_nothing() {
    let repo = repo(
        &TEXT.replace(r#"not: ".dq/**""#, r#"glob: "*.bin""#),
        &[("a.txt", "needle\n")],
    );
    repo.lint(&[]).fails(3, &["no ", "check"]);

    write_bytes(&repo, "c.bin", b"needle\0\n");
    repo.lint(&[]).fails(3, &["no ", "check"]);
    repo.add();
    repo.lint(&["--staged"]).is(0, &[]);

    repo.write("d.bin", "x\n");
    repo.lint(&[]).is(0, &[]);
}

/// `not` is asked before a file is opened.
#[test]
fn not_keeps_a_jq_rule_away_from_a_broken_file() {
    let rule = BAD_RULE.replace(
        r#"glob: "**/*.yaml""#,
        r#"glob: "**/*.yaml", not: "broken/**""#,
    );
    let repo = repo(&rule, &[("a.yaml", BAD), ("broken/b.yaml", BROKEN)]);

    repo.lint(&[]).is(4, &["t.bad a.yaml:1"]);
}

#[test]
fn override_turns_a_pattern_rule_off_or_changes_its_severity() {
    let repo = repo(TEXT, &[("a.txt", "needle\n")]);
    repo.write(".dq/rules/bad.yml", BAD_RULE);
    repo.write("c.yaml", "bad: false\n");

    repo.write(
        ".dq/config.yaml",
        &format!("{OWN_RULES}override: {{t.text: warn}}\n"),
    );
    let run = repo.lint(&[]);
    run.is(0, &["t.text a.txt:1"]);
    assert_eq!(run.report()["diagnostics"][0]["severity"], "warn");

    repo.write(
        ".dq/config.yaml",
        &format!("{OWN_RULES}override: {{t.text: off}}\n"),
    );
    repo.lint(&[]).is(0, &[]);
}

#[test]
fn require_used_holds_for_a_pattern_rule() {
    let repo = repo(TEXT, &[("a.txt", "x\n")]);
    repo.lint(&["--require-used"]).is(0, &[]);

    repo.write(
        ".dq/rules/text.yml",
        &TEXT.replace(r#"not: ".dq/**""#, r#"glob: "*.nope""#),
    );
    let run = repo.lint(&["--require-used"]);
    assert_eq!(run.code, 3, "{}", run.stderr);
    assert!(run.stdout.contains("t.text"), "{}", run.stdout);
}

#[test]
fn except_names_a_path_from_the_root() {
    let rule = format!("{TEXT}except: [{{path: sub/a.txt, reason: r}}]\n");
    let repo = repo(&rule, &[("sub/a.txt", "needle\n")]);

    let run = repo.lint_in("sub", &[]);

    run.is(0, &[]);
    assert_eq!(run.report()["suppressed"][0]["path"], "sub/a.txt");
}

#[cfg(unix)]
mod links {
    use std::os::unix::fs::symlink;

    use super::{TEXT, Value, repo};
    use crate::repo::Repo;

    fn link(repo: &Repo, target: &str, path: &str) {
        symlink(target, repo.path(path)).expect("symlink");
    }

    /// `path line:col` of each result.
    fn places(report: &Value) -> Vec<String> {
        report["diagnostics"]
            .as_array()
            .expect("diagnostics")
            .iter()
            .map(|d| {
                format!(
                    "{} {}:{}",
                    d["path"].as_str().unwrap_or("-"),
                    d["line"],
                    d["col"]
                )
            })
            .collect()
    }

    /// The target is the text, whatever is behind it or nothing at all; as
    /// git stores it, so the index answers as the disk does.
    #[test]
    fn a_link_is_a_line_of_text_its_target() {
        let repo = repo(TEXT, &[]);
        std::fs::write(repo.outside("secret.txt"), "needle\n").expect("write");
        link(&repo, "/nowhere/needle", "broken");
        link(&repo, "../secret.txt", "to_a_match");
        repo.add();

        for args in [&[][..], &["--staged"]] {
            let run = repo.lint(args);
            assert_eq!(run.code, 4, "{args:?}: {}", run.stderr);
            assert_eq!(places(&run.report()), ["broken 1:10"], "{args:?}");
        }
    }

    #[test]
    fn staged_takes_the_target_of_the_index() {
        let repo = repo(TEXT, &[]);
        link(&repo, "needle", "l");
        repo.add();
        std::fs::remove_file(repo.path("l")).expect("remove");
        link(&repo, "hay", "l");

        repo.lint(&["--staged"]).is(4, &["t.text l:1"]);
    }

    #[test]
    fn absent_and_anchors_see_the_whole_target() {
        let rule = TEXT.replace(
            "pattern: 'needle', message: found",
            "pattern: '^docs/[a-z]+$', message: found, absent: true",
        );
        let repo = repo(&rule, &[("docs/a", "docs/a\n")]);
        link(&repo, "docs/a", "good");
        link(&repo, "elsewhere", "bad");

        repo.lint(&[]).is(4, &["t.text bad:1"]);
    }
}

#[cfg(unix)]
#[test]
fn changed_takes_a_new_link_and_leaves_an_old_one() {
    let repo = repo(TEXT, &[]);
    std::os::unix::fs::symlink("needle", repo.path("old")).expect("symlink");
    repo.commit("a link");
    repo.git(&["tag", "base"]);
    std::os::unix::fs::symlink("needle", repo.path("committed")).expect("symlink");
    repo.commit("another");
    std::os::unix::fs::symlink("needle", repo.path("new")).expect("symlink");

    repo.lint(&["--changed", "base"])
        .is(4, &["t.text committed:1", "t.text new:1"]);
}

/// A link a sparse checkout leaves off the disk is not checked, and is one of
/// the files the warning counts.
#[cfg(unix)]
#[test]
fn a_link_a_sparse_checkout_leaves_out_is_counted_in_the_warning() {
    let repo = repo(TEXT, &[("a.txt", "x\n"), ("hidden/b.txt", "needle\n")]);
    std::os::unix::fs::symlink("needle", repo.path("hidden/l")).expect("symlink");
    repo.commit("a link");
    repo.lint(&[])
        .is(4, &["t.text hidden/b.txt:1", "t.text hidden/l:1"]);

    repo.git(&["sparse-checkout", "set", "--no-cone", "/*", "!/hidden/"]);
    assert!(repo.path("hidden").symlink_metadata().is_err());

    let run = repo.lint(&[]);

    run.is(0, &[]);
    let warning = run.stderr.lines().find(|line| line.contains("WARN"));
    let warning = warning.unwrap_or_else(|| panic!("no warning: {}", run.stderr));
    assert!(warning.contains("disk"), "{warning}");
    let mut words = warning.split(|c: char| c.is_whitespace() || "=:()".contains(c));
    assert!(words.any(|word| word == "2"), "{warning}");
}

#[test]
fn staged_sees_a_carriage_return_of_the_index() {
    let rule = TEXT.replace("pattern: 'needle'", r"pattern: '\r$'");
    let repo = repo(&rule, &[("a.txt", "x\n")]);
    repo.write("a.txt", "x\ny\r\n");
    repo.add();
    repo.write("a.txt", "x\ny\n");

    repo.lint(&["--staged"]).is(4, &["t.text a.txt:2"]);
}
