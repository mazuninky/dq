//! What a run meets around it: hooks of a linked worktree, the variables git
//! sets, a git that dies, objects and settings of the repository.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use crate::repo::{BAD, BAD_RULE, GOOD, Repo, Run};

#[test]
fn the_hook_of_a_linked_worktree_that_goes_below_the_root_sees_the_commit() {
    let repo = Repo::standard(&[("top.yaml", GOOD), ("sub/a.yaml", GOOD)]);
    let dq = repo.dq_path();
    repo.script(
        &repo.path(".git/hooks/pre-commit"),
        &format!(
            "cd sub || exit 9\n'{}' -F json lint --staged\ncode=$?\necho \"dq-exit $code\"\nexit $code",
            dq.display()
        ),
    );
    repo.git(&["worktree", "add", "-q", "-b", "side", "../linked"]);
    let commit = || {
        let out = repo.git_output(&["-C", "../linked", "commit", "-q", "-a", "-m", "c"]);
        let said = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    };

    std::fs::write(repo.outside("linked/sub/a.yaml"), "bad: false\nx: 1\n").expect("write");
    let (committed, said) = commit();
    assert!(committed && said.contains("dq-exit 0"), "{said}");

    std::fs::write(repo.outside("linked/top.yaml"), BAD).expect("write");
    let (committed, said) = commit();
    assert!(!committed && said.contains("dq-exit 4"), "{said}");
    assert!(said.contains("\"top.yaml\""), "{said}");
}

/// `dq -F json lint ARGS` in `sub` with variables of git set.
fn below_with(repo: &Repo, variables: &[(&str, PathBuf)], args: &[&str]) -> Run {
    let mut cmd = repo.dq_command("sub", &[&["-F", "json", "lint"], args].concat());
    for (name, value) in variables {
        cmd.env(name, value);
    }
    Repo::finish(cmd)
}

#[test]
fn with_git_dir_and_index_file_set_the_root_is_still_that_of_the_work_tree() {
    let repo = Repo::standard(&[("sub/keep.yaml", GOOD)]);
    repo.write("a.yaml", BAD);
    repo.write("sub/b.yaml", BAD);
    repo.add();
    let variables = [
        ("GIT_DIR", repo.path(".git")),
        ("GIT_INDEX_FILE", repo.path(".git/index")),
    ];

    for args in [&[][..], &["--staged"], &["--changed", "HEAD"]] {
        below_with(&repo, &variables, args).is(4, &["t.bad a.yaml:1", "t.bad sub/b.yaml:1"]);
    }
}

#[test]
fn a_git_dir_of_another_repository_is_invalid_input() {
    let repo = Repo::standard(&[("sub/a.yaml", BAD)]);
    let other = Repo::standard(&[("sub/a.yaml", GOOD), ("z.yaml", BAD)]);
    let variables = [("GIT_DIR", other.path(".git"))];

    for args in [&[][..], &["--staged"], &["--changed", "HEAD"]] {
        below_with(&repo, &variables, args).fails(6, &["git"]);
    }
}

/// The real git, as `PATH` of the tests finds it.
fn real_git() -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH");
    std::env::split_paths(&path)
        .map(|directory| directory.join("git"))
        .find(|git| git.is_file())
        .expect("git on PATH")
}

/// A `PATH` whose `git` passes everything on, but for `cat-file`, which
/// does `dies`.
fn with_a_git_that(repo: &Repo, dies: &str) -> OsString {
    let directory = repo.outside("fake");
    std::fs::create_dir(&directory).expect("mkdir");
    repo.script(
        &directory.join("git"),
        &format!(
            "real='{}'\nfor word in \"$@\"; do\n  if [ \"$word\" = cat-file ]; then\n{dies}\n  fi\ndone\nexec \"$real\" \"$@\"",
            real_git().display()
        ),
    );
    let path = std::env::var_os("PATH").expect("PATH");
    std::env::join_paths([directory].into_iter().chain(std::env::split_paths(&path))).expect("PATH")
}

fn a_git_whose_cat_file_dies(dies: &str) {
    let repo = Repo::standard(&[]);
    for n in 0..8 {
        repo.write(format!("f{n}.yaml"), GOOD);
    }
    repo.add();
    let path = with_a_git_that(&repo, dies);
    let mut cmd = repo.dq_command("", &["-F", "json", "lint", "--staged"]);
    cmd.env("PATH", path);

    // `finish` fails on a death by signal.
    Repo::finish(cmd).fails(6, &["cat-file"]);
}

