//! What jq does with strings: conversions, trims, searches, `@formats`.

use jaq_json::{Num, Rc, Val, ValR};

use super::errors::{message, unary};
use super::number::{self, double};
use super::print::{bytes, to_json};
use super::{ops, read};

/// A string made of `text`, which is UTF-8.
fn string(text: impl Into<Vec<u8>>) -> Val {
    Val::utf8_str(text.into())
}

/// The text of a string; nothing for another value.
fn text(v: &Val) -> Option<&str> {
    match v {
        Val::TStr(s) => std::str::from_utf8(s).ok(),
        _ => None,
    }
}

/// `tostring`: a string as it is, anything else as JSON.
pub(super) fn to_string(v: Val) -> Val {
    match v {
        Val::TStr(_) => v,
        v => string(to_json(&v)),
    }
}

pub(super) fn to_number(v: Val) -> ValR {
    let number = match &v {
        Val::Num(_) => return Ok(v),
        Val::TStr(s) => number::literal(s),
        _ => None,
    };
    number.ok_or_else(|| unary(&v, "cannot be parsed as a number"))
}

pub(super) fn to_boolean(v: Val) -> ValR {
    match (&v, text(&v)) {
        (Val::Bool(_), _) => Ok(v),
        (_, Some("true")) => Ok(Val::Bool(true)),
        (_, Some("false")) => Ok(Val::Bool(false)),
        _ => Err(unary(&v, "cannot be parsed as a boolean")),
    }
}

pub(super) fn from_json(v: &Val) -> ValR {
    match v {
        Val::TStr(s) => read::parse(s).map_err(message),
        v => Err(unary(v, "only strings can be parsed")),
    }
}

pub(super) fn length(v: &Val) -> ValR {
    Ok(match v {
        Val::Null => Val::from(0_usize),
        Val::Bool(_) => return Err(unary(v, "has no length")),
        Val::Num(n) => number::abs(n),
        Val::TStr(s) | Val::BStr(s) => Val::from(s.iter().filter(|&&c| c & 0xc0 != 0x80).count()),
        Val::Arr(items) => Val::from(items.len()),
        Val::Obj(map) => Val::from(map.len()),
    })
}

pub(super) fn byte_length(v: &Val) -> ValR {
    match v {
        Val::TStr(s) => Ok(Val::from(s.len())),
        v => Err(unary(v, "only strings have UTF-8 byte length")),
    }
}

pub(super) fn starts_with(v: &Val, part: &Val) -> ValR {
    match (v, part) {
        (Val::TStr(v), Val::TStr(part)) => Ok(Val::from(v.starts_with(part))),
        _ => Err(message("startswith() requires string inputs")),
    }
}

pub(super) fn ends_with(v: &Val, part: &Val) -> ValR {
    match (v, part) {
        (Val::TStr(v), Val::TStr(part)) => Ok(Val::from(v.ends_with(part))),
        _ => Err(message("endswith() requires string inputs")),
    }
}

/// `v` without `part` at its beginning.
pub(super) fn trim_start_part(v: Val, part: &Val) -> ValR {
    match (&v, part) {
        (Val::TStr(s), Val::TStr(part)) if s.starts_with(part) => {
            Ok(Val::utf8_str(s.slice(part.len()..)))
        }
        (Val::TStr(_), Val::TStr(_)) => Ok(v),
        _ => Err(message("startswith() requires string inputs")),
    }
}

/// `v` without `part` at its end.
pub(super) fn trim_end_part(v: Val, part: &Val) -> ValR {
    match (&v, part) {
        (Val::TStr(s), Val::TStr(part)) if s.ends_with(part) => {
            Ok(Val::utf8_str(s.slice(..s.len() - part.len())))
        }
        (Val::TStr(_), Val::TStr(_)) => Ok(v),
        _ => Err(message("endswith() requires string inputs")),
    }
}

/// `v` without the white space at the ends named.
pub(super) fn trim(v: &Val, start: bool, end: bool) -> ValR {
    let mut rest = text(v).ok_or_else(|| message("trim input must be a string"))?;
    if start {
        rest = rest.trim_start();
    }
    if end {
        rest = rest.trim_end();
    }
    Ok(string(rest))
}

pub(super) fn split(v: &Val, separator: &Val) -> ValR {
    match (v, separator) {
        (Val::TStr(_), Val::TStr(_)) => Ok(ops::split(v, separator)),
        _ => Err(message("split input and separator must be strings")),
    }
}

/// `ascii_downcase` and `ascii_upcase`, which jq defines through `explode`.
pub(super) fn ascii_case(v: &Val, upper: bool) -> ValR {
    match v {
        Val::TStr(s) if upper => Ok(string(s.to_ascii_uppercase())),
        Val::TStr(s) => Ok(string(s.to_ascii_lowercase())),
        _ => Err(message("explode input must be a string")),
    }
}

