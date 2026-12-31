//! The operators of jq: arithmetic, indexing, slicing, containment.

use std::ops::Range;

use jaq_json::{Error, Map, Num, Rc, Val, ValR};

use super::errors::{self, binary, message, unary};
use super::number::{self, double, num};
use super::order;
use super::print::bytes;

/// The longest string a repetition gives.
const MAX_REPEATED: usize = i32::MAX as usize;

/// The highest index an array is filled up to.
const MAX_INDEX: usize = (i32::MAX >> 2) as usize;

/// The longest list that is searched item by item.
const SHORT: usize = 8;

/// How deep [`contains`] compares.
const MAX_DEPTH: usize = 10_000;

/// `l + r`; an array, object or string on the left that nothing else holds
/// is extended in place.
pub(super) fn add(l: Val, r: Val) -> ValR {
    match (l, r) {
        (Val::Null, v) | (v, Val::Null) => Ok(v),
        (l @ Val::Num(_), r @ Val::Num(_)) => math(&l, &r, |l, r| l + r),
        (l @ Val::TStr(_), r @ Val::TStr(_))
        | (l @ Val::Arr(_), r @ Val::Arr(_))
        | (l @ Val::Obj(_), r @ Val::Obj(_)) => l + r,
        (l, r) => Err(binary(&l, &r, "cannot be added")),
    }
}

/// `l - r`.
pub(super) fn sub(l: Val, r: Val) -> ValR {
    match (l, r) {
        (l @ Val::Num(_), r @ Val::Num(_)) => math(&l, &r, |l, r| l - r),
        (Val::Arr(l), Val::Arr(r)) => Ok(without(l, &r)),
        (l, r) => Err(binary(&l, &r, "cannot be subtracted")),
    }
}

/// `l` without the items of `r`.
fn without(mut l: Rc<Vec<Val>>, r: &[Val]) -> Val {
    // Sorted, a long list is searched in few steps. What is found must be
    // equal all the same: NaN has its place in the order and equals nothing.
    let mut gone: Vec<&Val> = r.iter().collect();
    if gone.len() > SHORT {
        order::sort(&mut gone, &|a, b| order::cmp(a, b));
    }
    let kept = |v: &Val| {
        if gone.len() <= SHORT {
            return !gone.iter().any(|gone| order::eq(v, gone));
        }
        let found = gone.binary_search_by(|gone| order::cmp(gone, v));
        !found.is_ok_and(|i| order::eq(gone[i], v))
    };
    if !l.iter().all(kept) {
        Rc::make_mut(&mut l).retain(kept);
    }
    Val::Arr(l)
}

/// `l * r`.
pub(super) fn mul(l: Val, r: Val) -> ValR {
    match (l, r) {
        (l @ Val::Num(_), r @ Val::Num(_)) => math(&l, &r, |l, r| l * r),
        (text @ Val::TStr(_), n @ Val::Num(_)) | (n @ Val::Num(_), text @ Val::TStr(_)) => {
            repeat(&text, double(&n).unwrap_or(f64::NAN))
        }
        (Val::Obj(l), Val::Obj(r)) => merge(l, r, 0),
        (l, r) => Err(binary(&l, &r, "cannot be multiplied")),
    }
}

/// `r` put into `l`, objects at the same place into one another.
fn merge(mut l: Rc<Map>, r: Rc<Map>, depth: usize) -> ValR {
    if depth > MAX_DEPTH {
        return Err(message("Object merge too deep"));
    }
    let into = Rc::make_mut(&mut l);
    for (key, v) in Rc::unwrap_or_clone(r) {
        match (into.get_mut(&key), v) {
            (Some(place @ Val::Obj(_)), v @ Val::Obj(_)) => {
                let (Val::Obj(old), Val::Obj(new)) = (std::mem::take(place), v) else {
                    continue;
                };
                *place = merge(old, new, depth + 1)?;
            }
            (Some(place), v) => *place = v,
            (None, v) => {
                into.insert(key, v);
            }
        }
    }
    Ok(Val::Obj(l))
}

fn repeat(text: &Val, times: f64) -> ValR {
    if times.is_nan() || times < 0.0 {
        return Ok(Val::Null);
    }
    let text = bytes(text);
    let times = times as usize;
    if text.len().saturating_mul(times) >= MAX_REPEATED {
        return Err(message("Repeat string result too long"));
    }
    Ok(Val::utf8_str(text.repeat(times)))
}

/// `l / r`.
pub(super) fn div(l: Val, r: Val) -> ValR {
    match (l, r) {
        (l @ Val::Num(_), r @ Val::Num(_)) => {
            if double(&r) == Some(0.0) {
                return Err(binary(
                    &l,
                    &r,
                    "cannot be divided because the divisor is zero",
                ));
            }
            math(&l, &r, |l, r| l / r)
        }
        (l @ Val::TStr(_), r @ Val::TStr(_)) => Ok(split(&l, &r)),
        (l, r) => Err(binary(&l, &r, "cannot be divided")),
    }
}

