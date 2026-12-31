//! jq's own tests (`upstream/*.test`, from jq 1.8.2) through `dq jq -c`.
//!
//! What jq prints for a case is in `upstream.json`: the expected lines of the
//! `.test` files say the value only, jq's own reader compares by value.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::known::Known;
use crate::run::{Bytes, dq_jq, in_parallel, run};

const MODULES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/jq/upstream/modules");

const FILES: [(&str, &str); 5] = [
    ("base64.test", include_str!("upstream/base64.test")),
    ("jq.test", include_str!("upstream/jq.test")),
    ("man.test", include_str!("upstream/man.test")),
    ("onig.test", include_str!("upstream/onig.test")),
    ("uri.test", include_str!("upstream/uri.test")),
];

/// One case of a `.test` file.
struct Case {
    /// `FILE:LINE` of the program.
    at: String,
    program: &'static str,
    /// `None` for a program that must not compile (`%%FAIL`).
    input: Option<&'static str>,
}

/// What jq prints for a case.
#[derive(Deserialize)]
struct Recorded {
    at: String,
    code: i32,
    stdout: Bytes,
}

/// Whether jq's reader takes `line` for the end of a case.
fn ends_a_case(line: &str) -> bool {
    let line = line.trim_start_matches([' ', '\t']);
    line.is_empty() || line.starts_with('#')
}

impl Case {
    /// As `differences.txt` has it.
    fn name(&self) -> String {
        format!("{}  {}", self.at, self.program)
    }
}

/// The names of all cases.
pub fn names() -> Vec<String> {
    cases().iter().map(Case::name).collect()
}

fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for (file, text) in FILES {
        let mut lines = text.split('\n').zip(1..);
        let mut must_fail = false;
        while let Some((line, number)) = lines.next() {
            if ends_a_case(line) {
                continue;
            }
            if line == "%%FAIL" || line == "%%FAIL IGNORE MSG" {
                must_fail = true;
                continue;
            }
            // The line after the program is the input, whatever is on it.
            let input = (!must_fail).then(|| lines.next().expect("an input").0);
            for (line, _) in lines.by_ref() {
                if ends_a_case(line) {
                    break;
                }
            }
            cases.push(Case {
                at: format!("{file}:{number}"),
                program: line,
                input,
            });
            must_fail = false;
        }
    }
    cases
}

/// How `got` differs from `expected`: a number may be spelled otherwise.
fn kind(expected: &Bytes, got: &Bytes) -> &'static str {
    let values = |bytes: &Bytes| -> Option<Vec<serde_json::Value>> {
        serde_json::Deserializer::from_slice(&bytes.0)
            .into_iter()
            .collect::<Result<_, _>>()
            .ok()
    };
    // As f64: a spelling is all that can differ then.
    fn same(a: &serde_json::Value, b: &serde_json::Value) -> bool {
        use serde_json::Value::{Array, Number, Object};
        match (a, b) {
            (Number(a), Number(b)) => a.as_f64() == b.as_f64(),
            (Array(a), Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
            (Object(a), Object(b)) => {
                a.len() == b.len() && a.iter().all(|(k, a)| b.get(k).is_some_and(|b| same(a, b)))
            }
            _ => a == b,
        }
    }
    match (values(expected), values(got)) {
        (Some(a), Some(b)) if a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| same(a, b)) => {
            "the same value, spelled otherwise"
        }
        _ => "another value",
    }
}

#[test]
fn the_tests_of_jq_give_what_jq_gives() {
    let recorded: Vec<Recorded> =
        serde_json::from_str(include_str!("upstream.json")).expect("upstream.json");
    let cases = cases();
    assert!(
        cases
            .iter()
            .map(|case| &case.at)
            .eq(recorded.iter().map(|recorded| &recorded.at)),
        "upstream.json is not of these files: run record.py"
    );
    let known = Known::read();
    let dir = tempfile::tempdir().expect("tempdir");
    let got = in_parallel(&cases, |case| {
        let input = format!("{}\n", case.input.unwrap_or("null"));
        let command = dq_jq(&["-c", "-L", MODULES, "--", case.program]);
        run(command, dir.path(), &BTreeMap::new(), input.as_bytes())
    });

    let mut wrong = Vec::new();
    for ((case, recorded), got) in cases.iter().zip(&recorded).zip(&got) {
        let same = got.code == recorded.code && got.stdout == recorded.stdout;
        let name = case.name();
        let Some(what) = known.check(&name, same, got) else {
            continue;
        };
        let kind = match (recorded.code, got.code) {
            _ if same => "as jq",
            (3, _) => "must not compile",
            (_, 3) => "does not compile",
            (a, b) if a != b => "another exit code",
            _ => kind(&recorded.stdout, &got.stdout),
        };
        wrong.push(format!(
            "{name}\n    {kind}, {what}\n    input {:?}\n    jq    {} {:?}\n    dq    {} {:?} {:?}",
            case.input.unwrap_or_default(),
            recorded.code,
            recorded.stdout,
            got.code,
            got.stdout,
            got.stderr,
        ));
    }
    assert!(
        wrong.is_empty(),
        "{} of {} cases:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}
