//! Which file an error of a rule names in a run over a repository.

use crate::repo::{GOOD, Repo};

const UNKNOWN_FIELD: &str = "{id: t.x, description: d, severity: error, zz: 1, \
                             match: {format: yaml}, check: {jq: ., message: m}}\n";
const WRONG_JQ: &str = "{id: t.x, description: d, severity: error, match: {format: yaml}, \
                        check: {jq: '.a.[', message: m}}\n";
const UNUSED: &str = "{id: t.x, description: d, severity: error, match: {format: toml}, \
                      check: {jq: ., message: m}}\n";

const BROKEN: [(&str, &str); 2] = [
    (UNKNOWN_FIELD, "rule #1 failed to parse: "),
    (WRONG_JQ, "rule t.x failed to compile: "),
];

#[track_caller]
fn fails_with(repo: &Repo, directory: &str, args: &[&str], start: &str) {
    let run = repo.dq_in(directory, &[&["lint"], args].concat());
    assert_eq!((run.code, run.stdout.as_str()), (3, ""), "{}", run.stderr);
    assert!(
        run.stderr.starts_with(start),
        "{directory:?} {args:?}: expected {start}\ngot {}",
        run.stderr
    );
}

/// From another directory than the root the path is still one the user can
/// open from there.
#[test]
fn an_error_of_a_rule_starts_with_its_file_from_the_working_directory() {
    for (bad, text) in BROKEN {
        // By the config, then found without being named.
        for config in ["rules: [.dq/rules, more]\n", ""] {
            let repo = Repo::standard(&[("sub/a.yaml", GOOD)]);
            repo.write("more/fine.yml", crate::repo::BAD_RULE);
            repo.write(".dq/config.yaml", config);
            repo.write(".dq/rules/deep/x.yml", bad);
            repo.add();
            for args in [&[][..], &["--staged"]] {
                let start = format!(".dq/rules/deep/x.yml: {text}");
                fails_with(&repo, "", args, &start);
                fails_with(&repo, "sub", args, &format!("../{start}"));
            }
        }
    }
}

#[test]
fn an_error_of_a_rule_named_on_the_command_line_does_too() {
    for (bad, text) in BROKEN {
        let repo = Repo::standard(&[("sub/a.yaml", GOOD)]);
        repo.write("rules/x.yml", bad);
        let start = format!("rules/x.yml: {text}");
        fails_with(&repo, "", &["--rules", "rules"], &start);
        let start = format!("../{start}");
        fails_with(&repo, "sub", &["--rules", "../rules"], &start);
        fails_with(&repo, "sub", &["--rules", "../rules/x.yml"], &start);
    }
}

/// In the report every path is one from the root.
#[test]
fn an_unused_rule_is_at_its_file_from_the_root() {
    let repo = Repo::standard(&[("sub/a.yaml", GOOD)]);
    repo.write(".dq/rules/deep/x.yml", UNUSED);
    for directory in ["", "sub"] {
        repo.lint_in(directory, &["--require-used"])
            .is(3, &["lint.unused_rule .dq/rules/deep/x.yml:1"]);
    }
}
