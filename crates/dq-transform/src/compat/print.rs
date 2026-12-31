//! Values as jq prints them.

use jaq_json::{Map, Num, Val};

use super::number;

/// Below this level jq prints a placeholder instead of the value.
const MAX_DEPTH: usize = 10_000;

/// What stands for a value nested too deep.
const TOO_DEEP: &[u8] = b"<skipped: too deep>";

const RESET: &[u8] = b"\x1b[0m";

/// How much is printed before [`Printer::write`] hands it on.
const PAGE: usize = 1 << 16;

/// What a line of a pretty-printed value is indented with, per level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indent {
    /// No line breaks at all.
    Compact,
    /// So many spaces.
    Spaces(usize),
    /// One tab.
    Tab,
}

/// The escape sequences each kind of value is printed in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Colors([Vec<u8>; 8]);

const NULL: usize = 0;
const FALSE: usize = 1;
const TRUE: usize = 2;
const NUMBER: usize = 3;
const STRING: usize = 4;
const ARRAY: usize = 5;
const OBJECT: usize = 6;
const FIELD: usize = 7;

impl Default for Colors {
    fn default() -> Self {
        let color = |code: &str| format!("\x1b[{code}m").into_bytes();
        Self([
            color("0;90"),
            color("0;39"),
            color("0;39"),
            color("0;39"),
            color("0;32"),
            color("1;39"),
            color("1;39"),
            color("1;34"),
        ])
    }
}

impl Colors {
    /// jq's colours with those of `spec` (the value of `JQ_COLORS`) in
    /// place of the first ones: `null:false:true:numbers:strings:arrays:objects:keys`,
    /// each a list of numbers separated by `;`. An empty last one is left
    /// out.
    ///
    /// `None` when `spec` is not that.
    #[must_use]
    pub fn parse(spec: &str) -> Option<Self> {
        let mut colors = Self::default();
        let mut rest = spec.as_bytes();
        for (i, slot) in colors.0.iter_mut().enumerate() {
            let len = rest
                .iter()
                .take_while(|c| c.is_ascii_digit() || **c == b';')
                .count();
            let (code, after) = rest.split_at(len);
            let last = after.is_empty() || i == FIELD;
            if !(last && code.is_empty()) {
                *slot = [b"\x1b[", code, b"m"].concat();
            }
            if last {
                break;
            }
            rest = after.strip_prefix(b":")?;
        }
        Some(colors)
    }
}

/// Prints values the way the options of a jq call ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Printer {
    /// The layout.
    pub indent: Indent,
    /// Print the keys of every object sorted.
    pub sort_keys: bool,
    /// Escape everything that is not ASCII.
    pub ascii: bool,
    /// Print with colours.
    pub colors: Option<Colors>,
}

impl Default for Printer {
    /// One line, as `tojson` prints.
    fn default() -> Self {
        Self {
            indent: Indent::Compact,
            sort_keys: false,
            ascii: false,
            colors: None,
        }
    }
}

impl Printer {
    /// Prints `v` into `out`. Whenever a page has come together it is given
    /// to `spill`, which may take it: a big value is never all in memory a
    /// second time.
    pub fn write(&self, out: &mut Vec<u8>, v: &Val, spill: &mut dyn FnMut(&mut Vec<u8>)) {
        let mut sheet = Sheet {
            printer: self,
            out,
            spill,
            limit: usize::MAX,
        };
        if let Some(colors) = &self.colors {
            sheet.colored(v, 0, colors);
        } else {
            sheet.plain(v, 0);
        }
    }

    /// Prints `v`, a value too big for a message only as far as `limit`
    /// bytes and a little more.
    pub(super) fn head(&self, v: &Val, limit: usize) -> Vec<u8> {
        let mut out = Vec::new();
        Sheet {
            printer: self,
            out: &mut out,
            spill: &mut |_| {},
            limit,
        }
        .plain(v, 0);
        out
    }

    /// Prints a string with its quotes, in no colour.
    pub fn string(&self, out: &mut Vec<u8>, text: &[u8]) {
        write_string(out, text, self.ascii);
    }
}

/// `v` on one line, as `tojson` and `tostring` have it.
#[must_use]
pub fn to_json(v: &Val) -> Vec<u8> {
    let mut out = Vec::new();
    Printer::default().write(&mut out, v, &mut |_| {});
    out
}

struct Sheet<'a> {
    printer: &'a Printer,
    out: &'a mut Vec<u8>,
    spill: &'a mut dyn FnMut(&mut Vec<u8>),
    limit: usize,
}

