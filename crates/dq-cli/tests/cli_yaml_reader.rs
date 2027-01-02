//! YAML through the binary: edits of a list right under its key whose first
//! item is a collection in brackets, and files with an anchor, a tag or a
//! scalar over two lines, which are edited as the files without one are; edits
//! of files with lone `\r` line breaks, and where a finding in a stream stands.

use assert_cmd::Command;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

/// `dq` with a clean environment.
fn dq() -> Command {
    let mut cmd = Command::cargo_bin("dq").expect("dq binary built");
    cmd.env_clear();
    if let Ok(p) = std::env::var("PATH") {
        cmd.env("PATH", p);
    }
    cmd.env("HOME", "/tmp");
    cmd
}

/// `dq <args[0]> f.yaml <args[1..]>` on a file holding `src`: exit code and
/// stderr, and stdout.
fn edit(src: &str, args: &[&str]) -> (i32, String, String) {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("f.yaml"), src).expect("write fixture");
    let out = dq()
        .current_dir(dir.path())
        .arg("--no-color")
        .arg(args[0])
        .arg("f.yaml")
        .args(&args[1..])
        .output()
        .expect("dq runs");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("f.yaml")).expect("read back"),
        src,
        "without -i the file stays"
    );
    (
        out.status.code().expect("exit code"),
        String::from_utf8(out.stderr).expect("UTF-8 stderr"),
        String::from_utf8(out.stdout).expect("UTF-8 stdout"),
    )
}

fn assert_edits(src: &str, args: &[&str], want: &str) {
    let (code, stderr, stdout) = edit(src, args);
    assert_eq!(code, 0, "{src:?} {args:?}: {stderr}");
    assert_eq!(stdout, want, "{src:?} {args:?}");
}

/// What stands in front of a file: nothing, or an anchor elsewhere in it.
const ELSEWHERE: &[&str] = &["", "x: &a 1\n"];

