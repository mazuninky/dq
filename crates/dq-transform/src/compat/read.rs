//! Reads JSON values one after another, straight into jq values.
//!
//! What is accepted, and what is said about the rest and where, is jq's:
//! the grammar is the one of its token-driven parser, which knows `nan`,
//! takes values without a separator between them at the top level, and
//! raises most errors at the character after the one at fault.
//!
//! The text goes through one window that grows only for a token longer than
//! it: a file of any size with one value a line takes constant memory.

use jaq_json::{Map, Rc, Val};

use super::number;

/// How many arrays, objects and pending keys may be open at once.
const MAX_DEPTH: usize = 10_000;

/// The size the window starts with.
const WINDOW: usize = 1 << 16;

/// jq reads a line in pieces of this size, and counts a line when it has
/// read its last piece.
const PIECE: u64 = 4091;

/// Starts a text in a JSON text sequence.
const RS: u8 = 0x1e;

const AT_EOF: &str = " at EOF";

const BOM: [u8; 3] = [0xef, 0xbb, 0xbf];

/// The texts a [`Reader`] reads, one after another.
pub trait Source {
    /// Reads some bytes of the current text into `buf`; 0 at its end. A text
    /// that cannot be read further ends there: saying so is up to the
    /// source.
    fn read(&mut self, buf: &mut [u8]) -> usize;

    /// Goes to the next text. `false` when there is none, for good or for
    /// now ([`Reader::resume`]).
    fn advance(&mut self) -> bool;

    /// Whether [`advance`](Self::advance) said `false` for now only.
    fn pauses(&self) -> bool {
        false
    }
}

/// No text besides the one the window was filled with.
struct Nothing;

impl Source for Nothing {
    fn read(&mut self, _: &mut [u8]) -> usize {
        0
    }

    fn advance(&mut self) -> bool {
        false
    }
}

/// How the text is read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mode {
    /// Values come as events: `[path, leaf]`, and `[path]` where an array or
    /// object ends.
    pub stream: bool,
    /// With `stream`: an error comes as the value `[message, path]`.
    pub stream_errors: bool,
    /// The text is a JSON text sequence: values follow an RS character, and
    /// after an error reading goes on at the next one.
    pub seq: bool,
}

/// Reads the values of a [`Source`].
pub struct Reader<S> {
    source: S,
    mode: Mode,
    window: Vec<u8>,
    /// What is read and not consumed: `window[pos..end]`.
    pos: usize,
    end: usize,
    /// The offset of `window[0]` in all of the text.
    base: u64,
    /// The current text has been read to its end, or none was begun.
    text_done: bool,
    /// There is no further text.
    done: bool,
    bom_checked: bool,
    waiting_for_rs: bool,
    /// The source had an end that was none.
    resumed: bool,
    last_was_space: bool,

    // The place an error is at.
    line: u64,
    line_start: u64,
    // The lines of the current text.
    text_lines: u64,
    piece_start: u64,

    build: Build,
    events: Events,
}

/// What the text amounts to so far, read as values.
#[derive(Default)]
struct Build {
    next: Option<Val>,
    frames: Vec<Frame>,
    /// The elements of the open arrays, the keys and values of the open
    /// objects.
    values: Vec<Val>,
    /// Keys whose value has not come yet.
    keys: usize,
}

struct Frame {
    kind: Kind,
    /// Where its elements begin in `values`.
    start: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Array,
    Object,
    /// An object after a key and its colon.
    Entry,
}

/// What the text amounts to so far, read as events.
#[derive(Default)]
struct Events {
    next: Option<Val>,
    path: Vec<Val>,
    last: Last,
    output: Option<Val>,
    /// The end of an array or object, due after `output`.
    closing: Option<Val>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Last {
    #[default]
    None,
    OpenArray,
    OpenObject,
    Colon,
    Comma,
    Value,
}

enum Fill {
    More,
    /// The current text is at its end.
    TextEnd,
    /// There is no further text.
    End,
}

/// What a string token ended with.
enum StringEnd {
    Quote { len: usize, plain: bool },
    Rs { len: usize },
    End,
}

type Fault = &'static str;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Literal,
    Space,
    Structure,
    Quote,
}

const CLASS: [Class; 256] = {
    let mut table = [Class::Literal; 256];
    table[b' ' as usize] = Class::Space;
    table[b'\t' as usize] = Class::Space;
    table[b'\r' as usize] = Class::Space;
    table[b'\n' as usize] = Class::Space;
    table[b'"' as usize] = Class::Quote;
    table[b'[' as usize] = Class::Structure;
    table[b']' as usize] = Class::Structure;
    table[b'{' as usize] = Class::Structure;
    table[b'}' as usize] = Class::Structure;
    table[b':' as usize] = Class::Structure;
    table[b',' as usize] = Class::Structure;
    table
};

/// The one value `text` is, or what is wrong with it in the words of
/// `fromjson`.
///
/// # Errors
///
/// When `text` is not JSON, is empty or has more than one value.
pub fn parse(text: &[u8]) -> Result<Val, String> {
    let mut reader = Reader::new(Nothing, Mode::default());
    reader.window = text.to_vec();
    reader.end = text.len();
    let value = match reader.next_value() {
        None => Err("Expected JSON value".to_owned()),
        Some(Err(message)) => Err(message),
        Some(Ok(value)) => match reader.next_value() {
            None => Ok(value),
            Some(Ok(_)) => Err("Unexpected extra JSON values".to_owned()),
            Some(Err(message)) => Err(message),
        },
    };
    value.map_err(|message| {
        format!(
            "{message} (while parsing '{}')",
            String::from_utf8_lossy(text)
        )
    })
}

