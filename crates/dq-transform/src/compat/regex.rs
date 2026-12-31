//! `test`, `match` and the functions made of them.
//!
//! A pattern of jq is read by [`syntax`] and written down for the engine by
//! [`render`]. Matching goes on in the whole text from an offset, so that a
//! pattern sees what stands before.

mod render;
mod syntax;

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use fancy_regex::{
    CompileError, Error as EngineError, ParseError, Regex, RegexBuilder, RuntimeError,
};
use jaq_core::ValX;
use jaq_core::box_iter::box_once;
use jaq_core::native::v as values;
use jaq_json::{Error, Map, Val};

use super::errors::{binary, kind, message, unary};
use super::native::{Fun, Outs, mixed, one, value};
use super::print::bytes;
use render::Traits;
use syntax::{Modes, Syntax};

/// How often the engine may go back in one search: about a second.
const BACKTRACKS: usize = 50_000_000;
/// The sizes a compiled pattern may have, in bytes. They are tried one after
/// another: the engine does not tell how large a pattern has become.
const SIZES: [usize; 5] = [1 << 18, 1 << 20, 1 << 22, 1 << 24, 1 << 26];
/// How many patterns are kept, and how many bytes of them: a program can make
/// patterns of its data. The one in use stays whatever its size is.
const KEPT: usize = 64;
const KEPT_BYTES: usize = 32 << 20;

/// The modifiers of jq.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Flags {
    global: bool,
    /// Matches of nothing do not count.
    not_empty: bool,
    /// Of all matches in the text the longest one counts.
    longest: bool,
    modes: Modes,
}

fn flags(v: &Val) -> Result<Flags, Error> {
    let mut out = Flags::default();
    let modifiers = match v {
        Val::Null => return Ok(out),
        Val::TStr(s) => String::from_utf8_lossy(s),
        v => return Err(unary(v, "is not a string")),
    };
    for c in modifiers.chars() {
        match c {
            'g' => out.global = true,
            'i' => out.modes.any_case = true,
            'x' => out.modes.extended = true,
            'n' => out.not_empty = true,
            'l' => out.longest = true,
            // jq's name for this is multi-line: a dot takes line breaks too.
            'm' | 'p' => out.modes.dot_all = true,
            // `^` and `$` are only at the ends of the text without it too.
            's' => {}
            _ => {
                return Err(message(format!(
                    "{modifiers} is not a valid modifier string"
                )));
            }
        }
    }
    Ok(out)
}

fn failure(text: impl std::fmt::Display) -> Error {
    message(format!("Regex failure: {text}"))
}

/// A pattern that was read, with what it was compiled to so far.
struct Pattern {
    source: Vec<u8>,
    flags: Flags,
    syntax: Syntax,
    names: Vec<Val>,
    /// Whether it depends on a line break at the end of the text.
    has_line_end: bool,
    has_word_edge: bool,
    /// `None` where it cannot match.
    compiled: [[[OnceCell<Option<Regex>>; 2]; 2]; 3],
    /// About how many bytes these take.
    bytes: Cell<usize>,
}

impl Pattern {
    fn new(source: &[u8], flags: Flags) -> Result<Self, Error> {
        let text = String::from_utf8_lossy(source);
        let syntax = syntax::parse(&text, flags.modes).map_err(failure)?;
        if flags.longest && syntax.keeps {
            return Err(failure(r"\K with the modifier l is not supported"));
        }
        let name = |name: &Option<String>| name.clone().map_or(Val::Null, Val::from);
        Ok(Self {
            source: source.to_vec(),
            flags,
            names: syntax.names.iter().map(name).collect(),
            has_line_end: text.contains(['$', '^', 'Z']),
            has_word_edge: text.contains(['b', 'B']),
            syntax,
            compiled: Default::default(),
            bytes: Cell::new(0),
        })
    }

    /// The pattern out of the ones used last, or made anew.
    fn get(source: &[u8], flags: Flags) -> Result<Rc<Self>, Error> {
        thread_local! {
            /// The one used last stands first.
            static PATTERNS: RefCell<Vec<Rc<Pattern>>> = const { RefCell::new(Vec::new()) };
        }
        let flags = Flags {
            global: false,
            ..flags
        };
        PATTERNS.with_borrow_mut(|patterns| {
            let same = |p: &Rc<Self>| p.source == source && p.flags == flags;
            match patterns.iter().position(same) {
                Some(0) => return Ok(Rc::clone(&patterns[0])),
                Some(at) => patterns[..=at].rotate_right(1),
                None => patterns.insert(0, Rc::new(Self::new(source, flags)?)),
            }
            let mut bytes = 0;
            let kept = patterns.iter().take(KEPT).take_while(|p| {
                bytes += p.bytes.get();
                bytes <= KEPT_BYTES
            });
            let kept = kept.count().max(1);
            patterns.truncate(kept);
            Ok(Rc::clone(&patterns[0]))
        })
    }

