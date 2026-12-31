//! Numbers as jq reads, keeps and prints them.
//!
//! A literal nobody computed with keeps its digits, in the canonical
//! spelling of a decimal number (`1E2` is `1E+2`, `1.10` stays). Everything
//! computed is a double, printed with the shortest digits that read back as
//! the same double.
//!
//! How a jq number is held:
//!
//! - an integer literal is an `Int` or a `BigInt`, so two of them compare
//!   exactly; `-0` is the double, an integer has no sign for zero;
//! - any other literal is a `Dec` in its canonical spelling;
//! - a computed number is a `Float`, so it is never taken for a literal.
//!   Only what was counted, as a position in an array, is an `Int`, too.

use std::io::Write as _;

use jaq_json::{Num, Val};
use jaq_std::ValT as _;

/// The integers up to this one are all doubles, and print with all digits.
const MAX_SAFE: f64 = 9_007_199_254_740_992.0;

/// Past this many digits an integer literal is kept as text: reading and
/// printing a big integer takes time that grows with the square of its
/// length, and as a double it is infinite anyway.
const MAX_BIG_INT_DIGITS: usize = 400;

/// The largest exponent of a decimal literal; past it the number is infinite.
const MAX_EXPONENT: i64 = 999_999_999;

/// The number a computation came to.
#[must_use]
pub(super) fn num(f: f64) -> Val {
    Val::Num(Num::Float(f))
}

/// The double `v` is, for a number.
#[must_use]
pub(super) fn double(v: &Val) -> Option<f64> {
    match v {
        Val::Num(Num::Float(f)) => Some(*f),
        Val::Num(Num::Int(i)) => Some(round_int(*i) as f64),
        Val::Num(Num::Dec(text)) => round_decimal(text).or_else(|| v.as_f64()),
        Val::Num(Num::BigInt(i)) => round_decimal(&i.to_string()).or_else(|| v.as_f64()),
        _ => None,
    }
}

/// So many digits of a literal count when it is computed with. The rest is
/// rounded away before it becomes a double, a tie to the even digit.
const DIGITS: usize = 17;

/// Only a literal is that long: what is computed stays below 2^53.
fn round_int(i: isize) -> isize {
    let size = i.unsigned_abs();
    let unit = match size {
        0..100_000_000_000_000_000 => return i,
        100_000_000_000_000_000..1_000_000_000_000_000_000 => 10,
        _ => 100,
    };
    let (kept, rest) = (size / unit, size % unit);
    let up = rest > unit / 2 || (rest == unit / 2 && kept % 2 == 1);
    let rounded = (kept + usize::from(up)) * unit;
    // Past the end of the type there is only its end, the same double.
    let rounded = isize::try_from(rounded).unwrap_or(isize::MAX);
    if i < 0 { -rounded } else { rounded }
}

/// The double a decimal number is, if it has more digits than count.
fn round_decimal(text: &str) -> Option<f64> {
    if text.len() <= DIGITS {
        return None;
    }
    let (number, exponent) = text.split_once('E').unwrap_or((text, "0"));
    let (int, frac) = number.split_once('.').unwrap_or((number, ""));
    let (sign, int) = match int.strip_prefix('-') {
        Some(int) => ("-", int),
        None => ("", int),
    };
    let all = format!("{int}{frac}");
    let digits = all.trim_start_matches('0');
    if digits.len() <= DIGITS {
        return None;
    }
    let (kept, rest) = digits.split_at(DIGITS);
    let mut kept: u64 = kept.parse().ok()?;
    let half = match rest.as_bytes() {
        [b'5', zeros @ ..] if zeros.iter().all(|&c| c == b'0') => kept % 2 == 1,
        [first, ..] => *first >= b'5',
        [] => false,
    };
    kept += u64::from(half);
    let exponent = exponent.parse::<i64>().ok()?;
    let exponent = exponent - i64::try_from(frac.len()).ok()? + i64::try_from(rest.len()).ok()?;
    format!("{sign}{kept}e{exponent}").parse().ok()
}

/// `v` as an `int` of C: truncated toward zero, saturated.
#[must_use]
pub(super) fn c_int(f: f64) -> i64 {
    i64::from(f as i32)
}