/// An array of all the values in `text`.
///
/// # Errors
///
/// When there is something else in it.
pub fn parse_all(text: &[u8]) -> Result<Val, String> {
    let mut reader = Reader::new(Nothing, Mode::default());
    reader.window = text.to_vec();
    reader.end = text.len();
    std::iter::from_fn(|| reader.next_value()).collect()
}

/// The value `text` begins with, and what follows it.
pub(super) fn first(text: &[u8]) -> Option<(Val, &[u8])> {
    let mut reader = Reader::new(Nothing, Mode::default());
    reader.window = text.to_vec();
    reader.end = text.len();
    let value = reader.next_value()?.ok()?;
    Some((value, &text[reader.pos..]))
}

/// A string value of `bytes`, whatever is not UTF-8 in them replaced.
#[must_use]
pub fn string(bytes: &[u8]) -> Val {
    if bytes.is_ascii() || std::str::from_utf8(bytes).is_ok() {
        Val::utf8_str(bytes.to_vec())
    } else {
        Val::utf8_str(repair(bytes))
    }
}

/// The text of `bytes`, whatever is not UTF-8 in them replaced as jq does it.
#[must_use]
pub fn text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => String::from_utf8_lossy(&repair(bytes)).into_owned(),
    }
}

/// `bytes` with U+FFFD for whatever is not UTF-8. A surrogate, an overlong
/// form and a code point past the last one are one mistake each, not one for
/// every byte.
fn repair(mut bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 8);
    loop {
        let valid = match std::str::from_utf8(bytes) {
            Ok(_) => bytes.len(),
            Err(e) => e.valid_up_to(),
        };
        out.extend_from_slice(&bytes[..valid]);
        bytes = &bytes[valid..];
        let len = match bytes.first() {
            None => return out,
            Some(0xc2..=0xdf) => 2,
            Some(0xe0..=0xef) => 3,
            Some(0xf0..=0xf4) => 4,
            Some(_) => 1,
        };
        let len = if len > bytes.len() {
            // Whatever is left was to be one character.
            bytes.len()
        } else {
            let following = bytes[1..len].iter();
            1 + following.take_while(|&&c| c & 0xc0 == 0x80).count()
        };
        out.extend_from_slice("\u{fffd}".as_bytes());
        bytes = &bytes[len..];
    }
}

impl<S: Source> Reader<S> {
    /// A reader at the beginning of `source`.
    pub fn new(source: S, mode: Mode) -> Self {
        Self {
            source,
            mode,
            window: Vec::new(),
            pos: 0,
            end: 0,
            base: 0,
            text_done: true,
            done: false,
            bom_checked: false,
            waiting_for_rs: mode.seq,
            resumed: false,
            last_was_space: false,
            line: 1,
            line_start: 0,
            text_lines: 0,
            piece_start: 0,
            build: Build::default(),
            events: Events::default(),
        }
    }

    /// The source.
    pub fn source(&self) -> &S {
        &self.source
    }

    /// The source, to change it.
    pub fn source_mut(&mut self) -> &mut S {
        &mut self.source
    }

    /// Goes on after the end, when the source has got more.
    pub fn resume(&mut self) {
        self.done = false;
        self.resumed = true;
    }

    /// The next value, `None` at the end. After an error the rest of the
    /// line is left out, and reading goes on behind it; in a sequence nothing
    /// is left out.
    pub fn next_value(&mut self) -> Option<Result<Val, String>> {
        if self.done {
            return None;
        }
        if !self.bom_checked && !self.skip_bom() {
            if !self.mode.seq {
                self.done = true;
                return Some(Err("Malformed BOM".to_owned()));
            }
            // jq drops the beginning of a mark, and no longer waits.
            self.waiting_for_rs = self.peek().is_none();
        }
        if self.mode.stream
            && let Some(event) = self.events.take()
        {
            return Some(Ok(event));
        }
        loop {
            match self.step() {
                Ok(None) => {}
                Ok(Some(value)) => return Some(Ok(value)),
                Err(Stop::Fault(fault)) => {
                    let at_rs = self.pos > 0 && self.window[self.pos - 1] == RS;
                    let resync = self.mode.seq && !at_rs;
                    let suffix = if resync { " (need RS to resync)" } else { "" };
                    let error = self.fault(fault, "", suffix);
                    // With `--seq` jq says that it waits for the next RS, and
                    // goes on at once.
                    if !self.mode.seq {
                        self.skip_piece();
                    }
                    return Some(error);
                }
                Err(Stop::FaultAtEnd(fault)) => {
                    self.done = true;
                    return Some(self.fault(fault, AT_EOF, ""));
                }
                Err(Stop::End) => {
                    self.done = true;
                    return self.finish();
                }
            }
        }
    }

    /// The next line without its line break, `None` at the end. A last line
    /// without one goes on in the next text.
    pub fn next_line(&mut self) -> Option<Val> {
        let mut len = 0;
        loop {
            let unread = &self.window[self.pos..self.end];
            if let Some(at) = unread[len..].iter().position(|&c| c == b'\n') {
                len += at;
                let line = string(&unread[..len]);
                self.pos += len + 1;
                self.new_line();
                return Some(line);
            }
            len = unread.len();
            if matches!(self.fill(), Fill::End) {
                self.done = true;
                let rest = string(&self.window[self.pos..self.end]);
                self.pos = self.end;
                return (len > 0).then_some(rest);
            }
        }
    }