#[test]
fn a_git_whose_cat_file_dies_at_once_is_invalid_input() {
    a_git_whose_cat_file_dies("echo boom >&2\nexit 1");
}

/// Its input is closed before the third answer is out, so that the next
/// request meets a closed pipe.
#[test]
fn a_git_whose_cat_file_dies_after_three_answers_is_invalid_input() {
    a_git_whose_cat_file_dies(
        r#"n=0
while [ $n -lt 3 ] && read -r id; do
  n=$((n + 1))
  printf '%s\n' "$id" | "$real" "$@" > "$0.answer"
  [ $n -lt 3 ] || exec 0<&-
  cat "$0.answer"
done
echo boom >&2
exit 1"#,
    );
}

/// The answer to the request is larger than a pipe holds, and is no blob.
#[test]
fn an_index_entry_that_is_a_tree_is_invalid_input_and_does_not_hang() {
    let repo = Repo::standard(&[]);
    let blob = repo.git_fed(&["hash-object", "-w", "--stdin"], GOOD);
    let entries: String = (0..4000)
        .map(|n| format!("100644 blob {blob}\tfile-{n:04}.yaml\n"))
        .collect();
    let tree = repo.git_fed(&["mktree"], &entries);
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("100644,{tree},a.yaml"),
    ]);
    let mut cmd = repo.dq_command("", &["-F", "json", "lint", "--staged"]);
    cmd.timeout(Duration::from_secs(20));

    Repo::finish(cmd).fails(6, &["git"]);
}

/// A directory of tracked files that git takes for a repository, with a
/// work tree and a filter of its own.
#[test]
fn no_filter_of_a_tracked_git_directory_is_run() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    let mark = repo.outside("mark");
    repo.git(&["init", "-q", "--bare", "-b", "master", "e"]);
    repo.git(&["-C", "e", "config", "core.bare", "false"]);
    repo.git(&["-C", "e", "config", "core.worktree", "wt"]);
    repo.write("e/wt/.gitattributes", "*.yaml filter=x\n");
    repo.write("e/wt/f.yaml", "a: 1\n");
    let inner = ["--git-dir", "e", "--work-tree", "e/wt"];
    repo.git(&[&inner[..], &["add", "-A"]].concat());
    repo.git(&[&inner[..], &["commit", "-q", "-m", "inner"]].concat());
    let clean = format!("touch '{}'; cat", mark.display());
    repo.git(&["-C", "e", "config", "filter.x.clean", &clean]);
    repo.commit("a directory that is a git directory");
    // Of the same size, so that git has to read it to compare.
    repo.write("e/wt/f.yaml", "a: 2\n");
    repo.git_output(&["-C", "e", "diff", "--numstat", "HEAD"]);
    assert!(mark.exists(), "the probe itself is dead");
    std::fs::remove_file(&mark).expect("remove");

    let run = repo.lint_in("e", &["--changed", "HEAD"]);

    assert!(
        !mark.exists(),
        "exit {}: {}{}",
        run.code,
        run.stdout,
        run.stderr
    );
}

#[test]
fn a_replaced_object_does_not_stand_in_for_the_one_of_the_index() {
    let repo = Repo::standard(&[]);
    repo.write("a.yaml", BAD);
    repo.add();
    let bad = repo.git_fed(&["hash-object", "-w", "--stdin"], BAD);
    let good = repo.git_fed(&["hash-object", "-w", "--stdin"], GOOD);
    repo.git(&["replace", &bad, &good]);

    repo.lint(&["--staged"]).is(4, &["t.bad a.yaml:1"]);
}

#[test]
fn a_file_of_head_added_with_intent_alone_is_no_change() {
    let repo = Repo::standard(&[("a.json", "{\"a\": 1}\n")]);
    repo.write(
        ".dq/rules/json.yml",
        "{id: t.json, description: d, severity: error, match: {format: json}, \
         check: {jq: 'select(.bad)', message: m}}\n",
    );
    repo.commit("a rule that reads JSON");
    repo.git(&["rm", "-q", "--cached", "a.json"]);
    repo.git(&["add", "-N", "a.json"]);

    repo.lint(&["--staged"]).is(0, &[]);
}

