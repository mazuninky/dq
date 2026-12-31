//! `min_version` of `.dq/config.yaml`: the least dq the repository asks for.

use crate::repo::{BAD, OWN_RULES, Repo};

const CURRENT: &str = env!("CARGO_PKG_VERSION");

fn current() -> [u64; 3] {
    let parts: Vec<u64> = CURRENT
        .split('.')
        .map(|part| part.parse().expect("a number"))
        .collect();
    parts.try_into().expect("YYYY.WW.BUILD")
}

fn spelled([year, week, build]: [u64; 3]) -> String {
    format!("{year}.{week}.{build}")
}

/// Versions this dq is not older than: itself, and one older in each number.
fn satisfied() -> Vec<String> {
    let [year, week, build] = current();
    let mut all = vec![
        CURRENT.to_owned(),
        format!("v{CURRENT}"),
        spelled([year - 1, 99, 999]),
        spelled([year, week - 1, build + 1000]),
        spelled([year, week, build.saturating_sub(1)]),
    ];
    // As text `9` comes after the weeks of the second half of a year.
    all.push(spelled([year, 9, 1]));
    all
}

/// Versions newer than this dq, in each number.
fn newer() -> Vec<String> {
    let [year, week, build] = current();
    vec![
        spelled([year + 1, 1, 0]),
        spelled([year, week + 1, 0]),
        spelled([year, week, build + 1]),
        // As text a build of more digits may come before the one of this dq.
        spelled([year, week, 10u64.pow(build.to_string().len() as u32)]),
    ]
}

/// A repository with one finding whose config holds `lines` beside its rules.
fn repo(lines: &str) -> Repo {
    let repo = Repo::standard(&[("a.yaml", BAD)]);
    configure(&repo, lines);
    repo
}

fn configure(repo: &Repo, lines: &str) {
    repo.write(".dq/config.yaml", &format!("{OWN_RULES}{lines}"));
}

fn asks(version: &str) -> String {
    format!(
        "'.dq/config.yaml' asks for dq {version} or newer, this is {CURRENT}; update it, e.g. \
         `brew upgrade dq` or `dq self update`"
    )
}

#[test]
fn a_version_this_dq_has_reached_lets_the_run_go_on() {
    let repo = repo("");
    for version in satisfied() {
        configure(&repo, &format!("min_version: {version}\n"));
        let run = repo.lint(&[]);
        assert_eq!(run.code, 4, "{version}: {}", run.stderr);
        assert_eq!(run.found(), ["t.bad a.yaml:1"], "{version}");
    }
}

#[test]
fn a_newer_version_ends_the_run_and_says_what_to_do() {
    let repo = repo("");
    for version in newer() {
        for written in [version.clone(), format!("v{version}")] {
            configure(&repo, &format!("min_version: {written}\n"));
            let run = repo.lint(&[]);
            assert_eq!((run.code, run.stdout.as_str()), (6, ""), "{written}");
            assert!(
                run.stderr
                    .contains(&format!(" or newer, this is {CURRENT}"))
            );
            if written == version {
                assert!(run.stderr.contains(&asks(&version)), "{}", run.stderr);
            }
        }
    }
}

#[test]
fn a_key_this_dq_does_not_know_does_not_hide_the_version() {
    let repo = repo("");
    let newer = newer().remove(0);
    for later in [
        "future_key: 1\n",
        "override:\n  t.bad: quiet\n",
        "ignore: 1\n",
    ] {
        configure(&repo, &format!("{later}min_version: {newer}\n"));
        let run = repo.lint(&[]);
        assert_eq!(run.code, 6, "{later}: {}", run.stderr);
        assert!(
            run.stderr.contains(&asks(&newer)),
            "{later}: {}",
            run.stderr
        );

        // Without the newer version the key is what is wrong.
        configure(&repo, &format!("{later}min_version: {CURRENT}\n"));
        repo.lint(&[]).fails(3, &[".dq/config.yaml"]);
    }
}

#[test]
fn anything_else_than_a_version_is_a_wrong_config() {
    let repo = repo("");
    for value in [
        "'2026.53'",
        "2026.53",
        "2026",
        "latest",
        "[2026.53.3]",
        "\"\"",
        // The key without a value.
        "",
        "2026.53.3.1",
        "2026..3",
        "2026.53.3-rc1",
        "2026.x.3",
        "2026.+53.3",
        "V2026.1.1",
        "vv2026.1.1",
        "true",
        "{a: 1}",
    ] {
        configure(&repo, &format!("min_version: {value}\n"));
        let run = repo.lint(&[]);
        assert_eq!(
            (run.code, run.stdout.as_str()),
            (3, ""),
            "{value}: {}",
            run.stderr
        );
        assert!(
            run.stderr.contains("min_version"),
            "{value}: {}",
            run.stderr
        );
    }
}

#[test]
fn rules_on_the_command_line_do_not_lift_the_version() {
    let repo = repo(&format!("min_version: {}\n", newer()[0]));

    repo.lint(&["--rules", ".dq/rules"]).fails(6, &["or newer"]);
}

#[test]
fn files_named_alone_do_not_read_the_version() {
    let repo = repo("");
    for lines in [
        format!("min_version: {}\n", newer()[0]),
        "min_version: latest\n".to_owned(),
    ] {
        configure(&repo, &lines);
        repo.lint(&["a.yaml"]).is(4, &["t.bad a.yaml:1"]);
    }
}

#[test]
fn staged_takes_the_version_of_the_index() {
    let newer = newer().remove(0);
    let repo = repo("");
    repo.write("b.yaml", BAD);
    repo.add();
    configure(&repo, &format!("min_version: {newer}\n"));
    repo.lint(&["--staged"]).is(4, &["t.bad b.yaml:1"]);

    repo.add();
    configure(&repo, "");
    repo.lint(&["--staged"]).fails(6, &[&asks(&newer)]);
}

/// A second `---` starts another document; a version in either is looked at.
#[test]
fn a_newer_version_is_the_reason_in_a_config_of_several_documents() {
    let repo = repo("");
    let newer = newer().remove(0);
    for text in [
        format!("{OWN_RULES}min_version: {newer}\n---\n"),
        format!("---\n{OWN_RULES}min_version: {newer}\n---\n"),
        format!("min_version: {newer}\n---\n{OWN_RULES}"),
        format!("{OWN_RULES}---\nmin_version: {newer}\n"),
    ] {
        repo.write(".dq/config.yaml", &text);
        let run = repo.lint(&[]);
        assert_eq!((run.code, run.stdout.as_str()), (6, ""), "{text}");
        assert!(run.stderr.contains(&asks(&newer)), "{text}: {}", run.stderr);
    }
}

#[test]
fn a_reached_version_does_not_make_two_documents_a_config() {
    let repo = repo("");
    repo.write(
        ".dq/config.yaml",
        &format!("min_version: {CURRENT}\n---\n{OWN_RULES}"),
    );
    repo.lint(&[]).fails(3, &[".dq/config.yaml"]);

    configure(&repo, &format!("min_version: {CURRENT}\n---\n"));
    repo.lint(&[]).is(4, &["t.bad a.yaml:1"]);
}