    /// Everything that is left, as one string.
    pub fn rest(&mut self) -> Val {
        while !matches!(self.fill(), Fill::End) {}
        self.done = true;
        let unread = &self.window[self.pos..self.end];
        let text = string(unread);
        self.text_lines += unread.iter().filter(|&&c| c == b'\n').count() as u64;
        self.pos = self.end;
        text
    }

    /// How many lines of the current text jq would have read by now: it
    /// reads a line whole before it looks at it.
    pub fn line_number(&mut self) -> u64 {
        let within = self.consumed().saturating_sub(self.piece_start) % PIECE;
        if within == 0 {
            return self.text_lines;
        }
        let wanted = usize::try_from(PIECE - within).unwrap_or(0);
        loop {
            let unread = &self.window[self.pos..self.end];
            let piece = &unread[..wanted.min(unread.len())];
            if piece.contains(&b'\n') {
                return self.text_lines + 1;
            }
            if piece.len() == wanted || self.text_done || !matches!(self.fill(), Fill::More) {
                return self.text_lines;
            }
        }
    }

    fn consumed(&self) -> u64 {
        self.base + self.pos as u64
    }

    /// Reads more behind what is unread. Offsets from `pos` stay valid, the
    /// window may move.
    fn fill(&mut self) -> Fill {
        if self.text_done {
            if !self.source.advance() {
                return Fill::End;
            }
            self.text_done = false;
            self.text_lines = 0;
            self.piece_start = self.base + self.end as u64;
        }
        if self.end == self.window.len() {
            if self.pos > 0 {
                self.window.copy_within(self.pos..self.end, 0);
                self.base += self.pos as u64;
                self.end -= self.pos;
                self.pos = 0;
            }
            if self.end * 2 > self.window.len() || self.window.is_empty() {
                let size = (self.window.len() * 2).max(WINDOW);
                self.window.resize(size, 0);
            }
        }
        match self.source.read(&mut self.window[self.end..]) {
            0 => {
                self.text_done = true;
                Fill::TextEnd
            }
            n => {
                self.end += n;
                Fill::More
            }
        }
    }

    /// The next character, not consumed.
    fn peek(&mut self) -> Option<u8> {
        while self.pos == self.end {
            if matches!(self.fill(), Fill::End) {
                return None;
            }
        }
        Some(self.window[self.pos])
    }

    /// Notes that the character just consumed was a line break.
    fn new_line(&mut self) {
        self.line += 1;
        self.line_start = self.consumed();
        self.text_lines += 1;
        self.piece_start = self.line_start;
    }

    /// Notes the line breaks in the next `len` characters and consumes them.
    fn consume(&mut self, len: usize) {
        let from = self.consumed();
        for i in 0..len {
            if self.window[self.pos + i] == b'\n' {
                self.line += 1;
                self.line_start = from + i as u64 + 1;
                self.text_lines += 1;
                self.piece_start = self.line_start;
            }
        }
        self.pos += len;
    }

    /// Whether the text begins with a byte order mark or none at all.
    fn skip_bom(&mut self) -> bool {
        self.bom_checked = true;
        if self.peek() != Some(BOM[0]) {
            return true;
        }
        while self.end - self.pos < BOM.len() && matches!(self.fill(), Fill::More) {}
        let unread = &self.window[self.pos..self.end];
        let same = unread.iter().zip(&BOM).take_while(|(a, b)| a == b).count();
        self.pos += same;
        self.line_start += same as u64;
        same == BOM.len()
    }

    /// Leaves the rest of the line out, as far as jq has read it.
    fn skip_piece(&mut self) {
        let from = self.consumed();
        let within = from.saturating_sub(self.piece_start) % PIECE;
        if within == 0 {
            return;
        }
        let mut wanted = usize::try_from(PIECE - within).unwrap_or(0);
        while wanted > 0 {
            if self.pos == self.end && !matches!(self.fill(), Fill::More) {
                break;
            }
            let c = self.window[self.pos];
            self.pos += 1;
            wanted -= 1;
            if c == b'\n' {
                self.text_lines += 1;
                self.piece_start = self.consumed();
                break;
            }
        }
        self.line_start += self.consumed() - from;
    }

    fn fault(&mut self, message: &str, eof: &str, suffix: &str) -> Result<Val, String> {
        let column = self.consumed() - self.line_start;
        let message = format!(
            "{message}{eof} at line {}, column {column}{suffix}",
            self.line
        );
        let path = std::mem::take(&mut self.events).path;
        self.build.reset();
        if self.mode.stream && self.mode.stream_errors {
            Ok(array(vec![Val::from(message), array(path)]))
        } else {
            Err(message)
        }
    }

    fn finish(&mut self) -> Option<Result<Val, String>> {
        // Texts for another reader are no sequence without an RS.
        let elsewhere = self.source.pauses() || (self.resumed && self.consumed() == 0);
        if self.waiting_for_rs && !elsewhere {
            return Some(self.fault("Unfinished abandoned text", AT_EOF, ""));
        }
        if !self.build.frames.is_empty() || !self.events.path.is_empty() {
            return Some(self.fault("Unfinished JSON term", AT_EOF, ""));
        }
        None
    }

    fn put(&mut self, v: Val) -> Result<(), Fault> {
        if self.mode.stream {
            self.events.put(v)
        } else if self.build.next.is_some() {
            Err("Expected separator between values")
        } else {
            self.build.next = Some(v);
            Ok(())
        }
    }

    fn token(&mut self, c: u8) -> Result<(), Fault> {
        if self.mode.stream {
            self.events.token(c)
        } else {
            self.build.token(c)
        }
    }

    fn take(&mut self) -> Option<Val> {
        if self.mode.stream {
            self.events.take()
        } else if self.build.frames.is_empty() {
            self.build.next.take()
        } else {
            None
        }
    }

