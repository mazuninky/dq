//! Sorting, grouping, sums and streams of arrays and objects.

use std::cmp::Ordering;
use std::iter::from_fn;

use jaq_core::box_iter::box_once;
use jaq_core::native::v as values;
use jaq_core::{Exn, ValX};
use jaq_json::{Error, Map, Rc, Val, ValR};

use super::errors::{self, binary, message, unary};
use super::native::{Fun, Outs, filters, one, value};
use super::number::{self, double, num};
use super::strings::length;
use super::{ops, order, path};

/// The items of an array or the values of an object.
fn items(v: Val) -> Result<Vec<Val>, Error> {
    match v {
        Val::Arr(items) => Ok(Rc::unwrap_or_clone(items)),
        Val::Obj(map) => Ok(Rc::unwrap_or_clone(map).into_values().collect()),
        v => Err(errors::iterate(&v)),
    }
}

fn array(items: Vec<Val>) -> Val {
    Val::Arr(Rc::new(items))
}

/// A sum that grows in place.
enum Sum {
    Value(Val),
    Text(Vec<u8>),
}

impl Sum {
    fn add(self, v: Val) -> Result<Self, Error> {
        Ok(match (self, v) {
            (Self::Text(mut text), Val::TStr(more)) => {
                text.extend_from_slice(&more);
                Self::Text(text)
            }
            (Self::Text(text), v) => Self::Value(ops::add(Val::utf8_str(text), v)?),
            (Self::Value(Val::Null), Val::TStr(text)) => Self::Text(text.to_vec()),
            (Self::Value(sum), v) => Self::Value(ops::add(sum, v)?),
        })
    }

    fn done(self) -> Val {
        match self {
            Self::Value(v) => v,
            Self::Text(text) => Val::utf8_str(text),
        }
    }
}

fn sum<'a>(outs: impl Iterator<Item = ValX<'a, Val>>) -> ValX<'a, Val> {
    let mut sum = Sum::Value(Val::Null);
    for out in outs {
        sum = sum.add(out?)?;
    }
    Ok(sum.done())
}

fn join(v: Val, separator: &Val) -> ValR {
    let mut sum = Sum::Value(Val::Null);
    for (i, item) in items(v)?.into_iter().enumerate() {
        sum = if i == 0 {
            Sum::Text(Vec::new())
        } else {
            sum.add(separator.clone())?
        };
        sum = match item {
            Val::Null => sum.add(Val::utf8_str("")),
            Val::Bool(b) => sum.add(Val::utf8_str(if b { "true" } else { "false" })),
            Val::Num(n) => {
                let mut text = Vec::new();
                number::write(&mut text, &n);
                sum.add(Val::utf8_str(text))
            }
            item => sum.add(item),
        }?;
    }
    Ok(match sum {
        Sum::Value(Val::Null) => Val::utf8_str(""),
        sum => sum.done(),
    })
}

fn flatten_into(out: &mut Vec<Val>, v: Val, depth: Result<f64, &Val>) -> Result<(), Error> {
    for item in items(v)? {
        if matches!(item, Val::Arr(_)) && depth != Ok(0.0) {
            let depth = depth.map_err(|v| binary(v, &num(1.0), "cannot be subtracted"))?;
            flatten_into(out, item, Ok(depth - 1.0))?;
        } else {
            out.push(item);
        }
    }
    Ok(())
}

fn flatten(v: Val, depth: &Val) -> ValR {
    // What else is no number is above every number, and wrong as soon as it
    // is counted down.
    let depth = match depth {
        Val::Num(_) => Ok(double(depth).unwrap_or(f64::NAN)),
        Val::Null | Val::Bool(_) => Ok(-1.0),
        depth => Err(depth),
    };
    if depth.is_ok_and(|depth| depth < 0.0) {
        return Err(message("flatten depth must not be negative"));
    }
    let mut out = Vec::new();
    flatten_into(&mut out, v, depth)?;
    Ok(array(out))
}

fn flatten_all(v: Val) -> ValR {
    let mut out = Vec::new();
    flatten_into(&mut out, v, Ok(f64::INFINITY))?;
    Ok(array(out))
}