/// Reads a number literal: `None` when `text` is not one.
///
/// Takes what jq takes: a sign, digits on either side of the point, an
/// exponent, `nan` and `infinity`.
#[must_use]
pub(super) fn literal(text: &[u8]) -> Option<Val> {
    if let Some(n) = small_int(text) {
        return Some(Val::Num(Num::Int(n)));
    }
    let (negative, rest) = match text {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        rest => (false, rest),
    };
    let signed = |f: f64| Val::Num(Num::Float(if negative { -f } else { f }));
    if rest.eq_ignore_ascii_case(b"nan") {
        return Some(Val::Num(Num::Float(f64::NAN)));
    }
    if rest.eq_ignore_ascii_case(b"infinity") || rest.eq_ignore_ascii_case(b"inf") {
        return Some(signed(f64::INFINITY));
    }

    let int_len = digits(rest);
    let (int, rest) = rest.split_at(int_len);
    let (frac, rest) = match rest {
        [b'.', rest @ ..] => rest.split_at(digits(rest)),
        rest => (&[][..], rest),
    };
    if int.is_empty() && frac.is_empty() {
        return None;
    }
    let exponent = match rest {
        [] => 0,
        [b'e' | b'E', rest @ ..] => read_exponent(rest)?,
        _ => return None,
    };

    let mut coefficient: Vec<u8> = int.iter().chain(frac).copied().collect();
    let zeros = coefficient.iter().take_while(|&&c| c == b'0').count();
    coefficient.drain(..zeros.min(coefficient.len() - 1));
    let exponent = exponent.saturating_sub(i64::try_from(frac.len()).unwrap_or(i64::MAX));
    let adjusted =
        exponent.saturating_add(i64::try_from(coefficient.len()).unwrap_or(i64::MAX) - 1);
    if adjusted > MAX_EXPONENT && coefficient != b"0" {
        return Some(signed(f64::INFINITY));
    }

    let sign = if negative { "-" } else { "" };
    let coefficient = String::from_utf8(coefficient).ok()?;
    if exponent == 0 {
        if coefficient == "0" && negative {
            return Some(Val::Num(Num::Float(-0.0)));
        }
        let text = format!("{sign}{coefficient}");
        if coefficient.len() <= MAX_BIG_INT_DIGITS
            && let Some(n) = Num::from_str_radix(&text, 10)
        {
            return Some(Val::Num(n));
        }
        return Some(Val::Num(Num::Dec(text.into())));
    }
    let text = if exponent < 0 && adjusted >= -6 {
        plain(sign, &coefficient, exponent.unsigned_abs() as usize)
    } else {
        scientific(sign, &coefficient, adjusted)
    };
    Some(Val::Num(Num::Dec(text.into())))
}

/// The integer of up to 18 digits that `text` is: nearly every number.
fn small_int(text: &[u8]) -> Option<isize> {
    let (negative, digits) = match text {
        [b'-', rest @ ..] => (true, rest),
        rest => (false, rest),
    };
    if digits.is_empty() || digits.len() > 18 {
        return None;
    }
    let mut n: isize = 0;
    for &c in digits {
        if !c.is_ascii_digit() {
            return None;
        }
        n = n * 10 + isize::from(c - b'0');
    }
    match (negative, n) {
        (true, 0) => None,
        (true, n) => Some(-n),
        (false, n) => Some(n),
    }
}

fn digits(text: &[u8]) -> usize {
    text.iter().take_while(|c| c.is_ascii_digit()).count()
}

fn read_exponent(text: &[u8]) -> Option<i64> {
    let (negative, rest) = match text {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        rest => (false, rest),
    };
    if rest.is_empty() || digits(rest) != rest.len() {
        return None;
    }
    let n = rest.iter().fold(0_i64, |n, &c| {
        n.saturating_mul(10).saturating_add(i64::from(c - b'0'))
    });
    Some(if negative { -n } else { n })
}

/// The digits with a point `scale` places from the end.
fn plain(sign: &str, coefficient: &str, scale: usize) -> String {
    if coefficient.len() > scale {
        let (int, frac) = coefficient.split_at(coefficient.len() - scale);
        format!("{sign}{int}.{frac}")
    } else {
        format!("{sign}0.{coefficient:0>scale$}")
    }
}

fn scientific(sign: &str, coefficient: &str, adjusted: i64) -> String {
    let (first, rest) = coefficient.split_at(1);
    let point = if rest.is_empty() { "" } else { "." };
    format!("{sign}{first}{point}{rest}E{adjusted:+}")
}

/// The number with its sign turned. A literal stays one; zero loses its
/// sign.
#[must_use]
pub(super) fn negate(n: &Num) -> Val {
    match n {
        Num::Int(0) => Val::Num(Num::Int(0)),
        Num::Int(i) => Val::Num(match i.checked_neg() {
            Some(i) => Num::Int(i),
            None => Num::Dec(i.unsigned_abs().to_string().into()),
        }),
        Num::Float(f) => num(-f),
        Num::Dec(text) => {
            // The digits of an exponent do not make the number.
            let coefficient = text.split('E').next().unwrap_or_default();
            let zero = !coefficient.bytes().any(|c| matches!(c, b'1'..=b'9'));
            let turned = match text.strip_prefix('-') {
                Some(rest) => rest.to_owned(),
                None if zero => text.to_string(),
                None => format!("-{text}"),
            };
            Val::Num(Num::Dec(turned.into()))
        }
        Num::BigInt(i) => {
            let text = i.to_string();
            let turned = text
                .strip_prefix('-')
                .map_or_else(|| format!("-{text}"), str::to_owned);
            Num::from_str_radix(&turned, 10).map_or_else(|| Val::Num(n.clone()), Val::Num)
        }
    }
}