    /// Reads one token, and gives the value it completes.
    fn step(&mut self) -> Result<Option<Val>, Stop> {
        let c = self.peek().ok_or(Stop::End)?;
        if self.mode.seq {
            if self.waiting_for_rs {
                self.consume(1);
                self.waiting_for_rs = c != RS;
                return Ok(None);
            }
            if c == RS {
                return self.next_text();
            }
        }
        match CLASS[usize::from(c)] {
            Class::Space => {
                while self.pos < self.end {
                    let c = self.window[self.pos];
                    if CLASS[usize::from(c)] != Class::Space {
                        break;
                    }
                    self.pos += 1;
                    if c == b'\n' {
                        self.new_line();
                    }
                }
                self.last_was_space = true;
                Ok(None)
            }
            Class::Structure => {
                self.pos += 1;
                self.last_was_space = false;
                self.token(c)?;
                Ok(self.take())
            }
            Class::Quote => {
                self.last_was_space = false;
                self.string()
            }
            Class::Literal => {
                self.last_was_space = false;
                self.literal()
            }
        }
    }

    /// Consumes an RS and what it cuts off.
    fn next_text(&mut self) -> Result<Option<Val>, Stop> {
        self.consume(1);
        let truncated = if self.mode.stream {
            !self.events.path.is_empty()
        } else {
            !self.last_was_space && !self.build.frames.is_empty()
        };
        if truncated {
            return Err(Stop::Fault("Truncated value"));
        }
        self.build.reset();
        self.events = Events::default();
        Ok(None)
    }

    fn literal(&mut self) -> Result<Option<Val>, Stop> {
        let seq = self.mode.seq;
        let mut len = 0;
        let next = loop {
            let unread = &self.window[self.pos..self.end];
            let more = unread[len..]
                .iter()
                .position(|&c| CLASS[usize::from(c)] != Class::Literal || (seq && c == RS));
            if let Some(more) = more {
                len += more;
                break Some(unread[len]);
            }
            len = unread.len();
            match self.fill() {
                Fill::More => {}
                Fill::TextEnd | Fill::End => break None,
            }
        };
        let value = literal(&self.window[self.pos..self.pos + len]);
        self.pos += len;

        if next == Some(RS) && seq && !self.mode.stream {
            self.consume(1);
            let number = matches!(value, Ok(Val::Num(_))) && self.build.frames.is_empty();
            return Err(Stop::Fault(if number {
                "Potentially truncated top-level numeric value"
            } else {
                "Truncated value"
            }));
        }
        let number = matches!(value, Ok(Val::Num(_)));
        if let Err(fault) = value.and_then(|v| self.put(v)) {
            // jq looks at a literal when it sees what follows.
            if next.is_some() {
                self.consume(1);
            } else if self.at_end() {
                return Err(Stop::FaultAtEnd(fault));
            }
            return Err(Stop::Fault(fault));
        }
        let done = self.take();
        match next {
            Some(c) if CLASS[usize::from(c)] == Class::Structure && done.is_some() => {
                self.pos += 1;
                self.token(c)?;
            }
            None if seq && !self.mode.stream && number && done.is_some() && self.at_end() => {
                return Err(Stop::FaultAtEnd(
                    "Potentially truncated top-level numeric value",
                ));
            }
            _ => {}
        }
        Ok(done)
    }

    /// Whether there is nothing left in this text and in no further one.
    fn at_end(&mut self) -> bool {
        self.peek().is_none()
    }

    fn string(&mut self) -> Result<Option<Val>, Stop> {
        let (text, len, broken) = match self.scan_string() {
            StringEnd::Quote { len, plain: true } => {
                let token = &self.window[self.pos + 1..self.pos + 1 + len];
                (Ok(string(token)), len, false)
            }
            StringEnd::Quote { len, plain: false } => {
                let token = &self.window[self.pos + 1..self.pos + 1 + len];
                (unescape(token).map(|text| string(&text)), len, true)
            }
            StringEnd::Rs { len } => {
                self.consume(len + 2);
                return Err(Stop::Fault("Truncated value"));
            }
            StringEnd::End => {
                self.consume(self.end - self.pos);
                return Err(Stop::FaultAtEnd("Unfinished string"));
            }
        };
        if broken {
            self.consume(len + 2);
        } else {
            self.pos += len + 2;
        }
        let text = text?;
        self.put(text)?;
        Ok(self.take())
    }

    /// Finds the end of the string that begins at `pos`.
    fn scan_string(&mut self) -> StringEnd {
        // From `pos`, the quote included.
        let mut at = 1;
        let mut plain = true;
        loop {
            let unread = &self.window[self.pos..self.end];
            while let Some(found) = special(&unread[at.min(unread.len())..]) {
                at += found;
                match unread[at] {
                    b'"' => return StringEnd::Quote { len: at - 1, plain },
                    b'\\' => {
                        plain = false;
                        at += 2;
                    }
                    RS if self.mode.seq => return StringEnd::Rs { len: at - 1 },
                    _ => {
                        plain = false;
                        at += 1;
                    }
                }
                if at >= unread.len() {
                    break;
                }
            }
            at = at.max(self.end - self.pos);
            if matches!(self.fill(), Fill::End) {
                return StringEnd::End;
            }
        }
    }
}

enum Stop {
    Fault(Fault),
    /// Found when the text was over.
    FaultAtEnd(Fault),
    End,
}

impl From<Fault> for Stop {
    fn from(fault: Fault) -> Self {
        Self::Fault(fault)
    }
}

