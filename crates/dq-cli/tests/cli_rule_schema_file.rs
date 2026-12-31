//! A `schema_file` of a rule is the file beside the rule file that names it,
//! wherever below a rule directory that file is.

mod scratch;

use std::collections::BTreeSet;

use pretty_assertions::assert_eq;
use scratch::{Run, Scratch};
use serde_json::Value;

/// A rule `id` on YAML that checks a document against `schema`.
fn rule(id: &str, schema: &str) -> String {
    format!(
        "{{id: {id}, description: d, severity: error, match: {{format: yaml}}, \
         check: {{schema_file: '{schema}'}}}}\n"
    )
}

/// `x` is at most `maximum`.
fn schema(maximum: u32) -> String {
    format!(r#"{{"properties": {{"x": {{"maximum": {maximum}}}}}}}"#)
}

const DOC: (&str, &str) = ("doc.yaml", "x: 20\n");

/// `rule_id message` of each finding of a `-F json` run, sorted.
fn findings(run: &Run) -> Vec<String> {
    let report: Value = serde_json::from_str(&run.stdout)
        .unwrap_or_else(|e| panic!("no report ({e}): exit {}\n{}", run.code, run.stderr));
    let mut all: Vec<String> = report["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|d| {
            format!(
                "{} {}",
                d["rule_id"].as_str().expect("rule_id"),
                d["message"].as_str().expect("message")
            )
        })
        .collect();
    all.sort();
    all
}

fn over(id: &str, maximum: u32) -> String {
    format!("{id} /properties/x/maximum: 20 is greater than the maximum of {maximum}")
}

/// Every command that takes a rule directory reports `expected` on the
/// document.
#[track_caller]
fn all_find(scratch: &Scratch, directory: &str, expected: &[String]) {
    for args in [
        ["-F", "json", "lint", "--rules", directory, "doc.yaml"],
        ["-F", "json", "check", "--rule", directory, "doc.yaml"],
    ] {
        let run = scratch.run(&args);
        assert_eq!(findings(&run), expected, "{args:?}");
        assert_eq!(run.code, 4, "{args:?}: {}", run.stderr);
    }
}

#[test]
fn a_rule_in_a_subdirectory_reads_the_schema_beside_it() {
    // The one at the top of the set allows the document.
    let scratch = Scratch::new(&[
        DOC,
        ("set/sub/r.yml", &rule("t.sub", "s.json")),
        ("set/sub/s.json", &schema(10)),
        ("set/s.json", &schema(100)),
        ("set/sub/deeper/r.yml", &rule("t.deeper", "./in/s.json")),
        ("set/sub/deeper/in/s.json", &schema(11)),
    ]);
    all_find(&scratch, "set", &[over("t.deeper", 11), over("t.sub", 10)]);
}

#[test]
fn the_rules_of_dq_rules_read_the_schema_beside_them() {
    let scratch = Scratch::new(&[
        DOC,
        (".dq/rules/sub/r.yml", &rule("t.sub", "s.json")),
        (".dq/rules/sub/s.json", &schema(10)),
    ]);
    let run = scratch.run(&["-F", "json", "lint", "doc.yaml"]);
    assert_eq!(findings(&run), [over("t.sub", 10)]);
    assert_eq!(run.code, 4, "{}", run.stderr);

    let run = scratch.run(&["test", ".dq/rules"]);
    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    assert_eq!(
        run.stdout,
        "ERROR .dq/rules/sub/r.yml: rule t.sub has no case that expects a finding\n\
         summary: 0 passed, 0 failed, 1 errored, 1 total\n"
    );
}

#[test]
fn schemas_of_one_name_in_two_directories_are_two_schemas() {
    let scratch = Scratch::new(&[
        DOC,
        ("set/a/r.yml", &rule("t.a", "s.json")),
        ("set/a/s.json", &schema(10)),
        ("set/b/r.yml", &rule("t.b", "s.json")),
        ("set/b/s.json", &schema(15)),
        ("set/c/r.yml", &rule("t.c", "s.json")),
        ("set/c/s.json", &schema(100)),
    ]);
    all_find(&scratch, "set", &[over("t.a", 10), over("t.b", 15)]);
}

#[test]
fn a_nested_rule_reads_the_schema_beside_its_file() {
    let composite = format!(
        "{{id: t.outer, description: d, severity: error, match: {{format: yaml}}, check: \
         {{extract: '[{{value: \"x: 20\", format: \"yaml\", anchor: \"\"}}]', nested: {}, \
         message: outer}}}}\n",
        rule("t.inner", "s.json").trim_end()
    );
    let scratch = Scratch::new(&[
        DOC,
        ("set/sub/r.yml", &composite),
        ("set/sub/s.json", &schema(10)),
    ]);
    let run = scratch.run(&["-F", "json", "lint", "--rules", "set", "doc.yaml"]);
    let found = findings(&run);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("t.inner ") && found[0].contains("maximum of 10"),
        "{found:?}"
    );
    assert_eq!(run.code, 4, "{}", run.stderr);
}