/// The number without its sign, a literal staying one.
#[must_use]
pub(super) fn abs(n: &Num) -> Val {
    let negative = match n {
        Num::Int(i) => *i < 0,
        Num::Float(f) => f.is_sign_negative(),
        Num::Dec(text) => text.starts_with('-'),
        Num::BigInt(_) => Val::Num(n.clone()) < Val::Num(Num::Int(0)),
    };
    if negative {
        negate(n)
    } else {
        Val::Num(n.clone())
    }
}

/// Prints a number as jq does.
pub(super) fn write(out: &mut Vec<u8>, n: &Num) {
    match n {
        Num::Int(i) => write_int(out, *i),
        Num::BigInt(i) => out.extend_from_slice(i.to_string().as_bytes()),
        Num::Dec(text) => out.extend_from_slice(text.as_bytes()),
        Num::Float(f) => write_double(out, *f),
    }
}

fn write_int(out: &mut Vec<u8>, i: isize) {
    let mut buf = [0_u8; 20];
    let mut at = buf.len();
    let mut rest = i.unsigned_abs();
    loop {
        at -= 1;
        buf[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if i < 0 {
        out.push(b'-');
    }
    out.extend_from_slice(&buf[at..]);
}

/// Prints a double: the shortest digits that read back as `f`, with an
/// exponent when the point is far from them. JSON has no NaN and no
/// infinity: they are `null` and the largest double.
pub(super) fn write_double(out: &mut Vec<u8>, f: f64) {
    if f.is_nan() {
        out.extend_from_slice(b"null");
        return;
    }
    let f = f.clamp(f64::MIN, f64::MAX);
    if f.is_sign_negative() {
        out.push(b'-');
    }
    let f = f.abs();
    if f == 0.0 {
        out.push(b'0');
        return;
    }
    if f < MAX_SAFE && f.fract() == 0.0 {
        write_int(out, f as isize);
        return;
    }
    let (digits, n, point) = shortest(f);
    let digits = &digits[..n];
    let exponent = point - 1;
    let count = i32::try_from(n).unwrap_or(0);

    if point <= -4 || point > count + 15 {
        out.push(digits[0]);
        if n > 1 {
            out.push(b'.');
            out.extend_from_slice(&digits[1..]);
        }
        out.push(b'e');
        out.push(if exponent < 0 { b'-' } else { b'+' });
        let size = exponent.unsigned_abs() as isize;
        if size < 10 {
            out.push(b'0');
        }
        write_int(out, size);
    } else if point <= 0 {
        out.extend_from_slice(b"0.");
        out.extend(std::iter::repeat_n(b'0', point.unsigned_abs() as usize));
        out.extend_from_slice(digits);
    } else if point >= count {
        out.extend_from_slice(digits);
        out.extend(std::iter::repeat_n(
            b'0',
            (point - count).unsigned_abs() as usize,
        ));
    } else {
        let (int, frac) = digits.split_at(point.unsigned_abs() as usize);
        out.extend_from_slice(int);
        out.push(b'.');
        out.extend_from_slice(frac);
    }
}

/// The shortest digits that read back as `f`, how many they are, and where
/// the point is, counted from the first one. Of two that are as near the even
/// one is taken: Rust's own formatting takes the odd one.
fn shortest(f: f64) -> ([u8; 20], usize, i32) {
    let mut buf = [0_u8; 40];
    let mut cursor = std::io::Cursor::new(&mut buf[..]);
    let written = serde_json::Number::from_f64(f).is_some_and(|n| write!(cursor, "{n}").is_ok());
    debug_assert!(written, "a finite double takes at most 24 bytes");
    let len = usize::try_from(cursor.position()).unwrap_or(0);
    let text = &buf[..len];
    let e = text.iter().position(|&c| c == b'e').unwrap_or(len);
    let exponent = std::str::from_utf8(text.get(e + 1..).unwrap_or_default());
    let exponent = exponent.ok().and_then(|t| t.parse::<i32>().ok());
    let mut point = exponent.unwrap_or(0);
    let mut digits = [0_u8; 20];
    let (mut n, mut fraction) = (0, false);
    for &c in &text[..e] {
        if c == b'.' {
            fraction = true;
        } else if n == 0 && c == b'0' {
            point -= i32::from(fraction);
        } else {
            digits[n] = c;
            n += 1;
            point += i32::from(!fraction);
        }
    }
    while n > 1 && digits[n - 1] == b'0' {
        n -= 1;
    }
    (digits, n, point)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed(v: &Val) -> String {
        let mut out = Vec::new();
        match v {
            Val::Num(n) => write(&mut out, n),
            _ => panic!("not a number: {v:?}"),
        }
        String::from_utf8(out).unwrap()
    }

    /// What a literal comes to once it is computed with.
    fn computed(text: &str) -> String {
        printed(&num(double(&literal(text.as_bytes()).unwrap()).unwrap()))
    }

    #[test]
    fn a_literal_counts_with_seventeen_digits() {
        for (text, expected) in [
            ("134909786789221145", "134909786789221140"),
            ("-134909786789221155", "-134909786789221150"),
            ("416383886348987877E1", "4163838863489879000"),
            ("9007199254740993.0000000001", "9007199254740992"),
            ("9007199254740993", "9007199254740992"),
            ("0.1000000000000000055511151231257827", "0.1"),
            ("1.5", "1.5"),
            ("-1E+400", "-1.7976931348623157e+308"),
        ] {
            assert_eq!(computed(text), expected, "{text}");
        }
    }

    #[test]
    fn a_tie_between_two_spellings_goes_to_the_even_one() {
        let mut out = Vec::new();
        write_double(&mut out, 1.658_206_780_088_562_3e15);
        assert_eq!(out, b"1658206780088562.2");
    }

    #[test]
    fn a_literal_keeps_its_digits() {
        for (text, expected) in [
            ("0", "0"),
            ("-0", "-0"),
            ("007", "7"),
            ("-12", "-12"),
            ("+3", "3"),
            ("100000000000000000000", "100000000000000000000"),
            ("1.0", "1.0"),
            ("1.10", "1.10"),
            (".5", "0.5"),
            ("5.", "5"),
            ("1E2", "1E+2"),
            ("1e17", "1E+17"),
            ("1e1000", "1E+1000"),
            ("100e-2", "1.00"),
            ("12.5e3", "1.25E+4"),
            ("0.00001", "0.00001"),
            ("1e-7", "1E-7"),
            ("0.0000001", "1E-7"),
            ("0e10", "0E+10"),
            ("-0.0", "-0.0"),
            ("1e-5", "0.00001"),
        ] {
            let v = literal(text.as_bytes()).unwrap_or_else(|| panic!("{text} is a number"));
            assert_eq!(printed(&v), expected, "{text}");
        }
    }

    #[test]
    fn what_is_not_a_number_is_refused() {
        for text in [
            "", "-", ".", "1e", "1e+", "abc", "1x", "1.2.3", "0x10", "nan1", "--1",
        ] {
            assert!(literal(text.as_bytes()).is_none(), "{text}");
        }
    }

    #[test]
    fn a_computed_number_is_the_shortest_double() {
        for (f, expected) in [
            (5.0, "5"),
            (-5.0, "-5"),
            (1.0 / 3.0, "0.3333333333333333"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1e15, "1000000000000000"),
            (9e15, "9000000000000000"),
            (1e16, "1e+16"),
            (1e17, "1e+17"),
            (1.5e17, "1.5e+17"),
            (12_345_678e10, "123456780000000000"),
            (1_234_567_890_123_456_789.0, "1234567890123456800"),
            (123e15, "123000000000000000"),
            (1e-3, "0.001"),
            (1e-5, "1e-05"),
            (1.5e-7, "1.5e-07"),
            (1e300, "1e+300"),
            (1.5e300, "1.5e+300"),
            (f64::INFINITY, "1.7976931348623157e+308"),
            (f64::NEG_INFINITY, "-1.7976931348623157e+308"),
            (f64::NAN, "null"),
            (-0.0, "-0"),
            (3.0e-4, "0.0003"),
        ] {
            assert_eq!(printed(&num(f)), expected, "{f:e}");
        }
    }

    #[test]
    fn the_sign_of_a_literal_turns() {
        for (text, expected) in [
            ("1.0", "-1.0"),
            ("-1.50", "1.50"),
            ("0", "0"),
            ("-0", "0"),
            ("-0.0", "0.0"),
            ("0e10", "0E+10"),
            ("100000000000000000000", "-100000000000000000000"),
        ] {
            let Some(Val::Num(n)) = literal(text.as_bytes()) else {
                panic!("{text} is a number")
            };
            assert_eq!(printed(&negate(&n)), expected, "{text}");
        }
    }
}
