//! Pattern rules (`check.pattern`), over files named on the command line: what
//! a line matches and where, `absent`, `secret`, binary and non-UTF-8 files,
//! the errors of such a rule, and how the commands treat it. Runs over a
//! repository are in `lint_repository/text_rules.rs`, globs in
//! `cli_rule_globs.rs`.

mod scratch;

use pretty_assertions::assert_eq;
use scratch::{Run, Scratch};
use serde_json::Value;

/// A rule `t.p` with `pattern` and `message`; `check` are more keys of `check`,
/// `top` more lines of the rule.
fn rule_of(pattern: &str, message: &str, check: &str, top: &str) -> String {
    let pattern = pattern.replace('\'', "''");
    let check: String = check.lines().map(|l| format!("  {l}\n")).collect();
    format!(
        "id: t.p\ndescription: d\nseverity: error\n{top}check:\n  pattern: '{pattern}'\n  \
         message: \"{message}\"\n{check}"
    )
}

/// [`rule_of`] whose message is the match between `<` and `>`.
fn rule(pattern: &str) -> String {
    rule_of(pattern, "<{{ .match }}>", "", "")
}

const ABSENT: &str = "absent: true";
const SECRET: &str = "secret: true";

/// `rule` in `r.yml`, and `files`.
fn scratch(rule: &str, files: &[(&str, &str)]) -> Scratch {
    let scratch = Scratch::new(files);
    scratch.write("r.yml", rule);
    scratch
}

/// `-F json lint --rules r.yml FILES`.
fn lint(scratch: &Scratch, files: &[&str]) -> Run {
    scratch.run(&[&["-F", "json", "lint", "--rules", "r.yml"], files].concat())
}

#[track_caller]
fn report(run: &Run) -> Value {
    serde_json::from_str(&run.stdout).unwrap_or_else(|e| {
        panic!(
            "no JSON report ({e}), exit {}\nstdout: {}\nstderr: {}",
            run.code, run.stdout, run.stderr
        )
    })
}

/// `path line:col message` of every result, in the order of the report.
#[track_caller]
fn hits(run: &Run) -> Vec<String> {
    report(run)["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|d| {
            format!(
                "{} {}:{} {}",
                d["path"].as_str().unwrap_or("-"),
                d["line"],
                d["col"],
                d["message"].as_str().unwrap_or("-")
            )
        })
        .collect()
}

/// Exit `code`, and the results.
#[track_caller]
fn is(run: &Run, code: i32, expected: &[&str]) {
    assert_eq!(run.code, code, "{}\n{}", run.stdout, run.stderr);
    assert_eq!(hits(run), expected, "{}", run.stderr);
}

