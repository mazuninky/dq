//! Reading, writing and deleting by path, and the filters that are paths.
//!
//! A path is an array of keys, indices and slices. jaq has assignments of its
//! own, but they fail on what is not there and take several outputs apart;
//! here an update is jq's: collect the paths, then write one after another,
//! each in place.

use std::cell::RefCell;
use std::iter::from_fn;
use std::sync::atomic::Ordering::Relaxed;

use jaq_core::box_iter::{BoxIter, box_once};
use jaq_core::native::v as values;
use jaq_core::{Exn, Native, ValT as _, ValX};
use jaq_json::{Error, Rc, Val, ValR};

use super::errors::{self, message};
use super::native::{
    D, Fun, Outs, among_paths, check_place, filters, finish_path, mixed, one, step_to_constant,
    value,
};
use super::{ops, order};

/// The longest path that is written to.
const MAX_LENGTH: usize = 10_000;

fn keys(path: &Val) -> Result<&[Val], Error> {
    match path {
        Val::Arr(keys) if keys.len() > MAX_LENGTH => Err(message("Path too deep")),
        Val::Arr(keys) => Ok(keys),
        _ => Err(message("Path must be specified as an array")),
    }
}

/// What is at `path` in `v`: null where nothing is.
pub(super) fn get(v: &Val, path: &[Val]) -> ValR {
    let Some((key, rest)) = path.split_first() else {
        return Ok(v.clone());
    };
    match (v, key) {
        (Val::Obj(map), Val::TStr(_)) => get(map.get(key).unwrap_or(&Val::Null), rest),
        (v, key) => get(&ops::index(v, key)?, rest),
    }
}

/// Puts `new` at `path` in `v`, making what the path goes through.
pub(super) fn set(v: &mut Val, path: &[Val], new: Val) -> Result<(), Error> {
    let mut place = v;
    for (i, key) in path.iter().enumerate() {
        if let Val::Obj(bounds) = key
            && !matches!(place, Val::Obj(_))
        {
            let mut part = ops::index(place, key)?;
            set(&mut part, &path[i + 1..], new)?;
            return ops::replace_slice(place, bounds, part);
        }
        place = ops::place(place, key)?;
    }
    *place = new;
    Ok(())
}

/// Moves what is at `path` out of `v`, so that whoever changes it holds it
/// alone; null where nothing is, and nothing is made.
fn take(v: &mut Val, path: &[Val]) -> ValR {
    let mut place = v;
    for (i, key) in path.iter().enumerate() {
        place = match (place, key) {
            (Val::Null, _) => return Ok(Val::Null),
            (Val::Obj(map), Val::TStr(_)) => match Rc::make_mut(map).get_mut(key) {
                Some(v) => v,
                None => return Ok(Val::Null),
            },
            (Val::Arr(items), Val::Num(n)) => {
                let at = ops::position(n, items.len()).filter(|&i| i < items.len());
                match at {
                    Some(i) => &mut Rc::make_mut(items)[i],
                    None => return Ok(Val::Null),
                }
            }
            (v, _) => return get(v, &path[i..]),
        };
    }
    Ok(std::mem::take(place))
}

/// Removes everything at `paths` from `v`.
fn delete(v: &mut Val, mut paths: Vec<Vec<Val>>) -> Result<(), Error> {
    order::sort(&mut paths, &|a, b| order::lists(a, b));
    match paths.first() {
        None => Ok(()),
        Some(path) if path.is_empty() => {
            *v = Val::Null;
            Ok(())
        }
        Some(_) => delete_sorted(v, &paths, 0),
    }
}