fn sorted_keys(map: &Map) -> Vec<Val> {
    let mut keys: Vec<Val> = map.keys().cloned().collect();
    keys.sort_unstable();
    keys
}

fn keys(v: &Val, sorted: bool) -> ValR {
    match v {
        Val::Obj(map) if sorted => Ok(array(sorted_keys(map))),
        Val::Obj(map) => Ok(map.keys().cloned().collect()),
        Val::Arr(items) => Ok((0..items.len()).map(Val::from).collect()),
        v => Err(unary(v, "has no keys")),
    }
}

fn text(s: &'static str) -> Val {
    Val::utf8_str(s)
}

fn to_entries(v: Val) -> ValR {
    let (key, value) = (text("key"), text("value"));
    let entry = |k: Val, v: Val| {
        let mut map = Map::with_capacity_and_hasher(2, Default::default());
        map.insert(key.clone(), k);
        map.insert(value.clone(), v);
        Val::obj(map)
    };
    Ok(match v {
        Val::Obj(map) => Rc::unwrap_or_clone(map)
            .into_iter()
            .map(|(k, v)| entry(k, v))
            .collect(),
        Val::Arr(items) => Rc::unwrap_or_clone(items)
            .into_iter()
            .enumerate()
            .map(|(i, v)| entry(Val::from(i), v))
            .collect(),
        v => return Err(unary(&v, "has no keys")),
    })
}

fn from_entries(v: Val) -> ValR {
    let names = ["key", "Key", "name", "Name"].map(text);
    let (value, value_too) = (text("value"), text("Value"));
    let mut map = Map::default();
    for entry in items(v)? {
        let mut key = Val::Null;
        for name in &names {
            key = ops::index(&entry, name)?;
            if !matches!(key, Val::Null | Val::Bool(false)) {
                break;
            }
        }
        let value = if ops::has(&entry, &value)? == Val::Bool(true) {
            ops::index(&entry, &value)?
        } else {
            ops::index(&entry, &value_too)?
        };
        map.insert(object_key(key)?, value);
    }
    Ok(Val::obj(map))
}

/// `key` when it can be the key of an object.
pub(super) fn object_key(key: Val) -> ValR {
    match key {
        Val::TStr(_) => Ok(key),
        key => Err(message(format!(
            "Cannot use {} as object key",
            errors::describe(&key)
        ))),
    }
}

fn reverse(v: Val) -> ValR {
    match v {
        Val::Arr(mut items) => {
            Rc::make_mut(&mut items).reverse();
            Ok(Val::Arr(items))
        }
        Val::Null => Ok(array(Vec::new())),
        Val::Obj(map) if map.is_empty() => Ok(array(Vec::new())),
        Val::TStr(s) if s.is_empty() => Ok(array(Vec::new())),
        Val::Bool(_) => Err(unary(&v, "has no length")),
        Val::Num(_) if double(&v) == Some(0.0) => Ok(array(Vec::new())),
        v => {
            let last = super::strings::length(&v)?;
            Err(errors::index(&v, &ops::sub(last, Val::from(1_usize))?))
        }
    }
}

fn sort(v: Val) -> Result<Vec<Val>, Error> {
    match v {
        Val::Arr(items) => {
            let mut items = Rc::unwrap_or_clone(items);
            order::sort(&mut items, &order::cmp);
            Ok(items)
        }
        v => Err(unary(&v, "cannot be sorted, as it is not an array")),
    }
}

/// The least or the greatest item; among equal ones the first least and the
/// last greatest.
fn extreme(v: &Val, greatest: bool) -> ValR {
    match v {
        Val::Arr(items) => {
            let found = items.iter().reduce(|found, item| {
                if order::cmp(item, found).is_lt() == greatest {
                    found
                } else {
                    item
                }
            });
            Ok(found.cloned().unwrap_or_default())
        }
        v => Err(binary(v, v, "cannot be iterated over")),
    }
}

/// What an item is sorted by: all outputs of a filter, one as a rule.
enum Key {
    One(Val),
    Many(Vec<Val>),
}

