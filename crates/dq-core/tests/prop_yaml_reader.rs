//! Property: a YAML document written from a tree in random spellings reads
//! back as that tree, with each scalar's place at its spelling, and a textual
//! edit of one of its nodes changes that node's lines and no other.
//!
//! The tree is the oracle. The spellings are decided by a tape of random
//! bytes, where a zero is the plainest choice, so a failure shrinks to a plain
//! document.

use std::ops::Range;

use dq_core::{Document, Pointer, Value, parse_yaml_stream_with_spans, parse_yaml_with_spans};
use proptest::prelude::*;
use proptest::test_runner::Config as ProptestConfig;

const CASES: u32 = 2048;

const STRINGS: &[&str] = &[
    "a",
    "x y",
    "one two three",
    "it's",
    "say \"q\"",
    "a: b",
    "a # b",
    "a#b",
    "b:c",
    "http://x/y",
    "-x",
    "x-",
    "{{ .v }}",
    "[1]",
    "true",
    "12",
    "null",
    "",
    " lead",
    "trail ",
    "back\\slash",
    "ünï",
    "中文 字",
    "\u{1f389} wide",
    "tab\there",
    "l1\nl2",
    "l1\nl2\n",
    "l1\n\nl3\n",
    " ind\nrest\n",
    "a\n  deeper\nback\n",
    "kept\n\n\n",
    "\nafter a blank",
    "# no comment\n- no item\nk: no key\n",
    "para one two\npara three\n",
];

const KEYS: &[&str] = &[
    "ka", "kb", "kc", "kd", "ke", "ключ", "中 文", "a b", "it's", "x:y", "#h", "true", "7", "k\"q",
    "{k}",
];

fn arb_scalar() -> impl Strategy<Value = Value> {
    prop_oneof![
        4 => prop::sample::select(STRINGS).prop_map(|s| Value::String(s.to_owned())),
        1 => (-40_i64..300).prop_map(Value::Int),
        1 => any::<bool>().prop_map(Value::Bool),
        1 => prop::sample::select(&[1.5_f64, -0.25, 100.5][..]).prop_map(Value::Float),
        1 => Just(Value::Null),
    ]
}

fn arb_tree() -> impl Strategy<Value = Value> {
    arb_scalar().prop_recursive(3, 20, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map(prop::sample::select(KEYS), inner, 0..4).prop_map(|map| {
                Value::Map(map.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
            }),
        ]
    })
}

/// A collection with something in it, the root of one document.
fn arb_root() -> impl Strategy<Value = Value> {
    prop_oneof![
        3 => prop::collection::btree_map(prop::sample::select(KEYS), arb_tree(), 1..4).prop_map(
            |map| Value::Map(map.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
        ),
        1 => prop::collection::vec(arb_tree(), 1..4).prop_map(Value::Array),
    ]
}

/// Where a node was written.
#[derive(Debug, Clone)]
struct Spot {
    pointer: Vec<String>,
    /// The bytes of a scalar or of an empty collection.
    text: Option<Range<usize>>,
    /// The first and the last line that hold it or its key.
    lines: (usize, usize),
    /// Its first line holds the `-` of an item it is not.
    shares_line: bool,
    block_scalar: bool,
    /// It stands between the brackets of a flow collection.
    in_flow: bool,
    /// A mapping of one key with no braces of its own, as in `[a: 1]`.
    braceless: bool,
}

/// Writes a document with `\n` line breaks.
struct Writer<'a> {
    tape: &'a [u8],
    read: usize,
    out: String,
    spots: Vec<Spot>,
    /// The block scalar last written, until something ends it: the column of
    /// its text, and whether blank lines behind it are part of it.
    open_block: Option<(usize, bool)>,
    /// The least column of the text of a block scalar so far. A comment that
    /// is not left of it would be text of the scalar, once an edit took out
    /// what stands between them.
    least_block: usize,
}

