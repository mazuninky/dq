//! What `dq jq` has that jq has not, and what of dq must not show in it.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use assert_cmd::Command;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

use crate::run::{Bytes, Outcome, dq, dq_jq, run};

/// Only a hang takes this long.
const LIMIT: Duration = Duration::from_secs(30);

const FILES: [(&str, &str); 10] = [
    ("a.json", "{\"n\":1}\n{\"n\":2}\n"),
    ("b.json", "{\"n\":3}\n"),
    ("two.yaml", "n: 10 # ten\n---\nn: 11\nl: [a, true]\n"),
    ("one.yml", "b: 1\na: {c: x}\n"),
    ("empty.yaml", ""),
    ("t.toml", "n = 20\n[b]\nk = \"v\"\n[a]\n"),
    ("bad.yaml", "a: [1\nb: 2\n"),
    ("data", "{\"n\":30}\n{\"n\":31}\n"),
    ("data.txt", "{\"n\":32}"),
    ("text", "n: 1\n"),
];

fn dir_with_files() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    for (name, text) in FILES {
        std::fs::write(dir.path().join(name), text).expect("write");
    }
    dir
}

/// `dq jq ARGS` in a directory with [`FILES`].
fn jq(args: &[&str]) -> Outcome {
    let dir = dir_with_files();
    run(dq_jq(args), dir.path(), &BTreeMap::new(), b"")
}

fn assert_prints(args: &[&str], stdout: &str) {
    assert_eq!(jq(args), Outcome::new(0, stdout, ""), "{args:?}");
}

// --- the other formats ---

#[test]
fn each_document_of_a_yaml_stream_is_an_input() {
    let both = "{\"n\":10}\n{\"n\":11,\"l\":[\"a\",true]}\n";
    assert_prints(&["-c", ".", "two.yaml"], both);
    assert_prints(&["-c", ".n", "two.yaml"], "10\n11\n");
    assert_prints(&["-nc", "[inputs.n]", "two.yaml"], "[10,11]\n");
    assert_prints(&["-c", "[.n, input.n]", "two.yaml"], "[10,11]\n");
    assert_prints(&["-sc", "map(.n)", "two.yaml"], "[10,11]\n");
}