/// The [`BAD_RULE`], and a good file, committed; no config.
fn automatic() -> Repo {
    let repo = Repo::empty();
    repo.write(".dq/rules/bad.yml", BAD_RULE);
    repo.write("a.yaml", GOOD);
    repo.commit("base");
    repo
}

/// A commit would hold rules that this run cannot read.
#[track_caller]
fn refused_for_the_missing_rules(repo: &Repo) {
    let run = repo.lint(&["--staged"]);
    assert_eq!(run.code, 6, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stdout, "", "{}", run.stderr);
    assert!(run.stderr.contains(".dq/rules"), "{}", run.stderr);
}

#[test]
fn rules_that_are_gone_from_the_disk_alone_are_not_passed_over() {
    let configured = Repo::standard(&[("a.yaml", GOOD)]);
    for repo in [automatic(), configured] {
        std::fs::remove_dir_all(repo.path(".dq/rules")).expect("rm");
        repo.write("new.yaml", BAD);
        repo.git(&["add", "new.yaml"]);

        refused_for_the_missing_rules(&repo);
    }
}

#[test]
fn one_of_two_rule_files_gone_from_the_disk_is_not_passed_over() {
    let repo = automatic();
    repo.write(".dq/rules/two.yml", &BAD_RULE.replace("t.bad", "t.two"));
    repo.commit("a second rule");
    repo.remove(".dq/rules/bad.yml");
    repo.write("new.yaml", BAD);
    repo.git(&["add", "new.yaml"]);
    refused_for_the_missing_rules(&repo);

    // A deletion the commit holds: the run goes by what is left.
    repo.git(&["rm", "-q", "--cached", ".dq/rules/bad.yml"]);
    repo.lint(&["--staged"]).is(4, &["t.two new.yaml:1"]);
}

#[test]
fn rules_a_sparse_checkout_leaves_out_are_not_passed_over() {
    let repo = automatic();
    repo.git(&["sparse-checkout", "set", "--no-cone", "/*", "!/.dq/"]);
    assert!(!repo.path(".dq/rules").exists());
    repo.write("new.yaml", BAD);
    repo.git(&["add", "new.yaml"]);

    refused_for_the_missing_rules(&repo);
}

#[test]
fn a_partial_clone_without_the_old_content_still_finds_what_the_branch_brought() {
    let repo = Repo::standard(&[("f.yaml", "old: 1\n")]);
    repo.git(&["tag", "base"]);
    let old = repo.git_fed(&["rev-parse", "base:f.yaml"], "");
    repo.git(&["checkout", "-q", "-b", "topic"]);
    repo.write("f.yaml", BAD);
    repo.commit("on the branch");
    repo.git(&["clone", "-q", "--bare", ".", "../origin.git"]);
    repo.git(&[
        "-C",
        "../origin.git",
        "config",
        "uploadpack.allowFilter",
        "true",
    ]);
    let url = format!("file://{}", repo.outside("origin.git").display());
    repo.git(&[
        "clone",
        "-q",
        "--filter=blob:none",
        "--branch",
        "topic",
        &url,
        "../clone",
    ]);
    let missing = repo.git_fed(
        &[
            "-C",
            "../clone",
            "rev-list",
            "--objects",
            "--all",
            "--missing=print",
        ],
        "",
    );
    assert!(missing.contains(&format!("?{old}")), "{missing}");

    repo.lint_in("../clone", &["--changed", "base"])
        .is(4, &["t.bad f.yaml:1"]);
}

#[test]
fn a_temporary_directory_that_is_not_there_is_named_as_the_trouble() {
    let repo = Repo::standard(&[]);
    repo.write("a.yaml", BAD);
    repo.add();
    let mut cmd = repo.dq_command("", &["-F", "json", "lint", "--staged"]);
    cmd.env("TMPDIR", repo.outside("no-such-directory"));

    let run = Repo::finish(cmd);

    assert!(matches!(run.code, 5 | 6), "{}: {}", run.code, run.stderr);
    let stderr = run.stderr.to_lowercase();
    assert!(stderr.contains("temporary"), "{}", run.stderr);
    assert!(!stderr.contains("install"), "{}", run.stderr);
}
