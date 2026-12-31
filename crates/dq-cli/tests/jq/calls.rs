//! The table of calls: what jq 1.8.2 prints and returns for each is recorded
//! in `calls.json` (the calls themselves are in `record.py`).
//!
//! stdout and the exit code are compared whole, stderr too, but for the
//! messages of the compiler: their first words only.

use std::collections::BTreeMap;
use std::ffi::OsString;

use serde::Deserialize;
use serde_json::Value;
use tempfile::TempDir;

use crate::known::{DOES_NOT_COMPILE, Known, cut_compile_error};
use crate::run::{Bytes, Outcome, dq_jq, in_parallel, run};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    group: String,
    args: Vec<Bytes>,
    #[serde(default)]
    stdin: Option<Bytes>,
    /// Name to contents, `None` for a directory.
    #[serde(default)]
    files: BTreeMap<String, Option<Bytes>>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    /// Not run on Windows.
    #[serde(default)]
    unix: bool,
    /// The streams of which only the first line counts.
    #[serde(default)]
    start: Vec<String>,
    code: i32,
    stdout: Bytes,
    stderr: Bytes,
}

/// Windows has no arguments but text; the others are of `unix` calls.
fn argument(bytes: &Bytes) -> OsString {
    #[cfg(unix)]
    return std::os::unix::ffi::OsStringExt::from_vec(bytes.0.clone());
    #[cfg(not(unix))]
    return String::from_utf8(bytes.0.clone()).expect("UTF-8").into();
}

impl Call {
    /// As `differences.txt` has it: the arguments and what is read.
    fn name(&self) -> String {
        let json = |value: Value| value.to_string();
        let text = |bytes: &Bytes| Value::from(String::from_utf8_lossy(&bytes.0));
        let mut name = format!("jq {}", json(self.args.iter().map(text).collect()));
        if let Some(stdin) = &self.stdin {
            name += &format!("  stdin {}", json(text(stdin)));
        }
        if !self.files.is_empty() {
            let files = self.files.iter();
            let files =
                files.map(|(name, contents)| (name.clone(), contents.as_ref().map(text).into()));
            name += &format!("  files {}", json(Value::Object(files.collect())));
        }
        if !self.env.is_empty() {
            name += &format!("  env {}", json(serde_json::json!(self.env)));
        }
        name
    }

    fn run(&self) -> Outcome {
        let dir = TempDir::new().expect("tempdir");
        for (name, contents) in &self.files {
            let path = dir.path().join(name);
            match contents {
                None => std::fs::create_dir_all(path).expect("mkdir"),
                Some(Bytes(contents)) => {
                    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
                    std::fs::write(path, contents).expect("write");
                }
            }
        }
        let stdin = self.stdin.as_ref().map_or(&[][..], |bytes| &bytes.0);
        let args: Vec<OsString> = self.args.iter().map(argument).collect();
        run(dq_jq(&args), dir.path(), &self.env, stdin)
    }

    /// `outcome` without what this call does not compare.
    fn compared(&self, mut outcome: Outcome) -> Outcome {
        let first_line = |bytes: &mut Bytes| {
            let end = bytes.0.iter().position(|b| *b == b'\n');
            bytes.0.truncate(end.unwrap_or(bytes.0.len()));
        };
        if self.start.iter().any(|stream| stream == "stdout") {
            first_line(&mut outcome.stdout);
        }
        if self.start.iter().any(|stream| stream == "stderr") {
            first_line(&mut outcome.stderr);
        }
        // `halt_error(3)` has the same code, and a message of its own.
        if self.code == DOES_NOT_COMPILE {
            cut_compile_error(&mut outcome.stderr);
        }
        outcome
    }

    fn recorded(&self) -> Outcome {
        Outcome {
            code: self.code,
            stdout: self.stdout.clone(),
            stderr: self.stderr.clone(),
        }
    }

    /// The call, `what` is wrong and what differs.
    fn report(&self, what: &str, jq: &Outcome, dq: &Outcome) -> String {
        let mut text = format!("{}\n    {what}", self.name());
        if jq.code != dq.code {
            text += &format!("\n    code   jq {} dq {}", jq.code, dq.code);
        }
        for (name, jq, dq) in [
            ("stdout", &jq.stdout, &dq.stdout),
            ("stderr", &jq.stderr, &dq.stderr),
        ] {
            if jq != dq {
                text += &format!("\n    {name} jq {jq:?}\n           dq {dq:?}");
            }
        }
        text
    }
}

fn table() -> Vec<Call> {
    serde_json::from_str(include_str!("calls.json")).expect("calls.json")
}

/// The names of all calls.
pub fn names() -> Vec<String> {
    table().iter().map(Call::name).collect()
}

/// Every call of `group` gives what jq gave, or what is known to differ.
fn assert_as_jq(group: &str) {
    let calls: Vec<Call> = table()
        .into_iter()
        .filter(|call| call.group == group && (cfg!(unix) || !call.unix))
        .collect();
    assert!(!calls.is_empty(), "no calls in {group:?}");
    let known = Known::read();
    let wrong: Vec<String> = in_parallel(&calls, |call| {
        let (jq, dq) = (call.compared(call.recorded()), call.compared(call.run()));
        known
            .check(&call.name(), jq == dq, &dq)
            .map(|what| call.report(&what, &jq, &dq))
    })
    .into_iter()
    .flatten()
    .collect();
    assert!(
        wrong.is_empty(),
        "{group}: {} of {} calls:\n{}",
        wrong.len(),
        calls.len(),
        wrong.join("\n")
    );
}

