//! `dq EXPR [FILE…]` is `dq jq EXPR [FILE…]`; every other command line stays
//! with dq's own parser.

use assert_cmd::Command;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

const JSON: &str = "{\"a\":{\"b\":\"x\"},\"n\":1}\n";
const YAML: &str = "a:\n  b: x\nn: 1\n";
const TOML: &str = "n = 1\n\n[a]\nb = \"x\"\n";

/// `.a`, `.` and `[., .]` of the data, as jq prints them.
const A: &str = "{\n  \"b\": \"x\"\n}\n";
const ALL: &str = "{\n  \"a\": {\n    \"b\": \"x\"\n  },\n  \"n\": 1\n}\n";
const TWICE: &str = "[\n  {\n    \"a\": {\n      \"b\": \"x\"\n    },\n    \"n\": 1\n  },\n  \
                     {\n    \"a\": {\n      \"b\": \"x\"\n    },\n    \"n\": 1\n  }\n]\n";
const ENTRIES: &str = "[\n  {\n    \"key\": \"a\",\n    \"value\": {\n      \"b\": \"x\"\n    }\n  },\n  \
                       {\n    \"key\": \"n\",\n    \"value\": 1\n  }\n]\n";
const KEYS: &str = "[\n  \"a\",\n  \"n\"\n]\n";

/// A directory with the data.
fn data() -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    for (name, text) in [
        ("f.json", JSON),
        ("f.yaml", YAML),
        ("f.toml", TOML),
        ("p.jq", ".a.b\n"),
    ] {
        std::fs::write(dir.path().join(name), text).expect("write");
    }
    dir
}

/// The exit code, stdout and stderr.
type Said = (Option<i32>, String, String);

