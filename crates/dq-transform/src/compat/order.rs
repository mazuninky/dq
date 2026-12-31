//! What is equal and what comes first, the same for operators, sorting and
//! searching.
//!
//! Two literals compare digit by digit. As soon as one number is computed,
//! both are compared as doubles. So a computed number can be equal to two
//! literals that differ, and NaN is less than everything, itself included:
//! this is no total order.

use std::borrow::Cow;
use std::cmp::Ordering;

use jaq_json::{Map, Num, Rc, Val};

use super::number::double;

/// How `a` compares to `b`.
pub(super) fn cmp(a: &Val, b: &Val) -> Ordering {
    match (a, b) {
        (Val::Num(a), Val::Num(b)) => numbers(a, b),
        (Val::TStr(a), Val::TStr(b)) => a.cmp(b),
        (Val::Arr(a), Val::Arr(b)) => lists(a, b),
        (Val::Obj(a), Val::Obj(b)) => objects(a, b),
        (a, b) => rank(a).cmp(&rank(b)),
    }
}

/// Whether `a` equals `b`. The same array or object does, even with a NaN in
/// it.
pub(super) fn eq(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Num(a), Val::Num(b)) => numbers(a, b).is_eq(),
        (Val::TStr(a), Val::TStr(b)) => a == b,
        (Val::Arr(a), Val::Arr(b)) => {
            Rc::ptr_eq(a, b)
                || (a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| eq(a, b)))
        }
        (Val::Obj(a), Val::Obj(b)) => {
            let same = |(key, a)| b.get(key).is_some_and(|b| eq(a, b));
            Rc::ptr_eq(a, b) || (a.len() == b.len() && a.iter().all(same))
        }
        (a, b) => rank(a) == rank(b),
    }
}

/// How two lists compare: by the first items that differ, then by length.
pub(super) fn lists(a: &[Val], b: &[Val]) -> Ordering {
    first_that_differ(a.iter().zip(b)).then_with(|| a.len().cmp(&b.len()))
}

/// First by the keys, then by the values in the order of the keys.
fn objects(a: &Map, b: &Map) -> Ordering {
    // As a rule the keys of both come in the same order.
    if a.len() == b.len() && a.keys().zip(b.keys()).all(|(a, b)| a == b) {
        let mut entries: Vec<_> = a.iter().zip(b.values()).collect();
        entries.sort_unstable_by_key(|((key, _), _)| *key);
        return first_that_differ(entries.into_iter().map(|((_, a), b)| (a, b)));
    }
    let (a, b) = (sorted(a), sorted(b));
    let of = |entries: &[(&Val, &Val)]| entries.iter().map(|(key, _)| (*key).clone()).collect();
    let (keys, others): (Vec<_>, Vec<_>) = (of(&a), of(&b));
    lists(&keys, &others)
        .then_with(|| first_that_differ(a.iter().zip(&b).map(|((_, a), (_, b))| (*a, *b))))
}

/// The entries of `map` by their keys.
fn sorted(map: &Map) -> Vec<(&Val, &Val)> {
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_unstable_by_key(|(key, _)| *key);
    entries
}

/// How the first two that differ compare.
fn first_that_differ<'v>(pairs: impl Iterator<Item = (&'v Val, &'v Val)>) -> Ordering {
    let mut orders = pairs.map(|(a, b)| cmp(a, b));
    orders
        .find(|order| order.is_ne())
        .unwrap_or(Ordering::Equal)
}

/// The place of a kind among the others.
fn rank(v: &Val) -> u8 {
    match v {
        Val::Null => 0,
        Val::Bool(false) => 1,
        Val::Bool(true) => 2,
        Val::Num(_) => 3,
        Val::TStr(_) | Val::BStr(_) => 4,
        Val::Arr(_) => 5,
        Val::Obj(_) => 6,
    }
}

fn numbers(a: &Num, b: &Num) -> Ordering {
    match (a, b) {
        (Num::Int(a), Num::Int(b)) => a.cmp(b),
        (Num::Float(a), Num::Float(b)) => doubles(*a, *b),
        (Num::Int(a), Num::Float(b)) if is_exact(*a) => doubles(*a as f64, *b),
        (Num::Float(a), Num::Int(b)) if is_exact(*b) => doubles(*a, *b as f64),
        (a, b) if is_computed(a) || is_computed(b) => {
            let of = |n: &Num| double(&Val::Num(n.clone())).unwrap_or(f64::NAN);
            doubles(of(a), of(b))
        }
        (a, b) => literals(a, b),
    }
}