#[test]
fn options() {
    assert_as_jq("options");
}

#[test]
fn arguments() {
    assert_as_jq("arguments");
}

#[test]
fn input() {
    assert_as_jq("input");
}

#[test]
fn output() {
    assert_as_jq("output");
}

#[test]
fn exit_codes() {
    assert_as_jq("exit codes");
}

#[test]
fn functions() {
    assert_as_jq("functions");
}

#[test]
fn words_beyond_ascii() {
    assert_as_jq("words beyond ASCII");
}

#[test]
fn look_around_and_back_references() {
    assert_as_jq("look-around and back-references");
}

#[test]
fn objects() {
    assert_as_jq("objects");
}

#[test]
fn has() {
    assert_as_jq("has");
}

#[test]
fn computed_numbers() {
    assert_as_jq("computed numbers");
}

#[test]
fn long_literals() {
    assert_as_jq("long literals");
}

#[test]
fn broken_sequences() {
    assert_as_jq("broken sequences");
}

#[cfg(unix)]
#[test]
fn bytes_of_arguments() {
    assert_as_jq("bytes of arguments");
}

#[test]
fn parameters() {
    assert_as_jq("parameters");
}

#[test]
fn old_dates() {
    assert_as_jq("old dates");
}

#[cfg(unix)]
#[test]
fn zones() {
    assert_as_jq("zones");
}

#[test]
fn empty_matches() {
    assert_as_jq("empty matches");
}

#[test]
fn contains() {
    assert_as_jq("contains");
}

#[test]
fn order_of_evaluation() {
    assert_as_jq("order of evaluation");
}

#[test]
fn break_and_try() {
    assert_as_jq("break");
}

#[test]
fn names_in_modules() {
    assert_as_jq("names in modules");
}

#[test]
fn undefined_names() {
    assert_as_jq("undefined names");
}

#[test]
fn empty_replacements() {
    assert_as_jq("empty replacements");
}

#[test]
fn patterns() {
    assert_as_jq("patterns");
}

#[test]
fn constants_and_paths() {
    assert_as_jq("constants and paths");
}

#[test]
fn single_brackets_and_short_escapes() {
    assert_as_jq("single brackets and short escapes");
}

#[test]
fn names_in_patterns() {
    assert_as_jq("names in patterns");
}

#[test]
fn fields_of_objects() {
    assert_as_jq("fields of objects");
}

#[test]
fn many_objects_and_paths() {
    assert_as_jq("many objects and paths");
}

#[test]
fn repeated_names() {
    assert_as_jq("repeated names");
}

#[test]
fn order_in_array_patterns() {
    assert_as_jq("order in array patterns");
}

#[test]
fn literals_and_computed_numbers() {
    assert_as_jq("literals and computed numbers");
}

#[test]
fn literals_and_literals() {
    assert_as_jq("literals and literals");
}

#[test]
fn random_long_numbers() {
    assert_as_jq("random long numbers");
}

#[test]
fn last_numbers_of_a_sequence() {
    assert_as_jq("last numbers of a sequence");
}

#[test]
fn the_place_as_a_name() {
    assert_as_jq("the place as a name");
}

#[test]
fn alternatives_as_paths() {
    assert_as_jq("alternatives as paths");
}

#[test]
fn start_of_reduce_and_foreach() {
    assert_as_jq("start of reduce and foreach");
}

#[test]
fn updates_without_a_value() {
    assert_as_jq("updates without a value");
}

#[test]
fn labels() {
    assert_as_jq("labels");
}

#[test]
fn contains_of_other_kinds() {
    assert_as_jq("contains of other kinds");
}

#[test]
fn paths_through_functions() {
    assert_as_jq("paths through functions");
}

#[test]
fn cut_byte_order_marks() {
    assert_as_jq("cut byte order marks");
}

#[test]
fn constant_keys_and_empty_rounds() {
    assert_as_jq("constant keys and empty rounds");
}

#[test]
fn binary_search() {
    assert_as_jq("binary search");
}

#[test]
fn groups_of_long_numbers() {
    assert_as_jq("groups of long numbers");
}

#[test]
fn labels_without_try() {
    assert_as_jq("labels without try");
}

#[test]
fn every_call_of_the_table_is_in_a_test() {
    let tested = [
        "options",
        "arguments",
        "input",
        "output",
        "exit codes",
        "functions",
        "words beyond ASCII",
        "look-around and back-references",
        "objects",
        "has",
        "computed numbers",
        "long literals",
        "broken sequences",
        "bytes of arguments",
        "parameters",
        "old dates",
        "zones",
        "empty matches",
        "contains",
        "order of evaluation",
        "break",
        "names in modules",
        "undefined names",
        "empty replacements",
        "patterns",
        "constants and paths",
        "single brackets and short escapes",
        "names in patterns",
        "fields of objects",
        "many objects and paths",
        "repeated names",
        "order in array patterns",
        "literals and computed numbers",
        "literals and literals",
        "random long numbers",
        "last numbers of a sequence",
        "the place as a name",
        "alternatives as paths",
        "start of reduce and foreach",
        "updates without a value",
        "labels",
        "contains of other kinds",
        "paths through functions",
        "cut byte order marks",
        "constant keys and empty rounds",
        "binary search",
        "groups of long numbers",
        "labels without try",
    ];
    for call in table() {
        assert!(tested.contains(&call.group.as_str()), "{}", call.group);
    }
}