impl Sheet<'_> {
    fn plain(&mut self, v: &Val, depth: usize) {
        if depth > MAX_DEPTH {
            self.out.extend_from_slice(TOO_DEEP);
            return;
        }
        match v {
            Val::Null => self.out.extend_from_slice(b"null"),
            Val::Bool(true) => self.out.extend_from_slice(b"true"),
            Val::Bool(false) => self.out.extend_from_slice(b"false"),
            Val::Num(n) => number::write(self.out, n),
            Val::TStr(s) | Val::BStr(s) => write_string(self.out, s, self.printer.ascii),
            Val::Arr(items) if items.is_empty() => self.out.extend_from_slice(b"[]"),
            Val::Arr(items) => {
                self.out.push(b'[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        self.out.push(b',');
                    }
                    if self.turn_page() {
                        return;
                    }
                    self.new_line(depth + 1);
                    self.plain(item, depth + 1);
                }
                self.new_line(depth);
                self.out.push(b']');
            }
            Val::Obj(map) if map.is_empty() => self.out.extend_from_slice(b"{}"),
            Val::Obj(map) => {
                self.out.push(b'{');
                if self.printer.sort_keys {
                    for (i, (k, child)) in sorted(map).into_iter().enumerate() {
                        if self.plain_entry(i, k, child, depth) {
                            return;
                        }
                    }
                } else {
                    for (i, (k, child)) in map.iter().enumerate() {
                        if self.plain_entry(i, k, child, depth) {
                            return;
                        }
                    }
                }
                self.new_line(depth);
                self.out.push(b'}');
            }
        }
    }

    /// Whether the limit is reached and the rest not wanted.
    fn plain_entry(&mut self, i: usize, k: &Val, child: &Val, depth: usize) -> bool {
        if i > 0 {
            self.out.push(b',');
        }
        if self.turn_page() {
            return true;
        }
        self.new_line(depth + 1);
        write_string(self.out, bytes(k), self.printer.ascii);
        self.out.push(b':');
        if self.printer.indent != Indent::Compact {
            self.out.push(b' ');
        }
        self.plain(child, depth + 1);
        false
    }

    fn colored(&mut self, v: &Val, depth: usize, colors: &Colors) {
        let kind = match v {
            Val::Null => NULL,
            Val::Bool(false) => FALSE,
            Val::Bool(true) => TRUE,
            Val::Num(_) => NUMBER,
            Val::TStr(_) | Val::BStr(_) => STRING,
            Val::Arr(_) => ARRAY,
            Val::Obj(_) => OBJECT,
        };
        let color = &colors.0[kind];
        self.out.extend_from_slice(color);
        if depth > MAX_DEPTH {
            self.out.extend_from_slice(TOO_DEEP);
            self.out.extend_from_slice(RESET);
            return;
        }
        match v {
            Val::Num(Num::Float(f)) if f.is_nan() => self.colored(&Val::Null, depth, colors),
            Val::Arr(items) if !items.is_empty() => {
                self.out.push(b'[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        self.out.extend_from_slice(color);
                        self.out.push(b',');
                    }
                    self.out.extend_from_slice(RESET);
                    self.turn_page();
                    self.new_line(depth + 1);
                    self.colored(item, depth + 1, colors);
                }
                self.new_line(depth);
                self.out.extend_from_slice(color);
                self.out.push(b']');
            }
            Val::Obj(map) if !map.is_empty() => {
                self.out.push(b'{');
                let entries: Vec<_> = if self.printer.sort_keys {
                    sorted(map)
                } else {
                    map.iter().collect()
                };
                for (i, (k, child)) in entries.into_iter().enumerate() {
                    if i > 0 {
                        self.out.extend_from_slice(color);
                        self.out.push(b',');
                    }
                    self.out.extend_from_slice(RESET);
                    self.turn_page();
                    self.new_line(depth + 1);
                    self.out.extend_from_slice(&colors.0[FIELD]);
                    write_string(self.out, bytes(k), self.printer.ascii);
                    self.out.extend_from_slice(RESET);
                    self.out.extend_from_slice(color);
                    self.out.push(b':');
                    self.out.extend_from_slice(RESET);
                    if self.printer.indent != Indent::Compact {
                        self.out.push(b' ');
                    }
                    self.colored(child, depth + 1, colors);
                }
                self.new_line(depth);
                self.out.extend_from_slice(color);
                self.out.push(b'}');
            }
            _ => self.plain(v, depth),
        }
        self.out.extend_from_slice(RESET);
    }

    /// Hands a full page on; whether the limit is reached.
    fn turn_page(&mut self) -> bool {
        if self.out.len() >= PAGE {
            (self.spill)(self.out);
        }
        self.out.len() > self.limit
    }

    fn new_line(&mut self, depth: usize) {
        match self.printer.indent {
            Indent::Compact => {}
            Indent::Spaces(n) => {
                self.out.push(b'\n');
                self.out.resize(self.out.len() + n * depth, b' ');
            }
            Indent::Tab => {
                self.out.push(b'\n');
                self.out.resize(self.out.len() + depth, b'\t');
            }
        }
    }
}