/// What jq gives for the same values in JSON files (`record.py` has the calls)
/// comes from a mix of the two formats.
#[test]
fn json_and_yaml_files_are_one_sequence_of_inputs() {
    let mix = |args: &[&'static str]| [args, &["a.json", "two.yaml", "b.json"]].concat();
    let all = r#"{"n":1},{"n":2},{"n":10},{"n":11,"l":["a",true]},{"n":3}"#;
    assert_prints(&mix(&["-sc", "."]), &format!("[{all}]\n"));
    assert_prints(
        &mix(&["-sc", "map(.n), input_filename"]),
        "[1,2,10,11,3]\n\"b.json\"\n",
    );

    let events = [
        r#"[["n"],1]"#,
        r#"[["n"]]"#,
        r#"[["n"],2]"#,
        r#"[["n"]]"#,
        r#"[["n"],10]"#,
        r#"[["n"]]"#,
        r#"[["n"],11]"#,
        r#"[["l",0],"a"]"#,
        r#"[["l",1],true]"#,
        r#"[["l",1]]"#,
        r#"[["l"]]"#,
        r#"[["n"],3]"#,
        r#"[["n"]]"#,
    ];
    let lines = events.join("\n") + "\n";
    assert_prints(&mix(&["-c", "--stream", "."]), &lines);
    let slurped = format!("[{}]\n", events.join(","));
    assert_prints(&mix(&["-c", "--stream", "-s", "."]), &slurped);
    let values = [
        r#"{"n":1}"#,
        r#"{"n":2}"#,
        r#"{"n":10}"#,
        r#"{"n":11,"l":["a",true]}"#,
    ];
    assert_prints(
        &mix(&["-c", "--stream", "-n", "fromstream(inputs)"]),
        &(values.join("\n") + "\n{\"n\":3}\n"),
    );
    assert_prints(
        &mix(&[
            "-c",
            "--stream",
            "select(length == 2) | .[1], input_filename",
        ]),
        "1\n\"a.json\"\n2\n\"a.json\"\n10\n\"two.yaml\"\n11\n\"two.yaml\"\n\"a\"\n\
         \"two.yaml\"\ntrue\n\"two.yaml\"\n3\n\"b.json\"\n",
    );
}

#[test]
fn a_file_is_read_by_the_format_of_its_name() {
    // Keys keep the order they have in the file.
    assert_prints(&["-c", ".", "one.yml"], "{\"b\":1,\"a\":{\"c\":\"x\"}}\n");
    assert_prints(
        &["-c", ".", "t.toml"],
        "{\"n\":20,\"b\":{\"k\":\"v\"},\"a\":{}}\n",
    );
    assert_prints(&["-r", ".b.k", "t.toml"], "v\n");
    let all = ["-c", ".n", "a.json", "two.yaml", "t.toml", "data"];
    assert_prints(&all, "1\n2\n10\n11\n20\n30\n31\n");
    assert_prints(
        &["-sc", "map(.n)", "t.toml", "a.json", "two.yaml"],
        "[20,1,2,10,11]\n",
    );
}

#[test]
fn a_file_whose_name_says_nothing_is_json() {
    assert_prints(&["-c", ".", "data"], "{\"n\":30}\n{\"n\":31}\n");
    assert_prints(&["-c", ".", "data.txt"], "{\"n\":32}\n");
    // YAML under such a name is broken JSON, as it is on stdin.
    let broken = jq(&["-c", ".", "text"]);
    assert_eq!((broken.code, &broken.stdout), (5, &"".into()), "{broken:?}");
    assert!(
        broken.stderr.0.starts_with(b"jq: parse error: "),
        "{broken:?}"
    );
    let dir = dir_with_files();
    let stdin = run(dq_jq(&["-c", "."]), dir.path(), &BTreeMap::new(), b"n: 1\n");
    assert_eq!(stdin, broken);
}

#[test]
fn input_filename_names_a_file_of_any_format() {
    assert_prints(
        &["-c", "[input_filename, .n]", "two.yaml", "t.toml", "data"],
        "[\"two.yaml\",10]\n[\"two.yaml\",11]\n[\"t.toml\",20]\n[\"data\",30]\n[\"data\",31]\n",
    );
    assert_prints(
        &["-n", "input_filename, (input|input_filename)", "t.toml"],
        "null\n\"t.toml\"\n",
    );
}

/// `-R` is about the text of a file, whatever it is called.
#[test]
fn raw_input_is_the_text_of_a_file_of_any_format() {
    assert_prints(
        &["-R", ".", "two.yaml"],
        "\"n: 10 # ten\"\n\"---\"\n\"n: 11\"\n\"l: [a, true]\"\n",
    );
    assert_prints(
        &["-Rs", ".", "t.toml"],
        "\"n = 20\\n[b]\\nk = \\\"v\\\"\\n[a]\\n\"\n",
    );
    assert_prints(
        &["-n", "--rawfile", "x", "one.yml", "$x"],
        "\"b: 1\\na: {c: x}\\n\"\n",
    );
}

#[test]
fn a_file_of_another_format_that_cannot_be_read_fails_as_a_json_file_does() {
    let missing = jq(&["-c", ".n", "a.json", "missing.yaml", "t.toml"]);
    let message = "jq: error: Could not open file missing.yaml: No such file or directory\n";
    assert_eq!(missing, Outcome::new(2, "1\n2\n20\n", message));

    let broken = jq(&["-c", ".n", "a.json", "bad.yaml"]);
    assert_eq!(broken.stdout, "1\n2\n".into(), "{broken:?}");
    assert_eq!(broken.code, 5, "{broken:?}");
    assert!(broken.stderr.0.starts_with(b"jq: "), "{broken:?}");
}

/// The document of an empty YAML file is `null`, where a JSON file has no value.
#[test]
fn a_yaml_file_without_a_value_is_one_null() {
    let dir = dir_with_files();
    std::fs::write(dir.path().join("comment.yaml"), "# only\n").expect("write");
    let print = |args: &[&str]| run(dq_jq(args), dir.path(), &BTreeMap::new(), b"");
    for file in ["empty.yaml", "comment.yaml"] {
        assert_eq!(
            print(&["-c", ".", file]),
            Outcome::new(0, "null\n", ""),
            "{file}"
        );
        let all = print(&["-c", "-n", "[inputs]", file, "a.json"]);
        assert_eq!(
            all,
            Outcome::new(0, "[null,{\"n\":1},{\"n\":2}]\n", ""),
            "{file}"
        );
    }
}

/// `--seq` marks what is printed, and is no reason to miss marks in YAML.
#[test]
fn a_yaml_file_has_no_marks_of_a_sequence() {
    let two = "\u{1e}{\"n\":10}\n\u{1e}{\"n\":11,\"l\":[\"a\",true]}\n";
    assert_prints(&["-c", "--seq", ".", "two.yaml"], two);
    assert_prints(
        &["-c", "--seq", "-s", "map(.n)", "two.yaml"],
        "\u{1e}[10,11]\n",
    );
    assert_prints(
        &["-c", "--seq", "--stream", ".", "one.yml"],
        "\u{1e}[[\"b\"],1]\n\u{1e}[[\"a\",\"c\"],\"x\"]\n\u{1e}[[\"a\",\"c\"]]\n\u{1e}[[\"a\"]]\n",
    );
    let dir = dir_with_files();
    std::fs::write(dir.path().join("seq.json"), "\u{1e}[1]\n\u{1e}[2]\n").expect("write");
    let args = ["-c", "--seq", ".", "seq.json", "two.yaml", "seq.json"];
    let mixed = run(dq_jq(&args), dir.path(), &BTreeMap::new(), b"");
    let seq = "\u{1e}[1]\n\u{1e}[2]\n";
    assert_eq!(mixed, Outcome::new(0, &format!("{seq}{two}{seq}"), ""));
}

/// The text of a file reaches a terminal in a message of dq's own. It must not
/// steer it, nor may the message send the reader to options jq has not.
#[test]
fn a_message_about_a_file_is_plain_text() {
    const FILES: [(&str, &str); 4] = [
        ("t.yaml", "a: {{ .Values.x }} \u{1b}]0;pwn\u{7}\u{1b}[2J\n"),
        ("c1.yaml", "a: {{ .Values.x }} \u{9b}2J\n"),
        ("t.xml", "<a>{{ x }} \u{1b}[2J</a>\n"),
        ("tag.xml", "<a></b\u{9b}2J>\n"),
    ];
    let dir = TempDir::new().expect("tempdir");
    let mut wrong = Vec::new();
    for (file, text) in FILES {
        std::fs::write(dir.path().join(file), text).expect("write");
        for (args, code) in [
            (&["-c", ".", file][..], 5),
            (&["-n", "--slurpfile", "x", file, "$x"], 2),
        ] {
            let got = run(dq_jq(args), dir.path(), &BTreeMap::new(), b"");
            assert_eq!(
                (got.code, &got.stdout),
                (code, &"".into()),
                "{args:?}: {got:?}"
            );
            let stderr = String::from_utf8(got.stderr.0).expect("UTF-8");
            assert!(stderr.starts_with("jq: "), "{args:?}: {stderr:?}");
            let steers = stderr.chars().any(|c| c.is_control() && c != '\n');
            let options = ["--allow-templates", "--raw-template-strings"];
            if steers || options.iter().any(|option| stderr.contains(option)) {
                wrong.push(format!("{args:?}: {stderr:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// jq asks `HOME` first on Windows too, and `USERPROFILE` only without it.
#[test]
fn the_home_directory_is_that_of_home() {
    let dir = TempDir::new().expect("tempdir");
    let mut env = BTreeMap::new();
    for (name, home) in [("HOME", "one"), ("USERPROFILE", "two")] {
        let path = dir.path().join(home);
        std::fs::create_dir(&path).expect("mkdir");
        std::fs::write(path.join(".jq"), format!("def home: \"{home}\";")).expect("write");
        env.insert(
            name.to_owned(),
            path.to_str().expect("UTF-8 path").to_owned(),
        );
    }
    let got = run(dq_jq(&["-n", "home"]), dir.path(), &env, b"");
    assert_eq!(got, Outcome::new(0, "\"one\"\n", ""));
}

/// jq leaves these to the C library, which does not take such years on macOS
/// and prints them in its own way on Linux. dq has one answer everywhere.
#[test]
fn dates_long_ago_are_the_same_on_every_system() {
    for (program, answer) in [
        ("[1] | mktime", "-62135683200"),
        (
            "[-62135596800,-62035891200] | map(gmtime|mktime)",
            "[-62135596800,-62035891200]",
        ),
        (
            "[-62135596800,-62035891200] | map(todate)",
            r#"["0001-01-01T00:00:00Z","0004-02-29T00:00:00Z"]"#,
        ),
        (
            r#"["1200-02-29T00:00:00Z","1500-03-01T00:00:00Z"] | map(fromdate)"#,
            "[-24293779200,-14826672000]",
        ),
        // A Wednesday, the day before Thursday, the first of March.
        (
            r#""1500-02-28" | strptime("%Y-%m-%d") | strftime("%a %j")"#,
            r#""Wed 059""#,
        ),
    ] {
        let got = jq(&["-nc", program]);
        assert_eq!(
            got,
            Outcome::new(0, &format!("{answer}\n"), ""),
            "{program}"
        );
    }
}

/// What the regular expressions do not know is refused by its name, not
/// answered wrongly.
#[test]
fn a_pattern_that_is_not_supported_is_refused_by_name() {
    for (text, pattern, flags, message) in [
        (
            ".",
            r"(?:[a-z]*|\.)+",
            "",
            "a repeated group with a branch that can be empty before others is not supported",
        ),
        ("aa", r"(a)\g<1>", "", "calls of groups are not supported"),
        (
            "ab",
            "(a)(?(1)b)",
            "",
            "conditions (?(...)...) are not supported",
        ),
        (
            "b",
            "(?~a)",
            "",
            "absent functions (?~...) are not supported",
        ),
        ("e", r"\X", "", r"\X, a grapheme cluster, is not supported"),
        (
            "ab",
            r"a\Kb",
            "l",
            r"\K with the modifier l is not supported",
        ),
        (
            &"a".repeat(60),
            "(?:a|aa)+(?!a)b",
            "",
            "retry-limit-in-match over",
        ),
    ] {
        let program = "$text | test($pattern; $flags)";
        let named = ["-n", "--arg", "text", text, "--arg", "pattern", pattern];
        let got = jq(&[&named[..], &["--arg", "flags", flags, program]].concat());
        let stderr = format!("jq: error (at <unknown>): Regex failure: {message}\n");
        assert_eq!(got, Outcome::new(5, "", &stderr), "{pattern}");
    }
}

/// jq points at the key, dq at the object it is in. The recorded calls do not
/// compare the place of a compile error.
#[test]
fn a_number_as_a_key_is_shown_with_its_object() {
    let stderr = "jq: error: Cannot use number (1) as object key at <top-level>, line 1, column 1:\n    \
                  {(1):2}\n    ^^^^^^^\njq: 1 compile error\n";
    assert_eq!(jq(&["-n", "{(1):2}"]), Outcome::new(3, "", stderr));
}

/// An error at run time is of the document, and the next one goes on.
#[test]
fn an_error_in_one_document_does_not_end_the_stream() {
    let run = jq(&[
        "-c",
        ".l[0], (.n | if . == 10 then error(\"x\") else . end)",
        "two.yaml",
    ]);
    assert_eq!(
        (run.code, &run.stdout),
        (0, &"null\n\"a\"\n11\n".into()),
        "{run:?}"
    );
    assert!(
        run.stderr.0.starts_with(b"jq: error (at two.yaml:"),
        "{run:?}"
    );
    assert!(run.stderr.0.ends_with(b"): x\n"), "{run:?}");
}

// --- the version, the build, the help ---

/// Scripts read the number; the suffix is how distributions mark theirs.
#[test]
fn the_version_is_that_of_jq_with_a_suffix() {
    for args in [
        &["--version"][..],
        &["-V"],
        &["-Vh"],
        &["-n", "-V", "--foo"],
    ] {
        assert_prints(args, "jq-1.8.2-dq\n");
    }
}

#[test]
fn the_build_configuration_is_a_line() {
    let run = jq(&["--build-configuration"]);
    assert_eq!((run.code, &run.stderr), (0, &"".into()), "{run:?}");
    assert!(
        run.stdout.0.len() > 1 && run.stdout.0.ends_with(b"\n"),
        "{run:?}"
    );
}

#[test]
fn the_help_of_dq_lists_the_command() {
    let dir = TempDir::new().expect("tempdir");
    let mut help = dq();
    help.arg("--help");
    let help = run(help, dir.path(), &BTreeMap::new(), b"");
    let text = String::from_utf8(help.stdout.0).expect("UTF-8");
    assert!(text.lines().any(|line| line.starts_with("  jq ")), "{text}");
}

/// `dq help jq` is about jq's options, not those dq has for its own commands.
#[test]
fn the_help_of_the_command_names_no_option_it_refuses() {
    let dir = TempDir::new().expect("tempdir");
    let mut help = dq();
    help.args(["help", "jq"]);
    let help = run(help, dir.path(), &BTreeMap::new(), b"");
    assert_eq!((help.code, &help.stderr), (0, &"".into()), "{help:?}");
    let text = String::from_utf8(help.stdout.0).expect("UTF-8");
    assert!(text.contains("jq"), "{text}");
    let refused: Vec<&str> = [
        "--input-format",
        "--format",
        "--doc",
        "--parallel",
        "--in-place",
        "--backup",
        "--allow-templates",
        "--raw-template-strings",
        "--continue-on-error",
        "--no-color",
        "--plugins",
        "--strict",
    ]
    .into_iter()
    .filter(|option| text.contains(option))
    .collect();
    assert_eq!(refused, [""; 0], "in {text}");
}

// --- called by the name jq ---

/// The binary under `name` in `dir`: a link to it.
fn link(dir: &Path, name: &str) -> PathBuf {
    let dq = dq().get_program().to_owned();
    let link = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    #[cfg(unix)]
    std::os::unix::fs::symlink(dq, &link).expect("symlink");
    #[cfg(not(unix))]
    std::fs::copy(dq, &link).map(drop).expect("copy");
    link
}

#[test]
fn called_as_jq_it_is_jq() {
    let bin = TempDir::new().expect("tempdir");
    let link = link(bin.path(), "jq");
    let dir = dir_with_files();
    let run_link = |args: &[&str], stdin: &str| {
        let mut command = Command::new(&link);
        command.args(args);
        run(command, dir.path(), &BTreeMap::new(), stdin.as_bytes())
    };
    for (args, stdin, want) in [
        (&[][..], "[1]", Outcome::new(0, "[\n  1\n]\n", "")),
        (
            &["-c", ".n", "a.json", "two.yaml"],
            "",
            Outcome::new(0, "1\n2\n10\n11\n", ""),
        ),
        (&["-V"], "", Outcome::new(0, "jq-1.8.2-dq\n", "")),
        (&["-e", ".a"], "{}", Outcome::new(1, "null\n", "")),
        (&["-n", "\"x\" | halt_error"], "", Outcome::new(5, "", "x")),
        (&["-n", "$ENV.PAGER"], "", Outcome::new(0, "\"less\"\n", "")),
    ] {
        assert_eq!(run_link(args, stdin), want, "{args:?}");
    }
    // The commands and the flags of dq are none of jq.
    for command in ["jq", "query", "get", "skill", "help"] {
        let run = run_link(&[command, "a.json"], "");
        assert_eq!(
            (run.code, &run.stdout),
            (3, &"".into()),
            "{command}: {run:?}"
        );
    }
    assert_eq!(run_link(&["--no-color", "."], "1").code, 2);
}

/// As a shell finds it: `argv[0]` is the bare name.
#[cfg(unix)]
#[test]
fn called_as_jq_through_the_path_it_is_jq() {
    let bin = TempDir::new().expect("tempdir");
    link(bin.path(), "jq");
    let path = bin.path().to_str().expect("UTF-8 path").to_owned();
    let mut shell = Command::new("/bin/sh");
    shell.args(["-c", "jq -c '[.]'; echo $?"]);
    let env = BTreeMap::from([("PATH".to_owned(), path)]);
    let got = run(shell, bin.path(), &env, b"1");
    assert_eq!(got, Outcome::new(0, "[1]\n0\n", ""));
}

/// A caller may leave `argv[0]` empty: the first word still says jq.
#[cfg(unix)]
#[test]
fn called_by_no_name_it_goes_by_the_first_word() {
    use std::os::unix::process::CommandExt as _;

    let dir = TempDir::new().expect("tempdir");
    let mut command = std::process::Command::new(dq().get_program());
    command.arg0("").args(["jq", "-n", "1"]);
    let got = run(
        Command::from_std(command),
        dir.path(),
        &BTreeMap::new(),
        b"",
    );
    assert_eq!(got, Outcome::new(0, "1\n", ""));
}

#[test]
fn called_by_another_name_it_is_dq() {
    let bin = TempDir::new().expect("tempdir");
    let link = link(bin.path(), "data-query");
    let dir = dir_with_files();
    let run_link = |args: &[&str]| {
        let mut command = Command::new(&link);
        command.args(args);
        run(command, dir.path(), &BTreeMap::new(), b"")
    };
    assert_eq!(run_link(&["jq", "-n", "1"]), Outcome::new(0, "1\n", ""));
    let get = run_link(&["--no-color", "get", "one.yml", "/b"]);
    assert_eq!(get, Outcome::new(0, "1\n", ""));
}

// --- nothing of dq shows ---

/// The flags dq takes before and after any command are unknown to jq.
#[test]
fn the_flags_of_dq_are_unknown() {
    for (args, option) in [
        (&["--no-color", "."][..], "--no-color"),
        (&[".", "--input-format", "yaml"], "--input-format"),
        (&["--verbose", "."], "--verbose"),
        (&["-F", "json", "."], "-F"),
        (&["-q", "."], "-q"),
        (&["-i", "."], "-i"),
    ] {
        let run = jq(args);
        let first = format!("jq: Unknown option {option}\n");
        assert_eq!(
            (run.code, &run.stdout),
            (2, &"".into()),
            "{args:?}: {run:?}"
        );
        assert!(
            run.stderr.0.starts_with(first.as_bytes()),
            "{args:?}: {run:?}"
        );
    }
}

/// Every file below `dir`.
fn tree(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            found.extend(tree(&path));
        }
        found.push(path);
    }
    found.sort();
    found
}

/// What steers the log, the colour and the skill of dq does nothing here,
/// and nothing is left behind. (`skill/release.rs` runs the same with a skill
/// to update.)
#[test]
fn the_environment_of_dq_has_no_effect() {
    let set = |vars: &[(&str, &str)]| -> BTreeMap<String, String> {
        vars.iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    };
    for args in [
        &["-c", ".", "a.json", "two.yaml", "t.toml"][..],
        &["-c", ".n.x", "a.json"],
        &[".", "missing.json"],
        &["-n", "}"],
        &["-c", ".", "bad.yaml"],
        &["-n", "1 | debug"],
    ] {
        let dir = dir_with_files();
        let before = tree(dir.path());
        let plain = run(dq_jq(args), dir.path(), &BTreeMap::new(), b"");
        for env in [
            set(&[("RUST_LOG", "trace"), ("RUST_BACKTRACE", "0")]),
            set(&[("CLICOLOR_FORCE", "1"), ("CLICOLOR", "1")]),
            set(&[("NO_COLOR", "1")]),
            set(&[("DQ_NO_SKILL_UPDATE", "0"), ("CI", "")]),
        ] {
            let got = run(dq_jq(args), dir.path(), &env, b"");
            assert_eq!(got, plain, "{args:?} with {env:?}");
        }
        assert_eq!(tree(dir.path()), before, "{args:?}");
    }
    // `NO_COLOR` is jq's too, for a terminal only: `-C` is not undone by it.
    let dir = dir_with_files();
    let coloured = run(
        dq_jq(&["-nC", "1"]),
        dir.path(),
        &set(&[("NO_COLOR", "1")]),
        b"",
    );
    assert_eq!(coloured, Outcome::new(0, "\u{1b}[0;39m1\u{1b}[0m\n", ""));
}

// --- one value at a time ---

/// `child` and the lines it prints, as they come.
struct Lines {
    child: Child,
    lines: mpsc::Receiver<String>,
}

impl Lines {
    fn of(child: Child, stdout: ChildStdout) -> Self {
        let (send, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if send.send(line).is_err() {
                    return;
                }
            }
        });
        Self { child, lines }
    }

    fn next(&mut self) -> String {
        match self.lines.recv_timeout(LIMIT) {
            Ok(line) => line,
            Err(err) => {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!("no line: {err}");
            }
        }
    }
}

fn spawn(args: &[&str]) -> Child {
    std::process::Command::new(dq().get_program())
        .env("HOME", "/no/such/home")
        .arg("jq")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dq")
}

/// The answer to a value is there before the next value is.
#[test]
fn a_stream_is_answered_value_by_value() {
    let mut child = spawn(&["--unbuffered", "-c", "[.]"]);
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut lines = Lines::of(child, stdout);
    for n in 1..4 {
        writeln!(stdin, "{n}").expect("write");
        assert_eq!(lines.next(), format!("[{n}]"));
    }
    drop(stdin);
    assert!(lines.child.wait().expect("wait").success());
}

/// Runs `dq jq ARGS` in `dir`, reads the first bytes of its output and closes
/// the pipe. Gives the exit code, `None` for a death by a signal, and stderr.
fn without_a_reader(dir: &Path, args: &[&str]) -> (Option<i32>, Bytes) {
    let mut child = std::process::Command::new(dq().get_program())
        .env("HOME", dir)
        .arg("jq")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dq");
    let mut stdout = child.stdout.take().expect("stdout");
    stdout.read_exact(&mut [0; 2]).expect("a line");
    drop(stdout);
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        if start.elapsed() > LIMIT {
            child.kill().expect("kill");
            child.wait().expect("wait");
            panic!("{args:?}: dq goes on without a reader");
        }
        thread::yield_now();
    };
    let mut stderr = Vec::new();
    let mut pipe = child.stderr.take().expect("stderr");
    pipe.read_to_end(&mut stderr).expect("read stderr");
    (status.code(), Bytes(stderr))
}

/// The reader goes away in the middle of an output that is endless, or larger
/// than any pipe holds: dq ends, says nothing, and does not claim success.
#[test]
fn a_reader_that_is_gone_ends_it_quietly() {
    const VALUES: usize = 200_000;
    let dir = TempDir::new().expect("tempdir");
    let write = |name: &str, text: String| std::fs::write(dir.path().join(name), text);
    write("many.json", "12345\n".repeat(VALUES)).expect("write");
    let items = "- 12345\n".repeat(VALUES / 10);
    write("large.yaml", items).expect("write");
    for args in [
        &["-n", "repeat(1)"][..],
        &["-n", "--unbuffered", "repeat(1)"],
        &["-nj", "repeat(1)"],
        &["-n", "--seq", "repeat(1)"],
        &["-ne", "repeat(null)"],
        &["-n", "[range(1000000)]"],
        &[".", "many.json"],
        &["-s", ".", "many.json"],
        &["--stream", "-c", ".", "many.json", "large.yaml"],
        &["., .", "large.yaml"],
    ] {
        let (code, stderr) = without_a_reader(dir.path(), args);
        assert_eq!(stderr, "".into(), "{args:?}");
        // jq itself dies of the signal; Windows has none.
        assert!(matches!(code, None | Some(2)), "{args:?}: {code:?}");
    }
}

// --- the other commands ---

/// What `dq jq` adds to the language is its own: a program elsewhere sees the
/// environment through `env`, and nothing of a command line. (`halt` is in
/// `cli_jq_halt.rs`.)
#[test]
fn the_other_commands_keep_their_jq() {
    let env = BTreeMap::from([("VAR".to_owned(), "x".to_owned())]);
    let run_dq = |args: &[&str]| {
        let dir = dir_with_files();
        let mut command = dq();
        command.arg("--no-color").args(args);
        run(command, dir.path(), &env, b"")
    };
    let query = run_dq(&["query", "env.VAR", "one.yml"]);
    assert_eq!(query, Outcome::new(0, "x\n", ""));
    let set = run_dq(&["set", "--jq", "{v: env.VAR}", "one.yml"]);
    assert_eq!(set, Outcome::new(0, "v: x\n", ""));
    for name in [
        "$ENV",
        "$ARGS",
        "$__prog_args",
        "input_filename",
        "input",
        "inputs",
    ] {
        for args in [
            &["query", name, "one.yml"][..],
            &["set", "--jq", name, "one.yml"],
        ] {
            let run = run_dq(args);
            assert_eq!(
                (run.code, &run.stdout),
                (3, &"".into()),
                "{args:?}: {run:?}"
            );
            let stderr = String::from_utf8(run.stderr.0).expect("UTF-8");
            assert!(stderr.contains("undefined"), "{args:?}: {stderr}");
            assert!(stderr.contains(name), "{args:?}: {stderr}");
        }
    }
}