impl Key {
    fn values(&self) -> &[Val] {
        match self {
            Self::One(v) => std::slice::from_ref(v),
            Self::Many(vs) => vs,
        }
    }

    fn cmp(&self, other: &Self) -> Ordering {
        order::lists(self.values(), other.values())
    }
}

/// The items of `v` with their keys. An object has items too, but no order.
fn keyed<'a>(
    v: Val,
    by: impl Fn(Val) -> Outs<'a>,
    refusal: &str,
) -> ValX<'a, Vec<(Key, Val)>, Val> {
    let object = matches!(v, Val::Obj(_)).then(|| v.clone());
    let mut keyed = Vec::new();
    for item in items(v)? {
        let mut outs = by(item.clone());
        let key = match (outs.next().transpose()?, outs.next().transpose()?) {
            (Some(one), None) => Key::One(one),
            (one, two) => {
                let mut many: Vec<Val> = one.into_iter().chain(two).collect();
                for out in outs {
                    many.push(out?);
                }
                Key::Many(many)
            }
        };
        keyed.push((key, item));
    }
    let Some(object) = object else {
        return Ok(keyed);
    };
    let keys = keyed.iter().map(|(key, _)| array(key.values().to_vec()));
    Err(binary(&object, &keys.collect(), refusal).into())
}

const UNSORTABLE: &str = "cannot be sorted, as they are not both arrays";

fn sorted_by<'a>(v: Val, by: impl Fn(Val) -> Outs<'a>) -> ValX<'a, Vec<(Key, Val)>, Val> {
    let mut keyed = keyed(v, by, UNSORTABLE)?;
    order::sort(&mut keyed, &|(a, _), (b, _)| a.cmp(b));
    Ok(keyed)
}

fn group_by<'a>(v: Val, by: impl Fn(Val) -> Outs<'a>) -> ValX<'a, Val> {
    let mut groups = Vec::new();
    let mut group = Vec::new();
    // The key of the first item in the group: two that equal it may differ.
    let mut first: Option<Key> = None;
    for (key, item) in sorted_by(v, by)? {
        if first.as_ref().is_none_or(|first| first.cmp(&key).is_ne()) {
            if !group.is_empty() {
                groups.push(array(std::mem::take(&mut group)));
            }
            first = Some(key);
        }
        group.push(item);
    }
    if !group.is_empty() {
        groups.push(array(group));
    }
    Ok(array(groups))
}

fn unique_by<'a>(v: Val, by: impl Fn(Val) -> Outs<'a>) -> ValX<'a, Val> {
    let mut keyed = sorted_by(v, by)?;
    keyed.dedup_by(|(a, _), (b, _)| b.cmp(a).is_eq());
    Ok(keyed.into_iter().map(|(_, item)| item).collect())
}

fn extreme_by<'a>(v: Val, by: impl Fn(Val) -> Outs<'a>, greatest: bool) -> ValX<'a, Val> {
    let keyed = keyed(v, by, "cannot be iterated over")?;
    let found = keyed.into_iter().reduce(|found, item| {
        if item.0.cmp(&found.0).is_lt() == greatest {
            found
        } else {
            item
        }
    });
    Ok(found.map(|(_, item)| item).unwrap_or_default())
}

/// `range(from; to)`, on numbers only.
fn range<'a>(from: &Val, to: &Val) -> Outs<'a> {
    let (Val::Num(_), Val::Num(_), Some(mut at), Some(to)) = (from, to, double(from), double(to))
    else {
        return one(Err(message("Range bounds must be numeric")));
    };
    Box::new(from_fn(move || {
        (at < to).then(|| {
            let out = num(at);
            at += 1.0;
            Ok(out)
        })
    }))
}

/// `range(from; to; by)`: jq adds with `+` and compares with `<`, so it
/// takes any values.
fn range_by<'a>(from: Val, to: Val, by: Val) -> Outs<'a> {
    let zero = Val::from(0_usize);
    let wanted = match order::cmp(&by, &zero) {
        Ordering::Greater => Ordering::Less,
        Ordering::Less => Ordering::Greater,
        Ordering::Equal => return Box::new(std::iter::empty()),
    };
    let mut next = Some(Ok(from));
    Box::new(from_fn(move || match next.take()? {
        Ok(at) => (order::cmp(&at, &to) == wanted).then(|| {
            next = Some(ops::add(at.clone(), by.clone()));
            Ok(at)
        }),
        Err(e) => Some(Err(Exn::from(e))),
    }))
}

