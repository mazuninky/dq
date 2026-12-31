//! File names git quotes, and ones that are not UTF-8.

use crate::repo::{BAD, Repo};

/// Each of `names` is found by every way to list files, under its own name.
fn found_under_their_names(names: &[&str]) {
    let repo = Repo::standard(&[]);
    for name in names {
        repo.write(name, BAD);
    }
    let mut expected: Vec<String> = names.iter().map(|n| format!("t.bad {n}:1")).collect();
    expected.sort();
    let expected: Vec<&str> = expected.iter().map(String::as_str).collect();

    // Untracked, then in the index.
    repo.lint(&[]).is(4, &expected);
    repo.lint(&["--changed", "HEAD"]).is(4, &expected);
    repo.add();
    repo.lint(&[]).is(4, &expected);
    repo.lint(&["--staged"]).is(4, &expected);
    repo.lint(&["--changed", "HEAD"]).is(4, &expected);
}

#[test]
fn a_blank_and_a_letter_outside_ascii() {
    found_under_their_names(&[
        "with blank.yaml",
        "ü.yaml",
        "dir ü/x.yaml",
        "-dash.yaml",
        "$HOME;x.yaml",
    ]);
}

/// Windows has no such file names.
#[cfg(unix)]
#[test]
fn a_line_break_a_tab_a_quote_and_a_colon() {
    found_under_their_names(&[
        "line\nbreak.yaml",
        "tab\there.yaml",
        "\"quoted\".yaml",
        ":(top)magic.yaml",
        "[a].yaml",
    ]);
}

#[test]
fn such_a_name_narrows_as_an_argument() {
    let repo = Repo::standard(&[
        ("dir ü/x.yaml", BAD),
        ("[a]/y.yaml", BAD),
        ("a/z.yaml", BAD),
    ]);

    repo.lint(&["dir ü"]).is(4, &["t.bad dir ü/x.yaml:1"]);
    repo.lint(&["[a]"]).is(4, &["t.bad [a]/y.yaml:1"]);
}

/// The file system of macOS refuses a name that is not UTF-8.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_name_that_is_not_utf_8_is_passed_over_with_a_warning_that_names_it() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let repo = Repo::standard(&[("a.yaml", BAD)]);
    std::fs::write(repo.path(OsStr::from_bytes(b"odd\xff.yaml")), BAD).expect("write");

    for staged in [false, true] {
        if staged {
            repo.add();
        }
        let args: &[&str] = if staged { &["--staged"] } else { &[] };
        let run = repo.lint(args);
        let expected: &[&str] = if staged { &[] } else { &["t.bad a.yaml:1"] };
        run.is(if staged { 0 } else { 4 }, expected);
        assert!(run.stderr.contains("odd"), "{}", run.stderr);
    }
}

/// `[xy]` is also a glob that matches `x`.
#[test]
fn an_argument_is_a_name_on_the_list_before_it_is_a_glob() {
    let repo = Repo::standard(&[("keep/k.txt", "\n")]);
    repo.write("[xy].yaml", BAD);
    repo.write("x.yaml", BAD);
    let first = ["t.bad [xy].yaml:1"];

    repo.lint(&["keep", "[xy].yaml"]).is(4, &first);
    repo.lint(&["--changed", "HEAD", "[xy].yaml"]).is(4, &first);
    repo.add();
    repo.lint(&["--staged", "[xy].yaml"]).is(4, &first);
    repo.remove("[xy].yaml");
    repo.lint(&["--staged", "[xy].yaml"]).is(4, &first);
}
