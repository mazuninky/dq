//! Rules on text: `check.pattern`, a regular expression matched line by line.
//!
//! A line is looked at without its line break, `\n` or `\r\n`, so no match
//! goes over one and `$` stands before it. Only a pattern that names `\r`, as
//! `\r$` does to find CRLF, sees the `\r` of the break as the end of the line:
//! without it such a pattern would say of every CRLF file that it has none.
//!
//! Most files have no match at all, so
//! a file is first searched as a whole, which is much faster than line by
//! line: every match in a line is a match in the whole text too, as long as
//! each assertion of the pattern that holds in the line holds there as well
//! ([`Anchors`]).

use std::convert::Infallible;
use std::ops::Range;

use dq_core::Value;
use regex::bytes::{Regex, RegexBuilder};
use regex_syntax::ast::{self, Ast, ClassSet, ClassSetItem};
use regex_syntax::hir::{Class, Hir, HirKind, Look};

use crate::error::{ExecError, Result};
use crate::template;

/// Where git looks for a NUL to tell a binary file.
const BINARY_PREFIX: usize = 8_000;

/// What a report has in place of a secret.
const MASK: &str = "***";

/// The field of a violation with the whole match.
const WHOLE_MATCH: &str = "match";

/// The `check` of a rule on text, compiled.
#[derive(Debug)]
pub(crate) struct CompiledPattern {
    regex: Regex,
    /// The names of the groups that have one.
    groups: Vec<String>,
    anchors: Anchors,
    /// Whether the pattern names `\r` and so sees that of a line break.
    names_carriage_return: bool,
    absent: bool,
    secret: bool,
    message: String,
}

/// Which assertions of a pattern may hold at the end of a line and not at the
/// same place of the whole text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Anchors {
    /// None.
    Same,
    /// One that does not hold there when the line ends with `\r\n`.
    LineEnd,
    /// Those of the text, such as `\A`.
    Text,
}

/// A text and what is known of it before any pattern.
pub(crate) struct Text<'t> {
    bytes: &'t [u8],
    has_carriage_return: bool,
}

impl<'t> Text<'t> {
    /// `bytes` as a text; `None` for a binary file, which has a NUL near its
    /// start, as git tells one.
    pub(crate) fn of(bytes: &'t [u8]) -> Option<Self> {
        let start = &bytes[..bytes.len().min(BINARY_PREFIX)];
        (!start.contains(&0)).then(|| Self {
            bytes,
            has_carriage_return: bytes.contains(&b'\r'),
        })
    }
}

/// One finding of a pattern.
#[derive(Debug, PartialEq)]
pub(crate) struct TextViolation {
    /// Its line, from 1.
    pub(crate) line: u32,
    /// Its column, from 1, in bytes as for every other finding.
    pub(crate) col: u32,
    /// What the message and `except.where` see: `match` and the named groups.
    pub(crate) value: Value,
}