/// Whether a double holds `i`, whatever its size.
fn is_exact(i: isize) -> bool {
    i.unsigned_abs() <= 1 << f64::MANTISSA_DIGITS
}

/// Whether `n` was computed. `-0` may be either; it is taken for a literal.
fn is_computed(n: &Num) -> bool {
    matches!(n, Num::Float(f) if *f != 0.0 || f.is_sign_positive())
}

fn doubles(a: f64, b: f64) -> Ordering {
    if a.is_nan() {
        Ordering::Less
    } else {
        a.partial_cmp(&b).unwrap_or(Ordering::Greater)
    }
}

fn literals(a: &Num, b: &Num) -> Ordering {
    let (a, b) = (digits(a), digits(b));
    if a == b {
        return Ordering::Equal;
    }
    // Where the nearest doubles differ, the numbers do as well.
    let near = |text: &str| text.parse::<f64>().unwrap_or_default();
    match doubles(near(&a), near(&b)) {
        Ordering::Equal => Decimal::new(&a).cmp(&Decimal::new(&b)),
        order => order,
    }
}

/// How a literal is written.
fn digits(n: &Num) -> Cow<'_, str> {
    match n {
        Num::Dec(text) => Cow::Borrowed(text),
        Num::Int(i) => Cow::Owned(i.to_string()),
        Num::BigInt(i) => Cow::Owned(i.to_string()),
        // The only one is `-0`.
        Num::Float(_) => Cow::Borrowed("0"),
    }
}

/// A decimal number: `0.DIGITS` times ten to the power of `point`.
#[derive(PartialEq, Eq)]
struct Decimal {
    negative: bool,
    point: i64,
    /// Without zeros at either end, so there are none for zero.
    digits: String,
}

impl Decimal {
    fn new(text: &str) -> Self {
        let (negative, text) = match text.strip_prefix('-') {
            Some(text) => (true, text),
            None => (false, text),
        };
        let (number, exponent) = text.split_once('E').unwrap_or((text, "0"));
        let (int, frac) = number.split_once('.').unwrap_or((number, ""));
        let all = format!("{int}{frac}");
        let digits = all.trim_start_matches('0');
        if digits.is_empty() {
            return Self {
                negative: false,
                point: i64::MIN,
                digits: String::new(),
            };
        }
        let size = |len: usize| i64::try_from(len).unwrap_or(i64::MAX);
        let exponent: i64 = exponent.parse().unwrap_or_default();
        Self {
            negative,
            point: exponent + size(int.len()) - size(all.len() - digits.len()),
            digits: digits.trim_end_matches('0').to_owned(),
        }
    }

    fn cmp(&self, other: &Self) -> Ordering {
        let size = |n: &Self, m: &Self| n.point.cmp(&m.point).then_with(|| n.digits.cmp(&m.digits));
        match (self.negative, other.negative) {
            (false, false) => size(self, other),
            (true, true) => size(other, self),
            (negative, _) if negative => Ordering::Less,
            _ => Ordering::Greater,
        }
    }
}

/// So many items are sorted by moving each to its place.
const FEW: usize = 12;

/// Sorts `items`, equal ones staying in their order. The sort of the standard
/// library may panic with what is no total order.
pub(super) fn sort<T>(items: &mut Vec<T>, cmp: &impl Fn(&T, &T) -> Ordering) {
    if items.len() <= FEW {
        for i in 1..items.len() {
            let mut at = i;
            while at > 0 && cmp(&items[at - 1], &items[at]).is_gt() {
                items.swap(at - 1, at);
                at -= 1;
            }
        }
        return;
    }
    let mut right = items.split_off(items.len() / 2);
    sort(items, cmp);
    sort(&mut right, cmp);
    let in_order = match (items.last(), right.first()) {
        (Some(last), Some(first)) => cmp(last, first).is_le(),
        _ => true,
    };
    if in_order {
        items.append(&mut right);
        return;
    }
    let mut all = Vec::with_capacity(items.len() + right.len());
    let mut left = std::mem::take(items).into_iter().peekable();
    let mut right = right.into_iter().peekable();
    while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
        let next = if cmp(a, b).is_gt() {
            right.next()
        } else {
            left.next()
        };
        all.extend(next);
    }
    all.extend(left);
    all.extend(right);
    *items = all;
}