pub(super) fn explode(v: &Val) -> ValR {
    let text = text(v).ok_or_else(|| message("explode input must be a string"))?;
    Ok(text.chars().map(|c| Val::from(c as usize)).collect())
}

pub(super) fn implode(v: &Val) -> ValR {
    let Val::Arr(items) = v else {
        return Err(message("implode input must be an array"));
    };
    let mut out = String::with_capacity(items.len());
    for item in items.iter() {
        let Some(n) = double(item).filter(|n| !n.is_nan()) else {
            return Err(unary(
                item,
                "can't be imploded, unicode codepoint needs to be numeric",
            ));
        };
        let c = u32::try_from(n as i64).ok().and_then(char::from_u32);
        out.push(c.unwrap_or('\u{fffd}'));
    }
    Ok(string(out))
}

/// `_strindices`: positions of a string in a string, and nothing else.
pub(super) fn indices_in_string(v: &Val, wanted: &Val) -> ValR {
    match (v, wanted) {
        (Val::TStr(_), Val::TStr(_)) => indices(v, wanted),
        (Val::TStr(_), other) => Err(unary(other, "is not a string")),
        (v, _) => Err(unary(v, "cannot be searched, as it is not a string")),
    }
}

/// `indices` of a value: positions of a string, an item or a run of items.
pub(super) fn indices(v: &Val, wanted: &Val) -> ValR {
    match (v, wanted) {
        (Val::TStr(_), Val::TStr(_)) => {
            let (Some(text), Some(wanted)) = (text(v), text(wanted)) else {
                return Ok(Val::Null);
            };
            Ok(string_indices(text, wanted))
        }
        (Val::Arr(_), Val::Arr(_)) => ops::index(v, wanted),
        (Val::Arr(_), _) => ops::index(v, &Val::Arr(Rc::new(vec![wanted.clone()]))),
        _ => ops::index(v, wanted),
    }
}

/// Every place `wanted` begins at, counted in characters; they may overlap.
fn string_indices(text: &str, wanted: &str) -> Val {
    let mut found = Vec::new();
    let Some(first) = wanted.chars().next() else {
        return Val::Arr(Rc::default());
    };
    let (mut at, mut chars) = (0, 0);
    while let Some(next) = text[at..].find(wanted) {
        chars += text[at..at + next].chars().count();
        found.push(Val::from(chars));
        at += next + first.len_utf8();
        chars += 1;
    }
    Val::Arr(Rc::new(found))
}

/// `_format`: `v` in the format `@name`.
pub(super) fn format(v: Val, name: &Val) -> ValR {
    let Some(name) = text(name) else {
        return Err(unary(name, "is not a valid format"));
    };
    match name {
        "json" => Ok(string(to_json(&v))),
        "text" => Ok(to_string(v)),
        "csv" => row(&v, name, b",", |out, s| {
            out.push(b'"');
            escape(out, s, |c| match c {
                b'"' => Some(b"\"\""),
                0 => Some(b"\\0"),
                _ => None,
            });
            out.push(b'"');
        }),
        "tsv" => row(&v, name, b"\t", |out, s| {
            escape(out, s, |c| match c {
                b'\t' => Some(b"\\t"),
                b'\r' => Some(b"\\r"),
                b'\n' => Some(b"\\n"),
                b'\\' => Some(b"\\\\"),
                0 => Some(b"\\0"),
                _ => None,
            });
        }),
        "html" => {
            let mut out = Vec::new();
            escape(&mut out, bytes(&to_string(v)), |c| match c {
                b'&' => Some(b"&amp;"),
                b'<' => Some(b"&lt;"),
                b'>' => Some(b"&gt;"),
                b'\'' => Some(b"&apos;"),
                b'"' => Some(b"&quot;"),
                0 => Some(b"\\0"),
                _ => None,
            });
            Ok(string(out))
        }
        "uri" => Ok(string(percent_encode(bytes(&to_string(v))))),
        "urid" => {
            let v = to_string(v);
            percent_decode(bytes(&v))
                .and_then(|out| String::from_utf8(out).ok())
                .map(string)
                .ok_or_else(|| unary(&v, "is not a valid uri encoding"))
        }
        "sh" => shell(v),
        "base64" => Ok(string(base64(bytes(&to_string(v))))),
        "base64d" => {
            let v = to_string(v);
            unbase64(bytes(&v))
                .map(|out| read::string(&out))
                .map_err(|text| unary(&v, text))
        }
        _ => Err(message(format!("{name} is not a valid format"))),
    }
}

/// Copies `text`, each byte `with` gives something for replaced by it.
fn escape(out: &mut Vec<u8>, text: &[u8], with: impl Fn(u8) -> Option<&'static [u8]>) {
    for &c in text {
        match with(c) {
            Some(escaped) => out.extend_from_slice(escaped),
            None => out.push(c),
        }
    }
}

