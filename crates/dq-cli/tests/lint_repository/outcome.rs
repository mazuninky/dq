//! Nothing checked, no repository, no git, and what the options exclude.

use crate::repo::{BAD, GOOD, Repo};

const ELSEWHERE: &str = r#"id: t.elsewhere
description: d
severity: error
match: {format: yaml, glob: "data/**"}
check: {jq: 'select(.bad == true)', message: bad}
"#;

/// The only rule matches no file.
fn matching_nothing() -> Repo {
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    repo.remove(".dq/rules/bad.yml");
    repo.write(".dq/rules/elsewhere.yml", ELSEWHERE);
    repo.commit("the rule");
    repo
}

#[test]
fn a_run_that_checked_no_file_is_exit_3_and_says_so() {
    let repo = matching_nothing();

    repo.lint(&[]).fails(3, &["no ", "check"]);
    // The console too.
    repo.dq(&["lint"]).fails(3, &["no ", "check"]);

    repo.write("data/x.yaml", GOOD);
    repo.lint(&[]).is(0, &[]);
}

#[test]
fn nothing_to_check_with_staged_or_changed_is_exit_0() {
    let repo = matching_nothing();

    repo.lint(&["--staged"]).is(0, &[]);
    repo.lint(&["--changed", "HEAD"]).is(0, &[]);

    repo.write("a.yaml", "bad: true\nx: 1\n");
    repo.add();
    repo.lint(&["--staged"]).is(0, &[]);
    repo.lint(&["--changed", "HEAD"]).is(0, &[]);
}

/// The commit touches a file no rule is for, and no file of the change has a
/// format that would bring `@std` in.
#[test]
fn a_commit_of_files_of_an_unknown_format_alone_is_exit_0() {
    let repo = Repo::empty();
    repo.write("deploy.yaml", "kind: Pod\n");
    repo.commit("base");
    repo.write("main.rs", "fn main() {}\n");
    repo.add();

    repo.lint(&["--staged"]).is(0, &[]);
    repo.lint(&["--changed", "HEAD"]).is(0, &[]);
}

#[test]
fn no_rule_at_all_is_invalid_input() {
    let repo = Repo::empty();
    repo.write("notes.txt", "a\n");
    repo.write("main.rs", "fn main() {}\n");
    repo.commit("base");

    repo.lint(&[]).fails(6, &["rule"]);
    // With nothing changed, and with a change no rule would be for.
    for _ in 0..2 {
        repo.lint(&["--staged"]).fails(6, &["rule"]);
        repo.lint(&["--changed", "HEAD"]).fails(6, &["rule"]);
        repo.write("more.txt", "a\n");
        repo.add();
    }
}

#[test]
fn outside_a_repository_the_way_out_is_to_name_the_files() {
    let repo = Repo::bare_directory();
    repo.write(".dq/rules/bad.yml", crate::repo::BAD_RULE);
    repo.write("sub/a.yaml", BAD);

    for args in [
        &[][..],
        &["sub"],
        &["."],
        &["--staged"],
        &["--changed", "master"],
    ] {
        repo.lint(args).fails(6, &["git", "name", "file"]);
    }
    repo.lint(&["--rules", ".dq/rules", "sub/a.yaml"])
        .is(4, &["t.bad sub/a.yaml:1"]);
}

#[test]
fn without_git_on_the_path_the_way_out_is_the_same() {
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    let empty = repo.outside("no-programs");
    std::fs::create_dir(&empty).expect("mkdir");
    let without_git = |args: &[&str]| {
        let mut cmd = repo.dq_command("", &[&["-F", "json", "lint"], args].concat());
        cmd.env("PATH", &empty);
        Repo::finish(cmd)
    };

    for args in [&[][..], &["--staged"], &["--changed", "HEAD"]] {
        without_git(args).fails(6, &["git", "name", "file"]);
    }
    without_git(&["--rules", ".dq/rules", "a.yaml"]).is(4, &["t.bad a.yaml:1"]);
}