/// The events of `tostream`: every leaf with its path, and the path of the
/// last item when a container ends.
pub(super) fn events(v: Val) -> impl Iterator<Item = Val> {
    let mut path: Vec<Val> = Vec::new();
    let mut open: Vec<std::vec::IntoIter<(Val, Val)>> = Vec::new();
    let mut next = Some(v);
    from_fn(move || {
        loop {
            if let Some(v) = next.take() {
                let entries: Vec<(Val, Val)> = match v {
                    Val::Arr(items) if !items.is_empty() => {
                        let items = Rc::unwrap_or_clone(items).into_iter().enumerate();
                        items.map(|(i, v)| (Val::from(i), v)).collect()
                    }
                    Val::Obj(map) if !map.is_empty() => {
                        Rc::unwrap_or_clone(map).into_iter().collect()
                    }
                    leaf => return Some(array(vec![array(path.clone()), leaf])),
                };
                open.push(entries.into_iter());
                path.push(Val::Null);
            }
            match open.last_mut()?.next() {
                Some((key, v)) => {
                    if let Some(last) = path.last_mut() {
                        *last = key;
                    }
                    next = Some(v);
                }
                None => {
                    open.pop();
                    let end = array(vec![array(path.clone())]);
                    path.pop();
                    return Some(end);
                }
            }
        }
    })
}

/// `fromstream`: the values the events of `outs` build.
fn from_stream<'a>(mut outs: Outs<'a>) -> Outs<'a> {
    let first = Val::from(0_usize);
    let mut value = Val::Null;
    let mut step = move |event: Val| -> Result<Option<Val>, Error> {
        let path = ops::index(&event, &first)?;
        let keys = match &path {
            Val::Arr(keys) => &keys[..],
            _ => &[],
        };
        let whole = match &event {
            Val::Arr(event) if event.len() == 2 => {
                if !matches!(path, Val::Arr(_) | Val::Null) {
                    // jq keeps the value in an object, under this key.
                    let place = array(vec![Val::utf8_str("x")]);
                    return Err(binary(&place, &path, "cannot be added"));
                }
                path::set(&mut value, keys, event[1].clone())?;
                keys.is_empty()
            }
            _ => double(&length(&path)?) == Some(1.0),
        };
        Ok(whole.then(|| std::mem::take(&mut value)))
    };
    Box::new(from_fn(move || {
        loop {
            match outs.next()? {
                Ok(event) => match step(event) {
                    Ok(None) => {}
                    Ok(Some(v)) => return Some(Ok(v)),
                    Err(e) => return Some(Err(e.into())),
                },
                Err(e) => return Some(Err(e)),
            }
        }
    }))
}

fn transpose(v: &Val) -> ValR {
    let rows: Vec<&Val> = match v {
        Val::Arr(rows) => rows.iter().collect(),
        Val::Obj(map) => map.values().collect(),
        v => return Err(errors::iterate(v)),
    };
    let mut width = 0.0;
    for row in &rows {
        width = f64::max(width, double(&length(row)?).unwrap_or_default());
    }
    // Only a row that is no array has a length that is no size.
    let width = width as usize;
    let odd = |row: &&&Val| !matches!(row, Val::Arr(_) | Val::Null);
    if let Some(row) = rows.iter().find(odd).filter(|_| width > 0) {
        return Err(errors::index(row, &Val::from(0_usize)));
    }
    let cell = |row: &Val, i: usize| match row {
        Val::Arr(row) => row.get(i).cloned().unwrap_or_default(),
        _ => Val::Null,
    };
    Ok((0..width)
        .map(|i| rows.iter().map(|row| cell(row, i)).collect())
        .collect())
}