fn row(v: &Val, name: &str, separator: &[u8], quote: impl Fn(&mut Vec<u8>, &[u8])) -> ValR {
    let Val::Arr(items) = v else {
        return Err(unary(v, &format!("cannot be {name}-formatted, only array")));
    };
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(separator);
        }
        match item {
            Val::Null => {}
            Val::Num(Num::Float(f)) if f.is_nan() => {}
            Val::Num(n) => number::write(&mut out, n),
            Val::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
            Val::TStr(s) => quote(&mut out, s),
            item => return Err(unary(item, "is not valid in a csv row")),
        }
    }
    Ok(string(out))
}

fn shell(v: Val) -> ValR {
    let items = match v {
        Val::Arr(items) => items,
        v => Rc::new(vec![v]),
    };
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        match item {
            Val::TStr(s) => {
                out.push(b'\'');
                escape(&mut out, s, |c| match c {
                    b'\'' => Some(b"'\\''"),
                    0 => Some(b"\\0"),
                    _ => None,
                });
                out.push(b'\'');
            }
            Val::Arr(_) | Val::Obj(_) => {
                return Err(unary(item, "can not be escaped for shell"));
            }
            item => out.extend_from_slice(&to_json(item)),
        }
    }
    Ok(string(out))
}

fn percent_encode(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for &c in text {
        if c.is_ascii_alphanumeric() || b"-_.~".contains(&c) {
            out.push(c);
        } else {
            let digit = |n: u8| b"0123456789ABCDEF"[usize::from(n)];
            out.extend_from_slice(&[b'%', digit(c >> 4), digit(c & 0xf)]);
        }
    }
    out
}

fn percent_decode(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.iter();
    let digit = |c: Option<&u8>| char::from(*c?).to_digit(16);
    while let Some(&c) = rest.next() {
        out.push(if c == b'%' {
            u8::try_from(digit(rest.next())? * 16 + digit(rest.next())?).ok()?
        } else {
            c
        });
    }
    Some(out)
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len().div_ceil(3) * 4);
    for chunk in text.chunks(3) {
        let at = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let code = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                BASE64[(code >> (18 - 6 * i) & 0x3f) as usize]
            } else {
                b'='
            });
        }
    }
    out
}

fn unbase64(text: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 2);
    let (mut code, mut bits) = (0_u32, 0);
    for &c in text.iter().take_while(|&&c| c != b'=') {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("is not valid base64 data"),
        };
        code = code << 6 | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((code >> bits & 0xff) as u8);
        }
    }
    if bits == 6 {
        return Err("trailing base64 byte found");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Val {
        Val::from(s.to_owned())
    }

    #[test]
    fn formats() {
        let row = || read::parse(br#"[1.10,"a\"b\t",null,false,"it's"]"#).unwrap();
        for (v, name, expected) in [
            (row(), "csv", "1.10,\"a\"\"b\t\",,false,\"it's\""),
            (row(), "tsv", "1.10\ta\"b\\t\t\tfalse\tit's"),
            (row(), "sh", "1.10 'a\"b\t' null false 'it'\\''s'"),
            (text("é/ ~"), "uri", "%C3%A9%2F%20~"),
            (text("%c3%a9+"), "urid", "é+"),
            (text("ab"), "base64", "YWI="),
            (text("abcd"), "base64", "YWJjZA=="),
            (text("YWJjZA"), "base64d", "abcd"),
            (text("a"), "json", "\"a\""),
            (text("a"), "text", "a"),
        ] {
            assert_eq!(format(v, &text(name)), Ok(text(expected)), "{name}");
        }
    }

    #[test]
    fn formats_refuse() {
        for (v, name, expected) in [
            (
                text("a"),
                "csv",
                "string (\"a\") cannot be csv-formatted, only array",
            ),
            (
                text("%4"),
                "urid",
                "string (\"%4\") is not a valid uri encoding",
            ),
            (
                text("YWJjZ"),
                "base64d",
                "string (\"YWJjZ\") trailing base64 byte found",
            ),
            (
                text("!"),
                "base64d",
                "string (\"!\") is not valid base64 data",
            ),
            (text("a"), "nope", "nope is not a valid format"),
        ] {
            assert_eq!(format(v, &text(name)), Err(message(expected)), "{name}");
        }
    }

    #[test]
    fn indices_count_characters_and_overlap() {
        let found = |s, wanted| to_json(&string_indices(s, wanted));
        assert_eq!(found("é,b,é", "é"), b"[0,4]");
        assert_eq!(found("aaa", "aa"), b"[0,1]");
        assert_eq!(found("a", ""), b"[]");
    }
}
