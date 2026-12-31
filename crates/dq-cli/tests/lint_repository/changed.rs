//! `--changed BASE`: what differs between the merge base and the disk.

use crate::repo::{BAD, GOOD, Repo};

#[test]
fn what_the_branch_changed_is_checked_committed_or_not() {
    let repo = Repo::standard(&[
        ("old.yaml", BAD),
        ("fixed-on-master.yaml", BAD),
        ("committed.yaml", GOOD),
        ("on-disk.yaml", GOOD),
        ("put-back.yaml", GOOD),
        ("deleted.yaml", GOOD),
    ]);
    repo.git(&["checkout", "-q", "-b", "topic"]);
    repo.write("committed.yaml", BAD);
    repo.write("put-back.yaml", BAD);
    repo.commit("on the branch");
    // `master` moves on: what it got since is none of the branch's.
    repo.git(&["checkout", "-q", "master"]);
    repo.write("fixed-on-master.yaml", GOOD);
    repo.write("master-only.yaml", BAD);
    repo.commit("on master");
    repo.git(&["checkout", "-q", "topic"]);
    repo.write("on-disk.yaml", BAD);
    repo.write("put-back.yaml", GOOD);
    repo.write("untracked.yaml", BAD);
    repo.write("staged.yaml", BAD);
    repo.git(&["add", "staged.yaml"]);
    repo.remove("deleted.yaml");

    let expected = [
        "t.bad committed.yaml:1",
        "t.bad on-disk.yaml:1",
        "t.bad staged.yaml:1",
        "t.bad untracked.yaml:1",
    ];
    repo.lint(&["--changed", "master"]).is(4, &expected);
    repo.lint(&["--changed=master"]).is(4, &expected);
    repo.lint_in(".dq", &["--changed", "master"])
        .is(4, &expected);
}

#[test]
fn a_base_may_be_any_commit_git_knows() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    repo.git(&["tag", "v1"]);
    repo.write("a.yaml", BAD);
    repo.commit("second");

    repo.lint(&["--changed", "v1"]).is(4, &["t.bad a.yaml:1"]);
    repo.lint(&["--changed", "HEAD~1"])
        .is(4, &["t.bad a.yaml:1"]);
    repo.lint(&["--changed", "HEAD"]).is(0, &[]);
}

#[test]
fn a_renamed_file_is_a_new_one() {
    let repo = Repo::standard(&[("old.yaml", BAD)]);
    repo.git(&["tag", "base"]);
    repo.git(&["mv", "old.yaml", "moved.yaml"]);
    repo.commit("rename");

    repo.lint(&["--changed", "base"])
        .is(4, &["t.bad moved.yaml:1"]);
}

#[test]
fn a_base_git_does_not_know_is_invalid_input() {
    let repo = Repo::standard(&[("a.yaml", BAD)]);

    repo.lint(&["--changed", "no-such-branch"])
        .fails(6, &["no-such-branch"]);
}

#[test]
fn a_base_that_looks_like_an_option_is_no_option() {
    let repo = Repo::standard(&[("a.yaml", BAD)]);

    repo.lint(&["--changed=--output=pwned"])
        .fails(6, &["--output=pwned"]);
    repo.lint(&["--changed=--all"]).fails(6, &["--all"]);
    repo.lint(&["--changed=-h"]).fails(6, &["-h"]);

    assert!(!repo.path("pwned").exists());
}

#[test]
fn a_base_without_a_merge_base_is_invalid_input() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    repo.git(&["checkout", "-q", "--orphan", "lonely"]);
    repo.git(&["commit", "-q", "-m", "no parent"]);

    repo.lint(&["--changed", "master"])
        .fails(6, &["merge base", "master"]);
}

#[test]
fn an_argument_narrows_what_changed() {
    let repo = Repo::standard(&[("a/old.yaml", BAD)]);
    repo.write("a/new.yaml", BAD);
    repo.write("b/new.yaml", BAD);

    repo.lint(&["--changed", "HEAD", "a"])
        .is(4, &["t.bad a/new.yaml:1"]);
}