    /// The pattern compiled for `text`, `None` when it cannot match.
    fn regex(&self, text: &str) -> Result<Option<&Regex>, Error> {
        let (width, last) = match text.bytes().max() {
            None | Some(0..=0x7f) => (0, '\x7f'),
            // The first bytes of three and more begin here.
            Some(..0xe0) => (1, '\u{7ff}'),
            _ => (2, char::MAX),
        };
        let traits = Traits {
            last,
            broken: self.has_line_end && text.ends_with('\n'),
            odd: self.has_word_edge && width > 0 && text.contains(render::ODD),
        };
        let compiled = &self.compiled[width][usize::from(traits.odd)][usize::from(traits.broken)];
        if let Some(regex) = compiled.get() {
            return Ok(regex.as_ref());
        }
        // Not so with groups: what they take differs.
        let greedy = self.flags.longest && self.names.is_empty();
        let text = render::render(&self.syntax.tree, traits, greedy);
        let regex = SIZES.iter().find_map(|&size| {
            let regex = RegexBuilder::new(&text)
                .backtrack_limit(BACKTRACKS)
                .delegate_size_limit(size)
                .find_not_empty(self.flags.not_empty)
                .leftmost_longest(self.flags.longest)
                .build();
            match regex {
                Err(e) if is_too_big(&e) => None,
                // The size is that of each piece the engine makes of it.
                regex => Some((regex, size + 128 * text.len())),
            }
        });
        let (regex, bytes) = regex.ok_or_else(|| failure("the pattern is too big"))?;
        let regex = match regex {
            Ok(regex) => Some(regex),
            // It matches only nothing, and that does not count.
            Err(EngineError::CompileError(e))
                if matches!(*e, CompileError::PatternCanNeverMatch) =>
            {
                None
            }
            Err(e) => return Err(refused(e)),
        };
        self.bytes.set(self.bytes.get() + bytes);
        Ok(compiled.get_or_init(|| regex).as_ref())
    }

    /// The first match from the byte `at` on.
    fn find(&self, regex: &Regex, text: &str, at: usize) -> Result<Option<Found>, Error> {
        if self.names.is_empty() {
            let found = regex.find_from_pos(text, at).map_err(stopped)?;
            return Ok(found.map(|m| Found {
                whole: (m.start(), m.end()),
                groups: Vec::new(),
            }));
        }
        let found = regex.captures_from_pos(text, at).map_err(stopped)?;
        Ok(found.map(|captures| {
            let span = |group| captures.get(group).map(|m| (m.start(), m.end()));
            let whole = span(0).unwrap_or((at, at));
            // In a match of nothing jq has nothing for every group.
            let span = |group| span(group).map(|s| if whole.0 == whole.1 { whole } else { s });
            Found {
                whole,
                groups: (1..=self.names.len()).map(span).collect(),
            }
        }))
    }

    /// The match from the byte `at` on that counts.
    fn search(&self, regex: &Regex, text: &str, at: usize) -> Result<Option<Found>, Error> {
        let mut best = self.find(regex, text, at)?;
        if self.flags.longest {
            let length = |m: &Found| m.whole.1 - m.whole.0;
            let mut last = best.as_ref().map(|m| m.whole.0);
            while let Some(next) = last.and_then(|last| after(text, last)) {
                let found = self.find(regex, text, next)?;
                last = found.as_ref().map(|m| m.whole.0);
                if found.as_ref().map(length) > best.as_ref().map(length) {
                    best = found;
                }
            }
        }
        Ok(best)
    }

    /// The first match in `text`, or all of them.
    fn matches(&self, text: &str, global: bool) -> Result<Vec<Found>, Error> {
        let mut out = Vec::new();
        let Some(regex) = self.regex(text)? else {
            return Ok(out);
        };
        let mut next = Some(0);
        while let Some(at) = next {
            let Some(found) = self.search(regex, text, at)? else {
                break;
            };
            let (start, end) = found.whole;
            // Behind a match there may be one of nothing.
            next = match start < end && at < end {
                true => Some(end),
                false => after(text, at.max(end)),
            };
            out.push(found);
            if !global {
                break;
            }
        }
        Ok(out)
    }
}