/// The entries of an object by the bytes of their keys.
fn sorted(map: &Map) -> Vec<(&Val, &Val)> {
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_by(|a, b| bytes(a.0).cmp(bytes(b.0)));
    entries
}

/// The bytes of a string; nothing for another value.
pub(super) fn bytes(v: &Val) -> &[u8] {
    match v {
        Val::TStr(s) | Val::BStr(s) => s,
        _ => &[],
    }
}

/// The bytes a string cannot hold as they are.
const ESCAPED: [bool; 256] = {
    let mut table = [false; 256];
    let mut c = 0;
    while c < 0x20 {
        table[c] = true;
        c += 1;
    }
    table[b'"' as usize] = true;
    table[b'\\' as usize] = true;
    table[0x7f] = true;
    table
};

fn write_string(out: &mut Vec<u8>, text: &[u8], ascii: bool) {
    out.push(b'"');
    if ascii && !text.is_ascii() {
        for c in String::from_utf8_lossy(text).chars() {
            if c.is_ascii() {
                write_ascii(out, c as u8);
            } else {
                let mut units = [0_u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    write_unicode(out, *unit);
                }
            }
        }
    } else {
        let mut rest = text;
        while let Some(at) = rest.iter().position(|&c| ESCAPED[usize::from(c)]) {
            out.extend_from_slice(&rest[..at]);
            write_ascii(out, rest[at]);
            rest = &rest[at + 1..];
        }
        out.extend_from_slice(rest);
    }
    out.push(b'"');
}

fn write_ascii(out: &mut Vec<u8>, c: u8) {
    let short = match c {
        b'"' | b'\\' => c,
        b'\n' => b'n',
        b'\t' => b't',
        b'\r' => b'r',
        0x08 => b'b',
        0x0c => b'f',
        0x20..=0x7e => {
            out.push(c);
            return;
        }
        _ => {
            write_unicode(out, u16::from(c));
            return;
        }
    };
    out.extend_from_slice(&[b'\\', short]);
}

fn write_unicode(out: &mut Vec<u8>, unit: u16) {
    out.extend_from_slice(b"\\u");
    for shift in [12, 8, 4, 0] {
        out.push(b"0123456789abcdef"[usize::from(unit >> shift & 0xf)]);
    }
}

#[cfg(test)]
mod tests {
    use super::super::read;
    use super::*;

    fn printed(printer: &Printer, json: &str) -> String {
        let v = read::parse(json.as_bytes()).unwrap();
        let mut out = Vec::new();
        printer.write(&mut out, &v, &mut |_| {});
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn the_layouts() {
        let json = r#"{"b":[1,{}],"a":[]}"#;
        assert_eq!(printed(&Printer::default(), json), json);
        let two = Printer {
            indent: Indent::Spaces(2),
            ..Printer::default()
        };
        assert_eq!(
            printed(&two, json),
            "{\n  \"b\": [\n    1,\n    {}\n  ],\n  \"a\": []\n}"
        );
        let sorted = Printer {
            indent: Indent::Tab,
            sort_keys: true,
            ..Printer::default()
        };
        assert_eq!(
            printed(&sorted, json),
            "{\n\t\"a\": [],\n\t\"b\": [\n\t\t1,\n\t\t{}\n\t]\n}"
        );
    }

    #[test]
    fn strings_are_escaped() {
        let json = r#""a\"\\\/\b\f\n\r\t\u0001\u007fé😀""#;
        assert_eq!(
            printed(&Printer::default(), json),
            r#""a\"\\/\b\f\n\r\t\u0001\u007fé😀""#
        );
        let ascii = Printer {
            ascii: true,
            ..Printer::default()
        };
        assert_eq!(
            printed(&ascii, json),
            r#""a\"\\/\b\f\n\r\t\u0001\u007f\u00e9\ud83d\ude00""#
        );
    }

    #[test]
    fn colors_replace_the_first_ones() {
        assert_eq!(Colors::parse(""), Some(Colors::default()));
        assert_eq!(Colors::parse("0;31:x"), None);
        let colors = Colors::parse("0;31::4").unwrap();
        assert_eq!(colors.0[NULL], b"\x1b[0;31m");
        assert_eq!(colors.0[FALSE], b"\x1b[m");
        assert_eq!(colors.0[TRUE], b"\x1b[4m");
        assert_eq!(colors.0[NUMBER], Colors::default().0[NUMBER]);
    }

    #[test]
    fn a_page_is_handed_on() {
        let items = vec!["12345678"; 20_000].join(",");
        let v = read::parse(format!("[{items}]").as_bytes()).unwrap();
        let mut whole = Vec::new();
        let mut out = Vec::new();
        Printer::default().write(&mut out, &v, &mut |page| whole.append(page));
        assert!(out.len() <= PAGE + 16);
        whole.extend_from_slice(&out);
        assert_eq!(whole, to_json(&v));
    }
}