#[test]
fn a_list_of_brackets_right_under_its_key_takes_edits_of_its_items() {
    // The same for a first item in braces and in square brackets.
    for first in ["{a: b}", "[a]"] {
        for head in ELSEWHERE {
            let src = format!("{head}l:\n- {first}\n- c\n- d\n");
            let want = |rest: &str| format!("{head}{rest}");
            for (args, rest) in [
                (&["del", "/l/1"][..], format!("l:\n- {first}\n- d\n")),
                (&["del", "/l/0"][..], "l:\n- c\n- d\n".to_owned()),
                (
                    &["set", "/l/1", "z"][..],
                    format!("l:\n- {first}\n- z\n- d\n"),
                ),
                (
                    &["patch", r#"[{"op":"remove","path":"/l/0"}]"#][..],
                    "l:\n- c\n- d\n".to_owned(),
                ),
                (
                    &[
                        "patch",
                        r#"[{"op":"remove","path":"/l/1"},{"op":"add","path":"/m","value":2}]"#,
                    ][..],
                    format!("l:\n- {first}\n- d\nm: 2\n"),
                ),
            ] {
                assert_edits(&src, args, &want(&rest));
            }
        }
    }
}

#[test]
fn a_new_key_behind_such_a_list_goes_in_front_of_the_comment_behind_it() {
    for first in ["{a: b}", "[a]"] {
        for head in ELSEWHERE {
            let src = format!("{head}top:\n  l:\n  - {first}\n  - c\n\n# tail\n\nm: 1\n");
            let want =
                format!("{head}top:\n  l:\n  - {first}\n  - c\n  \"n\": 2\n\n# tail\n\nm: 1\n");
            assert_edits(&src, &["set", "/top/n", "2"], &want);
            assert_edits(
                &src,
                &["patch", r#"[{"op":"add","path":"/top/n","value":2}]"#],
                &want,
            );
        }
    }
}

/// A file with one place of a kind that `dq` reads in another way, and the
/// same file without it.
const PLACES: &[(&str, &str, &str)] = &[
    ("an anchor", "x: &a one two\n", "x: one two\n"),
    ("a tag", "x: !!str one two\n", "x: one two\n"),
    (
        "a plain scalar over two lines",
        "x: one\n  two\n",
        "x: one two\n",
    ),
];

const BODY: &str = "# c\nk:\n  a: 1   # keep\n  b: 'q'\nlist:\n- 1\n- 2\n";

#[test]
fn a_place_read_in_another_way_changes_nothing_about_an_edit() {
    let changes: &[(&[&str], &str)] = &[
        (
            &["set", "/k/a", "2"],
            "# c\nk:\n  a: 2   # keep\n  b: 'q'\nlist:\n- 1\n- 2\n",
        ),
        (
            &["set", "/k/b", "z"],
            "# c\nk:\n  a: 1   # keep\n  b: 'z'\nlist:\n- 1\n- 2\n",
        ),
        (
            &["set", "/k/n", "3"],
            "# c\nk:\n  a: 1   # keep\n  b: 'q'\n  \"n\": 3\nlist:\n- 1\n- 2\n",
        ),
        (&["del", "/k/a"], "# c\nk:\n  b: 'q'\nlist:\n- 1\n- 2\n"),
        (
            &["del", "/list/0"],
            "# c\nk:\n  a: 1   # keep\n  b: 'q'\nlist:\n- 2\n",
        ),
    ];
    for (label, with, without) in PLACES {
        for (args, body) in changes {
            for head in [with, without] {
                assert_edits(&format!("{head}{BODY}"), args, &format!("{head}{body}"));
            }
        }
        // The two files are read in the two ways the table is about.
        for (head, by_libraries) in [(with, true), (without, false)] {
            let dir = TempDir::new().expect("tempdir");
            std::fs::write(dir.path().join("f.yaml"), format!("{head}{BODY}")).expect("write");
            let out = dq()
                .current_dir(dir.path())
                .env("RUST_LOG", "dq_core=debug")
                .args(["--no-color", "get", "f.yaml", "/x"])
                .output()
                .expect("dq runs");
            assert_eq!(out.status.code(), Some(0), "{label}");
            assert_eq!(String::from_utf8_lossy(&out.stdout), "one two\n", "{label}");
            let log = String::from_utf8_lossy(&out.stderr);
            assert_eq!(
                log.contains("the YAML libraries read the text"),
                by_libraries,
                "{label} {head:?}: {log}"
            );
        }
    }
}

/// A file whose line breaks are a `\r` alone keeps them around an item added
/// next to a block scalar.
#[test]
fn a_patch_beside_a_block_scalar_keeps_lone_cr_line_breaks() {
    for header in ["|", ">-"] {
        let scalar = format!("- {header}\r  x\r");
        let src = format!("{scalar}- b\r");
        for (path, want) in [
            ("/0", format!("- 1\r{scalar}- b\r")),
            ("/1", format!("{scalar}- 1\r- b\r")),
            ("/-", format!("{scalar}- b\r- 1\r")),
        ] {
            let patch = format!(r#"[{{"op":"add","path":"{path}","value":1}}]"#);
            assert_edits(&src, &["patch", &patch], &want);
        }
    }
}

#[test]
fn a_missing_key_of_a_document_is_reported_where_that_document_starts() {
    let rule = "{id: r, description: d, match: {format: yaml}, \
                check: {schema: {required: [x]}}, severity: error}";
    let (code, stderr, stdout) = edit(
        "---\nk: [a, b: 1]\n---\nx: 1\n",
        &["check", "--inline", rule],
    );
    assert_eq!(code, 4, "{stderr}");
    let findings: Vec<&str> = stdout
        .lines()
        .chain(stderr.lines())
        .filter(|line| line.contains(": error: "))
        .collect();
    assert_eq!(
        findings,
        [r#"f.yaml:2:1: error: /required: "x" is a required property [r]"#]
    );
}