/// Every other reason for the inner engine to refuse is found while reading.
fn is_too_big(error: &EngineError) -> bool {
    matches!(error, EngineError::CompileError(e)
        if matches!(**e, CompileError::InnerError(_) | CompileError::PatternTooComplex))
}

/// The engine does not take a pattern that was read. Its own words are about
/// what [`render()`] made of it.
fn refused(error: EngineError) -> Error {
    match error {
        EngineError::ParseError(_, ParseError::RecursionExceeded) => {
            failure("parse depth limit over")
        }
        EngineError::CompileError(e) => match *e {
            CompileError::FeatureNotYetSupported(_) => {
                failure("lazy repetitions and groups with the modifier l are not supported")
            }
            _ => failure("the pattern is not supported"),
        },
        _ => failure("the pattern is not supported"),
    }
}

fn stopped(error: EngineError) -> Error {
    match error {
        EngineError::RuntimeError(RuntimeError::BacktrackLimitExceeded) => {
            failure("retry-limit-in-match over")
        }
        _ => failure("the search needs too much memory"),
    }
}

/// Where the character behind the one at `at` begins, up to the end of `text`.
fn after(text: &str, at: usize) -> Option<usize> {
    text[at..].chars().next().map(|c| at + c.len_utf8())
}

/// Where a match and its groups begin and end, in bytes.
struct Found {
    whole: (usize, usize),
    groups: Vec<Option<(usize, usize)>>,
}

impl Found {
    /// An object of the named groups.
    fn named(&self, text: &str, names: &[Val]) -> Val {
        let named = names.iter().zip(&self.groups);
        let named = named.filter(|(name, _)| !matches!(name, Val::Null));
        Val::obj(
            named
                .map(|(name, span)| (name.clone(), part(text, *span)))
                .collect(),
        )
    }
}

fn part(text: &str, span: Option<(usize, usize)>) -> Val {
    span.map_or(Val::Null, |(start, end)| {
        Val::from(text[start..end].to_owned())
    })
}

/// Counts the characters before a byte, going on from match to match: from
/// the start of the text each time it would take too long.
struct Counter<'t> {
    text: &'t str,
    byte: usize,
    chars: usize,
}

impl Counter<'_> {
    fn length(&self, start: usize, end: usize) -> usize {
        self.text[start..end].chars().count()
    }

    fn go(&mut self, byte: usize) {
        self.chars = self.at(byte);
        self.byte = byte;
    }

    fn at(&self, byte: usize) -> usize {
        match byte < self.byte {
            true => self.chars - self.length(byte, self.byte),
            false => self.chars + self.length(self.byte, byte),
        }
    }

    /// The object of a match or of a group.
    fn describe(&self, span: Option<(usize, usize)>, key: &'static str, last: Val) -> Val {
        let (offset, length) = match span {
            Some((start, end)) => (Val::from(self.at(start)), self.length(start, end)),
            None => (Val::from(-1_isize), 0),
        };
        let mut map = Map::with_capacity_and_hasher(4, Default::default());
        let mut put = |name: &'static str, v: Val| map.insert(Val::utf8_str(name), v);
        // jq writes the keys of a group without a text in another order.
        put("offset", offset);
        if key == "captures" || length > 0 {
            put("length", Val::from(length));
        }
        put("string", part(self.text, span));
        put("length", Val::from(length));
        put(key, last);
        Val::obj(map)
    }
}

/// What is made of the matches.
#[derive(Clone, Copy, PartialEq)]
enum Wanted {
    Test,
    Match,
    Capture,
    Scan,
}

/// `v` as a text that has matches of `pattern`.
fn prepare<'v>(
    v: &'v Val,
    pattern: &Val,
    modifiers: &Val,
) -> Result<(std::borrow::Cow<'v, str>, Rc<Pattern>, Flags), Error> {
    let Val::TStr(text) = v else {
        return Err(unary(v, "cannot be matched, as it is not a string"));
    };
    let Val::TStr(source) = pattern else {
        return Err(unary(pattern, "is not a string"));
    };
    let flags = flags(modifiers)?;
    let pattern = Pattern::get(source, flags)?;
    Ok((String::from_utf8_lossy(text), pattern, flags))
}