/// Where the first quote, backslash or control character is.
fn special(text: &[u8]) -> Option<usize> {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let hits = |word: u64, c: u8| {
        let x = word ^ (ONES * u64::from(c));
        x.wrapping_sub(ONES) & !x & HIGH
    };
    let (words, rest) = text.as_chunks::<8>();
    for (i, word) in words.iter().enumerate() {
        let word = u64::from_le_bytes(*word);
        let control = word.wrapping_sub(ONES * 0x20) & !word & HIGH;
        let found = hits(word, b'"') | hits(word, b'\\') | control;
        if found != 0 {
            return Some(i * 8 + found.trailing_zeros() as usize / 8);
        }
    }
    rest.iter()
        .position(|&c| c < 0x20 || c == b'"' || c == b'\\')
        .map(|i| words.len() * 8 + i)
}

fn literal(token: &[u8]) -> Result<Val, Fault> {
    let (word, value) = match token {
        [b't', ..] => (&b"true"[..], Val::Bool(true)),
        [b'f', ..] => (&b"false"[..], Val::Bool(false)),
        [b'n', b'u', ..] => (&b"null"[..], Val::Null),
        [b'\'', ..] => return Err("Invalid string literal; expected \", but got '"),
        _ => return number::literal(token).ok_or("Invalid numeric literal"),
    };
    if token == word {
        Ok(value)
    } else {
        Err("Invalid literal")
    }
}

/// The text between the quotes, its escapes resolved.
fn unescape(token: &[u8]) -> Result<Vec<u8>, Fault> {
    let mut out = Vec::with_capacity(token.len());
    let mut rest = token;
    loop {
        let Some(at) = special(rest) else {
            out.extend_from_slice(rest);
            return Ok(out);
        };
        out.extend_from_slice(&rest[..at]);
        if rest[at] != b'\\' {
            return Err(
                "Invalid string: control characters from U+0000 through U+001F must be escaped",
            );
        }
        rest = &rest[at + 1..];
        let (&c, after) = rest
            .split_first()
            .ok_or("Expected escape character at end of string")?;
        rest = after;
        out.push(match c {
            b'\\' | b'"' | b'/' => c,
            b'b' => 0x08,
            b'f' => 0x0c,
            b't' => b'\t',
            b'n' => b'\n',
            b'r' => b'\r',
            b'u' => {
                let (c, after) = unicode(rest)?;
                rest = after;
                out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                continue;
            }
            _ => return Err("Invalid escape"),
        });
    }
}

/// The character of `XXXX` or `XXXX\uXXXX`, and what follows it.
fn unicode(text: &[u8]) -> Result<(char, &[u8]), Fault> {
    const PAIR: Fault = "Invalid \\uXXXX\\uXXXX surrogate pair escape";
    let (hex, rest) = text
        .split_first_chunk::<4>()
        .ok_or("Invalid \\uXXXX escape")?;
    let unit = hex4(*hex).ok_or("Invalid characters in \\uXXXX escape")?;
    if !(0xd800..0xdc00).contains(&unit) {
        // Half a pair alone is no character.
        return Ok((char::from_u32(unit).unwrap_or('\u{fffd}'), rest));
    }
    let (pair, rest) = rest.split_first_chunk::<6>().ok_or(PAIR)?;
    let [b'\\', b'u', hex @ ..] = pair else {
        return Err(PAIR);
    };
    let low = hex4(*hex)
        .filter(|low| (0xdc00..0xe000).contains(low))
        .ok_or(PAIR)?;
    let c = 0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00);
    Ok((char::from_u32(c).unwrap_or('\u{fffd}'), rest))
}

fn hex4(hex: [u8; 4]) -> Option<u32> {
    hex.iter()
        .try_fold(0, |n, &c| Some(n * 16 + char::from(c).to_digit(16)?))
}

fn array(items: Vec<Val>) -> Val {
    Val::Arr(Rc::new(items))
}

impl Build {
    fn reset(&mut self) {
        self.next = None;
        self.frames.clear();
        self.values.clear();
        self.keys = 0;
    }

    fn token(&mut self, c: u8) -> Result<(), Fault> {
        match c {
            b'[' => self.open(Kind::Array),
            b'{' => self.open(Kind::Object),
            b':' => {
                let next = self.next.take().ok_or("Expected string key before ':'")?;
                let frame = self
                    .frames
                    .last_mut()
                    .filter(|frame| frame.kind == Kind::Object)
                    .ok_or("':' not as part of an object")?;
                if !matches!(next, Val::TStr(_)) {
                    return Err("Object keys must be strings");
                }
                frame.kind = Kind::Entry;
                self.keys += 1;
                self.values.push(next);
                Ok(())
            }
            b',' => {
                let next = self.next.take().ok_or("Expected value before ','")?;
                let frame = self
                    .frames
                    .last_mut()
                    .ok_or("',' not as part of an object or array")?;
                match frame.kind {
                    Kind::Array => {}
                    Kind::Entry => {
                        frame.kind = Kind::Object;
                        self.keys -= 1;
                    }
                    Kind::Object => return Err("Objects must consist of key:value pairs"),
                }
                self.values.push(next);
                Ok(())
            }
            b']' => {
                let frame = self
                    .frames
                    .pop_if(|frame| frame.kind == Kind::Array)
                    .ok_or("Unmatched ']'")?;
                if let Some(next) = self.next.take() {
                    self.values.push(next);
                } else if self.values.len() > frame.start {
                    return Err("Expected another array element");
                }
                // Exactly as big as it has to be.
                let items: Vec<Val> = self.values.drain(frame.start..).collect();
                self.next = Some(array(items));
                Ok(())
            }
            _ => self.close_object(),
        }
    }