impl Writer<'_> {
    /// One of `n` choices.
    fn pick(&mut self, n: usize) -> usize {
        let byte = self.tape.get(self.read).copied().unwrap_or(0);
        self.read += 1;
        usize::from(byte) % n
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.pick(n) == n - 1
    }

    fn line_of_end(&self) -> usize {
        self.out.trim_end_matches('\n').matches('\n').count()
    }

    fn line_here(&self) -> usize {
        self.out.matches('\n').count()
    }

    fn pad(&mut self, column: usize) {
        self.out.extend(std::iter::repeat_n(' ', column));
    }

    /// Blank lines and comments, in front of a node.
    fn fillers(&mut self) {
        while self.one_in(5) {
            if self.one_in(2) {
                if !matches!(self.open_block, Some((_, true))) {
                    self.out.push('\n');
                }
            } else {
                let column = self.pick(self.least_block);
                self.pad(column);
                self.out.push_str("# c: [é\n");
                self.open_block = None;
            }
        }
    }

    fn trailing_comment(&mut self) {
        if self.one_in(6) {
            self.out.push_str(" # t, }");
        }
    }

    fn end_line(&mut self) {
        self.trailing_comment();
        self.out.push('\n');
    }

    // ---- scalars ----------------------------------------------------------

    /// `value` on one line.
    fn scalar(&mut self, value: &Value, in_flow: bool) -> String {
        match value {
            Value::Null => ["~", "null", "Null", "NULL"][self.pick(4)].to_owned(),
            Value::Bool(true) => ["true", "True", "TRUE"][self.pick(3)].to_owned(),
            Value::Bool(false) => ["false", "False", "FALSE"][self.pick(3)].to_owned(),
            Value::Int(n) if *n >= 0 && self.one_in(5) => format!("0x{n:X}"),
            Value::Int(n) => n.to_string(),
            Value::Float(x) => format!("{x:?}"),
            Value::String(s) => self.string(s, in_flow),
            other => unreachable!("no scalar: {other:?}"),
        }
    }

    fn string(&mut self, s: &str, in_flow: bool) -> String {
        let style = self.pick(3);
        if style == 0 && is_plain_safe(s, in_flow) {
            return s.to_owned();
        }
        if style == 1 && !s.contains(['\n', '\t']) {
            return format!("'{}'", s.replace('\'', "''"));
        }
        let mut out = String::from("\"");
        for c in s.chars() {
            let code = u32::from(c);
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                _ if self.one_in(8) => match code {
                    0..=0xFF => out.push_str(&format!("\\x{code:02x}")),
                    0x100..=0xFFFF => out.push_str(&format!("\\u{code:04X}")),
                    _ => out.push_str(&format!("\\U{code:08X}")),
                },
                _ => out.push(c),
            }
        }
        out.push('"');
        out
    }

    /// `s` as a block scalar in a collection at the column `parent`, from its
    /// header on. Returns the bytes of its text.
    fn block_scalar(&mut self, s: &str, parent: usize) -> Range<usize> {
        let folded = self.one_in(2);
        let content = s.trim_end_matches('\n');
        let breaks = s.len() - content.len();
        let chomping = match breaks {
            0 => "-",
            1 => ["", "+"][self.pick(2)],
            _ => "+",
        };
        let step = 1 + self.pick(3);
        let indent = parent + step;
        let lines: Vec<&str> = content.split('\n').collect();
        let first = lines.iter().find(|line| !line.is_empty()).copied();
        let digit = if first.is_some_and(|l| l.starts_with(' ')) || self.one_in(4) {
            step.to_string()
        } else {
            String::new()
        };
        self.out.push(if folded { '>' } else { '|' });
        if self.one_in(2) {
            self.out.push_str(&digit);
            self.out.push_str(chomping);
        } else {
            self.out.push_str(chomping);
            self.out.push_str(&digit);
        }
        self.end_line();

        let mut written: Vec<String> = Vec::new();
        let mut last_text: Option<&str> = None;
        let mut gap = 0;
        for line in &lines {
            if line.is_empty() {
                gap += 1;
                continue;
            }
            // A break between two lines of a folded scalar that are not
            // indented takes a blank line of its own.
            let blanks = match last_text {
                None => gap,
                Some(last) if folded && !last.starts_with(' ') && !line.starts_with(' ') => gap + 1,
                Some(_) => gap,
            };
            written.extend(std::iter::repeat_n(String::new(), blanks));
            let mut piece = String::new();
            let mut rest = *line;
            // A blank between two words of a folded line may be a break.
            while folded && !line.starts_with(' ') {
                let Some(at) = rest.find(' ') else { break };
                let (word, behind) = (&rest[..at], &rest[at + 1..]);
                piece.push_str(word);
                if !word.is_empty()
                    && !behind.is_empty()
                    && !behind.starts_with(' ')
                    && self.one_in(2)
                {
                    written.push(std::mem::take(&mut piece));
                } else {
                    piece.push(' ');
                }
                rest = behind;
            }
            piece.push_str(rest);
            written.push(piece);
            last_text = Some(line);
            gap = 0;
        }
        let mut text = None;
        for line in &written {
            if !line.is_empty() {
                self.pad(indent);
                let at = self.out.len();
                let start = text.map_or(at, |(start, _)| start);
                text = Some((start, at + line.len()));
                self.out.push_str(line);
            }
            self.out.push('\n');
        }
        let kept = if chomping == "+" { breaks - 1 } else { 0 };
        self.out.extend(std::iter::repeat_n('\n', kept));
        self.open_block = Some((indent, chomping == "+"));
        self.least_block = self.least_block.min(indent);
        let (start, end) = text.expect("a block scalar has text");
        start..end
    }

    // ---- flow -------------------------------------------------------------

    fn flow_break(&mut self, many_lines: bool, min: usize, space: bool) {
        if many_lines && self.one_in(2) {
            self.trailing_comment();
            self.out.push('\n');
            while self.one_in(6) {
                if self.one_in(2) {
                    self.out.push('\n');
                } else {
                    self.pad(min);
                    self.out.push_str("# in flow ]\n");
                }
            }
            let more = self.pick(3);
            self.pad(min + more);
        } else if space {
            self.out.push(' ');
        }
    }

    fn flow(&mut self, value: &Value, min: usize, pointer: &mut Vec<String>, many_lines: bool) {
        let start = self.out.len();
        let line = self.line_here();
        let index = self.spots.len();
        self.spots.push(Spot {
            pointer: pointer.clone(),
            text: None,
            lines: (line, line),
            shares_line: false,
            block_scalar: false,
            in_flow: false,
            braceless: false,
        });
        match value {
            Value::Array(items) => {
                self.out.push('[');
                for (i, item) in items.iter().enumerate() {
                    self.flow_break(many_lines, min, i > 0);
                    pointer.push(i.to_string());
                    match item {
                        // `[a: 1]`, a mapping with no braces of its own.
                        Value::Map(map) if map.len() == 1 && self.one_in(3) => {
                            let line = self.line_here();
                            self.spot(pointer, None, line);
                            self.spots.last_mut().expect("just pushed").braceless = true;
                            for (key, inner) in map {
                                let key_text = self.string(key, true);
                                self.out.push_str(&key_text);
                                self.out.push_str(": ");
                                pointer.push(key.clone());
                                self.flow_node(inner, min, pointer, false);
                                pointer.pop();
                            }
                        }
                        _ => self.flow_node(item, min, pointer, many_lines),
                    }
                    pointer.pop();
                    // Behind the last entry a `,` may stand or not.
                    if i + 1 < items.len() || self.one_in(5) {
                        self.out.push(',');
                    }
                }
                if !items.is_empty() {
                    self.flow_break(many_lines, min, false);
                }
                self.out.push(']');
            }
            Value::Map(map) => {
                self.out.push('{');
                for (i, (key, item)) in map.iter().enumerate() {
                    self.flow_break(many_lines, min, i > 0);
                    let key_text = self.string(key, true);
                    self.out.push_str(&key_text);
                    self.out.push_str(": ");
                    pointer.push(key.clone());
                    self.flow_node(item, min, pointer, many_lines);
                    pointer.pop();
                    // Behind the last entry a `,` may stand or not.
                    if i + 1 < map.len() || self.one_in(5) {
                        self.out.push(',');
                    }
                }
                if !map.is_empty() {
                    self.flow_break(many_lines, min, false);
                }
                self.out.push('}');
            }
            other => unreachable!("no collection: {other:?}"),
        }
        let end = self.line_here();
        self.spots[index].lines.1 = end;
        for spot in &mut self.spots[index + 1..] {
            spot.in_flow = true;
        }
        if is_empty(value) {
            self.spots[index].text = Some(start..self.out.len());
        }
    }

    fn flow_node(
        &mut self,
        value: &Value,
        min: usize,
        pointer: &mut Vec<String>,
        many_lines: bool,
    ) {
        if matches!(value, Value::Array(_) | Value::Map(_)) {
            return self.flow(value, min, pointer, many_lines);
        }
        let line = self.line_here();
        let text = self.scalar(value, true);
        let start = self.out.len();
        self.out.push_str(&text);
        self.spot(pointer, Some(start..self.out.len()), line);
    }

    fn spot(&mut self, pointer: &[String], text: Option<Range<usize>>, first: usize) {
        let last = self.line_here();
        self.spots.push(Spot {
            pointer: pointer.to_vec(),
            text,
            lines: (first, last),
            shares_line: false,
            block_scalar: false,
            in_flow: false,
            braceless: false,
        });
    }

    // ---- block ------------------------------------------------------------

    /// A block mapping or sequence at `column`. With `compact`, its first
    /// entry stands on the line that is open.
    fn collection(
        &mut self,
        value: &Value,
        column: usize,
        pointer: &mut Vec<String>,
        compact: bool,
    ) {
        match value {
            Value::Map(map) => {
                for (i, (key, item)) in map.iter().enumerate() {
                    let shared = compact && i == 0;
                    if !shared {
                        self.fillers();
                        self.pad(column);
                    }
                    self.open_block = None;
                    let first = self.line_here();
                    let key_text = self.string(key, false);
                    self.out.push_str(&key_text);
                    if self.one_in(10) {
                        self.out.push(' ');
                    }
                    self.out.push(':');
                    pointer.push(key.clone());
                    self.value(item, column, pointer, first, Holder::Key);
                    pointer.pop();
                    if shared {
                        self.share_line(pointer, key);
                    }
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    let shared = compact && i == 0;
                    if !shared {
                        self.fillers();
                        self.pad(column);
                    }
                    self.open_block = None;
                    let first = self.line_here();
                    self.out.push('-');
                    pointer.push(i.to_string());
                    self.value(item, column, pointer, first, Holder::Dash);
                    pointer.pop();
                    if shared {
                        self.share_line(pointer, "0");
                    }
                }
            }
            other => unreachable!("no collection: {other:?}"),
        }
    }

    fn share_line(&mut self, parent: &[String], segment: &str) {
        let mut pointer = parent.to_vec();
        pointer.push(segment.to_owned());
        if let Some(spot) = self.spots.iter_mut().find(|s| s.pointer == pointer) {
            spot.shares_line = true;
        }
    }

    /// The value behind the `:` of a key or the `-` of an item, both written
    /// at `column` on the line `first`.
    fn value(
        &mut self,
        value: &Value,
        column: usize,
        pointer: &mut Vec<String>,
        first: usize,
        holder: Holder,
    ) {
        let is_collection = matches!(value, Value::Array(_) | Value::Map(_));
        if is_collection && !is_empty(value) && self.pick(3) != 2 {
            let index = self.spots.len();
            self.spot(pointer, None, first);
            if holder == Holder::Dash && self.pick(2) == 0 {
                let blanks = 1 + self.pick(2);
                self.pad(blanks);
                self.collection(value, column + 1 + blanks, pointer, true);
            } else {
                self.end_line();
                let right_under_its_key =
                    holder == Holder::Key && matches!(value, Value::Array(_)) && self.one_in(2);
                let step = if right_under_its_key {
                    0
                } else if holder == Holder::Dash {
                    2 + self.pick(2)
                } else {
                    1 + self.pick(4)
                };
                self.collection(value, column + step, pointer, false);
            }
            self.spots[index].lines.1 = self.line_of_end();
            return;
        }
        if is_collection {
            self.out.push(' ');
            let many_lines = self.one_in(3);
            let index = self.spots.len();
            self.flow(value, column + 1, pointer, many_lines);
            self.spots[index].lines.0 = first;
            self.end_line();
            return;
        }
        if matches!(value, Value::Null) && self.one_in(2) {
            // The place of an empty key value is its `:`, that of an empty
            // item the end of its line.
            let colon = self.out.len() - 1;
            // A comment behind an empty item leaves dq no place to edit it.
            if holder == Holder::Key {
                self.end_line();
            } else {
                self.out.push('\n');
            }
            let at = match holder {
                Holder::Key => colon,
                Holder::Dash => self.out.len() - 1,
            };
            self.spot(pointer, Some(at..at), first);
            self.spots.last_mut().expect("just pushed").lines.1 = first;
            return;
        }
        let blanks = 1 + usize::from(self.one_in(8));
        self.pad(blanks);
        if let Value::String(s) = value
            && !s.trim_matches('\n').is_empty()
            && s.split('\n')
                .all(|l| !l.ends_with([' ', '\t']) && !l.contains('\t'))
            && (s.contains('\n') || self.one_in(4))
            && self.pick(4) != 3
        {
            let text = self.block_scalar(s, column);
            self.spot(pointer, Some(text), first);
            let last = self.line_of_end();
            // Blank lines that are kept are part of it.
            let last = match self.open_block {
                Some((_, true)) => self.line_here() - 1,
                _ => last,
            };
            let spot = self.spots.last_mut().expect("just pushed");
            spot.block_scalar = true;
            spot.lines.1 = last;
            return;
        }
        let text = self.scalar(value, false);
        let start = self.out.len();
        self.out.push_str(&text);
        self.spot(pointer, Some(start..self.out.len()), first);
        self.end_line();
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Holder {
    Key,
    Dash,
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.is_empty(),
        Value::Map(map) => map.is_empty(),
        _ => false,
    }
}