#[cfg(test)]
mod tests {
    use super::super::number::num;
    use super::super::read::parse;
    use super::*;

    fn value(json: &str) -> Val {
        parse(json.as_bytes()).unwrap()
    }

    #[test]
    fn literals_compare_digit_by_digit() {
        for (less, more) in [
            ("0", "5E-400"),
            ("-5E-400", "0"),
            ("-5E-400", "-0"),
            ("1E+1000", "1E+1001"),
            ("-1E+1001", "-1E+1000"),
            ("100000000000000000001", "100000000000000000002"),
            ("0.1", "0.10000000000000000000001"),
            ("9007199254740992", "9007199254740993.5"),
            ("-1.5", "-1.4"),
            ("[1,5E-400]", "[1,6E-400]"),
            ("{\"a\":1E+1000}", "{\"a\":1E+1001}"),
        ] {
            let (less, more) = (value(less), value(more));
            assert_eq!(cmp(&less, &more), Ordering::Less, "{less} {more}");
            assert_eq!(cmp(&more, &less), Ordering::Greater, "{less} {more}");
            assert!(!eq(&less, &more), "{less} {more}");
        }
        for (a, b) in [
            ("1", "1.0"),
            ("0.10", "0.1"),
            ("1E+2", "100"),
            ("-0", "0.00"),
            ("100000000000000000000", "1E+20"),
        ] {
            assert_eq!(cmp(&value(a), &value(b)), Ordering::Equal, "{a} {b}");
            assert!(eq(&value(a), &value(b)), "{a} {b}");
        }
    }

    #[test]
    fn a_computed_number_compares_as_a_double() {
        for (literal, computed) in [
            ("5E-400", 0.0),
            ("1E+1000", f64::INFINITY),
            ("100000000000000000001", 1e20),
            ("2547190522391229695", 2_547_190_522_391_230_000.0),
            ("0.10000000000000000000001", 0.1),
        ] {
            let (literal, computed) = (value(literal), num(computed));
            assert_eq!(cmp(&literal, &computed), Ordering::Equal, "{literal}");
            assert!(eq(&computed, &literal), "{literal}");
        }
    }

    #[test]
    fn nan_is_least_and_equals_nothing() {
        let nan = num(f64::NAN);
        assert_eq!(cmp(&nan, &nan), Ordering::Less);
        assert_eq!(cmp(&value("-1E+1000"), &nan), Ordering::Greater);
        assert!(!eq(&nan, &nan));
        let list: Val = [nan].into_iter().collect();
        assert!(eq(&list, &list.clone()));
    }

    #[test]
    fn kinds_have_their_places() {
        let sorted = r#"[null,false,true,-1,"","a",[],[0],{},{"a":2},{"a":1,"b":0},{"b":0}]"#;
        let Val::Arr(items) = value(sorted) else {
            panic!("an array");
        };
        for (i, a) in items.iter().enumerate() {
            for (j, b) in items.iter().enumerate() {
                assert_eq!(cmp(a, b), i.cmp(&j), "{a} {b}");
                assert_eq!(eq(a, b), i == j, "{a} {b}");
            }
        }
    }

    #[test]
    fn sorting_is_stable_and_bears_what_is_no_order() {
        for len in [0, 1, 5, FEW, FEW + 1, 100, 1000] {
            let mut items: Vec<_> = (0..len).map(|i| (i * 7919 % 13, i)).collect();
            let mut expected = items.clone();
            expected.sort_by_key(|(key, _)| *key);
            sort(&mut items, &|(a, _), (b, _)| a.cmp(b));
            assert_eq!(items, expected);
        }
        let mut items = vec![num(f64::NAN); 100];
        items.extend((0..100).map(|i| num(f64::from(100 - i))));
        sort(&mut items, &cmp);
        assert!(eq(&items[100], &num(1.0)));
    }
}
