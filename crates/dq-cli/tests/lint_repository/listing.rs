//! Which files a run over a repository checks, and how arguments narrow them.

use crate::repo::{BAD, BAD_RULE, GOOD, OWN_RULES, Repo};

/// A repository with a violating file in each kind of place.
fn tree() -> Repo {
    Repo::standard(&[
        ("a.yaml", BAD),
        ("sub/b.yaml", BAD),
        ("sub/deep/c.yaml", BAD),
        ("sub-other/d.yaml", BAD),
        ("good.yaml", GOOD),
    ])
}

const ALL: [&str; 4] = [
    "t.bad a.yaml:1",
    "t.bad sub-other/d.yaml:1",
    "t.bad sub/b.yaml:1",
    "t.bad sub/deep/c.yaml:1",
];

#[test]
fn a_run_without_arguments_checks_the_tracked_and_the_new_files_that_are_not_ignored() {
    let repo = Repo::standard(&[
        (".gitignore", "ignored.yaml\nbuild/\nforced.yaml\n"),
        ("tracked.yaml", BAD),
        ("deleted.yaml", BAD),
    ]);
    repo.write("forced.yaml", BAD);
    repo.git(&["add", "-f", "forced.yaml"]);
    repo.git(&["commit", "-q", "-m", "an ignored file, tracked"]);
    repo.remove("deleted.yaml");
    repo.write("ignored.yaml", BAD);
    repo.write("build/out.yaml", BAD);
    repo.write("new/untracked.yaml", BAD);
    repo.write("staged.yaml", BAD);
    repo.git(&["add", "staged.yaml"]);

    repo.lint(&[]).is(
        4,
        &[
            "t.bad forced.yaml:1",
            "t.bad new/untracked.yaml:1",
            "t.bad staged.yaml:1",
            "t.bad tracked.yaml:1",
        ],
    );
}

#[cfg(unix)]
#[test]
fn symbolic_links_are_passed_over() {
    use std::os::unix::fs::symlink;

    let repo = Repo::standard(&[("real/a.yaml", BAD)]);
    std::fs::write(repo.outside("away.yaml"), BAD).expect("write");
    symlink("real/a.yaml", repo.path("to-file.yaml")).expect("symlink");
    symlink("real", repo.path("to-directory")).expect("symlink");
    symlink(repo.outside("away.yaml"), repo.path("to-outside.yaml")).expect("symlink");
    symlink("nowhere.yaml", repo.path("dangling.yaml")).expect("symlink");
    repo.commit("links");
    symlink("real/a.yaml", repo.path("untracked-link.yaml")).expect("symlink");

    repo.lint(&[]).is(4, &["t.bad real/a.yaml:1"]);

    repo.git(&["rm", "-q", "--cached", "to-file.yaml"]);
    repo.git(&["commit", "-q", "-m", "drop"]);
    repo.git(&["add", "to-file.yaml"]);
    repo.lint(&["--staged"]).is(0, &[]);
}

#[test]
fn a_submodule_and_a_nested_repository_are_passed_over() {
    let library = Repo::empty();
    library.write("lib.yaml", BAD);
    library.commit("lib");
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    let url = library.root();
    repo.git(&[
        "submodule",
        "add",
        "-q",
        url.to_str().expect("UTF-8"),
        "vendor",
    ]);
    assert!(repo.path("vendor/lib.yaml").is_file());
    repo.write("nested/n.yaml", BAD);
    repo.git(&["-C", "nested", "init", "-q"]);

    repo.lint(&[]).is(4, &["t.bad a.yaml:1"]);
    // The new gitlink and `.gitmodules` are what is staged.
    repo.lint(&["--staged"]).is(0, &[]);
}

#[test]
fn from_a_subdirectory_the_same_files_have_the_same_paths() {
    let repo = tree();

    repo.lint(&[]).is(4, &ALL);
    repo.lint_in("sub/deep", &[]).is(4, &ALL);
}