/// `bsearch`: where `wanted` is in a sorted array, or `-1 - i` when it would
/// go to `i`. Which one of equal items is found, and that NaN never is, comes
/// from the way jq halves and from the order in which it compares.
fn search(v: &Val, wanted: &Val) -> ValR {
    let Val::Arr(items) = v else {
        return Err(unary(v, "cannot be searched from"));
    };
    let (mut start, mut end) = (0, items.len());
    while start < end {
        let middle = (start + end) / 2;
        match order::cmp(wanted, &items[middle]) {
            Ordering::Equal => return Ok(Val::from(middle)),
            Ordering::Less => end = middle,
            Ordering::Greater => start = middle + 1,
        }
    }
    Ok(num(-1.0 - start as f64))
}

/// A filter that takes a filter to sort by.
macro_rules! by {
    ($name:literal, $f:expr) => {
        value!($name, filters(1), |mut cv| {
            let (by, ctx) = cv.0.pop_fun();
            box_once($f(cv.1, |v| by.run((ctx.clone(), v))))
        })
    };
}

pub(super) fn funs() -> Vec<Fun> {
    vec![
        value!("add", values(0), |cv| box_once(
            items(cv.1)
                .map_err(Exn::from)
                .and_then(|items| sum(items.into_iter().map(Ok)))
        )),
        value!("add", filters(1), |mut cv| {
            let (f, ctx) = cv.0.pop_fun();
            box_once(sum(f.run((ctx, cv.1))))
        }),
        value!("join", values(1), |mut cv| {
            let separator = cv.0.pop_var();
            one(join(cv.1, &separator))
        }),
        value!("flatten", values(0), |cv| one(flatten_all(cv.1))),
        value!("flatten", values(1), |mut cv| {
            let depth = cv.0.pop_var();
            one(flatten(cv.1, &depth))
        }),
        value!("keys", values(0), |cv| one(keys(&cv.1, true))),
        value!("keys_unsorted", values(0), |cv| one(keys(&cv.1, false))),
        value!("to_entries", values(0), |cv| one(to_entries(cv.1))),
        value!("from_entries", values(0), |cv| one(from_entries(cv.1))),
        value!("reverse", values(0), |cv| one(reverse(cv.1))),
        value!("sort", values(0), |cv| one(sort(cv.1).map(array))),
        value!("unique", values(0), |cv| one(sort(cv.1).map(
            |mut items| {
                items.dedup_by(|a, b| order::cmp(b, a).is_eq());
                array(items)
            }
        ))),
        value!("min", values(0), |cv| one(extreme(&cv.1, false))),
        value!("max", values(0), |cv| one(extreme(&cv.1, true))),
        by!("sort_by", |v, by| sorted_by(v, by).map(|keyed| {
            keyed.into_iter().map(|(_, item)| item).collect::<Val>()
        })),
        by!("group_by", group_by),
        by!("unique_by", unique_by),
        by!("min_by", |v, by| extreme_by(v, by, false)),
        by!("max_by", |v, by| extreme_by(v, by, true)),
        value!("_range", values(2), |mut cv| {
            let to = cv.0.pop_var();
            let from = cv.0.pop_var();
            range(&from, &to)
        }),
        value!("range", values(3), |mut cv| {
            let by = cv.0.pop_var();
            let to = cv.0.pop_var();
            let from = cv.0.pop_var();
            range_by(from, to, by)
        }),
        value!("tostream", values(0), |cv| Box::new(events(cv.1).map(Ok))),
        value!("fromstream", filters(1), |mut cv| {
            let (f, ctx) = cv.0.pop_fun();
            from_stream(f.run((ctx, cv.1)))
        }),
        value!("transpose", values(0), |cv| one(transpose(&cv.1))),
        value!("bsearch", values(1), |mut cv| {
            let wanted = cv.0.pop_var();
            one(search(&cv.1, &wanted))
        }),
        value!("has", values(1), |mut cv| {
            let key = cv.0.pop_var();
            one(ops::has(&cv.1, &key))
        }),
        value!("contains", values(1), |mut cv| {
            let part = cv.0.pop_var();
            one(ops::contains(&cv.1, &part))
        }),
        value!("type", values(0), |cv| one(Ok(text(errors::kind(&cv.1))))),
    ]
}