    fn open(&mut self, kind: Kind) -> Result<(), Fault> {
        if self.frames.len() + self.keys >= MAX_DEPTH {
            return Err("Exceeds depth limit for parsing");
        }
        if self.next.is_some() {
            return Err("Expected separator between values");
        }
        self.frames.push(Frame {
            kind,
            start: self.values.len(),
        });
        Ok(())
    }

    fn close_object(&mut self) -> Result<(), Fault> {
        let frame = self.frames.pop().ok_or("Unmatched '}'")?;
        if let Some(next) = self.next.take() {
            if frame.kind != Kind::Entry {
                return Err("Objects must consist of key:value pairs");
            }
            self.keys -= 1;
            self.values.push(next);
        } else if frame.kind != Kind::Object {
            return Err("Unmatched '}'");
        } else if self.values.len() > frame.start {
            return Err("Expected another key-value pair");
        }
        let entries = self.values.drain(frame.start..);
        let mut map = Map::with_capacity_and_hasher(entries.len() / 2, Default::default());
        let mut entries = entries;
        while let (Some(k), Some(v)) = (entries.next(), entries.next()) {
            map.insert(k, v);
        }
        drop(entries);
        self.next = Some(Val::obj(map));
        Ok(())
    }
}

impl Events {
    fn put(&mut self, v: Val) -> Result<(), Fault> {
        if self.next.is_some() || self.last == Last::Value {
            return Err("Expected separator between values");
        }
        self.last = if self.path.is_empty() {
            Last::None
        } else {
            Last::Value
        };
        self.next = Some(v);
        Ok(())
    }

    /// The event that is due.
    fn take(&mut self) -> Option<Val> {
        if self.path.is_empty()
            && let Some(next) = self.next.take()
        {
            return Some(array(vec![array(Vec::new()), next]));
        }
        self.output.take().or_else(|| self.closing.take())
    }

    fn path(&self) -> Val {
        array(self.path.clone())
    }

    fn token(&mut self, c: u8) -> Result<(), Fault> {
        match c {
            b'[' => {
                if self.next.is_some() {
                    return Err("Expected a separator between values");
                }
                if self.last == Last::OpenObject {
                    return Err("Expected string key after '{', not '['");
                }
                if self.last == Last::Comma && !self.in_array() {
                    return Err("Expected string key after ',' in object, not '['");
                }
                self.path.push(Val::from(0_usize));
                self.last = Last::OpenArray;
            }
            b'{' => {
                if self.last == Last::Value {
                    return Err("Expected a separator between values");
                }
                if self.last == Last::OpenObject {
                    return Err("Expected string key after '{', not '{'");
                }
                if self.last == Last::Comma && !self.in_array() {
                    return Err("Expected string key after ',' in object, not '{'");
                }
                // The key is not known yet.
                self.path.push(Val::Null);
                self.last = Last::OpenObject;
            }
            b':' => {
                if self.path.is_empty() || self.in_array() {
                    return Err("':' not as part of an object");
                }
                if self.last == Last::None {
                    return Err("Expected string key before ':'");
                }
                let next = self.next.take().ok_or("Expected string key before ':'")?;
                if !matches!(next, Val::TStr(_)) {
                    return Err("Object keys must be strings");
                }
                if self.last != Last::Value {
                    return Err("':' should follow a key");
                }
                self.last = Last::Colon;
                self.set_key(next);
            }
            b',' => self.comma()?,
            b']' => self.close_array()?,
            _ => self.close_object()?,
        }
        Ok(())
    }

    fn in_array(&self) -> bool {
        matches!(self.path.last(), Some(Val::Num(_)))
    }

    fn set_key(&mut self, key: Val) {
        if let Some(last) = self.path.last_mut() {
            *last = key;
        }
    }

    fn comma(&mut self) -> Result<(), Fault> {
        if self.last != Last::Value {
            return Err("Expected value before ','");
        }
        let after = match self.path.last() {
            None => return Err("',' not as part of an object or array"),
            Some(Val::Num(jaq_json::Num::Int(i))) => Val::from(*i + 1),
            Some(Val::TStr(_)) => Val::Null,
            Some(_) => return Err("Objects must consist of key:value pairs"),
        };
        if let Some(next) = self.next.take() {
            self.output = Some(array(vec![self.path(), next]));
        }
        self.set_key(after);
        self.last = Last::Comma;
        Ok(())
    }

    fn close_array(&mut self) -> Result<(), Fault> {
        if self.path.is_empty() {
            return Err("Unmatched ']' at the top-level");
        }
        if self.last == Last::Comma {
            return Err("Expected another array element");
        }
        if !self.in_array() {
            return Err("Unmatched ']' in the middle of an object");
        }
        self.close(Last::OpenArray, || array(Vec::new()));
        Ok(())
    }

    fn close_object(&mut self) -> Result<(), Fault> {
        if self.path.is_empty() {
            return Err("Unmatched '}' at the top-level");
        }
        if self.last == Last::Comma {
            return Err("Expected another key:value pair");
        }
        if self.in_array() {
            return Err("Unmatched '}' in the middle of an array");
        }
        if self.next.is_some() {
            if !matches!(self.path.last(), Some(Val::TStr(_))) {
                return Err("Objects must consist of key:value pairs");
            }
        } else if self.last == Last::Colon {
            return Err("Missing value in key:value pair");
        }
        self.close(Last::OpenObject, || Val::obj(Map::default()));
        Ok(())
    }