fn is_plain_safe(s: &str, in_flow: bool) -> bool {
    let typed = s.parse::<f64>().is_ok() || matches!(s, "true" | "null");
    !s.is_empty()
        && !typed
        && !s.contains(['\n', '\t', '"'])
        && !s.starts_with([
            ' ', '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '%',
            '@', '`',
        ])
        && !s.ends_with([' ', ':'])
        && !s.contains(": ")
        && !s.contains(" #")
        && !(in_flow && (s.contains([',', '[', ']', '{', '}', ':']) || s.ends_with('-')))
}

/// A document or a stream, with what is expected of it.
#[derive(Debug)]
struct Written {
    text: String,
    value: Value,
    /// With the offsets of `text`.
    spots: Vec<Spot>,
    is_stream: bool,
}

fn write(roots: &[Value], tape: &[u8]) -> Written {
    let mut w = Writer {
        tape,
        read: 0,
        out: String::new(),
        spots: Vec::new(),
        open_block: None,
        least_block: 9,
    };
    let is_stream = roots.len() > 1;
    let mut pointer = Vec::new();
    for (i, root) in roots.iter().enumerate() {
        if is_stream {
            pointer = vec![i.to_string()];
        }
        w.fillers();
        if i > 0 || w.one_in(4) {
            w.open_block = None;
            w.out.push_str("---");
            w.end_line();
        }
        w.fillers();
        if w.one_in(6) {
            let many_lines = w.one_in(2);
            w.flow(root, 0, &mut pointer, many_lines);
            w.end_line();
        } else {
            let column = if w.one_in(8) { 2 } else { 0 };
            let line = w.line_here();
            w.spot(&pointer, None, line);
            let index = w.spots.len() - 1;
            w.collection(root, column, &mut pointer, false);
            w.spots[index].lines.1 = w.line_of_end();
        }
        w.fillers();
        if w.one_in(24) {
            w.open_block = None;
            w.out.push_str("...\n");
        }
    }
    let mut text = w.out;
    let last_is_kept_or_clipped_block = w.open_block.is_some();
    if w.tape.last().is_some_and(|b| b % 8 == 0)
        && !last_is_kept_or_clipped_block
        && text.ends_with('\n')
        && !text.ends_with("\n\n")
    {
        text.pop();
    }
    let crlf = w.tape.first().is_some_and(|b| b % 4 == 3);
    let bom = if w.tape.get(1).is_some_and(|b| b % 6 == 5) {
        "\u{feff}"
    } else {
        ""
    };
    let moved = |at: usize, text: &str| {
        let breaks = if crlf {
            text[..at].matches('\n').count()
        } else {
            0
        };
        at + breaks + bom.len()
    };
    let mut spots = w.spots;
    for spot in &mut spots {
        if let Some(range) = &mut spot.text {
            *range = moved(range.start, &text)..moved(range.end, &text);
        }
    }
    if crlf {
        text = text.replace('\n', "\r\n");
    } else if w.tape.first().is_some_and(|b| b % 8 == 2) {
        text = text.replace('\n', "\r");
    }
    let value = if is_stream {
        Value::Array(roots.to_vec())
    } else {
        roots[0].clone()
    };
    Written {
        text: format!("{bom}{text}"),
        value,
        spots,
        is_stream,
    }
}

