//! Runtime errors in the words of jq.

use jaq_json::{Error, Val};

use super::print::Printer;
use super::read;

/// The longest dump of a value in a message, its closing dots included.
const DUMP: usize = 29;

/// An error with a text of its own.
pub(super) fn message(text: impl Into<String>) -> Error {
    Error::new(Val::from(text.into()))
}

/// The name jq gives the kind of `v`.
pub(super) fn kind(v: &Val) -> &'static str {
    match v {
        Val::Null => "null",
        Val::Bool(_) => "boolean",
        Val::Num(_) => "number",
        Val::TStr(_) | Val::BStr(_) => "string",
        Val::Arr(_) => "array",
        Val::Obj(_) => "object",
    }
}

/// The kind of `v` and its beginning, as in `string ("abc")`.
pub(super) fn describe(v: &Val) -> String {
    format!("{} ({})", kind(v), dump(v))
}

/// `KIND (VALUE) text`.
pub(super) fn unary(v: &Val, text: &str) -> Error {
    message(format!("{} {text}", describe(v)))
}

/// `KIND (VALUE) and KIND (VALUE) text`.
pub(super) fn binary(l: &Val, r: &Val, text: &str) -> Error {
    message(format!("{} and {} {text}", describe(l), describe(r)))
}

/// A value that cannot be indexed with `key`.
pub(super) fn index(v: &Val, key: &Val) -> Error {
    message(format!("Cannot index {} with {}", kind(v), describe(key)))
}

pub(super) fn iterate(v: &Val) -> Error {
    message(format!("Cannot iterate over {}", describe(v)))
}

/// `v` came out of an expression where a path was wanted.
pub(super) fn no_path(v: &Val) -> Error {
    message(format!("Invalid path expression with result {}", dump(v)))
}

/// The path goes on with `key` behind such a value.
pub(super) fn no_step(v: &Val, key: &Val) -> Error {
    message(format!(
        "Invalid path expression near attempt to access element {} of {}",
        dump(key),
        dump(v)
    ))
}

/// The path goes on with every item of such a value.
pub(super) fn no_steps(v: &Val) -> Error {
    message(format!(
        "Invalid path expression near attempt to iterate through {}",
        dump(v)
    ))
}

/// The beginning of `v` as JSON, long values cut short.
pub(super) fn dump(v: &Val) -> String {
    let text = Printer::default().head(v, DUMP + 1);
    let cut = |len: usize| {
        let mut end = len.min(text.len());
        while end > 0 && text.get(end).is_some_and(|c| c & 0xc0 == 0x80) {
            end -= 1;
        }
        String::from_utf8_lossy(&text[..end]).into_owned()
    };
    if text.len() <= DUMP {
        return cut(text.len());
    }
    match text[0] {
        b'"' => cut(DUMP - 4) + "...\"",
        b'[' => cut(DUMP - 4) + "...]",
        b'{' => cut(DUMP - 4) + "...}",
        _ => cut(DUMP - 3) + "...",
    }
}

/// The value `catch` gets for `error`: what a program raised as it is, and
/// what the engine itself found wrong as jq would say it.
pub(super) fn caught(error: Error) -> Val {
    let value = error.clone().into_val();
    if error == Error::new(value.clone()) {
        return value;
    }
    let Val::TStr(text) = &value else {
        return value;
    };
    translate(text).map_or(value, Val::from)
}

fn translate(text: &[u8]) -> Option<String> {
    if let Some(rest) = text.strip_prefix(b"cannot index ") {
        let (v, rest) = read::first(rest)?;
        let key = read::parse(rest.strip_prefix(b" with ")?).ok()?;
        return Some(format!("Cannot index {} with {}", kind(&v), describe(&key)));
    }
    if let Some(rest) = text.strip_prefix(b"cannot use ") {
        let (v, rest) = read::first(rest)?;
        return Some(match rest.strip_prefix(b" as ")? {
            b"iterable (array or object)" => format!("Cannot iterate over {}", describe(&v)),
            b"string" => format!("{} is not a string", describe(&v)),
            b"number" => format!("{} number required", describe(&v)),
            other => format!("{} is not {}", describe(&v), String::from_utf8_lossy(other)),
        });
    }
    if let Some(rest) = text.strip_prefix(b"invalid path expression with input ") {
        let (v, _) = read::first(rest)?;
        return Some(format!("Invalid path expression with result {}", dump(&v)));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(json: &str) -> Val {
        read::parse(json.as_bytes()).unwrap()
    }

    #[test]
    fn long_values_are_cut() {
        for (json, expected) in [
            ("[1,2]", "[1,2]"),
            (
                r#""abcdefghijklmnopqrstuvwxyz0""#,
                r#""abcdefghijklmnopqrstuvwxyz0""#,
            ),
            (
                r#""abcdefghijklmnopqrstuvwxyz01""#,
                r#""abcdefghijklmnopqrstuvwx...""#,
            ),
            (
                "[1,2,3,4,5,6,7,8,9,10,11,12,13,14]",
                "[1,2,3,4,5,6,7,8,9,10,11,...]",
            ),
            (r#""ааааааааааааааааааа""#, "\"аааааааааааа...\""),
        ] {
            assert_eq!(dump(&value(json)), expected);
        }
    }

    #[test]
    fn errors_of_the_engine_are_reworded() {
        let one = || Val::from(1_usize);
        for (error, expected) in [
            (
                Error::index(one(), value(r#""a""#)),
                "Cannot index number with string (\"a\")",
            ),
            (
                Error::typ(one(), "iterable (array or object)"),
                "Cannot iterate over number (1)",
            ),
            (
                Error::path_expr(one()),
                "Invalid path expression with result 1",
            ),
        ] {
            assert_eq!(caught(error), Val::from(expected.to_owned()));
        }
    }

    #[test]
    fn errors_of_a_program_are_not() {
        let text = Val::from("cannot index 1 with 2".to_owned());
        assert_eq!(caught(Error::new(text.clone())), text);
        assert_eq!(caught(Error::new(Val::Null)), Val::Null);
    }
}