fn matches(v: &Val, pattern: &Val, modifiers: &Val, wanted: Wanted) -> Result<Vec<Val>, Error> {
    let (text, pattern, flags) = prepare(v, pattern, modifiers)?;
    if wanted == Wanted::Test {
        let regex = pattern.regex(&text)?;
        let found = regex.map_or(Ok(false), |regex| regex.is_match(text.as_ref()));
        return Ok(vec![Val::Bool(found.map_err(stopped)?)]);
    }
    let found = pattern.matches(&text, flags.global)?;
    let names = &pattern.names;
    let mut counter = Counter {
        text: &text,
        byte: 0,
        chars: 0,
    };
    let out = found.iter().map(|found| match wanted {
        Wanted::Capture => found.named(&text, names),
        Wanted::Scan if names.is_empty() => part(&text, Some(found.whole)),
        Wanted::Scan => found.groups.iter().map(|span| part(&text, *span)).collect(),
        Wanted::Match | Wanted::Test => {
            counter.go(found.whole.0);
            let groups = found.groups.iter().zip(names);
            let captures = groups
                .map(|(span, name)| counter.describe(*span, "name", name.clone()))
                .collect();
            counter.describe(Some(found.whole), "captures", captures)
        }
    });
    Ok(out.collect())
}

/// The pattern and the modifiers in the only argument of `match`.
fn arguments(v: &Val) -> Result<(Val, Val), Error> {
    match v {
        Val::TStr(_) => Ok((v.clone(), Val::Null)),
        Val::Arr(both) if !both.is_empty() => {
            Ok((both[0].clone(), both.get(1).cloned().unwrap_or_default()))
        }
        v => Err(message(format!("{} not a string or array", kind(v)))),
    }
}

/// `v` split at the matches.
fn split(v: &Val, pattern: &Val, modifiers: &Val) -> Result<Val, Error> {
    let (text, pattern, flags) = prepare(v, pattern, modifiers)?;
    let mut parts = Vec::new();
    let mut from = 0;
    for found in pattern.matches(&text, flags.global)? {
        parts.push(part(&text, Some((from, found.whole.0.max(from)))));
        from = found.whole.1;
    }
    parts.push(part(&text, Some((from, text.len()))));
    Ok(parts.into_iter().collect())
}

/// `v` with what `replace` makes of the groups in the place of each match:
/// one text for the first outputs, one for the second ones, and so on.
fn substitute<'a>(
    v: &Val,
    pattern: &Val,
    modifiers: &Val,
    replace: impl Fn(Val) -> Outs<'a>,
) -> ValX<'a, Vec<Val>, Val> {
    let (text, pattern, flags) = prepare(v, pattern, modifiers)?;
    let mut results: Vec<Vec<u8>> = Vec::new();
    let mut from = 0;
    for found in pattern.matches(&text, flags.global)? {
        let gap = &text[from..found.whole.0.max(from)];
        from = found.whole.1;
        // All are there before any is put in: this is the order of errors.
        let groups = found.named(&text, &pattern.names);
        let inserts: Vec<Val> = replace(groups).collect::<Result<_, _>>()?;
        for (i, insert) in inserts.iter().enumerate() {
            if i == results.len() {
                results.push(Vec::new());
            }
            results[i].extend_from_slice(gap.as_bytes());
            match insert {
                Val::TStr(insert) => results[i].extend_from_slice(insert),
                Val::Null => {}
                insert => {
                    let gap = Val::from(gap.to_owned());
                    return Err(binary(&gap, insert, "cannot be added").into());
                }
            }
        }
    }
    if results.is_empty() {
        return Ok(vec![v.clone()]);
    }
    let results = results.into_iter().map(|mut result| {
        result.extend_from_slice(&text.as_bytes()[from..]);
        Val::utf8_str(result)
    });
    Ok(results.collect())
}

/// Runs `matches`; the last argument names what is wanted of them.
fn run<'a>(v: &Val, arguments: Result<(Val, Val), Error>, wanted: &Val) -> Outs<'a> {
    let wanted = match bytes(wanted) {
        b"test" => Wanted::Test,
        b"capture" => Wanted::Capture,
        b"scan" => Wanted::Scan,
        _ => Wanted::Match,
    };
    let found = arguments.and_then(|(pattern, flags)| matches(v, &pattern, &flags, wanted));
    match found {
        Ok(found) => Box::new(found.into_iter().map(Ok)),
        Err(e) => box_once(Err(e.into())),
    }
}