    /// Ends the innermost array or object. An empty one, `last` still being
    /// its opening, is a leaf.
    fn close(&mut self, opening: Last, empty: fn() -> Val) {
        if let Some(next) = self.next.take() {
            self.output = Some(array(vec![self.path(), next]));
            self.closing = Some(array(vec![self.path()]));
        } else if self.last != opening {
            self.output = Some(array(vec![self.path()]));
        }
        self.path.pop();
        if self.last == opening {
            self.output = Some(array(vec![self.path(), empty()]));
        }
        self.last = if self.path.is_empty() {
            Last::None
        } else {
            Last::Value
        };
    }
}

#[cfg(test)]
mod tests {
    use super::super::{on_deep_stack, print::to_json};
    use super::*;

    /// Texts given out a few bytes at a time.
    struct Texts {
        texts: Vec<Vec<u8>>,
        step: usize,
        begun: bool,
    }

    impl Source for Texts {
        fn read(&mut self, buf: &mut [u8]) -> usize {
            let text = &mut self.texts[0];
            let n = self.step.min(text.len()).min(buf.len());
            buf[..n].copy_from_slice(&text[..n]);
            text.drain(..n);
            n
        }

        fn advance(&mut self) -> bool {
            if self.begun && !self.texts.is_empty() {
                self.texts.remove(0);
            }
            self.begun = true;
            !self.texts.is_empty()
        }
    }

    fn reader(texts: &[&str], step: usize, mode: Mode) -> Reader<Texts> {
        let texts = texts.iter().map(|t| t.as_bytes().to_vec()).collect();
        let source = Texts {
            texts,
            step,
            begun: false,
        };
        Reader::new(source, mode)
    }

    fn read(texts: &[&str], mode: Mode) -> Vec<String> {
        let all = |step| {
            let mut reader = reader(texts, step, mode);
            let mut out = Vec::new();
            while let Some(item) = reader.next_value() {
                out.push(match item {
                    Ok(v) => String::from_utf8(to_json(&v)).unwrap(),
                    Err(message) => format!("error: {message}"),
                });
            }
            out
        };
        let whole = all(1 << 20);
        for step in [1, 2, 3, 7] {
            assert_eq!(all(step), whole, "{texts:?} by {step}");
        }
        whole
    }

    #[test]
    fn what_is_not_utf_8_is_one_mark_a_mistake() {
        for (bytes, marks) in [
            (&b"\x80"[..], 1),
            (b"\xc0\x80", 2),
            (b"\xe9\x65z", 1),
            (b"\x9e\xe9\x65", 2),
            // A surrogate, and a character that is cut off.
            (b"\xed\xa0\x80\xf0\x9f\x98", 2),
            (b"\xf4\xbf\xbf\xbf", 1),
        ] {
            let Val::TStr(text) = string(bytes) else {
                panic!("no string");
            };
            let text = String::from_utf8(text.to_vec()).unwrap();
            assert_eq!(text.matches('\u{fffd}').count(), marks, "{bytes:x?}");
        }
    }

    #[test]
    fn the_last_number_of_a_sequence() {
        let seq = Mode {
            seq: true,
            ..Mode::default()
        };
        let stream = Mode {
            stream: true,
            ..seq
        };
        let error =
            "error: Potentially truncated top-level numeric value at EOF at line 1, column 2";
        assert_eq!(read(&["\x1e1"], seq), [error]);
        assert_eq!(read(&["\x1e1"], stream), ["[[],1]"]);
    }

    #[test]
    fn behind_a_broken_mark_no_rs_is_waited_for() {
        for step in [1, 100] {
            let source = Texts {
                texts: vec![b"\xef\xbb1 2\n".to_vec()],
                step,
                begun: false,
            };
            let mode = Mode {
                seq: true,
                ..Mode::default()
            };
            let mut reader = Reader::new(source, mode);
            let values: Vec<_> = std::iter::from_fn(|| reader.next_value()).collect();
            assert_eq!(values, [Ok(Val::from(1_usize)), Ok(Val::from(2_usize))]);
        }
    }

    #[test]
    fn values_follow_one_another() {
        let text =
            "1 \"a\\u00e9\\ud83d\\ude00\"[1,{\"a\":null}]true\n{\"b\":[],\"a\":1,\"b\":2} nan";
        assert_eq!(
            read(&[text], Mode::default()),
            [
                "1",
                "\"aé😀\"",
                "[1,{\"a\":null}]",
                "true",
                "{\"b\":2,\"a\":1}",
                "null"
            ]
        );
        assert!(read(&[""], Mode::default()).is_empty());
        assert_eq!(read(&["\u{feff}1"], Mode::default()), ["1"]);
    }

    #[test]
    fn a_token_ends_with_its_text_and_a_value_does_not() {
        assert_eq!(read(&["1", "2"], Mode::default()), ["1", "2"]);
        assert_eq!(read(&["[1,", "2]"], Mode::default()), ["[1,2]"]);
    }