/// Removes `paths`, which are sorted, longer than `depth` and the same up to
/// it, from the value there.
fn delete_sorted(v: &mut Val, paths: &[Vec<Val>], depth: usize) -> Result<(), Error> {
    let mut whole = Vec::new();
    let mut end = paths.len();
    // From the last one on, so that indices still to come stay right.
    while end > 0 {
        let key = &paths[end - 1][depth];
        let start = paths[..end]
            .iter()
            .rposition(|path| !order::eq(&path[depth], key))
            // NaN is not even itself.
            .map_or(0, |i| (i + 1).min(end - 1));
        let group = &paths[start..end];
        end = start;
        if group[0].len() == depth + 1 {
            whole.push(key.clone());
            continue;
        }
        match (&mut *v, key) {
            (Val::Null, _) => {}
            (Val::Obj(map), Val::TStr(_)) => {
                if map.get(key).is_some_and(|v| !matches!(v, Val::Null))
                    && let Some(v) = Rc::make_mut(map).get_mut(key)
                {
                    delete_sorted(v, group, depth + 1)?;
                }
            }
            (Val::Arr(items), Val::Num(n)) => {
                if let Some(i) = ops::position(n, items.len()).filter(|&i| i < items.len()) {
                    delete_sorted(&mut Rc::make_mut(items)[i], group, depth + 1)?;
                }
            }
            (v, Val::Obj(bounds)) => {
                let mut part = ops::index(v, key)?;
                delete_sorted(&mut part, group, depth + 1)?;
                ops::replace_slice(v, bounds, part)?;
            }
            (v, key) => return Err(errors::index(v, key)),
        }
    }
    whole.reverse();
    ops::delete_keys(v, &whole)
}

fn delete_paths(mut v: Val, paths: &Val) -> ValR {
    let Val::Arr(paths) = paths else {
        return Err(message("Paths must be specified as an array"));
    };
    let paths = paths.iter().map(|path| match path {
        Val::Arr(keys) if keys.len() > MAX_LENGTH => Err(message("Path too deep")),
        Val::Arr(keys) => Ok(keys.to_vec()),
        path => Err(message(format!(
            "Path must be specified as array, not {}",
            errors::kind(path)
        ))),
    });
    delete(&mut v, paths.collect::<Result<_, _>>()?)?;
    Ok(v)
}

/// The key lists of the paths a filter gives, in order.
macro_rules! paths {
    ($filter:expr, $v:expr) => {{
        let (id, ctx) = $filter;
        id.paths((ctx, ($v, Default::default()))).map(|out| {
            let (_, path) = out?;
            let keys = finish_path!(path)?;
            if keys.len() > MAX_LENGTH {
                return Err(Exn::from(message("Path too deep")));
            }
            Ok(keys)
        })
    }};
}

/// Puts the first output of `update` in the place of what is at each path,
/// and deletes the place when there is none.
///
/// Until the end the old value stays there, and later paths see it. It is
/// only kept if `one` does not say that there is an output.
fn modify<'a>(
    mut v: Val,
    paths: Vec<Vec<Val>>,
    one: bool,
    update: impl Fn(Val) -> Outs<'a>,
) -> ValX<'a, Val> {
    let mut gone = Vec::new();
    let mut paths = paths.into_iter();
    while let Some(path) = paths.next() {
        let old = take(&mut v, &path)?;
        let kept = (!one && paths.len() > 0).then(|| old.clone());
        match update(old).next() {
            Some(new) => set(&mut v, &path, new?)?,
            None => {
                // Null may be there because nothing is.
                if let Some(old) = kept.filter(|old| !matches!(old, Val::Null)) {
                    set(&mut v, &path, old)?;
                }
                gone.push(path);
            }
        }
    }
    delete(&mut v, gone)?;
    Ok(v)
}

/// [`modify`] for `.[]`.
fn modify_items<'a>(mut v: Val, update: impl Fn(Val) -> Outs<'a>) -> ValX<'a, Val> {
    let mut error = None;
    let mut keep = |place: &mut Val| {
        if error.is_some() {
            return true;
        }
        match update(std::mem::take(place)).next() {
            Some(Ok(new)) => {
                *place = new;
                true
            }
            Some(Err(e)) => {
                error = Some(e);
                true
            }
            None => false,
        }
    };
    match &mut v {
        Val::Arr(items) => Rc::make_mut(items).retain_mut(&mut keep),
        Val::Obj(map) => Rc::make_mut(map).retain(|_, place| keep(place)),
        v => return Err(errors::iterate(v).into()),
    }
    error.map_or(Ok(v), Err)
}