/// Exit `code`, and stdout or stderr holds every one of `words`, in any case.
#[track_caller]
fn says(run: &Run, code: i32, words: &[&str]) {
    let all = format!("{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.code, code, "{all}");
    let lower = all.to_lowercase();
    for word in words {
        assert!(
            lower.contains(&word.to_lowercase()),
            "no {word:?} in: {all}"
        );
    }
}

// ---------------------------------------------------------------------------
// How a pattern matches
// ---------------------------------------------------------------------------

/// A name, a pattern, the text, and `line:col match` of every finding.
const MATCHES: &[(&str, &str, &str, &[&str])] = &[
    (
        "several on a line and in a file, left to right",
        "ab",
        "ab ab\nx\n--ab\n",
        &["1:1 <ab>", "1:4 <ab>", "3:3 <ab>"],
    ),
    (
        "matches do not overlap",
        "aa",
        "aaaa\n",
        &["1:1 <aa>", "1:3 <aa>"],
    ),
    ("nothing matches", "zz", "ab\n", &[]),
    (
        "the column counts bytes, behind a two byte letter",
        "x",
        "\u{fc}=x\n",
        &["1:4 <x>"],
    ),
    ("behind a tab", "x", "\tx\n", &["1:2 <x>"]),
    ("behind an emoji", "x", "\u{1f600}x\n", &["1:5 <x>"]),
    (
        "`^` and `$` are the ends of each line",
        "^a|b$",
        "a-a\nb-b\na\n",
        &["1:1 <a>", "2:3 <b>", "3:1 <a>"],
    ),
    (
        "the `\\r` of CRLF belongs to the line break",
        "foo$",
        "a foo\r\nfoo\r\n",
        &["1:3 <foo>", "2:1 <foo>"],
    ),
    (
        "so it is no trailing space",
        r"\s+$",
        "a\r\nb \r\n",
        &["2:2 < >"],
    ),
    (
        "nor is it matched by a negated class",
        "a[^x]*",
        "ab\r\n",
        &["1:1 <ab>"],
    ),
    (
        "the last line without a line break",
        "b$",
        "a\nb",
        &["2:1 <b>"],
    ),
    ("a negated class stays in the line", "a[^z]b", "a\nb\n", &[]),
    ("and matches within it", "a[^z]b", "a.b\n", &["1:1 <a.b>"]),
    (r"`\s` stays in the line", r"a\s+b", "a\n\nb\n", &[]),
    (
        r"and matches within it",
        r"a\s+b",
        "a \tb\n",
        &["1:1 <a \tb>"],
    ),
    ("`(?s)` does not join lines", "(?s)a.b", "a\nb\n", &[]),
    (
        "an empty match is no finding",
        "a*",
        "baab\n\n",
        &["1:2 <aa>"],
    ),
    ("case counts", "abc", "ABC\n", &[]),
    (
        "unless `(?i)` says otherwise",
        "(?i)abc",
        "ABC\n",
        &["1:1 <ABC>"],
    ),
    (
        "`\\w` is of all letters",
        r"\w+",
        "\u{442}\u{435}\u{441}\u{442} ok\n",
        &["1:1 <\u{442}\u{435}\u{441}\u{442}>", "1:10 <ok>"],
    ),
    (
        "a byte order mark is part of the text",
        r"\x{FEFF}",
        "\u{feff}a\n",
        &["1:1 <\u{feff}>"],
    ),
    (
        "so the line does not start at the letter behind it",
        "^a",
        "\u{feff}a\n",
        &[],
    ),
    ("which stands at its byte", "a", "\u{feff}a\n", &["1:4 <a>"]),
    ("a quote in the pattern", "'a'", "x 'a'\n", &["1:3 <'a'>"]),
];

#[test]
fn a_pattern_matches_line_by_line() {
    let mut wrong = Vec::new();
    for (name, pattern, text, expected) in MATCHES {
        let run = lint(&scratch(&rule(pattern), &[("a.txt", text)]), &["a.txt"]);
        let expected: Vec<String> = expected.iter().map(|e| format!("a.txt {e}")).collect();
        let code = if expected.is_empty() { 0 } else { 4 };
        let got = (run.code == code).then(|| hits(&run));
        if got.as_ref() != Some(&expected) {
            wrong.push(format!(
                "{name}: expected {code} {expected:?}, got {} {}{}",
                run.code, run.stdout, run.stderr
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_rule_that_found_it_and_its_severity_are_in_the_result() {
    let s = scratch(
        &rule("x").replace("severity: error", "severity: warn"),
        &[("a.txt", "x\n")],
    );

    let run = lint(&s, &["a.txt"]);

    is(&run, 0, &["a.txt 1:1 <x>"]);
    let found = &report(&run)["diagnostics"][0];
    assert_eq!(found["rule_id"], "t.p");
    assert_eq!(found["severity"], "warn");
    let strict = s.run(&["--strict", "lint", "--rules", "r.yml", "a.txt"]);
    assert_eq!(strict.code, 1, "{}", strict.stderr);
}

#[test]
fn the_message_has_the_named_groups() {
    let s = scratch(
        &rule_of(
            r"(?<user>\w+)@(?P<host>\w+)(?<port>:\d+)?",
            "{{ .user }} at {{ .host }} [{{ .match }}]",
            "",
            "",
        ),
        &[("a.txt", "mail ann@box:25 bob@hub\n")],
    );

    let run = lint(&s, &["a.txt"]);

    is(
        &run,
        4,
        &[
            "a.txt 1:6 ann at box [ann@box:25]",
            "a.txt 1:17 bob at hub [bob@hub]",
        ],
    );
}

#[test]
fn a_group_the_pattern_does_not_have_renders_as_missing() {
    let s = scratch(&rule_of("x", "[{{ .nope }}]", "", ""), &[("a.txt", "x\n")]);

    is(&lint(&s, &["a.txt"]), 4, &["a.txt 1:1 [<missing>]"]);
}

/// Which of the two spellings is for the implementation to choose; the group
/// that took no part never takes the run down.
#[test]
fn a_group_that_took_no_part_is_missing_or_empty() {
    let s = scratch(
        &rule_of("a(?<n>b)?", "[{{ .n }}]", "", ""),
        &[("a.txt", "a\n")],
    );

    let run = lint(&s, &["a.txt"]);

    assert_eq!(run.code, 4, "{}", run.stderr);
    let found = hits(&run);
    assert!(
        found == ["a.txt 1:1 [<missing>]"] || found == ["a.txt 1:1 []"],
        "{found:?}"
    );
}

#[test]
fn match_format_narrows_and_is_optional() {
    let files = [("a.yaml", "x\n"), ("b.swift", "x\n"), ("c.json", "x\n")];
    let all = scratch(&rule("x"), &files);
    is(
        &lint(&all, &["a.yaml", "b.swift", "c.json"]),
        4,
        &["a.yaml 1:1 <x>", "b.swift 1:1 <x>", "c.json 1:1 <x>"],
    );

    let narrowed = rule_of("x", "<{{ .match }}>", "", "match: {format: [yaml, json]}\n");
    let narrowed = scratch(&narrowed, &files);
    is(
        &lint(&narrowed, &["a.yaml", "c.json"]),
        4,
        &["a.yaml 1:1 <x>", "c.json 1:1 <x>"],
    );
    // A named file of no known format that no rule takes is refused as ever.
    says(&lint(&narrowed, &["b.swift"]), 6, &["unsupported format"]);
}

// ---------------------------------------------------------------------------
// `absent`
// ---------------------------------------------------------------------------

#[test]
fn absent_reports_a_file_in_which_no_line_matches_once_at_its_start() {
    let s = scratch(
        &rule_of("^# SPDX", "no licence line", ABSENT, ""),
        &[
            ("has.sh", "echo\n# SPDX\n"),
            ("lacks.sh", "echo\necho # SPDX\n"),
            ("empty.sh", ""),
        ],
    );

    let run = lint(&s, &["has.sh", "lacks.sh", "empty.sh"]);

    is(
        &run,
        4,
        &[
            "lacks.sh 1:1 no licence line",
            "empty.sh 1:1 no licence line",
        ],
    );
}

#[test]
fn an_empty_file_has_no_match() {
    let s = scratch(&rule("x*y?"), &[("a.txt", "")]);

    is(&lint(&s, &["a.txt"]), 0, &[]);
}

#[test]
fn absent_false_is_the_ordinary_check() {
    let s = scratch(
        &rule_of("x", "<{{ .match }}>", "absent: false", ""),
        &[("a.txt", "x\n")],
    );

    is(&lint(&s, &["a.txt"]), 4, &["a.txt 1:1 <x>"]);
}

// ---------------------------------------------------------------------------
// `secret`
// ---------------------------------------------------------------------------

const TOKEN: &str = "sk-q7w8e9r0";
/// A part of [`TOKEN`] that a group alone would show.
const TAIL: &str = "q7w8e9r0";
const TOKEN_PATTERN: &str = r"(?<kind>sk)-(?<tail>[a-z0-9]{8})";
const TOKEN_MESSAGE: &str = "{{ .match }} {{ .kind }} {{ .tail }}";
const FORMATS: [&str; 9] = [
    "console", "json", "jsonl", "yaml", "toml", "toon", "sarif", "junit", "tap",
];

fn secret_rule(check: &str, top: &str) -> String {
    rule_of(TOKEN_PATTERN, TOKEN_MESSAGE, check, top)
}

fn leak_free(run: &Run, what: &str) {
    for part in [TOKEN, TAIL] {
        assert!(
            !run.stdout.contains(part) && !run.stderr.contains(part),
            "{what} shows {part}:\n{}\n{}",
            run.stdout,
            run.stderr
        );
    }
}

fn token_file() -> String {
    format!("key = \"{TOKEN}\"\n")
}

#[test]
fn a_secret_is_masked_in_the_message_match_and_groups() {
    let s = scratch(&secret_rule(SECRET, ""), &[("a.txt", &token_file())]);

    is(&lint(&s, &["a.txt"]), 4, &["a.txt 1:8 *** *** ***"]);
}

/// The same run without `secret` shows the token in every format, so an
/// absent token says something.
#[test]
fn no_format_shows_a_secret() {
    let open = scratch(
        &secret_rule("secret: false", ""),
        &[("a.txt", &token_file())],
    );
    let closed = scratch(&secret_rule(SECRET, ""), &[("a.txt", &token_file())]);
    for format in FORMATS {
        for verbose in [&[][..], &["-v"], &["-vv"]] {
            let args = [
                verbose,
                &["-F", format, "lint", "--rules", "r.yml", "a.txt"],
            ]
            .concat();
            let shown = open.run(&args);
            assert_eq!(shown.code, 4, "{format}: {}", shown.stderr);
            assert!(shown.stdout.contains(TAIL), "{format}: {}", shown.stdout);

            let run = closed.run(&args);
            assert_eq!(run.code, 4, "{format}: {}", run.stderr);
            assert!(run.stdout.contains("***"), "{format}: {}", run.stdout);
            leak_free(&run, &format!("-F {format} {verbose:?}"));
        }
    }
}

#[test]
fn except_where_sees_a_secret_masked() {
    let except = r#"except: [{where: '.match == "***" and .tail == "***"', reason: r}]"#;
    let s = scratch(
        &secret_rule(SECRET, &format!("{except}\n")),
        &[("a.txt", &token_file())],
    );

    let run = s.run(&["-v", "-F", "json", "lint", "--rules", "r.yml", "a.txt"]);

    is(&run, 0, &[]);
    assert_eq!(report(&run)["suppressed"][0]["message"], "*** *** ***");
    leak_free(&run, "a suppressed finding");

    let except = "except: [{where: '.match | startswith(\"sk\")', reason: r}]\n";
    let s = scratch(&secret_rule(SECRET, except), &[("a.txt", &token_file())]);
    let run = s.run(&["-v", "-F", "json", "lint", "--rules", "r.yml", "a.txt"]);
    is(&run, 4, &["a.txt 1:8 *** *** ***"]);
    leak_free(&run, "a finding the entry does not cover");

    // An entry without a `path` is asked of only under `--require-used`.
    let args = ["lint", "--require-used", "--rules", "r.yml", "a.txt"];
    let run = s.run(&[&["-v", "-F", "json"], &args[..]].concat());
    says(&run, 3, &["lint.unused_exception"]);
    leak_free(&run, "an entry that covers nothing");
}

#[test]
fn allow_rule_errors_keeps_the_finding_and_still_masks_the_secret() {
    let except = "except: [{where: 'error(.match + .tail)', reason: r}]\n";
    let s = scratch(&secret_rule(SECRET, except), &[("a.txt", &token_file())]);
    let args = ["-F", "json", "lint", "--rules", "r.yml", "a.txt"];

    says(&s.run(&args), 3, &["t.p", "******"]);

    let run = s.run(&[&["-vv"], &args[..], &["--allow-rule-errors"]].concat());
    is(&run, 4, &["a.txt 1:8 *** *** ***"]);
    assert!(run.stderr.contains("t.p"), "{}", run.stderr);
    assert!(run.stderr.contains("******"), "{}", run.stderr);
    leak_free(&run, "--allow-rule-errors");
}

#[test]
fn a_rule_error_does_not_show_a_secret() {
    for (filter, word) in [("error(.match)", "***"), (".tail | tonumber", "t.p")] {
        let except = format!("except: [{{where: '{filter}', reason: r}}]\n");
        let s = scratch(&secret_rule(SECRET, &except), &[("a.txt", &token_file())]);
        for format in ["console", "json", "sarif"] {
            let run = s.run(&["-vv", "-F", format, "lint", "--rules", "r.yml", "a.txt"]);
            says(&run, 3, &["t.p", word]);
            leak_free(&run, filter);
        }
    }
}

#[test]
fn dq_check_and_a_failing_dq_test_do_not_show_a_secret() {
    let s = scratch(&secret_rule(SECRET, ""), &[("a.txt", &token_file())]);
    let run = s.run(&["-v", "check", "--rule", "r.yml", "a.txt"]);
    says(&run, 4, &["***"]);
    leak_free(&run, "dq check");

    let case = format!(
        "tests:\n  - name: wrong\n    input: 'key = {TOKEN}'\n    expected:\n      \
         violations: [{{rule: t.p, message_equals: other}}]\n"
    );
    let s = Scratch::new(&[
        ("set/r.yml", &secret_rule(SECRET, "")),
        ("set/r.test.yml", &case),
    ]);
    let run = s.run(&["-v", "test", "set"]);
    says(&run, 4, &["***"]);
    leak_free(&run, "dq test");
}

// ---------------------------------------------------------------------------
// Bytes
// ---------------------------------------------------------------------------

/// A file with a NUL at `at` (0-based), and `x` on its first line.
fn with_nul(at: usize) -> String {
    if at == 0 {
        return "\0x\n".to_owned();
    }
    format!("x\n{}\0", "a".repeat(at - 2))
}

#[test]
fn a_binary_file_is_passed_over_and_not_counted() {
    for at in [0, 7_999] {
        for check in ["", ABSENT] {
            let s = scratch(
                &rule_of("y|x", "found", check, ""),
                &[("b.bin", &with_nul(at)), ("a.txt", "z\n")],
            );

            let run = lint(&s, &["b.bin", "a.txt"]);

            let expected: &[&str] = if check.is_empty() {
                &[]
            } else {
                &["a.txt 1:1 found"]
            };
            is(&run, if check.is_empty() { 0 } else { 4 }, expected);
            assert_eq!(report(&run)["rules"][0]["files"], 1, "NUL at {at}");
        }
    }
}

#[test]
fn a_nul_after_the_first_8000_bytes_is_text() {
    let s = scratch(&rule("^x$"), &[("a.txt", &with_nul(8_000))]);

    let run = lint(&s, &["a.txt"]);

    is(&run, 4, &["a.txt 1:1 <x>"]);
    assert_eq!(report(&run)["rules"][0]["files"], 1);
}

#[test]
fn utf_16_is_binary() {
    let s = scratch(&rule("s"), &[]);
    let bytes: Vec<u8> = std::iter::once(0xfeff)
        .chain("sk\n".encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    std::fs::write(s.path("a.txt"), bytes).expect("write");

    let run = lint(&s, &["a.txt"]);

    is(&run, 0, &[]);
    assert_eq!(report(&run)["rules"][0]["files"], 0);
}

#[test]
fn text_that_is_not_utf_8_is_matched_as_it_is() {
    let s = scratch(&rule("key"), &[]);
    std::fs::write(s.path("a.txt"), b"caf\xe9 key\nkey\n").expect("write");

    is(
        &lint(&s, &["a.txt"]),
        4,
        &["a.txt 1:6 <key>", "a.txt 2:1 <key>"],
    );
}

#[test]
fn the_bytes_of_a_match_never_reach_the_terminal_raw() {
    let s = scratch(&rule("k=.*"), &[]);
    std::fs::write(s.path("a.txt"), b"k=\x1b[31mred\x07\xc2\x9b\xff\n").expect("write");

    for format in FORMATS {
        // `Run` also fails when stdout is not UTF-8.
        let run = s.run(&["-F", format, "lint", "--rules", "r.yml", "a.txt"]);

        assert_eq!(run.code, 4, "{format}: {}", run.stderr);
        assert!(run.stdout.contains("red"), "{format}: {}", run.stdout);
        for raw in ['\u{1b}', '\u{7}', '\u{9b}'] {
            if format == "console" || format == "tap" || format == "junit" {
                assert!(!run.stdout.contains(raw), "{format}: {:?}", run.stdout);
            }
            assert!(!run.stderr.contains(raw), "{format}: {:?}", run.stderr);
        }
    }
}

#[test]
fn junit_and_tap_show_control_characters_of_a_jq_rule_too() {
    let jq = "id: t.j\ndescription: d\nseverity: error\nmatch: {format: yaml}\n\
              check: {jq: '.', message: '{{ .v }}'}\n";
    let pattern = rule("k=.*");
    for (rule, file, text) in [
        (jq, "a.yaml", "v: \"k=\\e[31mred\\a\\x9b\\r.\"\n"),
        (&pattern, "a.txt", "k=\u{1b}[31mred\u{7}\u{9b}\r.\n"),
    ] {
        let s = scratch(rule, &[(file, text)]);
        for format in ["junit", "tap"] {
            let run = s.run(&["-F", format, "lint", "--rules", "r.yml", file]);

            assert_eq!(run.code, 4, "{file} {format}: {}", run.stderr);
            let shown = run.stdout.to_lowercase();
            for word in ["\\x1b[31mred", "\\x07", "\\x9b"] {
                assert!(shown.contains(word), "{file} {format}: {:?}", run.stdout);
            }
            let raw = |c: char| c.is_control() && c != '\n' && c != '\t';
            assert!(
                !run.stdout.contains(raw),
                "{file} {format}: {:?}",
                run.stdout
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Errors of the rule
// ---------------------------------------------------------------------------

/// A jq rule with one more key of `check`.
fn jq_with(key: &str) -> String {
    format!(
        "id: t.p\ndescription: d\nseverity: error\nmatch: {{format: yaml}}\n\
         check: {{jq: '.', message: m, {key}}}\n"
    )
}

/// A name, the rule, and the words its error must have beside the file and
/// the id.
fn broken() -> Vec<(&'static str, String, &'static [&'static str])> {
    let top = |line: &str| rule_of("x", "m", "", line);
    let check = |line: &str| rule_of("x", "m", line, "");
    let none: &[&str] = &[];
    vec![
        ("a bad pattern", rule("ab(cd"), &["ab(cd", "^"]),
        ("an empty pattern", rule(""), &["empty"]),
        ("the start of a line alone", rule("^"), &["empty"]),
        ("the end of a line alone", rule("$"), &["empty"]),
        ("an empty line", rule("^$"), &["empty"]),
        ("a word boundary alone", rule(r"\b"), &["empty"]),
        ("a repetition of nothing", rule("a{0}"), &["empty"]),
        ("an empty group", rule("()|^"), &["empty"]),
        ("filter", top("match: {filter: '.a'}\n"), &["filter"]),
        ("loc", top("loc: {pointer: '\"/a\"'}\n"), &["loc"]),
        ("fix", top("fix: {jq: '.'}\n"), &["fix"]),
        ("jq beside pattern", check("jq: '.'"), &["jq"]),
        ("schema beside pattern", check("schema: {}"), &["schema"]),
        ("an unknown key of check", check("zz: 1"), &["zz"]),
        ("an unknown key of the rule", top("zz: 1\n"), &["zz"]),
        ("an unknown key of match", top("match: {zz: 1}\n"), &["zz"]),
        ("absent that is no boolean", check("absent: 1"), &["absent"]),
        ("secret that is no boolean", check("secret: 1"), &["secret"]),
        (
            "absent with a message that uses the match",
            rule_of("x", "no {{ .match }}", ABSENT, ""),
            &["match"],
        ),
        (
            "absent with a message that uses a group",
            rule_of("(?<n>x)", "no {{ .n }}", ABSENT, ""),
            none,
        ),
        (
            "no message",
            rule("x").replace("  message: \"<{{ .match }}>\"\n", ""),
            &["message"],
        ),
        ("a group named match", rule("(?<match>x)"), &["match"]),
        ("a line break in the pattern", rule(r"a\nb"), &["nothing"]),
        ("text before the start", rule("a^b"), none),
        ("text after the end", rule("a$b"), none),
        ("the end before text", rule("$a"), none),
        ("the start after a character", rule("^.^"), none),
        ("a character after the end of the text", rule(r"\z."), none),
        ("the empty side first", rule("|x"), &["empty"]),
        ("a lazy repetition", rule("a*?"), &["empty"]),
        (
            "an empty branch first in a group",
            rule("(|ab)"),
            &["empty"],
        ),
        (
            "absent with a message that uses the violation",
            rule_of("x", "no {{ . }}", ABSENT, ""),
            &["absent"],
        ),
        (
            "absent with an empty marker",
            rule_of("x", "no {{ }}", ABSENT, ""),
            &["absent"],
        ),
        (
            "absent without pattern",
            jq_with("absent: true"),
            &["absent", "pattern"],
        ),
        (
            "secret without pattern",
            jq_with("secret: true"),
            &["secret", "pattern"],
        ),
        (
            "jq without match.format",
            "id: t.p\ndescription: d\nseverity: error\nmatch: {glob: '**'}\n\
             check: {jq: '.', message: m}\n"
                .to_owned(),
            &["format"],
        ),
    ]
}

#[test]
fn an_error_of_a_pattern_rule_is_exit_3_with_the_file_and_the_id() {
    let mut wrong = Vec::new();
    for (name, rule, words) in broken() {
        let s = scratch(&rule, &[("a.yaml", "x: 1\n")]);
        for command in [
            &["lint", "--rules", "r.yml", "a.yaml"][..],
            &["check", "--rule", "r.yml", "a.yaml"],
        ] {
            let run = s.run(command);
            let all = format!("{}\n{}", run.stdout, run.stderr).to_lowercase();
            let missing: Vec<&str> = ["r.yml", "t.p"]
                .iter()
                .chain(words)
                .copied()
                .filter(|w| !all.contains(&w.to_lowercase()))
                .collect();
            if run.code != 3 || !missing.is_empty() {
                wrong.push(format!(
                    "{name} ({}): exit {}, missing {missing:?}\n{all}",
                    command[0], run.code
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_rule_without_match_takes_every_file() {
    let s = scratch(&rule("x"), &[("a.yaml", "x\n"), ("noext", "x\n")]);

    is(
        &lint(&s, &["a.yaml", "noext"]),
        4,
        &["a.yaml 1:1 <x>", "noext 1:1 <x>"],
    );
}

// ---------------------------------------------------------------------------
// Files named, and the commands
// ---------------------------------------------------------------------------

#[test]
fn a_file_of_an_unknown_format_named_alone_needs_a_pattern_rule() {
    let s = scratch(&rule("x"), &[("main.swift", "x\n")]);
    is(&lint(&s, &["main.swift"]), 4, &["main.swift 1:1 <x>"]);

    // Neither a rule of another kind, nor a pattern rule that does not take
    // the file, opens it.
    for other in [
        "{id: t.j, description: d, severity: error, match: {format: yaml}, \
         check: {jq: empty, message: m}}\n"
            .to_owned(),
        rule_of("x", "m", "", "match: {glob: '*.txt'}\n"),
        rule_of("x", "m", "", "match: {format: yaml}\n"),
    ] {
        s.write("r.yml", &other);
        let run = s.run(&["lint", "--rules", "r.yml", "main.swift"]);
        says(&run, 6, &["unsupported format"]);
    }
}

#[test]
fn a_broken_yaml_named_for_a_pattern_rule_is_not_parsed() {
    let s = scratch(&rule("x"), &[("a.yaml", "x: [1,\n")]);

    is(&lint(&s, &["a.yaml"]), 4, &["a.yaml 1:1 <x>"]);
}

#[test]
fn stdin_is_checked_as_its_format() {
    let s = scratch(&rule("x"), &[]);
    let args = [
        "-F",
        "json",
        "--input-format",
        "yaml",
        "lint",
        "--rules",
        "r.yml",
        "-",
    ];

    let run = s.run_with_stdin(&args, "a: x\n");
    is(&run, 4, &["- 1:4 <x>"]);

    // Not parsed: the text is broken YAML.
    let run = s.run_with_stdin(&args, "x: [\n");
    is(&run, 4, &["- 1:1 <x>"]);
}

/// `--doc` picks a document; the text of a file is not one, and is checked
/// whole.
#[test]
fn doc_narrows_the_documents_and_not_the_text() {
    let jq = "id: t.j\ndescription: d\nseverity: error\nmatch: {format: yaml}\n\
              check: {jq: 'select(.x)', message: 'doc {{ .x }}'}\n";
    let s = scratch(&rule(r"x: \d"), &[("s.yaml", "x: 1\n---\nx: 2\n")]);
    s.write("j.yml", jq);
    let args = [
        "-F", "json", "--doc", "1", "lint", "--rules", "r.yml", "--rules", "j.yml", "s.yaml",
    ];

    let run = s.run(&args);

    assert_eq!(run.code, 4, "{}", run.stderr);
    let mut found: Vec<String> = report(&run)["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|d| d["message"].as_str().unwrap_or("-").to_owned())
        .collect();
    found.sort();
    assert_eq!(found, ["<x: 1>", "<x: 2>", "doc 2"]);

    // So an entry of `except` that covers nothing is known to be one of a
    // pattern rule, and not of a rule a document of which was left out.
    let except = "except: [{path: s.yaml, where: '.match == \"no\"', reason: r}]\n";
    s.write("r.yml", &rule_of("x", "m", "", except));
    says(&s.run(&args), 3, &["lint.unused_exception"]);

    s.write("r.yml", &rule("zz"));
    let except = "except: [{path: s.yaml, where: '.x == 9', reason: r}]\n";
    s.write("j.yml", &format!("{jq}{except}"));
    let run = s.run(&args);
    assert_eq!(run.code, 4, "{}\n{}", run.stdout, run.stderr);
    assert!(!run.stdout.contains("unused"), "{}", run.stdout);
}

#[test]
fn check_runs_a_pattern_rule_from_a_file_or_inline() {
    let s = scratch(&rule("x"), &[("main.swift", "ax\n"), ("b.swift", "b\n")]);
    let run = s.run(&["-F", "json", "check", "--rule", "r.yml", "main.swift"]);
    is(&run, 4, &["main.swift 1:2 <x>"]);

    let inline = rule("x");
    let run = s.run(&["-F", "json", "check", "--inline", &inline, "main.swift"]);
    is(&run, 4, &["main.swift 1:2 <x>"]);
    let run = s.run(&["-F", "json", "check", "--inline", &inline, "b.swift"]);
    is(&run, 0, &[]);
}

#[test]
fn except_takes_a_finding_by_path_and_by_where() {
    let except = "except:\n  - {path: a.txt, reason: r}\n  - {where: '.n == \"2\"', reason: r}\n";
    let s = scratch(
        &rule_of(r"x(?<n>\d)", "<{{ .match }}>", "", except),
        &[("a.txt", "x1\n"), ("b.txt", "x2 x3\n")],
    );

    let run = lint(&s, &["a.txt", "b.txt"]);

    is(&run, 4, &["b.txt 1:4 <x3>"]);
    assert_eq!(report(&run)["suppressed"].as_array().map(Vec::len), Some(2));
}

#[test]
fn require_used_asks_that_a_pattern_rule_checked_a_text_file() {
    let s = scratch(&rule("y"), &[("a.txt", "x\n"), ("b.bin", "\0\n")]);
    let args = ["lint", "--require-used", "--rules", "r.yml"];

    let run = s.run(&[&args[..], &["a.txt"]].concat());
    assert_eq!(run.code, 0, "{}\n{}", run.stdout, run.stderr);

    let run = s.run(&[&args[..], &["b.bin"]].concat());
    says(&run, 3, &["t.p"]);
}

#[test]
fn fix_passes_pattern_rules_over() {
    let fixing = "id: t.f\ndescription: d\nseverity: error\nmatch: {format: yaml}\n\
                  check: {jq: 'select(.a == 1)', message: m}\nfix: {jq: '.a = 2'}\n";
    let s = scratch(&rule("keep"), &[("a.yaml", "a: 1\nb: keep\n")]);
    s.write("f.yml", fixing);

    let run = s.run(&[
        "fix", "--rules", "r.yml", "--rules", "f.yml", "-i", "a.yaml",
    ]);

    assert_eq!(run.code, 0, "{}\n{}", run.stdout, run.stderr);
    let after = std::fs::read_to_string(s.path("a.yaml")).expect("read");
    assert_eq!(after, "a: 2\nb: keep\n");

    s.write("a.yaml", "b: keep\n");
    let run = s.run(&["fix", "--rules", "r.yml", "-i", "a.yaml"]);
    assert_eq!(run.code, 0, "{}\n{}", run.stdout, run.stderr);
    let after = std::fs::read_to_string(s.path("a.yaml")).expect("read");
    assert_eq!(after, "b: keep\n");
}

// ---------------------------------------------------------------------------
// `dq test`
// ---------------------------------------------------------------------------

/// `dq test` of `rule` with `cases`, the items of `tests:`.
fn tested(rule: &str, cases: &str) -> Run {
    Scratch::new(&[
        ("set/r.yml", rule),
        ("set/r.test.yml", &format!("tests:\n{cases}")),
    ])
    .run(&["test", "set"])
}

fn case(name: &str, path: &str, input: &str, violations: &str) -> String {
    let path = if path.is_empty() {
        String::new()
    } else {
        format!("path: {path}, ")
    };
    format!(
        "  - {{name: {name}, {path}input: {input}, expected: {{violations: [{violations}]}}}}\n"
    )
}

#[test]
fn a_case_gives_the_text_and_expects_line_and_column() {
    let rule = rule_of("x", "m", "", "match: {glob: '*.swift'}\n");
    let cases = [
        case(
            "fires",
            "main.swift",
            r#""a\n  x x""#,
            "{rule: t.p, line: 2, col: 3}, {rule: t.p, line: 2, col: 5}",
        ),
        case("other_path", "main.txt", "x", ""),
        case("clean", "main.swift", "a", ""),
    ]
    .concat();

    let run = tested(&rule, &cases);

    says(&run, 0, &["3 passed, 0 failed, 0 errored"]);
}

#[test]
fn a_wrong_line_or_column_fails_the_case() {
    let rule = rule_of("x", "m", "", "");
    for wrong in ["line: 1, col: 3", "line: 2, col: 4", "col: 1"] {
        let cases = case(
            "wrong",
            "a.weird",
            r#""a\n  x""#,
            &format!("{{rule: t.p, {wrong}}}"),
        );

        let run = tested(&rule, &cases);

        says(&run, 4, &["0 passed, 1 failed"]);
    }
}

#[test]
fn a_column_may_be_expected_of_a_jq_rule_too() {
    let rule = "{id: t.j, description: d, severity: error, match: {format: yaml}, \
                check: {jq: 'select(.a == 1)', message: m}, loc: {pointer: '\"/a\"'}}\n";

    let run = tested(
        rule,
        &case("right", "", "'a: 1'", "{rule: t.j, line: 1, col: 4}"),
    );
    says(&run, 0, &["1 passed, 0 failed"]);

    let run = tested(rule, &case("wrong", "", "'a: 1'", "{rule: t.j, col: 1}"));
    says(&run, 4, &["0 passed, 1 failed"]);
}

/// A `line` in YAML and JSON is that of the file, not always the first.
#[test]
fn a_case_of_yaml_or_json_has_real_lines() {
    for (format, path, input) in [
        ("yaml", "a.yaml", r#""x: 0\ny: 0\na: 1""#),
        ("json", "a.json", r#""{\n \"x\": 0,\n \"a\": 1}""#),
    ] {
        let rule = format!(
            "{{id: t.j, description: d, severity: error, match: {{format: {format}}}, \
             check: {{jq: 'select(.a == 1)', message: m}}, loc: {{pointer: '\"/a\"'}}}}\n"
        );
        for (line, code, summary) in [(3, 0, "1 passed, 0 failed"), (1, 4, "0 passed, 1 failed")] {
            let cases = case("c", path, input, &format!("{{rule: t.j, line: {line}}}"));

            let run = tested(&rule, &cases);

            says(&run, code, &[summary]);
        }
    }
}

#[test]
fn a_pattern_rule_without_a_firing_case_is_an_error() {
    let run = tested(&rule("x"), &case("clean", "a.txt", "a", ""));

    says(
        &run,
        4,
        &["rule t.p has no case that expects a finding", "1 errored"],
    );
}

// ---------------------------------------------------------------------------
// Two rules of use, with their cases
// ---------------------------------------------------------------------------

#[test]
fn the_example_rules_pass_their_cases() {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/text_rules");

    let run = Scratch::new(&[]).run(&["test", fixtures]);

    says(&run, 0, &["46 passed, 0 failed, 0 errored"]);
}

// ---------------------------------------------------------------------------
// A pattern that names `\r`
// ---------------------------------------------------------------------------

/// Only a pattern that names `\r`, alone or as the one character of a class,
/// sees the `\r` of a CRLF line break.
#[test]
fn a_pattern_that_names_the_carriage_return_sees_it() {
    const CRLF: &str = "a foo\r\nfoo\r\nbar \r\n";
    const MIXED: &str = "a\r\nb\nc\r\n";
    let every: &[&str] = &["1:6 <\r>", "2:4 <\r>", "3:5 <\r>"];
    let foo: &[&str] = &["1:3 <foo\r>", "2:1 <foo\r>"];
    let rows: &[(&str, &str, &[&str])] = &[
        (r"\r$", CRLF, every),
        (r"\r", CRLF, every),
        (r"[\r]", CRLF, every),
        (r"foo\r$", CRLF, foo),
        (r"foo\r?$", CRLF, foo),
        ("foo$", CRLF, &["1:3 <foo>", "2:1 <foo>"]),
        (r"\s+$", CRLF, &["3:4 < >"]),
        (r"[ \t\r]+$", CRLF, &["3:4 < >"]),
        ("[^a]$", CRLF, &["1:5 <o>", "2:3 <o>", "3:4 < >"]),
        (r"\r$", MIXED, &["1:2 <\r>", "3:2 <\r>"]),
        (r"\r$", "a\nfoo\n", &[]),
    ];
    let mut wrong = Vec::new();
    for (pattern, text, expected) in rows {
        let run = lint(&scratch(&rule(pattern), &[("a.txt", text)]), &["a.txt"]);
        let expected: Vec<String> = expected.iter().map(|e| format!("a.txt {e}")).collect();
        let code = if expected.is_empty() { 0 } else { 4 };
        let got = (run.code == code).then(|| hits(&run));
        if got.as_ref() != Some(&expected) {
            wrong.push(format!(
                "{pattern} in {text:?}: expected {code} {expected:?}, got {} {}{}",
                run.code, run.stdout, run.stderr
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn absent_sees_the_carriage_return_a_pattern_names() {
    let s = scratch(
        &rule_of(r"\r$", "no CRLF", ABSENT, ""),
        &[
            ("crlf.txt", "a\r\n"),
            ("lf.txt", "a\n"),
            ("mixed.txt", "a\nb\r\n"),
        ],
    );

    let run = lint(&s, &["crlf.txt", "lf.txt", "mixed.txt"]);

    is(&run, 4, &["lf.txt 1:1 no CRLF"]);
}

#[test]
fn patterns_with_anchors_that_can_match_are_fine() {
    for (pattern, text, expected) in [
        ("a$b|c", "c\n", "1:1 <c>"),
        ("^a|b$", "a\n", "1:1 <a>"),
        ("(?:^|x)a", "a\n", "1:1 <a>"),
        ("a(?:$|b)", "a\n", "1:1 <a>"),
        ("x|", "x\n", "1:1 <x>"),
        ("a*?$", "a\n", "1:1 <a>"),
    ] {
        let run = lint(&scratch(&rule(pattern), &[("a.txt", text)]), &["a.txt"]);

        is(&run, 4, &[&format!("a.txt {expected}")]);
    }
}

// ---------------------------------------------------------------------------
// Characters that reorder or break what is shown
// ---------------------------------------------------------------------------

const JQ_ECHO: &str = "id: t.j\ndescription: d\nseverity: error\nmatch: {format: yaml}\n\
                       check: {jq: '.', message: '{{ .v }}'}\n";

/// `-F FORMAT` of a finding whose message holds `chars`, spelled `escaped` in
/// YAML: of a jq rule and of a pattern rule.
fn echoed(format: &str, chars: &str, escaped: &str) -> [Run; 2] {
    let yaml = format!("v: \"x{escaped}y\"\n");
    let text = format!("k=x{chars}y\n");
    [
        (JQ_ECHO.to_owned(), "a.yaml", yaml),
        (rule("k=.*"), "a.txt", text),
    ]
    .map(|(rule, file, content)| {
        let s = scratch(&rule, &[(file, &content)]);
        let run = s.run(&["-F", format, "lint", "--rules", "r.yml", file]);
        assert_eq!(run.code, 4, "{file} {format}: {}", run.stderr);
        run
    })
}

#[test]
fn junit_and_tap_escape_direction_and_line_marks() {
    for format in ["junit", "tap"] {
        for run in echoed(format, "\u{202e}\u{2028}", r"\u202E\u2028") {
            let shown = run.stdout.to_lowercase();
            assert!(
                shown.contains("\\u202e") && shown.contains("\\u2028"),
                "{format}: {:?}",
                run.stdout
            );
            assert!(
                !run.stdout.contains(['\u{202e}', '\u{2028}']),
                "{format}: {:?}",
                run.stdout
            );
        }
    }
}

/// XML 1.0 has no U+FFFF, not even as a reference.
#[test]
fn junit_stays_xml_with_a_noncharacter_in_a_match() {
    for run in echoed("junit", "\u{ffff}", r"\uFFFF") {
        assert!(run.stdout.contains('x'), "{:?}", run.stdout);
        assert!(
            !run.stdout.contains(['\u{fffe}', '\u{ffff}']),
            "{:?}",
            run.stdout
        );
        assert!(
            !run.stdout.to_lowercase().contains("&#xffff;") && !run.stdout.contains("&#65535;"),
            "{:?}",
            run.stdout
        );
    }
}

// ---------------------------------------------------------------------------
// What `match` may hold, and a binary file named alone
// ---------------------------------------------------------------------------

#[test]
fn a_number_as_a_glob_is_its_text() {
    let files = [("1", "x\n"), ("2", "x\n"), ("a", "x\n")];
    for (glob, named, expected) in [
        ("1", &["1"][..], &["1 1:1 <x>"][..]),
        ("['a', 1]", &["1", "a"], &["1 1:1 <x>", "a 1:1 <x>"]),
    ] {
        let match_ = format!("match: {{glob: {glob}}}\n");
        let s = scratch(&rule_of("x", "<{{ .match }}>", "", &match_), &files);

        is(&lint(&s, named), 4, expected);
    }
}

#[test]
fn a_wrong_match_names_the_place_and_no_internal_type() {
    for (match_, word) in [
        ("match: null\n", "match"),
        ("match: {glob: '*'}\n", "format"),
        ("", "match"),
    ] {
        let rule = format!(
            "id: t.p\ndescription: d\nseverity: error\n{match_}check: {{jq: '.', message: m}}\n"
        );
        let s = scratch(&rule, &[("a.yaml", "x: 1\n")]);

        let run = s.run(&["lint", "--rules", "r.yml", "a.yaml"]);

        says(&run, 3, &["r.yml", word]);
        let all = format!("{}{}", run.stdout, run.stderr);
        for internal in ["RawRule", "RuleMatch", "struct ", "Option<"] {
            assert!(!all.contains(internal), "{match_:?}: {all}");
        }
    }
}

#[test]
fn a_binary_file_named_alone_is_nothing_checked_and_no_failure() {
    let s = scratch(&rule("x"), &[("b.bin", "x\0\n"), ("a.txt", "a\n")]);

    let run = s.run(&["lint", "--rules", "r.yml", "b.bin"]);
    says(&run, 0, &["nothing checked"]);

    let run = s.run(&["lint", "--rules", "r.yml", "a.txt"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(!run.stdout.contains("nothing checked"), "{}", run.stdout);
}