impl CompiledPattern {
    /// Compile the `check` of the rule `rule_id`.
    ///
    /// # Errors
    ///
    /// [`ExecError::InvalidPattern`] when the pattern does not compile, when it
    /// can match no text, when a group is named `match`, and for `absent` with
    /// a message that wants something of a match.
    pub(crate) fn compile(
        rule_id: &str,
        pattern: &str,
        absent: bool,
        secret: bool,
        message: &str,
    ) -> Result<Self> {
        let invalid = |message: String| ExecError::InvalidPattern {
            rule_id: rule_id.to_owned(),
            message,
        };
        let does_not_compile =
            |err: &dyn std::fmt::Display| invalid(format!("check.pattern does not compile: {err}"));
        // The two read the pattern with the same flags: that of the syntax
        // crate says what the pattern can match, which `Regex` does not.
        let hir = regex_syntax::ParserBuilder::new()
            .utf8(false)
            .multi_line(true)
            .build()
            .parse(pattern)
            .map_err(|err| does_not_compile(&err))?;
        let regex = RegexBuilder::new(pattern)
            .multi_line(true)
            .build()
            .map_err(|err| does_not_compile(&err))?;
        match longest_match(&hir) {
            Longest::Text => {}
            Longest::Empty => {
                return Err(invalid(format!(
                    "check.pattern '{pattern}' can match only the empty text, which is no finding"
                )));
            }
            Longest::None => {
                return Err(invalid(format!(
                    "check.pattern '{pattern}' can match nothing in a line: it needs a line \
                     break, an empty class, or text before the start or after the end of the line"
                )));
            }
        }
        let groups: Vec<String> = regex.capture_names().flatten().map(str::to_owned).collect();
        if groups.iter().any(|name| name == WHOLE_MATCH) {
            return Err(invalid(format!(
                "check.pattern has a group named `{WHOLE_MATCH}`, which is the name of the whole \
                 match"
            )));
        }
        // A marker renders as something other than itself, whatever it names.
        if absent && template::render(message, &Value::Null) != message {
            return Err(invalid(
                "the message of a rule with check.absent takes no `{{ … }}`: there is no match to \
                 tell of"
                    .to_owned(),
            ));
        }
        let names_carriage_return = names_carriage_return(pattern);
        Ok(Self {
            regex,
            groups,
            anchors: Anchors::of(&hir, names_carriage_return),
            names_carriage_return,
            absent,
            secret,
            message: message.to_owned(),
        })
    }

    /// The message of `violation`.
    pub(crate) fn message_of(&self, violation: &TextViolation) -> String {
        template::render(&self.message, &violation.value)
    }

    /// What the check finds in `text`, in the order of the text. Each is
    /// looked for when it is asked for: a short pattern may find something at
    /// every character of a big file.
    pub(crate) fn violations(&self, text: &Text<'_>) -> impl Iterator<Item = TextViolation> {
        let missing = (self.absent && self.matches(text).next().is_none()).then(|| TextViolation {
            line: 1,
            col: 1,
            value: Value::Map(std::iter::empty().collect()),
        });
        let found = (!self.absent).then(|| self.matches(text));
        found.into_iter().flatten().chain(missing)
    }

    /// The matches in `text` that take some of it.
    fn matches(&self, text: &Text<'_>) -> impl Iterator<Item = TextViolation> {
        self.lines_to_search(text)
            .map(|(line, range)| (line, &text.bytes[range]))
            // Without it every line would pay for the places of the groups.
            .filter(|(_, line_text)| self.regex.is_match(line_text))
            .flat_map(move |(line, line_text)| {
                self.regex
                    .captures_iter(line_text)
                    .filter_map(move |captures| {
                        let whole = captures.get(0).filter(|whole| !whole.is_empty())?;
                        Some(TextViolation {
                            line,
                            col: one_based(whole.start()),
                            value: self.value_of(&captures),
                        })
                    })
            })
    }

    /// `match` and the named groups of `captures`. A group that took no part
    /// is empty; of a secret all of them are masked, also that one.
    fn value_of(&self, captures: &regex::bytes::Captures<'_>) -> Value {
        let shown = |found: Option<regex::bytes::Match<'_>>| {
            Value::String(if self.secret {
                MASK.to_owned()
            } else {
                found.map_or_else(String::new, |found| {
                    String::from_utf8_lossy(found.as_bytes()).into_owned()
                })
            })
        };
        let groups = self.groups.iter();
        let groups = groups.map(|name| (name.clone(), shown(captures.name(name))));
        Value::Map(
            std::iter::once((WHOLE_MATCH.to_owned(), shown(captures.get(0))))
                .chain(groups)
                .collect(),
        )
    }

    /// The lines of `text` that may have a match, each with its number: none
    /// when the whole text has no match, else those from the first match on.
    /// The rest is not searched as a whole again, as a search that runs over
    /// many lines, once per line, would take the square of their number.
    fn lines_to_search<'t>(
        &self,
        text: &Text<'t>,
    ) -> impl Iterator<Item = (u32, Range<usize>)> + use<'t> {
        let searchable = match self.anchors {
            Anchors::Same => true,
            Anchors::LineEnd => !text.has_carriage_return,
            Anchors::Text => false,
        };
        let start = if searchable {
            self.regex.find(text.bytes).map(|found| found.start())
        } else {
            Some(0)
        };
        let bytes = text.bytes;
        let keep_carriage_return = self.names_carriage_return;
        start
            .into_iter()
            .flat_map(move |start| lines_from(bytes, start, keep_carriage_return))
    }
}

