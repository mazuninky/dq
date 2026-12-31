//! `--staged`: what the commit will hold, read from the index.

use crate::repo::{BAD, GOOD, Repo};

#[test]
fn a_violation_only_on_the_disk_is_not_seen() {
    let repo = Repo::standard(&[("a.yaml", GOOD), ("untouched.yaml", GOOD)]);
    repo.write("a.yaml", "bad: false\nx: 1\n");
    repo.add();
    repo.write("a.yaml", BAD);
    repo.write("untouched.yaml", BAD);
    repo.write("untracked.yaml", BAD);

    repo.lint(&["--staged"]).is(0, &[]);
}

#[test]
fn a_violation_only_in_the_index_is_found_at_its_line_of_the_index() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    repo.write("a.yaml", "x: 1\ny: 2\nbad: true\n");
    repo.add();
    repo.write("a.yaml", GOOD);

    repo.lint(&["--staged"]).is(4, &["t.bad a.yaml:3"]);
    repo.lint_in(".dq", &["--staged"])
        .is(4, &["t.bad a.yaml:3"]);
}

#[test]
fn a_file_added_to_the_index_and_removed_from_the_disk_is_checked() {
    let repo = Repo::standard(&[]);
    repo.write("a.yaml", BAD);
    repo.add();
    repo.remove("a.yaml");

    repo.lint(&["--staged"]).is(4, &["t.bad a.yaml:1"]);
}

/// A violation that was committed already is not of this commit.
#[test]
fn only_what_differs_from_head_is_checked_a_staged_deletion_included() {
    let repo = Repo::standard(&[("old.yaml", BAD), ("gone.yaml", BAD), ("a.yaml", GOOD)]);
    repo.git(&["rm", "-q", "gone.yaml"]);
    repo.lint(&["--staged"]).is(0, &[]);

    repo.write("new.yaml", BAD);
    repo.add();
    repo.lint(&["--staged"]).is(4, &["t.bad new.yaml:1"]);
}

#[test]
fn a_renamed_file_is_a_new_one() {
    let repo = Repo::standard(&[("old.yaml", BAD)]);
    repo.git(&["mv", "old.yaml", "moved.yaml"]);

    repo.lint(&["--staged"]).is(4, &["t.bad moved.yaml:1"]);
}

#[test]
fn before_the_first_commit_everything_in_the_index_is_checked() {
    let repo = Repo::empty();
    repo.write(".dq/rules/bad.yml", crate::repo::BAD_RULE);
    repo.write("a.yaml", BAD);
    repo.add();
    repo.write("untracked.yaml", BAD);

    repo.lint(&["--staged"]).is(4, &["t.bad a.yaml:1"]);
}

#[test]
fn nothing_staged_is_exit_0() {
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    repo.write("a.yaml", "bad: true\nx: 1\n");

    repo.lint(&["--staged"]).is(0, &[]);
}

#[test]
fn an_argument_narrows_what_is_staged() {
    let repo = Repo::standard(&[("a/old.yaml", BAD)]);
    repo.write("a/new.yaml", BAD);
    repo.write("b/new.yaml", BAD);
    repo.add();

    repo.lint(&["--staged", "a"]).is(4, &["t.bad a/new.yaml:1"]);
    repo.lint(&["--staged", "b/new.yaml"])
        .is(4, &["t.bad b/new.yaml:1"]);
    repo.lint_in("b", &["--staged", "."])
        .is(4, &["t.bad b/new.yaml:1"]);
    // In the list, and not changed.
    repo.lint(&["--staged", "a/old.yaml"]).is(0, &[]);
    repo.lint(&["--staged", "missing.yaml"])
        .fails(6, &["missing.yaml"]);
}