pub(super) fn funs() -> Vec<Fun> {
    vec![
        value!("_match", values(2), |mut cv| {
            let wanted = cv.0.pop_var();
            let v = cv.0.pop_var();
            run(&cv.1, arguments(&v), &wanted)
        }),
        value!("_match", values(3), |mut cv| {
            let wanted = cv.0.pop_var();
            let modifiers = cv.0.pop_var();
            let pattern = cv.0.pop_var();
            run(&cv.1, Ok((pattern, modifiers)), &wanted)
        }),
        value!("_split", values(2), |mut cv| {
            let modifiers = cv.0.pop_var();
            let pattern = cv.0.pop_var();
            one(split(&cv.1, &pattern, &modifiers))
        }),
        value!("_sub", mixed(2, 1), |mut cv| {
            let (replace, ctx) = cv.0.pop_fun();
            let modifiers = cv.0.pop_var();
            let pattern = cv.0.pop_var();
            let replace = |v| replace.run((ctx.clone(), v));
            match substitute(&cv.1, &pattern, &modifiers, replace) {
                Ok(results) => Box::new(results.into_iter().map(Ok)),
                Err(e) => box_once(Err(e)),
            }
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Val {
        Val::utf8_str(s.to_owned())
    }

    fn all(v: &str, pattern: &str, modifiers: &str, wanted: Wanted) -> Vec<String> {
        let found = matches(&text(v), &text(pattern), &text(modifiers), wanted);
        found.unwrap().iter().map(ToString::to_string).collect()
    }

    fn error(v: &Val, pattern: &Val, modifiers: &Val) -> Error {
        matches(v, pattern, modifiers, Wanted::Match).unwrap_err()
    }

    #[test]
    fn modifiers() {
        assert_eq!(flags(&Val::Null).unwrap(), Flags::default());
        let some = flags(&text("gixpnl")).unwrap();
        assert!(some.global && some.not_empty && some.longest);
        assert!(some.modes.any_case && some.modes.extended && some.modes.dot_all);
        for (v, expected) in [
            (text("q"), "q is not a valid modifier string"),
            (Val::from(1_usize), "number (1) is not a string"),
        ] {
            assert_eq!(flags(&v).err(), Some(message(expected)));
        }
    }

    #[test]
    fn a_match_counts_characters() {
        assert_eq!(
            all("я éa", "(?<x>é)(b)?", "", Wanted::Match),
            [concat!(
                r#"{"offset":2,"length":1,"string":"é","captures":["#,
                r#"{"offset":2,"length":1,"string":"é","name":"x"},"#,
                r#"{"offset":-1,"string":null,"length":0,"name":null}]}"#
            )]
        );
    }

    #[test]
    fn what_is_made_of_matches() {
        assert_eq!(all("ab", "b", "", Wanted::Test), ["true"]);
        assert_eq!(all("ab", "^b", "", Wanted::Test), ["false"]);
        assert_eq!(
            all("ab", "(?<x>.)(.)", "", Wanted::Capture),
            [r#"{"x":"a"}"#]
        );
        assert_eq!(
            all("Привет, мир", r"\w+", "g", Wanted::Scan),
            [r#""Привет""#, r#""мир""#]
        );
        assert_eq!(
            all("ab", "(.)(c)?", "g", Wanted::Scan),
            [r#"["a",null]"#, r#"["b",null]"#]
        );
    }

    #[test]
    fn matches_of_nothing() {
        assert_eq!(all("яb", "", "g", Wanted::Scan).len(), 3);
        assert_eq!(all("яb", "b*", "gn", Wanted::Scan), [r#""b""#]);
        assert!(all("яb", "^", "gn", Wanted::Scan).is_empty());
    }

    #[test]
    fn the_longest_match_of_the_text() {
        assert_eq!(all("a aaa aa", "a+?", "l", Wanted::Scan), [r#""aaa""#]);
        let lazy = error(&text("a"), &text("(a+?)"), &text("l"));
        assert_eq!(
            lazy,
            failure("lazy repetitions and groups with the modifier l are not supported")
        );
        let keeps = error(&text("a"), &text(r"a\Kb"), &text("l"));
        assert_eq!(keeps, failure(r"\K with the modifier l is not supported"));
    }

    #[test]
    fn a_text_is_seen_from_its_start() {
        assert_eq!(all("aab", "(?<=a)a|^a", "g", Wanted::Scan).len(), 2);
        let commas = |v| {
            let replace = |_| -> Outs { box_once(Ok(text(","))) };
            substitute(&text(v), &text(r"(?<!^)(?=(\d{3})+$)"), &text("g"), replace)
        };
        assert_eq!(commas("1234567").ok(), Some(vec![text("1,234,567")]));
        assert_eq!(commas("12").ok(), Some(vec![text("12")]));
    }

    #[test]
    fn replacements() {
        let replaced = |outputs: Vec<Val>| {
            let replace = |_| -> Outs { Box::new(outputs.clone().into_iter().map(Ok)) };
            substitute(&text("abc"), &text("b"), &Val::Null, replace)
        };
        assert_eq!(
            replaced(vec![text("1"), text("2")]).ok(),
            Some(vec![text("a1c"), text("a2c")])
        );
        assert_eq!(replaced(vec![Val::Null]).ok(), Some(vec![text("ac")]));
        assert_eq!(replaced(Vec::new()).ok(), Some(vec![text("abc")]));
        let failed = replaced(vec![Val::from(1_usize)])
            .err()
            .map(|e| e.get_err().ok());
        let expected = binary(&text("a"), &Val::from(1_usize), "cannot be added");
        assert_eq!(failed, Some(Some(expected)));
    }

    #[test]
    fn a_text_is_split() {
        let parts = split(&text("я, b,c"), &text(", *"), &text("g")).unwrap();
        assert_eq!(parts.to_string(), r#"["я","b","c"]"#);
    }

    #[test]
    fn the_only_argument_may_hold_both() {
        let both: Val = [text("a"), text("g")].into_iter().collect();
        assert_eq!(arguments(&both), Ok((text("a"), text("g"))));
        assert_eq!(arguments(&text("a")), Ok((text("a"), Val::Null)));
        let number = arguments(&Val::from(1_usize));
        assert_eq!(number, Err(message("number not a string or array")));
    }

    #[test]
    fn what_is_no_text_and_no_pattern() {
        let one = Val::from(1_usize);
        assert_eq!(
            error(&one, &text("a"), &Val::Null),
            unary(&one, "cannot be matched, as it is not a string")
        );
        assert_eq!(
            error(&text("a"), &one, &Val::Null),
            unary(&one, "is not a string")
        );
    }

    #[test]
    fn patterns_the_engine_does_not_take() {
        let deep = format!("{}a{}", "(".repeat(100), ")".repeat(100));
        for (pattern, expected) in [
            (deep.as_str(), "parse depth limit over"),
            (r"\w{50000}", "the pattern is too big"),
        ] {
            let found = error(&text("—"), &text(pattern), &Val::Null);
            assert_eq!(found, failure(expected), "{pattern}");
        }
    }

    #[test]
    fn going_back_has_an_end() {
        let v = "a".repeat(40);
        let stopped = error(&text(&v), &text("^(?:a|a)*(?=x)x"), &Val::Null);
        assert_eq!(stopped, failure("retry-limit-in-match over"));
    }

    #[test]
    fn patterns_are_kept_up_to_a_number() {
        let get = |pattern: &str| Pattern::get(pattern.as_bytes(), Flags::default()).unwrap();
        let first = get("first");
        assert!(Rc::ptr_eq(&first, &get("first")));
        for i in 0..KEPT {
            // In use it stays.
            assert!(Rc::ptr_eq(&first, &get("first")));
            get(&format!("other {i}"));
        }
        (0..KEPT).for_each(|i| _ = get(&format!("another {i}")));
        assert!(!Rc::ptr_eq(&first, &get("first")));
    }

    #[test]
    fn large_patterns_are_kept_up_to_a_size() {
        let test = |pattern: &str| {
            let pattern = Pattern::get(pattern.as_bytes(), Flags::default()).unwrap();
            pattern.regex("—").unwrap();
            pattern
        };
        let first = test(r"\w{200}a");
        assert!(Rc::ptr_eq(&first, &test(r"\w{200}a")));
        (0..2).for_each(|i| _ = test(&format!(r"\w{{200}}{i}")));
        assert!(!Rc::ptr_eq(&first, &test(r"\w{200}a")));
    }

    #[test]
    fn sets_are_no_classes_by_name() {
        for v in ["foo, bar 12", "foo, bar 12, é", "foo, bar 12 —"] {
            assert!(all(v, "[:digit:]+", "", Wanted::Scan).is_empty());
            assert_eq!(all(v, "[[:digit:]]+", "", Wanted::Scan), [r#""12""#]);
        }
    }
}