/// The lines of `bytes` from the one that holds the byte `from` to the last,
/// each with its number and without its line break, but for the `\r` of one
/// when `keep_carriage_return` is set.
fn lines_from(
    bytes: &[u8],
    from: usize,
    keep_carriage_return: bool,
) -> impl Iterator<Item = (u32, Range<usize>)> + use<'_> {
    let is_break = |byte: &u8| *byte == b'\n';
    let before = &bytes[..from];
    let mut number = before.iter().filter(|byte| is_break(byte)).count();
    let mut start = before.iter().rposition(is_break).map_or(0, |at| at + 1);
    std::iter::from_fn(move || {
        let rest = bytes.get(start..).filter(|rest| !rest.is_empty())?;
        let length = rest.iter().position(is_break).unwrap_or(rest.len());
        let line = &rest[..length];
        // A `\r` that ends the text without a `\n` is no line break.
        let text = match line.strip_suffix(b"\r") {
            Some(text) if length < rest.len() && !keep_carriage_return => text.len(),
            _ => line.len(),
        };
        let range = start..start + text;
        start += length + 1;
        number += 1;
        Some((u32::try_from(number).unwrap_or(u32::MAX), range))
    })
}

/// The place `offset` counted from 1.
fn one_based(offset: usize) -> u32 {
    u32::try_from(offset + 1).unwrap_or(u32::MAX)
}

impl Anchors {
    fn of(hir: &Hir, names_carriage_return: bool) -> Self {
        let looks = hir.properties().look_set();
        // `$` stands before the `\n`, which is the end of the line only with
        // the `\r` in it. Those of `(?R)` tell a `\r` at the end of a text
        // from one before a `\n`.
        let at_line_end = if names_carriage_return {
            looks.contains(Look::StartCRLF) || looks.contains(Look::EndCRLF)
        } else {
            looks.contains(Look::EndLF)
        };
        if looks.contains(Look::Start) || looks.contains(Look::End) {
            Self::Text
        } else if at_line_end {
            Self::LineEnd
        } else {
            Self::Same
        }
    }
}

/// Whether `pattern`, which parses, names `\r`: as a literal, or as the one
/// character of a class. A class of more, such as `\s` or `[^a]`, is mostly
/// not written with the line break in mind.
fn names_carriage_return(pattern: &str) -> bool {
    /// Whether it has been seen.
    struct Named(bool);

    impl ast::Visitor for Named {
        type Output = bool;
        type Err = Infallible;

        fn finish(self) -> std::result::Result<bool, Infallible> {
            Ok(self.0)
        }

        fn visit_pre(&mut self, ast: &Ast) -> std::result::Result<(), Infallible> {
            let literal = match ast {
                Ast::Literal(literal) => Some(&**literal),
                Ast::ClassBracketed(class) if !class.negated => match &class.kind {
                    ClassSet::Item(ClassSetItem::Literal(literal)) => Some(literal),
                    _ => None,
                },
                _ => None,
            };
            self.0 |= literal.is_some_and(|literal| literal.c == '\r');
            Ok(())
        }
    }

    // Not asked of the `Hir`, which makes one class of `\r|\t`.
    ast::parse::Parser::new()
        .parse(pattern)
        .is_ok_and(|ast| ast::visit(&ast, Named(false)) == Ok(true))
}

/// The most a pattern can match in a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Longest {
    /// It never matches.
    None,
    /// The empty text.
    Empty,
    /// Some text.
    Text,
}

