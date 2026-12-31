//! A file is opened only when a rule asks for it by format and glob.

use crate::repo::{BAD, BROKEN, GOOD, Repo};

const DATA_RULE: &str = r#"id: t.data
description: d
severity: error
match: {format: yaml, glob: "data/**"}
check: {jq: 'select(.bad == true)', message: bad}
"#;

/// The only rule is for `data/`.
fn repo(files: &[(&str, &str)]) -> Repo {
    let repo = Repo::standard(&[("data/ok.yaml", GOOD)]);
    repo.remove(".dq/rules/bad.yml");
    repo.write(".dq/rules/data.yml", DATA_RULE);
    for (path, text) in files {
        repo.write(path, text);
    }
    repo
}

#[test]
fn a_broken_file_no_rule_asks_for_does_not_matter() {
    let repo = repo(&[
        ("templates/broken.yaml", BROKEN),
        ("broken.json", "{"),
        ("broken.toml", "a = ["),
    ]);

    repo.lint(&[]).is(0, &[]);
}

#[test]
fn a_broken_file_a_rule_asks_for_is_a_finding_and_the_others_stay() {
    let repo = repo(&[("data/broken.yaml", BROKEN), ("data/z.yaml", BAD)]);

    let run = repo.lint(&[]);

    assert_eq!(run.code, 3, "{}", run.stderr);
    let found = run.found();
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(
        found[0].starts_with("lint.parse data/broken.yaml:"),
        "{found:?}"
    );
    assert!(found[1].starts_with("t.data data/z.yaml:"), "{found:?}");
}

#[test]
fn files_of_an_unknown_format_are_passed_over() {
    let repo = repo(&[
        ("data/main.rs", BROKEN),
        ("data/App.swift", BAD),
        ("data/README", BAD),
        ("data/dockerfile.rs", "fn main() {}\n"),
        ("data/z.yaml", BAD),
    ]);

    let run = repo.lint(&[]);

    assert_eq!(run.code, 4, "{}", run.stderr);
    assert_eq!(run.found().len(), 1, "{:?}", run.found());
}

/// `dockerfile.rs` is source code; `Dockerfile.dev` is a Dockerfile.
#[test]
fn a_lower_case_prefix_does_not_make_a_dockerfile() {
    let repo = Repo::standard(&[]);
    repo.write(
        ".dq/rules/docker.yml",
        "{id: t.docker, description: d, severity: error, match: {format: dockerfile}, \
         check: {jq: 'select(true)', message: m}}\n",
    );
    for name in ["dockerfile.rs", "dockerfile.go", "dockerfile.dev"] {
        repo.write(name, "package main\n");
    }
    for name in [
        "Dockerfile.dev",
        "Containerfile.prod",
        "dockerfile",
        "app.dockerfile",
    ] {
        repo.write(format!("images/{name}"), "FROM a:1\n");
    }

    let run = repo.lint(&[]);

    assert_eq!(run.code, 4, "{}", run.stderr);
    let paths: Vec<String> = run
        .found()
        .iter()
        .map(|f| f.rsplit_once(':').expect("a line").0.to_owned())
        .collect();
    assert_eq!(
        paths,
        [
            "t.docker images/Containerfile.prod",
            "t.docker images/Dockerfile.dev",
            "t.docker images/app.dockerfile",
            "t.docker images/dockerfile",
        ]
    );
}

#[test]
fn a_named_file_is_read_whether_a_rule_asks_for_it_or_not() {
    let repo = repo(&[("templates/broken.yaml", BROKEN)]);

    let run = repo.lint(&["templates/broken.yaml"]);

    assert_eq!(run.code, 3, "{}", run.stderr);
    assert!(
        run.found()[0].starts_with("lint.parse templates/broken.yaml:"),
        "{:?}",
        run.found()
    );
}

#[test]
fn with_staged_and_changed_only_a_changed_broken_file_that_is_asked_for_fails() {
    let repo = repo(&[("data/old.yaml", BROKEN)]);
    repo.commit("a broken file in history");
    repo.git(&["branch", "base"]);
    repo.write("data/ok.yaml", "bad: false\nx: 1\n");
    repo.write("templates/new.yaml", BROKEN);
    repo.add();

    repo.lint(&["--staged"]).is(0, &[]);
    repo.lint(&["--changed", "base"]).is(0, &[]);

    repo.write("data/new.yaml", BROKEN);
    repo.add();
    for args in [&["--staged"][..], &["--changed", "base"]] {
        let run = repo.lint(args);
        assert_eq!(run.code, 3, "{args:?}: {}", run.stderr);
        let found = run.found();
        assert_eq!(found.len(), 1, "{args:?}: {found:?}");
        assert!(
            found[0].starts_with("lint.parse data/new.yaml:"),
            "{args:?}: {found:?}"
        );
    }
}
