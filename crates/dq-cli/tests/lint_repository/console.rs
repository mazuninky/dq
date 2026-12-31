//! What a run over a repository prints on the console.

use crate::repo::{BAD, BROKEN, GOOD, Repo};

const FOUND: &str = "sub/b.yaml:1:6: error: bad [t.bad]\n";

#[track_caller]
fn prints(repo: &Repo, directory: &str, args: &[&str], code: i32, stdout: &str) {
    let run = repo.dq_in(directory, &[&["lint"], args].concat());
    assert_eq!(
        (run.code, run.stdout.as_str()),
        (code, stdout),
        "{directory:?} {args:?}: {}",
        run.stderr
    );
}

#[test]
fn a_finding_is_a_line_with_its_path_from_the_root() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    repo.write("sub/b.yaml", BAD);
    repo.add();

    for args in [&[][..], &["--staged"], &["--changed", "HEAD"]] {
        prints(&repo, "", args, 4, FOUND);
        prints(&repo, "sub", args, 4, FOUND);
    }
}

#[test]
fn a_clean_repository_has_no_findings() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    prints(&repo, "", &[], 0, "no findings\n");

    // A change a rule did check.
    repo.write("a.yaml", "bad: false\nx: 1\n");
    repo.add();
    for args in [&["--staged"], &["--changed", "HEAD"][..]] {
        prints(&repo, "", args, 0, "no findings\n");
    }
}

#[test]
fn a_change_no_rule_checked_a_file_of_is_nothing_checked() {
    let repo = Repo::standard(&[("a.yaml", BAD), ("notes.txt", "a\n")]);
    let change = [&["--staged"], &["--changed", "HEAD"][..]];

    // Nothing changed.
    for args in change {
        prints(&repo, "", args, 0, "nothing checked\n");
    }
    // What did is for no rule: of no format, and of one no rule has.
    repo.write("notes.txt", "b\n");
    repo.write("c.toml", "a = 1\n");
    repo.add();
    for args in change {
        prints(&repo, "", args, 0, "nothing checked\n");
    }
    // One of the files is.
    repo.write("c.yaml", GOOD);
    repo.add();
    for args in change {
        prints(&repo, "", args, 0, "no findings\n");
    }
}

#[test]
fn a_data_format_says_neither() {
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    for args in [&[][..], &["--staged"]] {
        repo.lint(args).is(0, &[]);
    }
}

#[test]
fn a_run_that_fails_for_another_reason_says_neither() {
    // A file that does not parse.
    let repo = Repo::standard(&[("a.yaml", GOOD)]);
    repo.write("broken.yaml", BROKEN);
    repo.add();
    for args in [&[][..], &["--staged"], &["--changed", "HEAD"]] {
        prints(&repo, "", args, 3, "");
    }

    // No rule checked a file of the whole repository.
    let repo = Repo::standard(&[]);
    repo.write(
        ".dq/rules/bad.yml",
        "{id: t.toml, description: d, severity: error, match: {format: toml}, \
         check: {jq: ., message: m}}",
    );
    prints(&repo, "", &[], 3, "");
}