/// A schema outside the directory of the rule file is refused, one that is in
/// the rule directory too.
#[test]
fn a_schema_above_the_rule_or_at_an_absolute_path_is_refused() {
    let scratch = Scratch::new(&[DOC, ("set/s.json", &schema(10))]);
    let absolute = scratch.path("set/s.json");
    let absolute = absolute.to_str().expect("UTF-8 path");
    for path in ["../s.json", absolute] {
        scratch.write("set/sub/r.yml", &rule("t.sub", path));
        let run = scratch.run(&["lint", "--rules", "set", "doc.yaml"]);
        assert_eq!(
            (run.code, run.stdout.as_str()),
            (3, ""),
            "{path}: {}",
            run.stderr
        );
        assert!(run.stderr.contains("t.sub"), "{path}: {}", run.stderr);
        assert!(run.stderr.contains("s.json"), "{path}: {}", run.stderr);
    }
}

/// The copy `dq rules add` makes checks what the embedded set checks.
#[test]
fn an_added_set_with_schemas_lints_as_the_embedded_one_does() {
    for (namespace, file, text) in [
        (
            "openapi",
            "api.yaml",
            "openapi: '3.0.0'\ninfo: {}\npaths: {}\n",
        ),
        ("skills", "evals.json", r#"{"skill_name": 1, "evals": []}"#),
        ("jsonschema", "values.yaml", "image: {repository: ''}\n"),
    ] {
        let scratch = Scratch::new(&[(file, text)]);
        let source = format!("@std/{namespace}");
        let embedded = scratch.run(&["-F", "json", "lint", "--rules", &source, file]);
        let expected: BTreeSet<String> = findings(&embedded).into_iter().collect();
        assert!(
            !expected.is_empty(),
            "{namespace}: the file breaks no schema"
        );

        let added = scratch.run(&["rules", "add", &source]);
        assert_eq!(added.code, 0, "{namespace}: {}", added.stderr);
        for args in [
            vec!["-F", "json", "lint", file],
            vec!["-F", "json", "lint", "--rules", ".dq/rules", file],
        ] {
            let run = scratch.run(&args);
            let found: BTreeSet<String> = findings(&run).into_iter().collect();
            assert_eq!(found, expected, "{namespace} {args:?}: {}", run.stderr);
            assert_eq!(run.code, embedded.code, "{namespace} {args:?}");
        }
    }
}

/// A link to a rule file has its schema beside the link, not beside the file
/// the link leads to.
#[cfg(unix)]
#[test]
fn a_schema_is_beside_the_link_to_a_rule_file() {
    let scratch = Scratch::new(&[
        DOC,
        ("real/r.yml", &rule("t.link", "s.json")),
        ("real/s.json", &schema(100)),
        ("set/s.json", &schema(10)),
    ]);
    std::os::unix::fs::symlink("../real/r.yml", scratch.path("set/r.yml")).expect("link");
    let expected = [over("t.link", 10)];
    all_find(&scratch, "set", &expected);
    let run = scratch.run(&["-F", "json", "check", "--rule", "set/r.yml", "doc.yaml"]);
    assert_eq!(findings(&run), expected);
    assert_eq!(run.code, 4, "{}", run.stderr);
}

/// A rule set with a schema at two depths, and one file name in both.
fn set_with_schemas() -> Scratch {
    Scratch::new(&[
        DOC,
        ("set/r.yml", &rule("t.top", "s.json")),
        ("set/s.json", &schema(12)),
        ("set/sub/r.yml", &rule("t.sub", "in/s.json")),
        ("set/sub/in/s.json", &schema(10)),
        ("one.yml", &rule("t.one", "in/s.json")),
        ("in/s.json", &schema(11)),
    ])
}

/// The copy `rules add` made lints by itself: the sources are gone.
#[test]
fn rules_add_of_a_directory_or_a_file_takes_the_schemas_along() {
    let scratch = set_with_schemas();
    for source in ["set", "one.yml"] {
        let run = scratch.run(&["rules", "add", source]);
        assert_eq!((run.code, run.stderr.as_str()), (0, ""), "{source}");
    }
    for source in ["set", "in"] {
        std::fs::remove_dir_all(scratch.path(source)).expect("remove the source");
    }
    let run = scratch.run(&["-F", "json", "lint", "doc.yaml"]);
    assert_eq!(
        findings(&run),
        [over("t.one", 11), over("t.sub", 10), over("t.top", 12)]
    );
    assert_eq!(run.code, 4, "{}", run.stderr);
}

/// `--symlink` links the rules. A schema is read from the directory of its rule
/// alone, which a link would lead out of: it is copied, with a warning each.
#[cfg(unix)]
#[test]
fn rules_add_with_links_copies_the_schemas_and_says_so() {
    let scratch = set_with_schemas();
    for (source, rules, schemas) in [
        (
            "set",
            &["set/r.yml", "set/sub/r.yml"][..],
            &["set/s.json", "set/sub/in/s.json"][..],
        ),
        ("one.yml", &["one/one.yml"], &["one/in/s.json"]),
    ] {
        for flags in [&["--symlink"][..], &["--symlink", "--force"]] {
            let run = scratch.run(&[&["rules", "add", source], flags].concat());
            assert_eq!(run.code, 0, "{source}: {}", run.stderr);
            let warnings: Vec<&str> = run.stderr.lines().collect();
            assert_eq!(warnings.len(), schemas.len(), "{}", run.stderr);
            for (line, schema) in warnings.iter().zip(schemas) {
                assert!(line.contains("copying instead"), "{line}");
                assert!(line.ends_with(&format!(".dq/rules/{schema}")), "{line}");
            }
        }
        for (copy, linked) in rules
            .iter()
            .map(|rule| (rule, true))
            .chain(schemas.iter().map(|schema| (schema, false)))
        {
            let meta =
                std::fs::symlink_metadata(scratch.path(&format!(".dq/rules/{copy}"))).expect(copy);
            assert_eq!(meta.is_symlink(), linked, "{copy}");
        }
    }
    let run = scratch.run(&["-F", "json", "lint", "doc.yaml"]);
    assert_eq!(
        findings(&run),
        [over("t.one", 11), over("t.sub", 10), over("t.top", 12)]
    );
    assert_eq!(run.code, 4, "{}", run.stderr);
}

#[test]
fn rules_add_refuses_a_rule_whose_schema_is_not_there() {
    for (source, missing) in [("set", "set/sub/in/s.json"), ("one.yml", "in/s.json")] {
        let scratch = set_with_schemas();
        std::fs::remove_file(scratch.path(missing)).expect("remove");
        for flags in [&[][..], &["--symlink"]] {
            let run = scratch.run(&[&["rules", "add", source], flags].concat());
            assert_eq!(run.code, 5, "{source}: {}", run.stderr);
            assert!(run.stderr.contains("s.json"), "{source}: {}", run.stderr);
            assert!(!scratch.path(".dq").exists(), "{source} {flags:?}");
        }
    }
}

/// A rule file added by itself comes with its fixture, so the copy can be
/// tested.
#[test]
fn rules_add_of_a_file_takes_its_fixture_along() {
    let fixture = "tests:\n  - name: over\n    format: yaml\n    input: 'x: 20'\n    \
                   expected:\n      violations: [{rule: t.one}]\n";
    for flags in [&[][..], &["--symlink"]] {
        let scratch = set_with_schemas();
        scratch.write("one.test.yml", fixture);
        let run = scratch.run(&[&["rules", "add", "one.yml"], flags].concat());
        assert_eq!(run.code, 0, "{flags:?}: {}", run.stderr);
        // Under `--symlink` the schema is copied, and that is all there is to
        // say.
        #[cfg(unix)]
        assert_eq!(
            run.stderr.lines().count(),
            usize::from(!flags.is_empty()),
            "{}",
            run.stderr
        );
        for name in ["one.yml", "one.test.yml", "in/s.json"] {
            assert!(
                scratch.path(&format!(".dq/rules/one/{name}")).is_file(),
                "{flags:?} {name}"
            );
        }
        #[cfg(unix)]
        {
            let linked = |name: &str| {
                std::fs::symlink_metadata(scratch.path(&format!(".dq/rules/one/{name}")))
                    .expect(name)
                    .is_symlink()
            };
            assert_eq!(linked("one.yml"), !flags.is_empty(), "{flags:?}");
            assert_eq!(linked("one.test.yml"), !flags.is_empty(), "{flags:?}");
            assert!(!linked("in/s.json"), "{flags:?}");
        }
        let run = scratch.run(&["test", ".dq/rules"]);
        assert_eq!(
            (run.code, run.stdout.as_str()),
            (
                0,
                "ok .dq/rules/one/one.test.yml: over\n\
                 summary: 1 passed, 0 failed, 0 errored, 1 total\n"
            ),
            "{flags:?}: {}",
            run.stderr
        );
    }
}