/// Runs `command` in `dir`. No option is added: the first word of a command
/// line decides what reads it.
fn finish(mut command: Command, dir: &TempDir, words: &[&str], stdin: &str) -> Said {
    let out = command
        .current_dir(dir.path())
        .args(words)
        .write_stdin(stdin)
        .output()
        .expect("run dq");
    let text = |bytes| String::from_utf8(bytes).expect("UTF-8");
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn dq(dir: &TempDir, words: &[&str], stdin: &str) -> Said {
    let mut command = Command::cargo_bin("dq").expect("dq binary built");
    command.env_clear().env("HOME", dir.path());
    finish(command, dir, words, stdin)
}

#[test]
fn a_line_that_is_jqs_runs_as_dq_jq() {
    // The words, stdin, the exit code and stdout.
    let lines: &[(&[&str], &str, i32, &str)] = &[
        (&[".a.b", "f.json"], "", 0, "\"x\"\n"),
        (&[".a.b", "f.yaml"], "", 0, "\"x\"\n"),
        (&[".a", "f.toml"], "", 0, A),
        (&["-r", ".a.b", "f.json"], "", 0, "x\n"),
        (&["-rc", ".a", "f.json"], "", 0, "{\"b\":\"x\"}\n"),
        (&["--arg", "n", "x", ".[$n]", "f.json"], "", 0, "null\n"),
        (&["-n", "1+1"], "", 0, "2\n"),
        (&["-e", ".no", "f.json"], "", 1, "null\n"),
        (&[".a.b"], JSON, 0, "\"x\"\n"),
        (&["."], JSON, 0, ALL),
        (&["-s", ".", "f.json", "f.json"], "", 0, TWICE),
        (
            &["--indent", "1", ".", "f.json"],
            "",
            0,
            "{\n \"a\": {\n  \"b\": \"x\"\n },\n \"n\": 1\n}\n",
        ),
        (&["--sort-keys", ".", "f.json"], "", 0, ALL),
        (&["--sort-keys", "--indent", "2", ".a", "f.json"], "", 0, A),
        (&["--sort-keys", "-r", ".a.b", "f.json"], "", 0, "x\n"),
        (&["--", ".a", "f.json"], "", 0, A),
        (&[".a | keys", "f.json"], "", 0, "[\n  \"b\"\n]\n"),
        (&["[.n]", "f.json"], "", 0, "[\n  1\n]\n"),
        (&["{x: .n}", "f.json"], "", 0, "{\n  \"x\": 1\n}\n"),
        (&["\"x\"", "f.json"], "", 0, "\"x\"\n"),
        (&["$ENV | type", "f.json"], "", 0, "\"object\"\n"),
        (&["(1)", "f.json"], "", 0, "1\n"),
        (&["to_entries", "f.json"], "", 0, ENTRIES),
        (&[".. | numbers", "f.json"], "", 0, "1\n"),
        (&[".n,.n", "f.json"], "", 0, "1\n1\n"),
        // The first word that is no option decides, whatever follows.
        (&[".a", "-c", "f.json"], "", 0, "{\"b\":\"x\"}\n"),
        // After an option only jq has, or `--`, a word of letters or the
        // name of a command is a program.
        (&["-c", "length", "f.json"], "", 0, "2\n"),
        (&["-r", "keys", "f.json"], "", 0, KEYS),
        (&["--", "keys", "f.json"], "", 0, KEYS),
        (&["-f", "p.jq", "f.json"], "", 0, "\"x\"\n"),
        // Failures, with jq's exit codes.
        (&[".[", "f.json"], "", 3, ""),
        (&[".a", "nope.json"], "", 2, ""),
        (&["error(\"x\")", "f.json"], "", 5, ""),
    ];
    let dir = data();
    // Every line is run before the first difference is told.
    let mut wrong = Vec::new();
    for &(words, stdin, code, stdout) in lines {
        let long = dq(&dir, &[&["jq"][..], words].concat(), stdin);
        assert_eq!(
            (long.0, long.1.as_str()),
            (Some(code), stdout),
            "dq jq {words:?}: {}",
            long.2
        );
        let short = dq(&dir, words, stdin);
        if short != long {
            wrong.push(format!("dq {words:?}: {short:?}\n  and as dq jq: {long:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} lines differ\n{}",
        wrong.len(),
        lines.len(),
        wrong.join("\n")
    );
}

/// What a command line that stays with dq says.
enum Expected {
    /// Success with exactly this on stdout and nothing on stderr.
    Output(&'static str),
    /// Success with this line among others on stdout.
    Line(&'static str),
    /// A wrong command line: this on stderr.
    Refused(&'static str),
}

#[test]
fn the_commands_of_dq_stay_commands() {
    use Expected::{Line, Output, Refused};
    const USAGE: &str = "Usage: dq [OPTIONS] <COMMAND>";
    const VERSION: &str = concat!("dq ", env!("CARGO_PKG_VERSION"), "\n");
    let lines: &[(&[&str], Expected)] = &[
        (&["keys", "f.json"], Refused("<POINTER>")),
        (&["type", "f.json"], Refused("<POINTER>")),
        (&["-F", "json", "keys", "f.json"], Refused("<POINTER>")),
        (&["--format=json", "keys", "f.json"], Refused("<POINTER>")),
        (&["-Fjson", "keys", "f.json"], Refused("<POINTER>")),
        (&["keys", "f.json", ""], Output("a\nn\n")),
        (&["-F", "json", "keys", "f.json", ""], Output(KEYS)),
        (&["--format=json", "keys", "f.json", ""], Output(KEYS)),
        (&["-Fjson", "keys", "f.json", ""], Output(KEYS)),
        // The value of an option is no program, whatever it looks like.
        (
            &["--plugins", "no.dir", "keys", "f.json", ""],
            Output("a\nn\n"),
        ),
        (
            &["--input-format", "json", "keys", "f.json", ""],
            Output("a\nn\n"),
        ),
        (&["--doc", "0", "keys", "f.json", ""], Output("a\nn\n")),
        (
            &["paths", "f.json"],
            Output(": object\n/a: object\n/a/b: string\n/n: int\n"),
        ),
        (&["--indent", "2", "fmt", "f.json"], Output(ALL)),
        (&["--sort-keys", "fmt", "f.json"], Output(ALL)),
        (&["-q", "validate", "f.json"], Output("")),
        (&["--help"], Line(USAGE)),
        (&["-h"], Line(USAGE)),
        (&["help"], Line(USAGE)),
        (
            &["help", "keys"],
            Line("Usage: dq keys [OPTIONS] <FILE> <POINTER>"),
        ),
        (&["-V"], Output(VERSION)),
        (&["--version"], Output(VERSION)),
        (&[], Refused(USAGE)),
    ];
    let dir = data();
    for (words, expected) in lines {
        let (code, stdout, stderr) = dq(&dir, words, "");
        match expected {
            Output(text) => assert_eq!(
                (code, stdout.as_str(), stderr.as_str()),
                (Some(0), *text, ""),
                "{words:?}"
            ),
            Line(line) => {
                assert_eq!((code, stderr.as_str()), (Some(0), ""), "{words:?}");
                assert!(stdout.lines().any(|l| l == *line), "{words:?}: {stdout}");
            }
            Refused(text) => {
                assert_eq!((code, stdout.as_str()), (Some(2), ""), "{words:?}");
                assert!(stderr.contains(text), "{words:?}: {stderr}");
            }
        }
    }
}

#[test]
fn a_line_that_is_neither_is_refused_with_a_way_on() {
    // The words, and what stderr has to name.
    let lines: &[(&[&str], &[&str])] = &[
        (&["length", "f.json"], &["'len'", "dq jq length FILE"]),
        (&["valdate", "f.yaml"], &["'validate'"]),
        (&["-F", "yaml", ".a", "f.yaml"], &["dq query"]),
        (&[".a", "f.yaml", "-F", "yaml"], &["dq query"]),
        (&["-i", ".a = 1", "f.yaml"], &["dq set", "--jq"]),
        // An option of dq keeps the line with dq's parser.
        (&["-v", ".a", "f.json"], &[".a"]),
        (&["-q", ".a", "f.json"], &[".a"]),
        (&["--no-color", ".a", "f.json"], &[".a"]),
        (&["--input-format", "json", ".a", "f.json"], &[".a"]),
    ];
    let dir = data();
    // Every line is run before the first failure is told.
    let mut wrong = Vec::new();
    for &(words, named) in lines {
        let (code, stdout, stderr) = dq(&dir, words, "");
        let names_all = named.iter().all(|text| stderr.contains(text));
        if (code, stdout.as_str()) != (Some(2), "") || !names_all {
            wrong.push(format!(
                "{words:?} has to name {named:?}: code {code:?}, stdout {stdout:?}\n{stderr}"
            ));
        }
        let yaml = std::fs::read_to_string(dir.path().join("f.yaml")).expect("read");
        assert_eq!(yaml, YAML, "{words:?} changed the file");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `dq jq` and a link named `jq` are jq: no tip of dq's in what they say.
#[test]
fn jq_by_its_name_says_what_jq_says() {
    const UNKNOWN: &str = "jq: Unknown option -F\n\
                           Use jq --help for help with command-line options,\n\
                           or see the jq manpage, or online docs at https://jqlang.org\n";
    let expected = (Some(2), String::new(), UNKNOWN.to_owned());
    let dir = data();
    let words = [".a", "f.yaml", "-F", "yaml"];
    assert_eq!(dq(&dir, &[&["jq"][..], &words].concat(), ""), expected);
    #[cfg(unix)]
    {
        let link = dir.path().join("jq");
        std::os::unix::fs::symlink(assert_cmd::cargo::cargo_bin("dq"), &link).expect("symlink");
        // The link is the binary: it gets the same `HOME`.
        let mut command = Command::new(link);
        command.env_clear().env("HOME", dir.path());
        assert_eq!(finish(command, &dir, &words, ""), expected);
    }
}

const QUERY: &str = "to run a jq program with options of dq: dq query EXPR FILE -F FORMAT";
const WRITE: &str = "to change a file with a jq program: dq set FILE --jq EXPR -i";

/// The data, and files that are and are not to be printed by their name.
fn files() -> TempDir {
    let dir = data();
    for (name, text) in [
        ("Dockerfile", "FROM alpine\n"),
        ("notes.txt", "a note\n"),
        ("a b.yaml", YAML),
    ] {
        std::fs::write(dir.path().join(name), text).expect("write");
    }
    std::fs::create_dir(dir.path().join("dir.yaml")).expect("mkdir");
    dir
}

/// The lines of `stderr` that are tips of the short call, as they stand.
fn tips(stderr: &str) -> Vec<&str> {
    let ours = |l: &&str| l.contains("jq program") || l.contains(" is a file");
    stderr.lines().filter(ours).collect()
}

/// A line refused by dq's parser or, behind `is_jqs`, by jq: the tip with
/// the indentation of that path.
fn refused(dir: &TempDir, words: &[&str], is_jqs: bool, tip: &str) -> Result<(), String> {
    let (code, stdout, stderr) = dq(dir, words, "");
    let indent = if is_jqs { "" } else { "  " };
    let expected = format!("{indent}tip: {tip}");
    if (code, stdout.as_str()) == (Some(2), "") && tips(&stderr) == [expected.as_str()] {
        return Ok(());
    }
    Err(format!(
        "{words:?} has to say {expected:?}: code {code:?}, stdout {stdout:?}\n{stderr}"
    ))
}

#[test]
fn an_option_of_dq_leads_to_a_fixed_command() {
    // The words, whether jq is who refuses them, and the tip.
    let lines: &[(&[&str], bool, &str)] = &[
        // Before the program.
        (&["-F", "yaml", ".a", "f.yaml"], false, QUERY),
        (&["--input-format", "yaml", ".a", "f.yaml"], false, QUERY),
        (&["--raw-template-strings", ".a", "f.yaml"], false, QUERY),
        (&["-v", ".a", "f.yaml"], false, QUERY),
        (&["-q", ".a", "f.yaml"], false, QUERY),
        (&["--no-color", ".a", "f.yaml"], false, QUERY),
        (&["--doc", "1", ".a", "f.yaml"], false, QUERY),
        (&["--backup", ".a", "f.yaml"], false, QUERY),
        (&["--diff", ".a", "f.yaml"], false, QUERY),
        (&["-F", "yaml", ".a | keys", "it's a.yaml"], false, QUERY),
        (&["-i", ".a = 1", "f.yaml"], false, WRITE),
        (&["--in-place", ".a", "f.yaml"], false, WRITE),
        (&["-i", "--diff", ".a", "f.yaml"], false, WRITE),
        // After it.
        (&[".a", "f.yaml", "-F", "yaml"], true, QUERY),
        (&[".a", "f.yaml", "-F"], true, QUERY),
        (&[".a", "f.yaml", "--doc", "1"], true, QUERY),
        (&[".a", "f.yaml", "--backup"], true, QUERY),
        (&[".a", "it's a.yaml", "-F", "yaml"], true, QUERY),
        (&["-rF", "yaml", ".a", "f.yaml"], true, QUERY),
        (&[".a", "f.yaml", "-i"], true, WRITE),
        (&[".a", "f.yaml", "-iF", "yaml"], true, WRITE),
        (&[".a", "f.yaml", "-i", "--diff"], true, WRITE),
        // jq refuses `--diff` first; `-i` is on the line all the same.
        (&[".a", "f.yaml", "--diff", "-i"], true, WRITE),
        (&["-ri", ".a", "f.yaml"], true, WRITE),
    ];
    let dir = data();
    // Every line is run before the first failure is told.
    let wrong: Vec<String> = lines
        .iter()
        .filter_map(|&(words, is_jqs, tip)| refused(&dir, words, is_jqs, tip).err())
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let yaml = std::fs::read_to_string(dir.path().join("f.yaml")).expect("read");
    assert_eq!(yaml, YAML, "a refused line changed the file");
}

#[test]
fn only_a_word_that_is_a_program_leads_to_dq_jq() {
    let dir = data();
    for word in ["length", "add", "tojson"] {
        let tip = format!("to run a jq program: dq jq {word} FILE");
        refused(&dir, &[word, "f.json"], false, &tip).unwrap();
    }
    for word in ["valdate", "lnt", "nosuch"] {
        let (code, stdout, stderr) = dq(&dir, &[word, "f.json"], "");
        assert_eq!((code, stdout.as_str()), (Some(2), ""), "{word}");
        assert!(stderr.contains(&format!("'{word}'")), "{word}: {stderr}");
        assert_eq!(tips(&stderr), [""; 0], "{word}: {stderr}");
    }
    // A mistaken command is one whatever options of dq are on the line.
    for (words, meant) in [
        (&["valdate", "f.json"][..], "'validate'"),
        (&["valdate", "f.json", "-F", "json"], "'validate'"),
        (&["lnt", "-F", "sarif", "f.yaml"], "'lint'"),
    ] {
        let (code, stdout, stderr) = dq(&dir, words, "");
        assert_eq!((code, stdout.as_str()), (Some(2), ""), "{words:?}");
        assert!(stderr.contains(meant), "{words:?}: {stderr}");
        assert_eq!(tips(&stderr), [""; 0], "{words:?}: {stderr}");
    }
    refused(&dir, &["-F", "json", "length", "f.json"], false, QUERY).unwrap();
}

/// jq would say of `dq f.yaml` only that `f` is not defined.
#[test]
fn a_file_in_the_place_of_the_program_is_answered_with_how_to_print_it() {
    let dir = files();
    for file in ["f.yaml", "./f.yaml"] {
        let long = dq(&dir, &["jq", file], "");
        assert_eq!((long.0, long.1.as_str()), (Some(3), ""), "dq jq {file}");
        assert!(
            long.2.ends_with("jq: 1 compile error\n"),
            "{file}: {}",
            long.2
        );
        let tip = format!("tip: {file} is a file, to print it: dq . {file}\n");
        assert_eq!(dq(&dir, &[file], ""), (long.0, long.1, long.2 + &tip));
    }
    let tip = "Dockerfile is a file, to print it: dq . Dockerfile";
    refused(&dir, &["Dockerfile"], false, tip).unwrap();
    // No tip: the words say what `dq jq` says of them.
    for words in [
        &["p.jq"][..],
        &["notes.txt"],
        &["dir.yaml"],
        &["a b.yaml"],
        &["nofile.yaml"],
        // Not the name of a file, though one is behind it.
        &[".a.", "f.yaml"],
    ] {
        let long = dq(&dir, &[&["jq"][..], words].concat(), "");
        assert_eq!((long.0, long.1.as_str()), (Some(3), ""), "dq jq {words:?}");
        assert_eq!(tips(&long.2), [""; 0], "dq jq {words:?}");
        assert_eq!(dq(&dir, words, ""), long, "dq {words:?}");
    }
    let long = dq(&dir, &["jq", "f.yaml"], "");
    assert_eq!(tips(&long.2), [""; 0], "dq jq f.yaml");
    #[cfg(unix)]
    {
        let link = dir.path().join("jq");
        std::os::unix::fs::symlink(assert_cmd::cargo::cargo_bin("dq"), &link).expect("symlink");
        // The link is the binary: it gets the same `HOME`.
        let mut command = Command::new(link);
        command.env_clear().env("HOME", dir.path());
        assert_eq!(finish(command, &dir, &["f.yaml"], ""), long);
    }
}

/// The command of the tip of `words`, with `names` in the places of its
/// capitals, run in `dir`: what it says, after success.
fn run_tip(dir: &TempDir, words: &[&str], names: &[(&str, &str)]) -> String {
    let (.., stderr) = dq(dir, words, "");
    let tips = tips(&stderr);
    assert_eq!(tips.len(), 1, "{words:?}: {stderr}");
    let (_, command) = tips[0].rsplit_once(": ").expect("a command");
    let command = command.strip_prefix("dq ").expect("a command of dq");
    let name = |word| {
        names
            .iter()
            .find(|(place, _)| *place == word)
            .map_or(word, |(_, name)| *name)
    };
    let command: Vec<&str> = command.split(' ').map(name).collect();
    let (code, stdout, stderr) = dq(dir, &command, "");
    assert_eq!(
        (code, stderr.as_str()),
        (Some(0), ""),
        "{words:?}: {command:?}"
    );
    stdout
}

#[test]
fn the_command_of_every_kind_of_tip_runs() {
    let dir = files();
    let names = [("EXPR", ".a.b"), ("FILE", "f.yaml"), ("FORMAT", "json")];
    let said = run_tip(&dir, &["-F", "yaml", ".a", "f.yaml"], &names);
    assert_eq!(said, "[\n  \"x\"\n]\n");
    assert_eq!(
        run_tip(&dir, &["length", "f.json"], &[("FILE", "f.json")]),
        "2\n"
    );
    assert_eq!(run_tip(&dir, &["f.yaml"], &[]), ALL);
    assert_eq!(run_tip(&dir, &["./f.yaml"], &[]), ALL);
    let said = run_tip(&dir, &["Dockerfile"], &[]);
    assert!(said.contains("\"instruction\": \"FROM\""), "{said}");

    // The one that writes comes last: it changes the data.
    let names = [("EXPR", ".a.b = \"y\""), ("FILE", "f.yaml")];
    run_tip(&dir, &["-i", ".a", "f.yaml"], &names);
    let (code, stdout, _) = dq(&dir, &["-c", ".", "f.yaml"], "");
    assert_eq!(
        (code, stdout.as_str()),
        (Some(0), "{\"a\":{\"b\":\"y\"},\"n\":1}\n")
    );
}

#[test]
fn the_help_of_dq_names_the_short_call_and_that_of_jq_stays() {
    let dir = data();
    for words in [&["--help"][..], &["help"]] {
        let (code, stdout, stderr) = dq(&dir, words, "");
        assert_eq!((code, stderr.as_str()), (Some(0), ""), "{words:?}");
        assert!(stdout.contains("dq EXPR [FILE]"), "{words:?}: {stdout}");
    }
    let help = include_str!("../src/jq/help.txt").to_owned();
    assert_eq!(
        dq(&dir, &["jq", "--help"], ""),
        (Some(0), help, String::new())
    );
}