#[test]
fn the_options_that_exclude_each_other_are_usage_errors() {
    let repo = Repo::standard(&[("sub/a.yaml", GOOD)]);

    for (args, word) in [
        (&["lint", "--staged", "--changed", "HEAD"][..], "--changed"),
        (&["lint", "--staged", "--require-used"], "--require-used"),
        (
            &["lint", "--changed", "HEAD", "--require-used"],
            "--require-used",
        ),
        (&["--input-format", "yaml", "lint"], "--input-format"),
        (&["--input-format", "yaml", "lint", "sub"], "--input-format"),
        (
            &["--input-format", "yaml", "lint", "--staged"],
            "--input-format",
        ),
        (
            &["--input-format", "yaml", "lint", "--changed", "HEAD"],
            "--input-format",
        ),
    ] {
        let run = repo.dq(args);
        assert_eq!(run.code, 2, "{args:?}: {}", run.stderr);
        assert!(run.stderr.contains(word), "{args:?}: {}", run.stderr);
        assert_eq!(run.stdout, "", "{args:?}");
    }
}

#[test]
fn the_same_options_are_allowed_apart() {
    let repo = Repo::standard(&[("sub/a.yaml", GOOD)]);

    repo.lint(&["--staged"]).is(0, &[]);
    repo.lint(&["--changed", "HEAD"]).is(0, &[]);
    repo.lint(&["--require-used"]).is(0, &[]);
    repo.lint(&["--require-used", "sub"]).is(0, &[]);
    repo.dq(&[
        "--input-format",
        "yaml",
        "-F",
        "json",
        "lint",
        "--rules",
        ".dq/rules",
        "sub/a.yaml",
    ])
    .is(0, &[]);
}

#[test]
fn require_used_names_a_rule_that_checked_no_file_of_the_repository() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    repo.write(".dq/rules/elsewhere.yml", ELSEWHERE);

    repo.lint(&["--require-used"])
        .fails(3, &["t.elsewhere", "--require-used"]);
    repo.lint(&[]).is(0, &[]);
}

/// `@std` has a rule that takes every YAML file: it must not hide that no
/// rule of the repository's own checked one.
#[test]
fn a_typo_in_the_glob_of_the_only_own_rule_is_nothing_checked() {
    let repo = Repo::empty();
    repo.write(
        ".dq/rules/typo.yml",
        &ELSEWHERE.replace("data/**", "dtaa/**"),
    );
    repo.write("data/a.yaml", GOOD);
    repo.commit("base");

    let run = repo.lint(&[]);
    assert_eq!(run.code, 3, "{}", run.stderr);
    assert!(
        run.found()
            .iter()
            .any(|f| f.starts_with("lint.nothing_checked ")),
        "{:?}",
        run.found()
    );

    repo.write(".dq/rules/typo.yml", ELSEWHERE);
    repo.lint(&[]).is(0, &[]);
}

#[test]
fn a_repository_without_own_rules_is_as_before() {
    let repo = Repo::empty();
    repo.write("data/a.yaml", GOOD);
    repo.commit("base");

    repo.lint(&[]).is(0, &[]);
}

/// A change of the rules checks every file, so it is asked what a run over
/// all of them is.
#[test]
fn a_commit_that_brings_a_rule_for_no_file_is_nothing_checked() {
    let repo = Repo::empty();
    repo.write("data/a.yaml", GOOD);
    repo.commit("base");
    repo.write(
        ".dq/rules/typo.yml",
        &ELSEWHERE.replace("data/**", "dtaa/**"),
    );
    repo.add();

    for args in [&[][..], &["--staged"], &["--changed", "HEAD"]] {
        let run = repo.lint(args);
        assert_eq!(run.code, 3, "{args:?}: {}", run.stderr);
        assert!(
            run.found()
                .iter()
                .any(|f| f.starts_with("lint.nothing_checked ")),
            "{args:?}: {:?}",
            run.found()
        );
    }

    repo.write(".dq/rules/typo.yml", ELSEWHERE);
    repo.add();
    for args in [&[][..], &["--staged"], &["--changed", "HEAD"]] {
        repo.lint(args).is(0, &[]);
    }
}
