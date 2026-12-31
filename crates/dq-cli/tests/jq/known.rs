//! `differences.txt`: the cases where `dq jq` is known to differ from jq, with
//! what it gives there.
//!
//! The list is exact both ways: a difference that is not in it, an answer that
//! is not the listed one and an entry that no longer differs each fail the
//! test the case is in.

use std::collections::BTreeMap;

use crate::run::{Bytes, Outcome};

/// How the compiler begins its messages; the rest is not compared.
const COMPILER: &[u8] = b"jq: error: ";
pub const DOES_NOT_COMPILE: i32 = 3;

/// An output longer than this is listed by its ends and its length.
const LONG: usize = 300;
const END: usize = 30;

/// The entries by the names of their cases.
pub struct Known(BTreeMap<&'static str, &'static str>);

impl Known {
    pub fn read() -> Self {
        Self::parse(include_str!("differences.txt"))
    }

    fn parse(text: &'static str) -> Self {
        let mut entries = BTreeMap::new();
        let mut lines = text
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
            .peekable();
        while let Some(case) = lines.next() {
            assert!(!case.starts_with(' '), "no case above {case:?}");
            let mut reason = false;
            let mut answer = None;
            while let Some(line) = lines.next_if(|line| line.starts_with("    ")) {
                assert!(answer.is_none(), "{case}: {line:?} is after the answer");
                match line.trim_start().strip_prefix("dq: ") {
                    Some(line) => answer = Some(line),
                    None => reason = true,
                }
            }
            assert!(reason, "no reason under {case:?}");
            let answer = answer.unwrap_or_else(|| panic!("no `dq: …` under {case:?}"));
            let twice = entries.insert(case, answer).is_some();
            assert!(!twice, "{case} is there twice");
        }
        Self(entries)
    }

    /// Panics for an entry that is of none of `cases`, or of several.
    pub fn assert_each_is_one_of(&self, cases: &[String]) {
        for name in self.0.keys() {
            let n = cases.iter().filter(|case| case == name).count();
            assert_eq!(n, 1, "differences.txt: cases with the name {name}");
        }
    }

    /// What is wrong with the case `name`, where dq gives `got`, and jq the
    /// same or not. Nothing, when it is as jq or as listed.
    pub fn check(&self, name: &str, as_jq: bool, got: &Outcome) -> Option<String> {
        let answer = answer(got);
        match self.0.get(name) {
            None if as_jq => None,
            None => Some(format!("not in differences.txt\n    dq: {answer}")),
            Some(_) if as_jq => Some("no longer differs: take it out of differences.txt".into()),
            Some(listed) if *listed == answer => None,
            Some(listed) => Some(format!(
                "differs in another way than listed\n    was {listed}\n    dq: {answer}"
            )),
        }
    }
}

/// Leaves the first words of a message of the compiler.
pub fn cut_compile_error(stderr: &mut Bytes) {
    if stderr.0.starts_with(COMPILER) {
        stderr.0.truncate(COMPILER.len());
    }
}

/// The exit code, stdout and stderr on one line, as the list has them.
fn answer(outcome: &Outcome) -> String {
    let mut stderr = outcome.stderr.clone();
    if outcome.code == DOES_NOT_COMPILE {
        cut_compile_error(&mut stderr);
    }
    let (stdout, stderr) = (shown(&outcome.stdout), shown(&stderr));
    format!("{} {stdout} {stderr}", outcome.code)
}

fn shown(bytes: &Bytes) -> String {
    let quoted = |part: &[u8]| {
        serde_json::to_string(&String::from_utf8_lossy(part)).expect("a string is JSON")
    };
    let all = &bytes.0;
    if all.len() <= LONG {
        return quoted(all);
    }
    let (start, end) = (&all[..END], &all[all.len() - END..]);
    format!("{} … {} ({} bytes)", quoted(start), quoted(end), all.len())
}

#[test]
fn each_entry_is_of_one_case() {
    let mut cases = crate::upstream::names();
    cases.extend(crate::calls::names());
    Known::read().assert_each_is_one_of(&cases);
}

#[test]
fn an_entry_has_a_reason_and_an_answer() {
    let known = Known::parse(
        "# x\na:1  .\n    why\n    and how\n    dq: 0 \"1\\n\" \"\"\n\nb\n    z\n    dq: 5 \"\" \"x\"\n",
    );
    let cases = ["a:1  .", "b", "c"].map(str::to_owned);
    known.assert_each_is_one_of(&cases);
    let got = |code, stdout| Outcome::new(code, stdout, "");
    assert_eq!(known.check("a:1  .", false, &got(0, "1\n")), None);
    assert_eq!(known.check("c", true, &got(0, "")), None);
    for (name, as_jq, outcome, wrong) in [
        ("a:1  .", true, got(0, "1\n"), "no longer differs"),
        ("a:1  .", false, got(0, "2\n"), "differs in another way"),
        ("a:1  .", false, got(5, "1\n"), "differs in another way"),
        ("b", false, got(5, ""), "differs in another way"),
        ("c", false, got(0, ""), "not in differences.txt"),
    ] {
        let said = known.check(name, as_jq, &outcome).expect("wrong");
        assert!(said.starts_with(wrong), "{name}: {said}");
    }
}

#[test]
fn a_long_output_is_listed_by_its_ends_and_length() {
    let long = "a".repeat(LONG) + "b";
    let said = answer(&Outcome::new(0, &long, "jq: error: x"));
    let (a, b) = ("a".repeat(END), "a".repeat(END - 1) + "b");
    assert_eq!(
        said,
        format!("0 \"{a}\" … \"{b}\" (301 bytes) \"jq: error: x\"")
    );
    let compiler = answer(&Outcome::new(3, "", "jq: error: x at 1"));
    assert_eq!(compiler, "3 \"\" \"jq: error: \"");
}