/// `try … catch …`: the outputs up to the first error, then those of
/// `handler` for it. An end by `halt` is none.
fn catch<'a, T: 'a>(
    mut outs: impl Iterator<Item = ValX<'a, T, Val>> + 'a,
    handler: impl Fn(Val) -> BoxIter<'a, ValX<'a, T, Val>> + 'a,
) -> BoxIter<'a, ValX<'a, T, Val>> {
    let mut rest = None;
    Box::new(from_fn(move || {
        loop {
            if let Some(rest) = &mut rest {
                return Iterator::next(rest);
            }
            match outs.next()? {
                Ok(out) => return Some(Ok(out)),
                Err(e) => match e.get_err() {
                    Ok(e) => rest = Some(handler(errors::caught(e))),
                    Err(end) => return Some(Err(end)),
                },
            }
        }
    }))
}

fn pair(a: Val, b: Val) -> Val {
    Val::Arr(Rc::new(vec![a, b]))
}

/// The outputs up to the error that `break` raises for the label `number`.
/// To jq a `break` is an error like others: who catches it may raise it again.
fn until_break<'a, T: 'a>(
    mut outs: impl Iterator<Item = ValX<'a, T, Val>> + 'a,
    number: Val,
) -> BoxIter<'a, ValX<'a, T, Val>> {
    Box::new(from_fn(move || match outs.next()? {
        Ok(out) => Some(Ok(out)),
        Err(e) => match e.get_err() {
            Ok(e) if is_break(&e.clone().into_val(), &number) => None,
            Ok(e) => Some(Err(e.into())),
            Err(end) => Some(Err(end)),
        },
    }))
}

/// Whether `error` is what [`broken`] gives for `number`.
fn is_break(error: &Val, number: &Val) -> bool {
    let Val::Obj(map) = error else {
        return false;
    };
    let mut entries = map.iter();
    let label = entries.next().filter(|_| map.len() == 1);
    label.is_some_and(|(key, v)| {
        super::print::bytes(key) == LABEL.as_bytes() && order::eq(v, number)
    })
}

/// The key of the number in the error of a `break`.
const LABEL: &str = "__jq";

/// What a `break` to the label `number` raises.
fn broken(number: Val) -> Val {
    let label = (Val::utf8_str(LABEL), number);
    Val::obj([label].into_iter().collect())
}

/// The outputs of `l` that are neither null nor false, or those of `r` if
/// there are none.
fn alternative<'a, T: 'a>(
    mut l: impl Iterator<Item = ValX<'a, T, Val>> + 'a,
    r: impl FnOnce() -> BoxIter<'a, ValX<'a, T, Val>> + 'a,
    value: fn(&T) -> &Val,
) -> BoxIter<'a, ValX<'a, T, Val>> {
    let is_false = move |out: &T| matches!(value(out), Val::Null | Val::Bool(false));
    match l.find(|out| !out.as_ref().is_ok_and(is_false)) {
        None => r(),
        Some(first) => {
            let rest = l.filter(move |out| !out.as_ref().is_ok_and(is_false));
            Box::new(std::iter::once(first).chain(rest))
        }
    }
}

/// The last output, or the first error.
fn last<'a, T>(outs: impl Iterator<Item = ValX<'a, T, Val>>) -> ValX<'a, Option<T>, Val> {
    let mut last = None;
    for out in outs {
        last = Some(out?);
    }
    Ok(last)
}

/// The native `$name` for the items of an array or object, and `$other` for
/// what has none.
macro_rules! items {
    ($name:literal, $other:expr) => {
        (
            $name,
            values(0),
            Native::<D>::new(|cv| {
                let other: fn(&Val) -> Result<(), Error> = $other;
                match cv.1 {
                    v @ (Val::Arr(_) | Val::Obj(_)) => {
                        Box::new(v.key_values().map(|item| Ok(item?.1)))
                    }
                    v => Box::new(other(&v).err().map(|e| Err(e.into())).into_iter()),
                }
            })
            .with_paths(|cv| {
                let other: fn(&Val) -> Result<(), Error> = $other;
                let (v, at) = cv.1;
                if let Err(e) = check_place!(at, errors::no_steps) {
                    return box_once(Err(e.into()));
                }
                match v {
                    v @ (Val::Arr(_) | Val::Obj(_)) => Box::new(v.key_values().map(move |item| {
                        let (key, v) = item?;
                        Ok((v, at.clone().cons(key)))
                    })),
                    v => Box::new(other(&v).err().map(|e| Err(e.into())).into_iter()),
                }
            }),
        )
    };
}