/// The most `hir` can match in a line, which holds no line break.
///
/// Word boundaries are taken to hold anywhere, so `a\bb` passes for a pattern
/// that matches.
fn longest_match(hir: &Hir) -> Longest {
    let ends = Steps::of(hir).0[0];
    if ends == 0 {
        Longest::None
    } else if prefers_empty(hir) || ends & (1 << TAKEN | 1 << (TAKEN | ENDED)) == 0 {
        Longest::Empty
    } else {
        Longest::Text
    }
}

/// Whether `hir` takes the empty text wherever it is tried, though it could
/// take more, as `a*?` and `|x` do. An anchor or a word boundary holds only in
/// some places, and elsewhere the match goes on to what takes text.
fn prefers_empty(hir: &Hir) -> bool {
    match hir.kind() {
        HirKind::Empty => true,
        HirKind::Repetition(repeated) => repeated.min == 0 && !repeated.greedy,
        HirKind::Capture(group) => prefers_empty(&group.sub),
        HirKind::Concat(parts) => parts.iter().all(prefers_empty),
        HirKind::Alternation(sides) => sides.first().is_some_and(prefers_empty),
        HirKind::Literal(_) | HirKind::Class(_) | HirKind::Look(_) => false,
    }
}

/// Of the state of a match: it has taken text, so the start of the line is
/// behind it.
const TAKEN: usize = 1;

/// Of the state of a match: it has passed the end of the line, so there is no
/// more text.
const ENDED: usize = 2;

/// What a part of a pattern makes of a match: for each state before it, any
/// of [`TAKEN`] and [`ENDED`], the set of states it can leave, a bit for each.
/// An empty set is a part that cannot match there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Steps([u8; 4]);

impl Steps {
    /// Those of a part that leaves every state as it is.
    const STAY: Self = Self([1, 1 << TAKEN, 1 << ENDED, 1 << (TAKEN | ENDED)]);
    /// Those of a part that never matches.
    const NEVER: Self = Self([0; 4]);
    /// Those of a part that takes text.
    const TAKE: Self = Self([1 << TAKEN, 1 << TAKEN, 0, 0]);
    /// Those of an anchor at the start of the line.
    const START: Self = Self([1, 0, 1 << ENDED, 0]);
    /// Those of an anchor at the end of the line.
    const END: Self = Self([
        1 << ENDED,
        1 << (TAKEN | ENDED),
        1 << ENDED,
        1 << (TAKEN | ENDED),
    ]);

    fn of(hir: &Hir) -> Self {
        match hir.kind() {
            HirKind::Empty => Self::STAY,
            HirKind::Look(Look::Start | Look::StartLF) => Self::START,
            HirKind::Look(Look::End | Look::EndLF) => Self::END,
            HirKind::Look(_) => Self::STAY,
            HirKind::Literal(literal) if literal.0.contains(&b'\n') => Self::NEVER,
            HirKind::Class(class) if only_line_breaks(class) => Self::NEVER,
            HirKind::Literal(_) | HirKind::Class(_) => Self::TAKE,
            HirKind::Capture(group) => Self::of(&group.sub),
            HirKind::Concat(parts) => parts
                .iter()
                .fold(Self::STAY, |all, part| all.then(Self::of(part))),
            HirKind::Alternation(sides) => sides
                .iter()
                .fold(Self::NEVER, |all, side| all.or(Self::of(side))),
            HirKind::Repetition(repeated) => {
                // A state changes at most twice, so a fourth round leaves
                // nothing that the third does not.
                const ROUNDS: u32 = 3;
                let round = Self::of(&repeated.sub);
                let least =
                    (0..repeated.min.min(ROUNDS)).fold(Self::STAY, |all, _| all.then(round));
                let more = repeated.max.map_or(ROUNDS, |max| max - repeated.min);
                (0..more.min(ROUNDS)).fold(least, |all, _| all.or(all.then(round)))
            }
        }
    }