fn arb_written() -> impl Strategy<Value = Written> {
    let roots = prop_oneof![
        4 => prop::collection::vec(arb_root(), 1),
        1 => prop::collection::vec(arb_root(), 2..4),
    ];
    (roots, prop::collection::vec(any::<u8>(), 400)).prop_map(|(roots, tape)| write(&roots, &tape))
}

fn parse(written: &Written, bytes: &[u8]) -> dq_core::Result<Document> {
    if written.is_stream {
        parse_yaml_stream_with_spans(bytes)
    } else {
        parse_yaml_with_spans(bytes)
    }
}

fn pointer_of(segments: &[String]) -> Pointer {
    let text: String = segments
        .iter()
        .map(|s| format!("/{}", s.replace('~', "~0").replace('/', "~1")))
        .collect();
    Pointer::parse(&text).expect("pointer")
}

fn node<'a>(value: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(value, |node, segment| match node {
        Value::Array(items) => items.get(segment.parse::<usize>().ok()?),
        Value::Map(map) => map.get(segment),
        _ => None,
    })
}

fn node_mut<'a>(value: &'a mut Value, path: &[String]) -> &'a mut Value {
    path.iter().fold(value, |node, segment| match node {
        Value::Array(items) => &mut items[segment.parse::<usize>().expect("index")],
        Value::Map(map) => map.get_mut(segment).expect("key"),
        _ => unreachable!("a path goes through collections"),
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Del,
    SetInt,
    SetString,
    AddKey,
}

#[derive(Debug, Clone)]
struct Edit {
    kind: Kind,
    path: Vec<String>,
}

/// Whether dq may refuse to delete from `text`, leaving it as it was: where
/// two `-` share a line, or a block scalar keeps its blank lines, it cannot
/// always tell which bytes are the node's alone.
fn may_refuse_a_delete(text: &str) -> bool {
    text.split(['\n', '\r']).any(|line| {
        let line = line.trim_start_matches('\u{feff}').trim_start();
        let after_dash = line.strip_prefix('-').map(str::trim_start);
        after_dash.is_some_and(|rest| rest.starts_with('-') && rest.len() < line.len() - 1)
            || line.contains(['|', '>']) && line.contains('+')
    })
}

/// An empty item with nothing but comments behind it: dq has no place to
/// write its value, and refuses.
fn is_empty_before_the_end(written: &Written, spot: &Spot) -> bool {
    spot.text
        .as_ref()
        .is_some_and(|range| only_comments_follow(&written.text, range))
}

fn only_comments_follow(text: &str, range: &Range<usize>) -> bool {
    range.is_empty()
        && text[range.end..]
            .split(['\n', '\r'])
            .all(|line| line.trim().is_empty() || line.trim().starts_with('#'))
}

/// The edit `kind` of one of the nodes of `tree` it applies to, and the tree
/// it leaves.
fn edit_of(
    tree: &Value,
    written: &Written,
    kind: Kind,
    pick: prop::sample::Index,
) -> Option<(Edit, Value)> {
    // A whole document of a stream is not edited here.
    let floor = usize::from(written.is_stream);
    let targets: Vec<&Spot> = written
        .spots
        .iter()
        .filter(|spot| {
            let Some(at) = node(tree, &spot.pointer) else {
                return false;
            };
            match kind {
                Kind::Del => spot.pointer.len() > floor,
                Kind::SetInt | Kind::SetString => {
                    spot.pointer.len() > floor
                        && !matches!(at, Value::Array(_) | Value::Map(_))
                        && !is_empty_before_the_end(written, spot)
                }
                // dq has no braces to add a key between there, and refuses.
                Kind::AddKey => {
                    !spot.braceless && matches!(at, Value::Map(map) if !map.contains_key("zz"))
                }
            }
        })
        .collect();
    if targets.is_empty() {
        return None;
    }
    let path = targets[pick.index(targets.len())].pointer.clone();
    let mut want = tree.clone();
    match kind {
        Kind::Del => {
            let (last, parent) = path.split_last().expect("below the root");
            match node_mut(&mut want, parent) {
                Value::Array(items) => {
                    items.remove(last.parse::<usize>().expect("index"));
                }
                Value::Map(map) => {
                    map.shift_remove(last);
                }
                _ => unreachable!("a parent is a collection"),
            }
        }
        Kind::SetInt => *node_mut(&mut want, &path) = Value::Int(7),
        Kind::SetString => *node_mut(&mut want, &path) = Value::String("new: v".to_owned()),
        Kind::AddKey => {
            let Value::Map(map) = node_mut(&mut want, &path) else {
                unreachable!("filtered above");
            };
            map.insert("zz".to_owned(), Value::Int(7));
        }
    }
    Some((Edit { kind, path }, want))
}

fn apply(doc: &mut Document, edit: &Edit) -> dq_core::Result<()> {
    let mut path = edit.path.clone();
    match edit.kind {
        Kind::Del => doc.del_at(&pointer_of(&path)),
        Kind::SetInt => doc.set_at(&pointer_of(&path), Value::Int(7)),
        Kind::SetString => doc.set_at(&pointer_of(&path), Value::String("new: v".to_owned())),
        Kind::AddKey => {
            path.push("zz".to_owned());
            doc.set_at(&pointer_of(&path), Value::Int(7))
        }
    }
}

fn line_break_of(text: &str) -> &'static str {
    match (text.contains('\r'), text.contains('\n')) {
        (true, true) => "\r\n",
        (true, false) => "\r",
        _ => "\n",
    }
}