    #[test]
    fn errors_say_what_and_where() {
        for (text, expected) in [
            (
                "[1 2]",
                "Expected separator between values at line 1, column 5",
            ),
            (
                "{\"a\" 1}",
                "Expected separator between values at line 1, column 7",
            ),
            (
                "{\"a\"}",
                "Objects must consist of key:value pairs at line 1, column 5",
            ),
            ("{1:2}", "Object keys must be strings at line 1, column 3"),
            ("[1,]", "Expected another array element at line 1, column 4"),
            (
                "{\"a\":1,}",
                "Expected another key-value pair at line 1, column 8",
            ),
            ("[:", "Expected string key before ':' at line 1, column 2"),
            ("1]", "Unmatched ']' at line 1, column 2"),
            ("}", "Unmatched '}' at line 1, column 1"),
            (",", "Expected value before ',' at line 1, column 1"),
            ("truth ", "Invalid literal at line 1, column 6"),
            ("\nabc\n", "Invalid numeric literal at line 3, column 0"),
            (
                "'a' ",
                "Invalid string literal; expected \", but got ' at line 1, column 4",
            ),
            ("\"\\x\"", "Invalid escape at line 1, column 4"),
            ("\"\\u12\"", "Invalid \\uXXXX escape at line 1, column 6"),
            (
                "\"\\u12xy\"",
                "Invalid characters in \\uXXXX escape at line 1, column 8",
            ),
            (
                "\"\\ud800\"",
                "Invalid \\uXXXX\\uXXXX surrogate pair escape at line 1, column 8",
            ),
            (
                "\"a\nb\"",
                "Invalid string: control characters from U+0000 through U+001F must be escaped at line 2, column 2",
            ),
            ("[1", "Unfinished JSON term at EOF at line 1, column 2"),
            ("\"abc", "Unfinished string at EOF at line 1, column 4"),
            ("abc", "Invalid numeric literal at EOF at line 1, column 3"),
        ] {
            assert_eq!(
                read(&[text], Mode::default()),
                [format!("error: {expected}")],
                "{text}"
            );
        }
    }

    #[test]
    fn reading_goes_on_on_the_line_after_an_error() {
        assert_eq!(
            read(&["1 [1 2] 3\n4 5\n"], Mode::default()),
            [
                "1",
                "error: Expected separator between values at line 1, column 7",
                "4",
                "5"
            ]
        );
    }

    #[test]
    fn nesting_is_limited() {
        let deep = |n: usize| "[".repeat(n) + &"]".repeat(n);
        let message = on_deep_stack(|| {
            assert!(parse(deep(MAX_DEPTH).as_bytes()).is_ok());
            parse(deep(MAX_DEPTH + 1).as_bytes()).unwrap_err()
        })
        .unwrap();
        assert!(
            message.starts_with("Exceeds depth limit for parsing at line 1, column 10001 "),
            "{}",
            &message[..80]
        );
    }

    #[test]
    fn one_value_is_parsed() {
        assert_eq!(parse(b" [1] ").map(|v| to_json(&v)), Ok(b"[1]".to_vec()));
        assert_eq!(
            parse(b"").unwrap_err(),
            "Expected JSON value (while parsing '')"
        );
        assert_eq!(
            parse(b"1 2").unwrap_err(),
            "Unexpected extra JSON values (while parsing '1 2')"
        );
    }

    #[test]
    fn events() {
        let stream = Mode {
            stream: true,
            ..Mode::default()
        };
        assert_eq!(
            read(&["{\"a\":[1,{\"b\":2}],\"c\":[]} 3 []"], stream),
            [
                "[[\"a\",0],1]",
                "[[\"a\",1,\"b\"],2]",
                "[[\"a\",1,\"b\"]]",
                "[[\"a\",1]]",
                "[[\"c\"],[]]",
                "[[\"c\"]]",
                "[[],3]",
                "[[],[]]"
            ]
        );
        assert_eq!(
            read(&["[1,}"], stream),
            [
                "[[0],1]",
                "error: Expected another key:value pair at line 1, column 4"
            ]
        );
        let errors = Mode {
            stream_errors: true,
            ..stream
        };
        assert_eq!(
            read(&["[1,}"], errors),
            [
                "[[0],1]",
                "[\"Expected another key:value pair at line 1, column 4\",[1]]"
            ]
        );
    }

    #[test]
    fn a_text_sequence() {
        let seq = Mode {
            seq: true,
            ..Mode::default()
        };
        assert_eq!(read(&["\u{1e}1\n\u{1e}[2]\n"], seq), ["1", "[2]"]);
        assert_eq!(
            read(&["\u{1e}[1\u{1e}2\n"], seq),
            ["error: Truncated value at line 1, column 4", "2"]
        );
        // After a mistake it goes on at once, not at the next RS.
        assert_eq!(
            read(&["\u{1e}[1,}\n[2]\n"], seq),
            [
                "error: Unmatched '}' at line 1, column 5 (need RS to resync)",
                "[2]"
            ]
        );
        assert_eq!(
            read(&["1\n"], seq),
            ["error: Unfinished abandoned text at EOF at line 2, column 0"]
        );
    }

    #[test]
    fn lines_are_counted_as_they_are_read() {
        let mut reader = reader(&["{}\n1\n2", "3\n"], 1 << 20, Mode::default());
        let mut seen = Vec::new();
        while let Some(Ok(v)) = reader.next_value() {
            seen.push((
                String::from_utf8(to_json(&v)).unwrap(),
                reader.line_number(),
            ));
        }
        let expected = [("{}", 1), ("1", 2), ("2", 2), ("3", 1)];
        assert_eq!(seen, expected.map(|(v, n)| (v.to_owned(), n)));
    }

    #[test]
    fn raw_lines_and_raw_text() {
        let raw = |texts| {
            let mut reader = reader(texts, 2, Mode::default());
            let mut out = Vec::new();
            while let Some(line) = reader.next_line() {
                out.push(String::from_utf8(to_json(&line)).unwrap());
            }
            out
        };
        assert_eq!(raw(&["a\n\nb", "c\n"]), ["\"a\"", "\"\"", "\"bc\""]);
        let mut whole = reader(&["a\nb", "c\n"], 2, Mode::default());
        assert_eq!(to_json(&whole.rest()), b"\"a\\nbc\\n\"");
    }
}
