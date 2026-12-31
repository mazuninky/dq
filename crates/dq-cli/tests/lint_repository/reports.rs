//! What the reports of a run over a repository name.

use serde_json::{Value, json};

use crate::repo::{BAD, BAD_RULE, GOOD, Repo};

fn repo() -> Repo {
    Repo::standard(&[
        ("a.yaml", GOOD),
        ("sub/b.yaml", BAD),
        ("notes.txt", "bad: true\n"),
    ])
}

/// The `uri` of each SARIF result.
fn uris(sarif: &str) -> Vec<String> {
    let sarif: Value = serde_json::from_str(sarif).expect("SARIF");
    sarif["runs"][0]["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|r| {
            r["locations"][0]["physicalLocation"]["artifactLocation"]["uri"]
                .as_str()
                .expect("uri")
                .to_owned()
        })
        .collect()
}

#[test]
fn json_and_sarif_name_paths_from_the_root() {
    let repo = repo();

    repo.lint_in("sub", &[]).is(4, &["t.bad sub/b.yaml:1"]);
    repo.lint_in("sub", &["."]).is(4, &["t.bad sub/b.yaml:1"]);
    let run = repo.dq_in("sub", &["-F", "sarif", "lint"]);
    assert_eq!(run.code, 4, "{}", run.stderr);
    assert_eq!(uris(&run.stdout), ["sub/b.yaml"]);
}

#[test]
fn the_counts_of_rules_are_of_the_files_each_rule_checked() {
    let repo = repo();
    let files = |args: &[&str]| repo.lint(args).report()["rules"].clone();

    // `a.yaml`, `sub/b.yaml` and `.dq/config.yaml`.
    assert_eq!(files(&[]), json!([{"id": "t.bad", "files": 3}]));
    assert_eq!(files(&["sub"]), json!([{"id": "t.bad", "files": 1}]));
    assert_eq!(files(&["--staged"]), json!([{"id": "t.bad", "files": 0}]));
}

fn accepting(path: &str) -> String {
    format!("{BAD_RULE}except:\n  - {{path: {path}, reason: accepted}}\n")
}

#[test]
fn except_names_a_path_from_the_root() {
    let repo = repo();
    repo.write(".dq/rules/bad.yml", &accepting("sub/b.yaml"));

    for directory in ["", "sub"] {
        let run = repo.lint_in(directory, &[]);
        run.is(0, &[]);
        assert_eq!(run.report()["suppressed"][0]["path"], "sub/b.yaml");
    }
}

#[test]
fn an_except_entry_that_covers_nothing_is_exit_3() {
    let repo = repo();
    repo.write(".dq/rules/bad.yml", &accepting("a.yaml"));

    let run = repo.lint(&[]);

    assert_eq!(run.code, 3, "{}", run.stderr);
    assert!(
        run.found()
            .iter()
            .any(|f| f.starts_with("lint.unused_exception ")),
        "{:?}",
        run.found()
    );
}

/// The file of the entry is no part of the change, so nothing can be said of
/// the entry.
#[test]
fn an_except_entry_for_an_unchanged_file_passes_with_staged() {
    let repo = repo();
    repo.write(".dq/rules/bad.yml", &accepting("sub/b.yaml"));
    repo.commit("except");
    repo.write("a.yaml", "bad: false\nx: 1\n");
    repo.add();

    repo.lint(&["--staged"]).is(0, &[]);
    repo.lint(&["--changed", "HEAD"]).is(0, &[]);
}
