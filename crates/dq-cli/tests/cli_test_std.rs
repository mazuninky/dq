//! `dq test @std/<ns>` runs the fixtures embedded for a standard
//! namespace, and `dq test @std` those of every namespace. `dq test`
//! used to take only a directory: `dq test @std/k8s` exited 6 with
//! "rules directory does not exist or is not a directory: @std/k8s".

mod scratch;

use assert_cmd::Command;
use predicates::prelude::*;

/// Build a `dq` command with a clean environment (same discipline as
/// `cli_smoke.rs::dq`), run from a directory with no rules in it.
fn dq() -> Command {
    let mut cmd = Command::cargo_bin("dq").expect("dq binary built");
    cmd.env_clear();
    if let Ok(p) = std::env::var("PATH") {
        cmd.env("PATH", p);
    }
    cmd.env("HOME", "/tmp");
    cmd.current_dir(std::env::temp_dir());
    cmd
}

/// The summary line of a run with no failure and no error.
fn clean_summary() -> impl Predicate<str> {
    predicate::str::is_match(r"\nsummary: [1-9][0-9]* passed, 0 failed, 0 errored, [0-9]+ total\n$")
        .expect("regex")
}

#[test]
fn test_runs_every_std_namespace() {
    for ns in dq_lint::list_std_rulesets() {
        dq().args(["--no-color", "test", &format!("@std/{ns}")])
            .assert()
            .success()
            .stdout(predicate::str::starts_with(format!("ok @std/{ns}/")))
            .stdout(clean_summary())
            .stderr("");
    }
}

#[test]
fn test_runs_all_std_namespaces_at_once() {
    dq().args(["--no-color", "test", "@std"])
        .assert()
        .success()
        .stdout(predicate::str::starts_with("ok @std/dockerfile/"))
        .stdout(predicate::str::contains("\nok @std/terraform/"))
        .stdout(clean_summary())
        .stderr("");
}

#[test]
fn test_names_an_unknown_std_namespace() {
    dq().args(["--no-color", "test", "@std/k8z"])
        .assert()
        .code(6)
        .stdout("")
        .stderr("unknown rule @std/k8z\n");
}

/// `dq rules add` copies the fixtures with the rules, so the copy passes.
#[test]
fn test_passes_on_the_rules_and_fixtures_rules_add_copies() {
    let all = scratch::Scratch::new(&[]);
    for ns in dq_lint::list_std_rulesets() {
        let one = scratch::Scratch::new(&[]);
        for scratch in [&one, &all] {
            let run = scratch.run(&["rules", "add", &format!("@std/{ns}")]);
            assert_eq!(run.code, 0, "{ns}: {run:?}");
        }
        for (name, text) in dq_lint::std_test_files(ns).expect("fixtures") {
            let copy = one.path(&format!(".dq/rules/{ns}/{name}"));
            let copied = std::fs::read_to_string(copy).expect(name);
            assert_eq!(copied, *text, "{ns}/{name}");
        }
        let run = one.run(&["test", ".dq/rules"]);
        assert_eq!(run.code, 0, "{ns}: {}{}", run.stdout, run.stderr);
        assert!(
            run.stdout.contains(" passed, 0 failed, 0 errored, "),
            "{ns}: {}",
            run.stdout
        );
    }
    let run = all.run(&["test", ".dq/rules"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
}

/// `dq rules add` writes the rules of a namespace, their fixtures and the
/// schemas they name; with `--force` over what is there.
#[test]
fn rules_add_writes_rules_fixtures_and_schemas() {
    for ns in dq_lint::list_std_rulesets() {
        let files: std::collections::BTreeMap<&str, &str> = dq_lint::std_rule_files(ns)
            .expect("rules")
            .iter()
            .chain(dq_lint::std_test_files(ns).expect("fixtures"))
            .chain(dq_lint::std_schema_files(ns))
            .copied()
            .collect();
        let scratch = scratch::Scratch::new(&[]);
        let add = format!("@std/{ns}");
        let directory = format!(".dq/rules/{ns}");
        let written = |what: &str| {
            let names: std::collections::BTreeSet<String> =
                std::fs::read_dir(scratch.path(&directory))
                    .expect(what)
                    .map(|entry| entry.expect(what).file_name().into_string().expect(what))
                    .collect();
            assert!(
                names.iter().map(String::as_str).eq(files.keys().copied()),
                "{ns} {what}: {names:?}"
            );
            for (name, text) in &files {
                let path = scratch.path(&format!("{directory}/{name}"));
                assert_eq!(
                    std::fs::read_to_string(path).expect(name),
                    *text,
                    "{ns}/{name} {what}"
                );
            }
        };

        let run = scratch.run(&["rules", "add", &add]);
        assert_eq!(run.code, 0, "{ns}: {run:?}");
        written("added");

        for name in files.keys() {
            scratch.write(&format!("{directory}/{name}"), "mine\n");
        }
        let run = scratch.run(&["rules", "add", &add]);
        assert_eq!(run.code, 6, "{ns}: {run:?}");
        for name in files.keys() {
            let path = scratch.path(&format!("{directory}/{name}"));
            assert_eq!(
                std::fs::read_to_string(path).expect(name),
                "mine\n",
                "{ns}/{name}"
            );
        }
        let run = scratch.run(&["rules", "add", "--force", &add]);
        assert_eq!(run.code, 0, "{ns}: {run:?}");
        written("forced");
    }
    assert!(!dq_lint::std_schema_files("openapi").is_empty());
}

/// The embedded files are nowhere to link to: `--symlink` copies them and says
/// so once, not once a file.
#[test]
fn rules_add_of_a_std_set_with_links_warns_once() {
    for ns in dq_lint::list_std_rulesets() {
        let scratch = scratch::Scratch::new(&[]);
        let run = scratch.run(&["rules", "add", &format!("@std/{ns}"), "--symlink"]);
        assert_eq!(run.code, 0, "{ns}: {}", run.stderr);
        assert_eq!(run.stderr.lines().count(), 1, "{ns}: {}", run.stderr);
        assert!(run.stderr.starts_with("WARN "), "{ns}: {}", run.stderr);
        assert!(run.stderr.contains("--symlink"), "{ns}: {}", run.stderr);
    }
}