/// `l % r`, on whole numbers.
pub(super) fn rem(l: Val, r: Val) -> ValR {
    let (Some(a), Some(b)) = (double(&l), double(&r)) else {
        return Err(binary(&l, &r, "cannot be divided (remainder)"));
    };
    if a.is_nan() || b.is_nan() {
        return Ok(num(f64::NAN));
    }
    let (a, b) = (a as i64, b as i64);
    match b {
        0 => Err(binary(
            &l,
            &r,
            "cannot be divided (remainder) because the divisor is zero",
        )),
        b => Ok(num(a.wrapping_rem(b) as f64)),
    }
}

fn math(l: &Val, r: &Val, f: fn(f64, f64) -> f64) -> ValR {
    let nan = f64::NAN;
    Ok(num(f(double(l).unwrap_or(nan), double(r).unwrap_or(nan))))
}

/// An operator: the left side, then the right one.
pub(super) type Operation = fn(Val, Val) -> ValR;

pub(super) fn eq(l: Val, r: Val) -> ValR {
    Ok(Val::Bool(order::eq(&l, &r)))
}

pub(super) fn ne(l: Val, r: Val) -> ValR {
    Ok(Val::Bool(!order::eq(&l, &r)))
}

pub(super) fn lt(l: Val, r: Val) -> ValR {
    Ok(Val::Bool(order::cmp(&l, &r).is_lt()))
}

pub(super) fn le(l: Val, r: Val) -> ValR {
    Ok(Val::Bool(order::cmp(&l, &r).is_le()))
}

pub(super) fn gt(l: Val, r: Val) -> ValR {
    Ok(Val::Bool(order::cmp(&l, &r).is_gt()))
}

pub(super) fn ge(l: Val, r: Val) -> ValR {
    Ok(Val::Bool(order::cmp(&l, &r).is_ge()))
}

/// `-v`.
pub(super) fn neg(v: &Val) -> ValR {
    match v {
        Val::Num(n) => Ok(number::negate(n)),
        v => Err(unary(v, "cannot be negated")),
    }
}

/// The parts of `text` between the separators; every character when the
/// separator is empty.
pub(super) fn split(text: &Val, separator: &Val) -> Val {
    let (Val::TStr(whole), Ok(text), Ok(separator)) = (
        text,
        std::str::from_utf8(bytes(text)),
        std::str::from_utf8(bytes(separator)),
    ) else {
        return Val::Null;
    };
    // The parts are views of the whole.
    let part = |range: Range<usize>| Val::utf8_str(whole.slice(range));
    let at = |part: &str| {
        let start = part.as_ptr() as usize - text.as_ptr() as usize;
        start..start + part.len()
    };
    if text.is_empty() {
        Val::Arr(Rc::default())
    } else if separator.is_empty() {
        text.char_indices()
            .map(|(i, c)| part(i..i + c.len_utf8()))
            .collect()
    } else {
        text.split(separator).map(|p| part(at(p))).collect()
    }
}

/// `v[key]`.
pub(super) fn index(v: &Val, key: &Val) -> ValR {
    Ok(match (v, key) {
        (Val::Obj(map), Val::TStr(_)) => map.get(key).cloned().unwrap_or_default(),
        (Val::Arr(items), Val::Num(n)) => position(n, items.len())
            .and_then(|i| items.get(i))
            .cloned()
            .unwrap_or_default(),
        (Val::Arr(items), Val::Arr(wanted)) => occurrences(items, wanted),
        (Val::Null, Val::TStr(_) | Val::Num(_) | Val::Obj(_)) => Val::Null,
        (Val::Arr(_) | Val::TStr(_), Val::Obj(bounds)) => slice(v, bounds)?,
        _ => return Err(errors::index(v, key)),
    })
}

/// Where in an array of `len` items `n` points to, counted from the end
/// when it is negative. `None` before the first item and for NaN.
pub(super) fn position(n: &Num, len: usize) -> Option<usize> {
    let i = match n {
        Num::Int(i) => i64::try_from(*i).ok()?,
        n => {
            let f = double(&Val::Num(n.clone()))?;
            if f.is_nan() {
                return None;
            }
            f as i64
        }
    };
    if i >= 0 {
        usize::try_from(i).ok()
    } else {
        len.checked_sub(usize::try_from(i.unsigned_abs()).ok()?)
    }
}

/// Where `wanted` begins in `items`.
fn occurrences(items: &[Val], wanted: &[Val]) -> Val {
    if wanted.is_empty() {
        return Val::Arr(Rc::default());
    }
    items
        .windows(wanted.len())
        .enumerate()
        .filter(|(_, window)| window.iter().zip(wanted).all(|(a, b)| order::eq(a, b)))
        .map(|(i, _)| Val::from(i))
        .collect()
}

