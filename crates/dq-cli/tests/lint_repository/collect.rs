//! A rule over several files never sees a part of them: with `--staged` and
//! `--changed` it runs when a file of one of its sources changed, and gathers
//! from all of them.

use crate::repo::{BROKEN, Repo};

/// Every route of `routes.yaml` leads to the name of a file of `jobs/`.
const DANGLING: &str = r#"id: t.route
description: d
severity: error
check:
  collect:
    declared: {match: {format: yaml, glob: "jobs/*.yaml"}, jq: '.name // empty'}
    wanted: {match: {format: yaml, glob: "routes.yaml"}, jq: '.routes // [] | to_entries[] | {idx: .key, job: .value}', pointer: '"/routes/\(.idx)"'}
  jq: '([.declared[].value]) as $known | .wanted[] | select(.value.job as $job | $known | index($job) | not)'
  message: "no job '{{ .value.job }}'"
"#;

const ROUTES: &str = "routes:\n  - web\n";
const DANGLES: &str = "routes:\n  - web\n  - db\n";
const WEB: &str = "name: web\n";

fn repo(files: &[(&str, &str)]) -> Repo {
    let repo = Repo::standard(&[("jobs/web.yaml", WEB), ("routes.yaml", ROUTES)]);
    repo.write(".dq/rules/route.yml", DANGLING);
    for (path, text) in files {
        repo.write(path, text);
    }
    repo.commit("the rule");
    repo
}

#[test]
fn a_changed_route_finds_its_job_in_an_unchanged_file() {
    let repo = repo(&[]);
    repo.write("routes.yaml", "routes:\n  - web\n  - web\n");
    repo.add();

    repo.lint(&["--staged"]).is(0, &[]);
    repo.lint(&["--changed", "HEAD"]).is(0, &[]);

    repo.write("routes.yaml", DANGLES);
    repo.add();
    repo.lint(&["--staged"]).is(4, &["t.route routes.yaml:3"]);
    repo.lint(&["--changed", "HEAD"])
        .is(4, &["t.route routes.yaml:3"]);
}

#[test]
fn a_deleted_job_is_found_through_the_unchanged_route() {
    let repo = repo(&[("jobs/db.yaml", "name: db\n"), ("routes.yaml", DANGLES)]);

    repo.git(&["rm", "-q", "jobs/db.yaml"]);

    repo.lint(&["--staged"]).is(4, &["t.route routes.yaml:3"]);
    repo.lint(&["--changed", "HEAD"])
        .is(4, &["t.route routes.yaml:3"]);
}

#[test]
fn a_job_deleted_on_the_disk_alone_counts_for_changed_and_not_for_staged() {
    let repo = repo(&[("jobs/db.yaml", "name: db\n"), ("routes.yaml", DANGLES)]);

    repo.remove("jobs/db.yaml");

    repo.lint(&["--staged"]).is(0, &[]);
    repo.lint(&["--changed", "HEAD"])
        .is(4, &["t.route routes.yaml:3"]);
}

#[test]
fn a_rule_none_of_whose_sources_changed_does_not_run() {
    // The route dangles in what was committed already.
    let repo = repo(&[("routes.yaml", DANGLES), ("other.yaml", "a: 1\n")]);
    repo.write("other.yaml", "a: 2\n");
    repo.write("jobs.yaml", "name: db\n");
    repo.write("jobs/notes.txt", "db\n");
    repo.add();

    repo.lint(&["--staged"]).is(0, &[]);
    repo.lint(&["--changed", "HEAD"]).is(0, &[]);
    // The whole repository still has the finding.
    repo.lint(&[]).is(4, &["t.route routes.yaml:3"]);
}

#[test]
fn with_staged_the_sources_are_read_from_the_index() {
    let repo = repo(&[]);
    repo.write("routes.yaml", "routes:\n  - web\n  - web\n");
    repo.add();
    // Neither the job nor the routes of the disk are part of the commit.
    repo.write("jobs/web.yaml", "name: other\n");
    repo.write("routes.yaml", DANGLES);
    repo.write("jobs/db.yaml", "name: db\n");
    repo.lint(&["--staged"]).is(0, &[]);

    repo.write("routes.yaml", DANGLES);
    repo.git(&["add", "routes.yaml"]);
    repo.write("routes.yaml", ROUTES);
    repo.lint(&["--staged"]).is(4, &["t.route routes.yaml:3"]);
}