/// Settings of the repository that change how `git diff` prints paths.
#[test]
fn the_settings_of_the_repository_do_not_change_the_paths() {
    let repo = Repo::standard(&[("sub/keep.yaml", GOOD)]);
    repo.git(&["config", "diff.relative", "true"]);
    repo.git(&["config", "diff.noprefix", "true"]);
    repo.write("a.yaml", BAD);
    repo.write("sub/b.yaml", BAD);
    repo.add();

    let both = ["t.bad a.yaml:1", "t.bad sub/b.yaml:1"];
    repo.lint_in("sub", &["--staged"]).is(4, &both);
    repo.lint_in("sub", &["--changed", "HEAD"]).is(4, &both);
}

#[test]
fn an_entry_in_conflict_is_invalid_input_with_staged_and_one_file_without() {
    let repo = Repo::standard(&[("c.yaml", GOOD)]);
    repo.git(&["checkout", "-q", "-b", "side"]);
    repo.git(&["rm", "-q", "c.yaml"]);
    repo.git(&["commit", "-q", "-m", "delete"]);
    repo.git(&["checkout", "-q", "master"]);
    repo.write("c.yaml", BAD);
    repo.commit("modify");
    assert!(!repo.git_output(&["merge", "side"]).status.success());

    repo.lint(&["--staged"]).fails(6, &["conflict", "c.yaml"]);
    // Git lists each side of the conflict: the file is one.
    repo.lint(&[]).is(4, &["t.bad c.yaml:1"]);
}

/// `git commit -- PATH` hands its hook an index of its own.
#[cfg(unix)]
#[test]
fn a_pre_commit_hook_sees_the_index_of_the_commit_it_is_run_for() {
    let repo = Repo::standard(&[("a.yaml", GOOD), ("b.yaml", GOOD)]);
    let hook = repo.path(".git/hooks/pre-commit");
    let dq = repo.dq_path();
    repo.script(
        &hook,
        &format!(
            "printenv GIT_INDEX_FILE > ../index-of-hook\nexec '{}' lint --staged",
            dq.display()
        ),
    );
    // Staged, and no part of a commit of `a.yaml`.
    repo.write("b.yaml", BAD);
    repo.git(&["add", "b.yaml"]);

    repo.write("a.yaml", "bad: false\nx: 1\n");
    let clean = repo.git_output(&["commit", "-q", "-m", "a", "--", "a.yaml"]);
    assert!(
        clean.status.success(),
        "{}",
        String::from_utf8_lossy(&clean.stderr)
    );
    let index = std::fs::read_to_string(repo.outside("index-of-hook")).expect("the hook ran");
    assert!(index.contains("next-index"), "no index of its own: {index}");

    // The violation is not in the index of the repository.
    repo.write("a.yaml", BAD);
    let dirty = repo.git_output(&["commit", "-q", "-m", "a", "--", "a.yaml"]);
    assert!(!dirty.status.success());
    // git hands what a hook prints on to its own stderr.
    let said = [dirty.stdout, dirty.stderr].concat();
    let said = String::from_utf8_lossy(&said);
    assert!(said.contains("a.yaml"), "{said}");
    assert!(!said.contains("b.yaml"), "{said}");
}

/// git runs what `core.fsmonitor` names; a lint does not ask it to.
#[cfg(unix)]
#[test]
fn no_fsmonitor_program_is_run() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    let monitor = repo.outside("monitor");
    repo.script(
        &monitor,
        &format!("touch '{}'", repo.outside("ran").display()),
    );
    repo.git(&["config", "core.fsmonitor", monitor.to_str().expect("UTF-8")]);
    repo.write("b.yaml", BAD);
    repo.git(&["status"]);
    assert!(repo.outside("ran").exists(), "the probe itself is dead");
    std::fs::remove_file(repo.outside("ran")).expect("remove");

    repo.lint(&[]).is(4, &["t.bad b.yaml:1"]);
    repo.lint(&["--changed", "HEAD"]).is(4, &["t.bad b.yaml:1"]);
    repo.lint(&["--staged"]).is(0, &[]);

    assert!(!repo.outside("ran").exists());
}