/// The items or characters of `v` that `bounds` names.
fn slice(v: &Val, bounds: &Map) -> ValR {
    let bounds = read_bounds(bounds)?;
    Ok(match v {
        Val::Arr(items) => {
            let range = bounds.range(items.len());
            if range == (0..items.len()) {
                v.clone()
            } else {
                items[range].iter().cloned().collect()
            }
        }
        Val::TStr(text) => {
            let ascii = text.is_ascii();
            let chars = if ascii {
                text.len()
            } else {
                text.iter().filter(|&&c| c & 0xc0 != 0x80).count()
            };
            let range = bounds.range(chars);
            let range = if ascii {
                range
            } else {
                let mut starts = (0..text.len()).filter(|&i| text[i] & 0xc0 != 0x80);
                let start = starts.clone().nth(range.start).unwrap_or(text.len());
                let end = starts.nth(range.end).unwrap_or(text.len());
                start..end
            };
            Val::utf8_str(text.slice(range))
        }
        _ => Val::Null,
    })
}

struct Bounds {
    from: f64,
    to: Option<f64>,
}

fn read_bounds(bounds: &Map) -> Result<Bounds, Error> {
    let bound = |name: &str| match bounds.get(&Val::from(name.to_owned())) {
        Some(Val::Null) => Ok(None),
        Some(n @ Val::Num(_)) => Ok(double(n)),
        _ => Err(message("Array/string slice indices must be integers")),
    };
    Ok(Bounds {
        from: bound("start")?.unwrap_or(0.0),
        to: bound("end")?,
    })
}

impl Bounds {
    /// Rounded outward and cut to `len`.
    fn range(&self, len: usize) -> Range<usize> {
        let size = len as f64;
        let place = |f: f64| if f < 0.0 { f + size } else { f };
        let from = place(self.from).max(0.0).min(size) as usize;
        let to = self.to.filter(|to| !to.is_nan()).map_or(size, place);
        // A negative one is before `from`, wherever that is.
        let to = to.min(size).ceil() as usize;
        from..to.max(from)
    }
}

/// Whether `v` has `key`.
pub(super) fn has(v: &Val, key: &Val) -> ValR {
    match (v, key) {
        (Val::Null, _) => Ok(Val::Bool(false)),
        (Val::Obj(map), Val::TStr(_)) => Ok(Val::from(map.contains_key(key))),
        (Val::Arr(items), Val::Num(_)) => {
            let i = double(key).unwrap_or(f64::NAN);
            Ok(Val::from(i > -1.0 && (i as usize) < items.len()))
        }
        _ => Err(message(format!(
            "Cannot check whether {} has a {} key",
            errors::kind(v),
            errors::kind(key)
        ))),
    }
}

/// Whether `a` contains `b`.
pub(super) fn contains(a: &Val, b: &Val) -> ValR {
    // To jq true and false are of two kinds.
    let differ = matches!((a, b), (Val::Bool(a), Val::Bool(b)) if a != b);
    if differ || errors::kind(a) != errors::kind(b) {
        return Err(binary(a, b, "cannot have their containment checked"));
    }
    contains_at(a, b, 0).map(Val::from)
}

fn contains_at(a: &Val, b: &Val, depth: usize) -> Result<bool, Error> {
    if depth > MAX_DEPTH {
        return Err(message("Containment check too deep"));
    }
    match (a, b) {
        (Val::Obj(a), Val::Obj(b)) => {
            for (key, b) in b.iter() {
                match a.get(key) {
                    Some(a) if a_kind_contains(a, b, depth)? => {}
                    _ => return Ok(false),
                }
            }
            Ok(true)
        }
        (Val::Arr(a), Val::Arr(b)) => {
            for b in b.iter() {
                let mut found = false;
                for a in a.iter() {
                    if a_kind_contains(a, b, depth)? {
                        found = true;
                        break;
                    }
                }
                if !found {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Val::TStr(a), Val::TStr(b)) => Ok(find(a, b).is_some()),
        (a, b) => Ok(order::eq(a, b)),
    }
}

/// Inside a value, one of another kind is just not contained.
fn a_kind_contains(a: &Val, b: &Val, depth: usize) -> Result<bool, Error> {
    if errors::kind(a) == errors::kind(b) {
        contains_at(a, b, depth + 1)
    } else {
        Ok(false)
    }
}

/// Where `needle` is in `text`.
fn find(text: &[u8], needle: &[u8]) -> Option<usize> {
    let (text, needle) = (
        std::str::from_utf8(text).ok()?,
        std::str::from_utf8(needle).ok()?,
    );
    text.find(needle)
}

/// The place `v[key] = …` writes to, made when it is not there.
pub(super) fn place<'v>(v: &'v mut Val, key: &Val) -> Result<&'v mut Val, Error> {
    if matches!(v, Val::Null) {
        *v = match key {
            Val::TStr(_) => Val::obj(Map::default()),
            Val::Num(_) => Val::Arr(Rc::default()),
            _ => return Err(errors::index(v, key)),
        };
    }
    match (v, key) {
        (Val::Obj(map), Val::TStr(_)) => Ok(Rc::make_mut(map).entry(key.clone()).or_default()),
        (Val::Arr(items), Val::Num(n)) => {
            if double(key).is_some_and(f64::is_nan) {
                return Err(message("Cannot set array element at NaN index"));
            }
            let i = position(n, items.len())
                .ok_or_else(|| message("Out of bounds negative array index"))?;
            if i > MAX_INDEX {
                return Err(message("Array index too large"));
            }
            let items = Rc::make_mut(items);
            if i >= items.len() {
                items.resize(i + 1, Val::Null);
            }
            Ok(&mut items[i])
        }
        (Val::Arr(_), Val::Arr(_)) => Err(message("Cannot update field at array index of array")),
        (v, key) => Err(errors::index(v, key)),
    }
}