/// The `.dq` of the root is the one, not one beside the working directory.
#[test]
fn the_dq_directory_is_the_one_at_the_root() {
    let repo = tree();
    repo.write(
        "sub/.dq/rules/other.yml",
        &BAD_RULE.replace("t.bad", "t.other"),
    );
    repo.write("sub/.dq/config.yaml", OWN_RULES);

    repo.lint_in("sub", &[]).is(4, &ALL);
}

#[test]
fn directory_arguments_narrow_the_files_to_what_is_below_them() {
    let repo = tree();
    let below_sub = ["t.bad sub/b.yaml:1", "t.bad sub/deep/c.yaml:1"];

    repo.lint(&["sub"]).is(4, &below_sub);
    repo.lint(&["sub/"]).is(4, &below_sub);
    repo.lint(&["sub/deep", "sub-other"])
        .is(4, &["t.bad sub-other/d.yaml:1", "t.bad sub/deep/c.yaml:1"]);
    repo.lint(&["."]).is(4, &ALL);
    let absolute = repo.path("sub");
    repo.lint(&[absolute.to_str().expect("UTF-8")])
        .is(4, &below_sub);
}

#[test]
fn a_directory_argument_is_taken_from_the_working_directory() {
    let repo = tree();

    repo.lint_in("sub", &["."])
        .is(4, &["t.bad sub/b.yaml:1", "t.bad sub/deep/c.yaml:1"]);
    repo.lint_in("sub", &["deep"])
        .is(4, &["t.bad sub/deep/c.yaml:1"]);
    repo.lint_in("sub", &["../sub-other"])
        .is(4, &["t.bad sub-other/d.yaml:1"]);
    repo.lint_in("sub", &[".."]).is(4, &ALL);
}

#[test]
fn a_file_argument_beside_a_directory_narrows_too() {
    let repo = tree();

    repo.lint(&["a.yaml", "sub/deep"])
        .is(4, &["t.bad a.yaml:1", "t.bad sub/deep/c.yaml:1"]);
    repo.lint(&["sub/deep", "good.yaml"])
        .is(4, &["t.bad sub/deep/c.yaml:1"]);
    repo.lint(&["sub", "sub/b.yaml"])
        .is(4, &["t.bad sub/b.yaml:1", "t.bad sub/deep/c.yaml:1"]);
}

#[test]
fn an_argument_outside_the_list_is_invalid_input() {
    let repo = tree();
    repo.write(".gitignore", "ignored.yaml\nbuild/\n");
    repo.write("ignored.yaml", BAD);
    repo.write("build/out.yaml", BAD);
    std::fs::create_dir(repo.outside("elsewhere")).expect("mkdir");
    std::fs::write(repo.outside("elsewhere/e.yaml"), BAD).expect("write");

    for argument in [
        "ignored.yaml",
        "build",
        "missing.yaml",
        "../elsewhere",
        "../elsewhere/e.yaml",
    ] {
        let run = repo.lint(&["sub", argument]);
        assert_eq!(run.code, 6, "{argument}: {}", run.stderr);
        assert!(
            run.stderr.contains(argument.trim_start_matches("../")),
            "{argument} is not named: {}",
            run.stderr
        );
    }
    // A directory alone that git lists nothing below.
    repo.lint(&["build"]).fails(6, &["build"]);
}

/// Without a directory, `--staged` or `--changed`, the files are read as they
/// are named, ignored ones included.
#[test]
fn named_files_alone_are_read_as_today() {
    let repo = tree();
    repo.write(".gitignore", "ignored.yaml\n");
    repo.write("sub/ignored.yaml", BAD);

    repo.lint(&["--rules", ".dq/rules", "sub/ignored.yaml"])
        .is(4, &["t.bad sub/ignored.yaml:1"]);
    repo.lint_in("sub", &["--rules", "../.dq/rules", "ignored.yaml"])
        .is(4, &["t.bad ignored.yaml:1"]);
}