#[test]
fn with_changed_the_sources_are_read_from_the_disk() {
    let repo = repo(&[]);
    repo.write("routes.yaml", DANGLES);
    repo.add();
    repo.write("jobs/db.yaml", "name: db\n");

    repo.lint(&["--changed", "HEAD"]).is(0, &[]);
}

#[test]
fn a_broken_source_is_a_finding_with_staged_too() {
    let repo = repo(&[("jobs/db.yaml", BROKEN)]);
    repo.write("routes.yaml", DANGLES);
    repo.add();

    let run = repo.lint(&["--staged"]);

    assert_eq!(run.code, 3, "{}", run.stderr);
    assert!(
        run.found()
            .iter()
            .any(|f| f.starts_with("lint.parse jobs/db.yaml:")),
        "{:?}",
        run.found()
    );
}

/// Whether a warning names `files` files that are not on the disk.
fn warns_of(stderr: &str, files: usize) -> bool {
    let number = files.to_string();
    stderr.lines().any(|line| {
        line.contains("WARN")
            && line.contains("disk")
            && line
                .split(|c: char| c.is_whitespace() || "=:()".contains(c))
                .any(|word| word == number)
    })
}

#[test]
fn a_sparse_checkout_does_not_change_what_a_rule_over_several_files_finds() {
    let repo = repo(&[
        ("jobs/db.yaml", "name: db\n"),
        ("routes.yaml", "routes:\n  - web\n  - db\n  - ghost\n"),
        ("hidden/x.yaml", "bad: true\n"),
        ("hidden/y.yaml", "bad: true\n"),
    ]);
    let ghost = "t.route routes.yaml:4";
    let full = repo.lint(&[]);
    full.is(
        4,
        &["t.bad hidden/x.yaml:1", "t.bad hidden/y.yaml:1", ghost],
    );
    assert!(!warns_of(&full.stderr, 3), "{}", full.stderr);

    repo.git(&[
        "sparse-checkout",
        "set",
        "--no-cone",
        "/*",
        "!/hidden/",
        "!/jobs/db.yaml",
    ]);
    assert!(!repo.path("jobs/db.yaml").exists());
    assert!(!repo.path("hidden/x.yaml").exists());

    let sparse = repo.lint(&[]);
    sparse.is(4, &[ghost]);
    assert!(warns_of(&sparse.stderr, 3), "{}", sparse.stderr);

    repo.write(
        "routes.yaml",
        "routes:\n  - web\n  - db\n  - ghost\n# more\n",
    );
    repo.lint(&["--changed", "HEAD"]).is(4, &[ghost]);
}

#[test]
fn a_directory_a_sparse_checkout_leaves_out_is_still_one_of_the_repository() {
    let repo = Repo::standard(&[
        ("keep/a.yaml", "bad: true\n"),
        ("hidden/x.yaml", "bad: true\n"),
        ("hidden/y.yaml", "bad: true\n"),
    ]);
    repo.lint(&["hidden"])
        .is(4, &["t.bad hidden/x.yaml:1", "t.bad hidden/y.yaml:1"]);
    repo.git(&["sparse-checkout", "set", "--no-cone", "/*", "!/hidden/"]);
    assert!(!repo.path("hidden").exists());

    let alone = repo.lint(&["hidden"]);
    assert_eq!(alone.code, 3, "{}", alone.stderr);
    let found = alone.found();
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("lint.nothing_checked "), "{found:?}");
    assert!(warns_of(&alone.stderr, 2), "{}", alone.stderr);

    let beside = repo.lint(&["hidden", "keep"]);
    beside.is(4, &["t.bad keep/a.yaml:1"]);
    assert!(warns_of(&beside.stderr, 2), "{}", beside.stderr);
}