/// Puts `new` in the place of a slice of `v`.
pub(super) fn replace_slice(v: &mut Val, bounds: &Map, new: Val) -> Result<(), Error> {
    if matches!(v, Val::Null) {
        *v = Val::Arr(Rc::default());
    }
    let Val::Arr(items) = v else {
        return Err(message("Cannot update string slices"));
    };
    let range = read_bounds(bounds)?.range(items.len());
    let Val::Arr(new) = new else {
        return Err(message(
            "A slice of an array can only be assigned another array",
        ));
    };
    Rc::make_mut(items).splice(range, new.iter().cloned());
    Ok(())
}

/// `v` without `keys`, which are sorted.
pub(super) fn delete_keys(v: &mut Val, keys: &[Val]) -> Result<(), Error> {
    if keys.is_empty() {
        return Ok(());
    }
    match v {
        Val::Null => Ok(()),
        Val::Obj(map) => {
            if let Some(key) = keys.iter().find(|key| !matches!(key, Val::TStr(_))) {
                return Err(message(format!(
                    "Cannot delete {} field of object",
                    errors::kind(key)
                )));
            }
            if keys.iter().any(|key| map.contains_key(key)) {
                let map = Rc::make_mut(map);
                if let [key] = keys {
                    map.shift_remove(key);
                } else {
                    map.retain(|key, _| keys.binary_search(key).is_err());
                }
            }
            Ok(())
        }
        Val::Arr(items) => {
            let mut gone = vec![false; items.len()];
            for key in keys {
                match key {
                    Val::Num(n) => {
                        if let Some(gone) = position(n, items.len()).and_then(|i| gone.get_mut(i)) {
                            *gone = true;
                        }
                    }
                    Val::Obj(bounds) => gone[read_bounds(bounds)?.range(items.len())].fill(true),
                    key => {
                        return Err(message(format!(
                            "Cannot delete {} element of array",
                            errors::kind(key)
                        )));
                    }
                }
            }
            if gone.contains(&true) {
                let mut gone = gone.into_iter();
                Rc::make_mut(items).retain(|_| !gone.next().unwrap_or(false));
            }
            Ok(())
        }
        v => Err(message(format!(
            "Cannot delete fields from {}",
            errors::kind(v)
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::super::read::parse;
    use super::*;

    #[test]
    fn what_is_contained() {
        for (a, b, expected) in [
            (r#"{"a":1}"#, r#"{"b":null}"#, false),
            (r#"{"a":[1,"xy"]}"#, r#"{"a":["x"]}"#, true),
            (r#"[[1],"a"]"#, r#"["b"]"#, false),
            ("null", "null", true),
        ] {
            let [a, b] = [a, b].map(|text| parse(text.as_bytes()).unwrap());
            assert_eq!(contains(&a, &b).unwrap(), Val::Bool(expected));
        }
        assert!(contains(&Val::Null, &Val::Bool(true)).is_err());
    }

    #[test]
    fn what_has_a_key() {
        for (v, key, expected) in [
            (r#"{"a":null}"#, r#""a""#, Some(true)),
            ("[1]", "0.5", Some(true)),
            ("[1]", "-1", Some(false)),
            ("null", r#""a""#, Some(false)),
            ("null", "[]", Some(false)),
            ("[1]", r#""a""#, None),
        ] {
            let [v, key] = [v, key].map(|text| parse(text.as_bytes()).unwrap());
            assert_eq!(has(&v, &key).ok(), expected.map(Val::Bool));
        }
    }
}