fn lines_of(text: &str, line_break: &str) -> Vec<String> {
    let mut text = text.to_owned();
    if !text.ends_with(line_break) {
        text.push_str(line_break);
    }
    let end = if line_break == "\r" { '\r' } else { '\n' };
    text.split_inclusive(end).map(str::to_owned).collect()
}

/// How many of the lines `behind` the node that starts on `first` are blank
/// or comments indented further than it: they go with it when it is deleted.
fn trailing_of(first: &str, behind: &[String]) -> usize {
    let column = |line: &str| line.len() - line.trim_start_matches(' ').len();
    let node = column(first);
    behind
        .iter()
        .take_while(|line| {
            let text = line.trim();
            text.is_empty() || (text.starts_with('#') && column(line) > node)
        })
        .count()
}

/// The lines an edit may change: those of the node, or of what holds it when
/// the node cannot be taken out of its lines by itself.
fn own_lines(tree: &Value, written: &Written, edit: &Edit) -> (usize, usize) {
    let mut path = edit.path.clone();
    loop {
        let spot = written
            .spots
            .iter()
            .find(|s| s.pointer == path)
            .expect("every node has a spot");
        let only_child = path.len() > usize::from(written.is_stream)
            && match node(tree, &path[..path.len() - 1]) {
                Some(Value::Array(items)) => items.len() == 1,
                Some(Value::Map(map)) => map.len() == 1,
                _ => false,
            };
        // In a flow collection the break and the `,` beside an entry go with
        // it.
        let widen = edit.kind == Kind::Del && (spot.shares_line || only_child || spot.in_flow);
        if !widen || path.is_empty() {
            return spot.lines;
        }
        path.pop();
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: CASES, ..ProptestConfig::default() })]

    #[test]
    fn a_written_tree_is_read_as_the_tree(written in arb_written()) {
        let doc = parse(&written, written.text.as_bytes())
            .unwrap_or_else(|err| panic!("{:?} does not parse: {err}", written.text));
        prop_assert_eq!(doc.value(), &written.value, "{:?}", written.text);
        for spot in &written.spots {
            let Some(want) = &spot.text else { continue };
            let pointer = pointer_of(&spot.pointer);
            let span = doc.span_at(&pointer);
            prop_assert!(span.is_some(), "no place for {pointer:?} in {:?}", written.text);
            let found = span.expect("checked").value_range;
            let end = if spot.block_scalar {
                // Its text runs on over the breaks behind the last line.
                found.start + written.text[found.clone()].trim_end().len()
            } else {
                found.end
            };
            prop_assert_eq!(
                found.start..end,
                want.clone(),
                "{:?} in {:?}", pointer, written.text
            );
        }
    }

    #[test]
    fn an_edit_changes_the_lines_of_its_node(
        written in arb_written(),
        kind in prop_oneof![
            Just(Kind::Del), Just(Kind::SetInt), Just(Kind::SetString), Just(Kind::AddKey)
        ],
        pick in any::<prop::sample::Index>(),
    ) {
        let Some((edit, want)) = edit_of(&written.value, &written, kind, pick) else {
            return Ok(());
        };
        let mut doc = parse(&written, written.text.as_bytes()).expect("the source parses");
        if let Err(err) = apply(&mut doc, &edit) {
            prop_assert_eq!(doc.original_bytes(), written.text.as_bytes());
            if edit.kind == Kind::Del && may_refuse_a_delete(&written.text) {
                return Ok(());
            }
            prop_assert!(false, "{:?} refused for {:?}: {}", edit, written.text, err);
        }
        let after = String::from_utf8(doc.original_bytes().to_vec()).expect("UTF-8");
        let reread = parse(&written, after.as_bytes())
            .unwrap_or_else(|err| panic!("{:?} -> {after:?}: {err}", written.text));
        prop_assert_eq!(reread.value(), &want, "{:?} {:?} -> {:?}", edit, written.text, after);
        prop_assert_eq!(doc.value(), &want);

        // The mark stays, whichever line it is in front of.
        prop_assert_eq!(after.starts_with('\u{feff}'), written.text.starts_with('\u{feff}'));
        let line_break = line_break_of(&written.text);
        let (old, new) = (
            lines_of(written.text.trim_start_matches('\u{feff}'), line_break),
            lines_of(after.trim_start_matches('\u{feff}'), line_break),
        );
        let (first, last) = own_lines(&written.value, &written, &edit);
        let head = &old[..first];
        let mut tail = &old[(last + 1).min(old.len())..];
        if edit.kind == Kind::Del {
            // The lines of a node may start with comments in front of it.
            let start = old[first..]
                .iter()
                .find(|line| !line.trim().is_empty() && !line.trim().starts_with('#'))
                .unwrap_or(&old[first]);
            tail = &tail[trailing_of(start, tail)..];
        }
        let around = new.starts_with(head) && new.ends_with(tail);
        // A new key may also go in as lines of its own behind the blank lines
        // and comments of its mapping.
        let inserted = edit.kind == Kind::AddKey
            && (first..=old.len())
                .any(|at| new.starts_with(&old[..at]) && new.ends_with(&old[at..]));
        prop_assert!(around || inserted, "{:?} {:?} -> {:?}", edit, written.text, after);
        // No line break of another kind comes in.
        if line_break != "\n" {
            let written_so = after.matches(line_break).count();
            prop_assert!(
                after.matches('\r').count() == written_so
                    && after.matches('\n').count() <= written_so,
                "{:?} -> {:?}", written.text, after
            );
        }
    }

    #[test]
    fn a_second_edit_applies_to_what_the_first_left(
        written in arb_written(),
        kinds in prop::array::uniform2(prop_oneof![
            Just(Kind::Del), Just(Kind::SetInt), Just(Kind::SetString), Just(Kind::AddKey)
        ]),
        picks in prop::array::uniform2(any::<prop::sample::Index>()),
    ) {
        let mut doc = parse(&written, written.text.as_bytes()).expect("the source parses");
        let mut tree = written.value.clone();
        let mut deleted: Option<Vec<String>> = None;
        for (kind, pick) in kinds.into_iter().zip(picks) {
            let Some((edit, want)) = edit_of(&tree, &written, kind, pick) else {
                return Ok(());
            };
            // The places noted are those of the text as written: behind a deleted
            // item, the items have other numbers.
            if deleted.as_ref().is_some_and(|gone| {
                let parent = &gone[..gone.len() - 1];
                edit.path.starts_with(parent)
                    && matches!(node(&written.value, parent), Some(Value::Array(_)))
            }) {
                return Ok(());
            }
            if edit.kind == Kind::Del {
                deleted = Some(edit.path.clone());
            }
            let before = doc.original_bytes().to_vec();
            let place = doc.span_at(&pointer_of(&edit.path));
            if let Err(err) = apply(&mut doc, &edit) {
                prop_assert_eq!(doc.original_bytes(), &before[..]);
                let source = String::from_utf8_lossy(&before);
                if edit.kind == Kind::Del && may_refuse_a_delete(&source) {
                    return Ok(());
                }
                if matches!(edit.kind, Kind::SetInt | Kind::SetString)
                    && place.is_some_and(|p| only_comments_follow(&source, &p.value_range))
                {
                    return Ok(());
                }
                prop_assert!(
                    false,
                    "{:?} refused for {:?}: {}", edit, String::from_utf8_lossy(&before), err
                );
            }
            tree = want;
            let reread = parse(&written, doc.original_bytes()).expect("the result parses");
            prop_assert_eq!(
                reread.value(), &tree,
                "{:?} {:?}", edit, String::from_utf8_lossy(&before)
            );
        }
    }
}