/// The native `$name` for an update; `$one` says that it has an output.
macro_rules! modify {
    ($name:literal, $one:literal) => {
        value!($name, filters(2), |mut cv| {
            let (update, ctx) = cv.0.pop_fun();
            let paths = paths!(cv.0.pop_fun(), cv.1.clone()).collect::<Result<_, Exn<_>>>();
            let update = |v| update.run((ctx.clone(), v));
            box_once(paths.and_then(|paths| modify(cv.1, paths, $one, update)))
        })
    };
}

pub(super) fn funs() -> Vec<Fun> {
    vec![
        (
            "getpath",
            values(1),
            Native::<D>::new(|mut cv| {
                let path = cv.0.pop_var();
                one(keys(&path).and_then(|path| get(&cv.1, path)))
            })
            .with_paths(|mut cv| {
                let path = cv.0.pop_var();
                let (v, mut at) = cv.1;
                let found = keys(&path).and_then(|path| get(&v, path));
                if check_place!(at, errors::no_path).is_err() {
                    let outs = std::iter::once(found.map_err(Exn::from));
                    return among_paths!(outs, (v, at));
                }
                box_once(found.map_err(Exn::from).and_then(|found| {
                    for key in keys(&path)? {
                        at = at.cons(key.clone());
                    }
                    Ok((found, at))
                }))
            }),
        ),
        value!("path", filters(1), |mut cv| {
            let (f, ctx) = cv.0.pop_fun();
            let outs = f.paths((ctx, (cv.1, Default::default())));
            Box::new(outs.map(|out| {
                let (_, path) = out?;
                Ok(finish_path!(path)?.into_iter().collect())
            }))
        }),
        value!("_setpath", values(2), |mut cv| {
            let new = cv.0.pop_var();
            let path = cv.0.pop_var();
            let mut v = cv.1;
            one(keys(&path)
                .and_then(|path| set(&mut v, path, new))
                .map(|()| v))
        }),
        value!("delpaths", values(1), |mut cv| {
            let paths = cv.0.pop_var();
            one(delete_paths(cv.1, &paths))
        }),
        value!("del", filters(1), |mut cv| {
            let paths = paths!(cv.0.pop_fun(), cv.1.clone()).collect::<Result<_, Exn<_>>>();
            let mut v = cv.1;
            box_once(paths.and_then(|paths| {
                delete(&mut v, paths)?;
                Ok(v)
            }))
        }),
        modify!("_modify", false),
        // For an update that has an output or fails.
        modify!("_modify_all", true),
        value!("_modify_items", filters(1), |mut cv| {
            let (update, ctx) = cv.0.pop_fun();
            box_once(modify_items(cv.1, |v| update.run((ctx.clone(), v))))
        }),
        value!("_assign", mixed(1, 1), |mut cv| {
            let mut paths = paths!(cv.0.pop_fun(), cv.1.clone());
            let new = cv.0.pop_var();
            let mut v = cv.1;
            box_once(
                paths
                    .try_for_each(|path| Ok(set(&mut v, &path?, new.clone())?))
                    .map(|()| v),
            )
        }),
        (
            "_index",
            values(1),
            Native::<D>::new(|mut cv| {
                let key = cv.0.pop_var();
                one(ops::index(&cv.1, &key))
            })
            .with_paths(|mut cv| {
                let key = cv.0.pop_var();
                let (v, at) = cv.1;
                box_once(
                    check_place!(at, |v| errors::no_step(v, &key))
                        .and_then(|()| ops::index(&v, &key))
                        .map(|found| (found, at.cons(key)))
                        .map_err(Exn::from),
                )
            }),
        ),
        (
            "_index_opt",
            values(1),
            Native::<D>::new(|mut cv| {
                let key = cv.0.pop_var();
                Box::new(ops::index(&cv.1, &key).ok().map(Ok).into_iter())
            })
            .with_paths(|mut cv| {
                let key = cv.0.pop_var();
                let (v, at) = cv.1;
                if let Err(e) = check_place!(at, |v| errors::no_step(v, &key)) {
                    return box_once(Err(e.into()));
                }
                let found = ops::index(&v, &key).ok();
                Box::new(found.map(|found| Ok((found, at.cons(key)))).into_iter())
            }),
        ),
        // `.[]` and `.[]?` of what may be a value that is no place.
        items!("_each", |v| Err(errors::iterate(v))),
        items!("_each_opt", |_| Ok(())),
        (
            "_try",
            filters(2),
            Native::<D>::new(|mut cv| {
                let (handler, ctx) = cv.0.pop_fun();
                let (body, body_ctx) = cv.0.pop_fun();
                catch(body.run((body_ctx, cv.1)), move |e| {
                    handler.run((ctx.clone(), e))
                })
            })
            .with_paths(|mut cv| {
                let (handler, ctx) = cv.0.pop_fun();
                let (body, body_ctx) = cv.0.pop_fun();
                let input = cv.1.clone();
                catch(body.paths((body_ctx, cv.1)), move |e| {
                    // The handler goes on from a value that is no place.
                    let ctx = ctx.clone();
                    let given: BoxIter<'_, ValX<'_, _, Val>> =
                        among_paths!(std::iter::once(Ok::<_, Exn<_>>(e)), input.clone());
                    Box::new(given.flat_map(move |given| match given {
                        Ok(given) => handler.paths((ctx.clone(), given)),
                        Err(e) => box_once(Err(e)),
                    }))
                })
            }),
        ),
        value!("_new_label", values(0), |cv| {
            let number = cv.0.data().labels.fetch_add(1, Relaxed);
            one(Ok(Val::from(number)))
        }),
        value!("_break", values(1), |mut cv| {
            let number = cv.0.pop_var();
            one(Err(Error::new(broken(number))))
        }),
        (
            "_label",
            mixed(1, 1),
            Native::<D>::new(|mut cv| {
                let (body, ctx) = cv.0.pop_fun();
                let number = cv.0.pop_var();
                until_break(body.run((ctx, cv.1)), number)
            })
            .with_paths(|mut cv| {
                let (body, ctx) = cv.0.pop_fun();
                let number = cv.0.pop_var();
                until_break(body.paths((ctx, cv.1)), number)
            }),
        ),
        // `//` where paths are wanted: the engine gives those of null, too.
        (
            "_alt",
            filters(2),
            Native::<D>::new(|mut cv| {
                let (r, r_ctx) = cv.0.pop_fun();
                let (l, l_ctx) = cv.0.pop_fun();
                let input = cv.1.clone();
                alternative(l.run((l_ctx, cv.1)), move || r.run((r_ctx, input)), |v| v)
            })
            .with_paths(|mut cv| {
                let (r, r_ctx) = cv.0.pop_fun();
                let (l, l_ctx) = cv.0.pop_fun();
                let input = cv.1.clone();
                let l = l.paths((l_ctx, cv.1));
                alternative(l, move || r.paths((r_ctx, input)), |(v, _)| v)
            }),
        ),
        // What a `reduce` goes on with when an update has not one output.
        (
            "_last_or_null",
            filters(1),
            Native::<D>::new(|mut cv| {
                let (f, ctx) = cv.0.pop_fun();
                box_once(last(f.run((ctx, cv.1))).map(Option::unwrap_or_default))
            })
            .with_paths(|mut cv| {
                let (f, ctx) = cv.0.pop_fun();
                box_once(
                    last(f.paths((ctx, cv.1)))
                        .map(|out| out.unwrap_or_else(|| (Val::Null, Default::default()))),
                )
            }),
        ),
        // `foreach` for an update with any number of outputs: all are given,
        // each with the item it is for, and the last one goes on. The update
        // gets such a pair, too.
        value!("_foreach", filters(3), |mut cv| {
            let update = cv.0.pop_fun();
            let init = cv.0.pop_fun();
            let source = cv.0.pop_fun();
            let input = cv.1;
            Box::new(
                init.0
                    .run((init.1, input.clone()))
                    .flat_map(move |init| -> Outs<'_> {
                        let state = match init {
                            Ok(init) => std::rc::Rc::new(RefCell::new(init)),
                            Err(e) => return box_once(Err(e)),
                        };
                        let (update, update_ctx) = update.clone();
                        let items = source.0.run((source.1.clone(), input.clone()));
                        Box::new(items.flat_map(move |item| -> Outs<'_> {
                            let item = match item {
                                Ok(item) => item,
                                Err(e) => return box_once(Err(e)),
                            };
                            let from = pair(state.take(), item.clone());
                            let state = state.clone();
                            let outs = update.run((update_ctx.clone(), from));
                            Box::new(outs.map(move |out| {
                                let out = out?;
                                state.replace(out.clone());
                                Ok(pair(out, item.clone()))
                            }))
                        }))
                    }),
            )
        }),
        // A filter that gives values, where paths are wanted.
        value!("_value", filters(1), |mut cv| {
            let (f, ctx) = cv.0.pop_fun();
            f.run((ctx, cv.1))
        }),
        // The same where a number is another one, even when it is as large: one
        // the program says or reads out of a text.
        (
            "_constant",
            filters(1),
            Native::<D>::new(|mut cv| {
                let (f, ctx) = cv.0.pop_fun();
                f.run((ctx, cv.1))
            })
            .with_paths(|mut cv| {
                let (f, ctx) = cv.0.pop_fun();
                let outs = f.run((ctx, cv.1.0.clone()));
                among_paths!(outs, cv.1, step_to_constant)
            }),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::super::print::to_json;
    use super::super::read::parse;
    use super::*;

    fn value(json: &str) -> Val {
        parse(json.as_bytes()).unwrap()
    }

    fn json(v: &Val) -> String {
        String::from_utf8(to_json(v)).unwrap()
    }

    #[test]
    fn set_makes_what_is_missing() {
        for (v, path, expected) in [
            ("null", r#"["a",1]"#, r#"{"a":[null,0]}"#),
            ("[1,2,3]", r#"[{"start":1,"end":null},0]"#, "[1,0,3]"),
            ("[1,2,3]", "[-1]", "[1,2,0]"),
            ("{}", "[]", "0"),
        ] {
            let mut v = value(v);
            set(&mut v, keys(&value(path)).unwrap(), Val::from(0_usize)).unwrap();
            assert_eq!(json(&v), expected);
        }
    }

    #[test]
    fn delete_takes_all_paths_together() {
        for (v, paths, expected) in [
            ("[1,2,3,4]", r#"[[0],[{"start":1,"end":3}]]"#, "[4]"),
            (r#"{"a":[1,2]}"#, r#"[["a",0],["a"]]"#, "{}"),
            ("[[1,2,3]]", r#"[[0,{"start":1,"end":null}]]"#, "[[1]]"),
            (
                r#"{"a":1,"b":2,"c":3}"#,
                r#"[["a"],["x"]]"#,
                r#"{"b":2,"c":3}"#,
            ),
            ("null", r#"[["a","b"]]"#, "null"),
        ] {
            let v = delete_paths(value(v), &value(paths)).unwrap();
            assert_eq!(json(&v), expected);
        }
    }

    #[test]
    fn paths_that_are_none() {
        for (paths, expected) in [
            ("1", "Paths must be specified as an array"),
            ("[1]", "Path must be specified as array, not number"),
            (r#"[["a"]]"#, "Cannot delete string element of array"),
        ] {
            let result = delete_paths(value("[1]"), &value(paths));
            assert_eq!(result, Err(message(expected)));
        }
        let error = get(&value("[1]"), &[value(r#""a""#)]);
        assert_eq!(
            error,
            Err(message("Cannot index array with string (\"a\")"))
        );
    }
}