    /// Those of this part with `next` behind it.
    fn then(self, next: Self) -> Self {
        Self(self.0.map(|states| {
            let after = next.0.iter().enumerate();
            after
                .filter(|(state, _)| states & (1 << state) != 0)
                .fold(0, |all, (_, states)| all | states)
        }))
    }

    /// Those of this part or `other` in its place.
    fn or(self, other: Self) -> Self {
        Self(std::array::from_fn(|state| self.0[state] | other.0[state]))
    }
}

/// Whether `class` has no character but a line break; true for an empty one.
fn only_line_breaks(class: &Class) -> bool {
    match class {
        Class::Unicode(class) => class
            .iter()
            .all(|range| (range.start(), range.end()) == ('\n', '\n')),
        Class::Bytes(class) => class
            .iter()
            .all(|range| (range.start(), range.end()) == (b'\n', b'\n')),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn compiled(pattern: &str) -> CompiledPattern {
        CompiledPattern::compile("t.p", pattern, false, false, "m").expect(pattern)
    }

    fn error(pattern: &str, absent: bool, message: &str) -> String {
        CompiledPattern::compile("t.p", pattern, absent, false, message)
            .expect_err(pattern)
            .to_string()
    }

    fn places(pattern: &CompiledPattern, text: &[u8]) -> Vec<(u32, u32)> {
        let text = Text::of(text).expect("text");
        let found = pattern.violations(&text);
        found.map(|v| (v.line, v.col)).collect()
    }

    /// The search of the whole text may only leave out lines without a match:
    /// with and without it the findings are the same, whatever the pattern
    /// asserts and however the lines end.
    #[test]
    fn a_search_of_the_whole_text_loses_no_match() {
        let patterns = [
            "a",
            "^a",
            "a$",
            r"\Aa",
            r"a\z",
            "(?-m)^a",
            "(?-m:a$)",
            "(?R)a$",
            "(?R)^a",
            r"\ba\b",
            r"\Ba",
            r"a\B",
            r"(?-u:\b)a",
            r"\b{start}a",
            r"a\b{end-half}",
            r"\s+$",
            r"[^x]*a",
            "(?s)a.b",
            "a.b",
            "(?R)a.b",
            r"a|\n",
            r"\r",
            r"\r$",
            r"a\r?$",
            r"^\r",
            r"\r\z",
            r"(?R)\r$",
            r"(?R)\r|a$",
            r"(?R)\r^",
            r"\r\b|\B\r",
            "^$|b",
            r"(?x) ( ?-m: ^ ) a",
            r"(?-u)\xff",
        ];
        let lines: [&[u8]; 9] = [
            b"", b"a", b"ba", b"ab", b"a\rb", b"a ", b"\xffa", b"xa\r", b"a b a",
        ];
        for pattern in patterns {
            let fast = compiled(pattern);
            let slow = CompiledPattern {
                anchors: Anchors::Text,
                ..compiled(pattern)
            };
            for first in lines {
                for second in lines {
                    for (between, end) in [
                        (&b"\n"[..], &b""[..]),
                        (b"\n", b"\n"),
                        (b"\r\n", b"\r\n"),
                        (b"\n\n", b"\r\n"),
                        (b"\r\n", b""),
                    ] {
                        let text = [first, between, second, end].concat();
                        assert_eq!(
                            places(&fast, &text),
                            places(&slow, &text),
                            "{pattern} in {:?}",
                            text.escape_ascii().to_string()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_line_has_its_number_and_no_line_break() {
        let text = b"a\r\n\nb\rc\nd\r";
        let lines = |from| -> Vec<(u32, &[u8])> {
            lines_from(text, from, false)
                .map(|(number, range)| (number, &text[range]))
                .collect()
        };
        let all: [(u32, &[u8]); 4] = [(1, b"a"), (2, b""), (3, b"b\rc"), (4, b"d\r")];
        assert_eq!(lines(0), all);
        assert_eq!(lines(2), all);
        assert_eq!(lines(3), all[1..]);
        assert_eq!(lines(6), all[2..]);
        assert_eq!(lines(text.len()), all[3..]);
        assert_eq!(lines_from(b"", 0, false).count(), 0);
        assert_eq!(lines_from(b"a\n", 2, false).count(), 0);
        let kept = lines_from(text, 0, true).map(|(_, range)| &text[range]);
        assert_eq!(
            kept.collect::<Vec<_>>(),
            [&b"a\r"[..], b"", b"b\rc", b"d\r"]
        );
    }

    #[test]
    fn a_pattern_that_finds_nothing_is_an_error() {
        for pattern in ["", "^", "$", r"\b", "a{0}", "()|^", "(?:^|$)*", r"\n?"] {
            let err = error(pattern, false, "m");
            assert!(err.contains("only the empty text"), "{pattern}: {err}");
        }
        for pattern in ["a\nb", r"a\nb", r"a\n", r"(a\n)+", "[\n]", "[a&&b]"] {
            let err = error(pattern, false, "m");
            assert!(err.contains("can match nothing"), "{pattern}: {err}");
        }
        for pattern in ["a*", r"\s", "[^a]", r"a\n?", r"a|\n", "^a", "(?x) a \n b"] {
            compiled(pattern);
        }
    }

    #[test]
    fn an_anchor_on_the_wrong_side_of_text_is_an_error() {
        for pattern in [
            "a^b",
            "a$b",
            "$a",
            "^.^",
            r"\z.",
            r"a\A",
            "a$b|c^",
            "(a)(^)",
            "(?:a|b)^",
            "(?:^a){2}",
            "(?:a$){2,}",
            "a+(?:$b)+",
            r"a$\r",
        ] {
            let err = error(pattern, false, "m");
            assert!(err.contains("can match nothing"), "{pattern}: {err}");
        }
        for pattern in ["$^", "^^$", "(?:a^)?", "a$b|^"] {
            let err = error(pattern, false, "m");
            assert!(err.contains("only the empty text"), "{pattern}: {err}");
        }
        for (pattern, text) in [
            ("a$b|c", "c"),
            ("^a$", "a"),
            ("a*^b", "b"),
            ("a$b*", "a"),
            ("(?:^a)+", "a"),
            ("(?:^a){1,3}", "a"),
            ("(?:^|a)b", "ab"),
            ("(?:^a|b){3}", "abb"),
            ("(?:a|b$){3}", "aab"),
            ("a(?:$|b)", "a"),
            ("(?:^a|b)c$", "bc"),
            ("^a$$", "a"),
        ] {
            let found = places(&compiled(pattern), text.as_bytes());
            assert_eq!(found.first(), Some(&(1, 1)), "{pattern}");
        }
    }

    #[test]
    fn a_pattern_that_prefers_the_empty_text_everywhere_is_an_error() {
        for pattern in [
            "|x",
            "a*?",
            "a??",
            "a{0,3}?",
            "(|x)",
            "(?<n>a*?)",
            "a*?b*?",
            "(?:|x)(?:|y)",
            "a*?|x",
            "(?:|x)|y",
        ] {
            let regex = Regex::new(pattern).expect(pattern);
            let mut matches = regex.find_iter(b"xaab yx");
            assert!(matches.all(|found| found.is_empty()), "{pattern}");
            let err = error(pattern, false, "m");
            assert!(err.contains("only the empty text"), "{pattern}: {err}");
        }
        for (pattern, text) in [
            ("x|", "x"),
            ("(?:^|x)a", "a"),
            ("a*?$", "aa"),
            ("a*?b", "aab"),
            ("a+?", "a"),
            ("a*?b*", "b"),
            (r"(?:a*?\b|x)y", "y"),
            ("a*", "a"),
            ("x||y", "x"),
        ] {
            let found = places(&compiled(pattern), text.as_bytes());
            assert_eq!(found.first(), Some(&(1, 1)), "{pattern}");
        }
    }

    /// Only a pattern that names `\r` sees that of a line break.
    #[test]
    fn a_pattern_that_names_the_carriage_return_sees_it_in_a_line_break() {
        let text = b"foo\r\nb \r\nc\nd\re\n";
        for (pattern, expected) in [
            (r"\r$", &[(1, 4), (2, 3)][..]),
            (r"\r", &[(1, 4), (2, 3), (4, 2)]),
            (r"[\r]$", &[(1, 4), (2, 3)]),
            (r"\x0d$", &[(1, 4), (2, 3)]),
            (r"\r|\t", &[(1, 4), (2, 3), (4, 2)]),
            (r"(x|(\r))$", &[(1, 4), (2, 3)]),
            (r"foo\r?$", &[(1, 1)]),
            ("foo$", &[(1, 1)]),
            (r"\s+$", &[(2, 2)]),
            (r"[ \t\r]+$", &[(2, 2)]),
            (r"o[^a]$", &[(1, 2)]),
            (r"[^\r]$", &[(1, 3), (2, 2), (3, 1), (4, 3)]),
        ] {
            assert_eq!(places(&compiled(pattern), text), expected, "{pattern}");
        }
        let pattern = CompiledPattern::compile("t.p", r"\r$", true, false, "m").expect("pattern");
        assert_eq!(places(&pattern, b"a\nb\r\n"), []);
        assert_eq!(places(&pattern, b"a\nb\n"), [(1, 1)]);
    }

    #[test]
    fn a_pattern_that_does_not_compile_is_an_error_with_the_place() {
        let err = error("ab(cd", false, "m");
        assert!(err.starts_with("rule t.p: check.pattern does not compile: "));
        assert!(err.contains("    ab(cd\n      ^\n"), "{err}");
    }

    #[test]
    fn a_group_named_as_the_whole_match_is_an_error() {
        let err = error("(?<match>a)", false, "m");
        assert!(err.contains("a group named `match`"), "{err}");
    }

    #[test]
    fn a_message_about_a_match_does_not_go_with_absent() {
        for message in ["{{ .match }}", "no {{.n}}", "{{ . }}", "{{ }}"] {
            let err = error("(?<n>a)", true, message);
            assert!(err.contains("check.absent"), "{message}: {err}");
        }
        CompiledPattern::compile("t.p", "a", true, false, "{ no {{ match").expect("no marker");
    }

    #[test]
    fn the_value_has_the_match_and_the_groups_masked_for_a_secret() {
        let value = |secret| {
            let pattern = CompiledPattern::compile("t.p", "(?<a>x)(?<b>y)?(z)", false, secret, "");
            let pattern = pattern.expect("pattern");
            let text = Text::of(b"-xz").expect("text");
            let found = pattern.violations(&text).next().expect("a finding");
            assert_eq!((found.line, found.col), (1, 2));
            found.value
        };
        let map = |fields: [(&str, &str); 3]| {
            let fields = fields.map(|(k, v)| (k.to_owned(), Value::String(v.to_owned())));
            Value::Map(fields.into_iter().collect())
        };
        assert_eq!(value(false), map([("match", "xz"), ("a", "x"), ("b", "")]));
        assert_eq!(
            value(true),
            map([("match", "***"), ("a", "***"), ("b", "***")])
        );
    }

    #[test]
    fn absent_reports_a_text_without_a_match_that_is_not_empty() {
        let pattern = CompiledPattern::compile("t.p", "a*", true, false, "m").expect("pattern");
        assert_eq!(places(&pattern, b"b\nba\n"), []);
        assert_eq!(places(&pattern, b"b\n\n"), [(1, 1)]);
        assert_eq!(places(&pattern, b""), [(1, 1)]);
    }

    #[test]
    fn a_nul_near_the_start_makes_a_binary_file() {
        let with_nul = |at: usize| [vec![b'a'; at], vec![0]].concat();
        assert!(Text::of(&with_nul(0)).is_none());
        assert!(Text::of(&with_nul(7_999)).is_none());
        assert!(Text::of(&with_nul(8_000)).is_some());
        assert!(Text::of(b"").is_some());
    }
}
