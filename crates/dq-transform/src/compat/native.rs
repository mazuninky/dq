//! How the natives of this mode are written down.

use jaq_core::box_iter::box_once;
use jaq_core::{Bind, Cv, DataT, Exn, ValXs};
use jaq_json::{Num, Rc, Val, ValR};

use super::{Data, Host};

/// The kind of data the programs of this mode run on.
pub(super) struct D;

impl DataT for D {
    type V<'a> = Val;
    type Data<'a> = Data<'a>;
}

pub(super) type Fun = jaq_core::native::Fun<D>;
pub(super) type Outs<'a> = ValXs<'a, Val>;

/// What a path goes on with behind a value that is no place: the value, and
/// the one at the place before. Byte strings do not occur here otherwise, so
/// this is no key.
fn stray(value: Val, place: Val) -> Val {
    Val::Arr(Rc::new(vec![Val::byte_str(Vec::new()), value, place]))
}

/// The two values of a [`stray`].
pub(super) fn as_stray(key: &Val) -> Option<(&Val, &Val)> {
    match key {
        Val::Arr(items) => match &items[..] {
            [Val::BStr(_), value, place] => Some((value, place)),
            _ => None,
        },
        _ => None,
    }
}

/// Whether `a` is `b` itself, as jq has it. Of long values an equal one is
/// another one.
fn is_same(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Arr(a), Val::Arr(b)) => Rc::ptr_eq(a, b),
        (Val::Obj(a), Val::Obj(b)) => Rc::ptr_eq(a, b),
        (Val::TStr(a), Val::TStr(b)) => a.as_ptr() == b.as_ptr() && a.len() == b.len(),
        (Val::Null, Val::Null) => true,
        (Val::Bool(a), Val::Bool(b)) => a == b,
        (Val::Num(a), Val::Num(b)) => match (a, b) {
            (Num::Int(a), Num::Int(b)) => a == b,
            (Num::Float(a), Num::Float(b)) => a.to_bits() == b.to_bits(),
            (Num::Dec(a), Num::Dec(b)) => Rc::ptr_eq(a, b),
            (Num::BigInt(a), Num::BigInt(b)) => Rc::ptr_eq(a, b),
            // One is a literal, the other one was computed.
            _ => false,
        },
        _ => false,
    }
}

/// What a path gets for `out`, when the last place has the value `place`:
/// nothing if that is what came out.
pub(super) fn step_to(out: &Val, place: &Val) -> Option<Val> {
    (!is_same(out, place)).then(|| stray(out.clone(), place.clone()))
}

/// [`step_to`] for a constant or what is like one: a number is never the one
/// at the place.
pub(super) fn step_to_constant(out: &Val, place: &Val) -> Option<Val> {
    match out {
        Val::Num(_) => Some(stray(out.clone(), place.clone())),
        out => step_to(out, place),
    }
}

/// The outputs `$outs` of a filter that gives values, where paths are wanted;
/// `$input` is what the filter got, a value and its path. A value is no error
/// yet: it is one when the path ends with it or goes on from it.
macro_rules! among_paths {
    ($outs:expr, $input:expr) => {
        crate::compat::native::among_paths!($outs, $input, crate::compat::native::step_to)
    };
    ($outs:expr, $input:expr, $step_to:expr) => {{
        let (v, at) = $input;
        // Behind a stray value the place is the one before that.
        let place = at
            .head()
            .and_then(crate::compat::native::as_stray)
            .map(|(_, place)| place.clone());
        let (place, at) = match place {
            Some(place) => (place, at.skip(1).clone()),
            None => (v, at),
        };
        Box::new($outs.map(move |out| {
            let out = out?;
            let at = at.clone();
            Ok(match $step_to(&out, &place) {
                Some(step) => (out, at.cons(step)),
                None => (out, at),
            })
        }))
    }};
}
pub(super) use among_paths;

/// Fails with `$error` if the path `$at` ends with a value that is no place.
macro_rules! check_place {
    ($at:expr, $error:expr) => {
        match $at.head().and_then(crate::compat::native::as_stray) {
            Some((value, _)) => Err($error(value)),
            None => Ok(()),
        }
    };
}
pub(super) use check_place;

/// The path `$at` as jq has it, unless there is a value on it that is no
/// place.
macro_rules! finish_path {
    ($at:expr) => {{
        let mut keys: Vec<Val> = Vec::new();
        let mut stray = Ok(());
        for key in $at.iter() {
            if let Some((value, _)) = crate::compat::native::as_stray(key) {
                stray = Err(match keys.last() {
                    Some(next) => crate::compat::errors::no_step(value, next),
                    None => crate::compat::errors::no_path(value),
                });
            }
            keys.push(key.clone());
        }
        keys.reverse();
        stray.map(|()| keys)
    }};
}
pub(super) use finish_path;

/// A native whose outputs are values.
macro_rules! value {
    ($name:expr, $args:expr, $run:expr) => {
        (
            $name,
            $args,
            jaq_core::Native::<crate::compat::native::D>::new($run).with_paths(|(ctx, input)| {
                let run: jaq_core::RunPtr<crate::compat::native::D> = $run;
                let outs = run((ctx, input.0.clone()));
                crate::compat::native::among_paths!(outs, input)
            }),
        )
    };
}
pub(super) use value;

/// One output.
pub(super) fn one<'a>(out: ValR) -> Outs<'a> {
    box_once(out.map_err(Exn::from))
}

/// The arguments of a native that takes filters.
pub(super) fn filters(n: usize) -> Box<[Bind]> {
    std::iter::repeat_n(Bind::Fun(()), n).collect()
}

/// The arguments of a native that takes values, then filters.
pub(super) fn mixed(values: usize, filters: usize) -> Box<[Bind]> {
    let values = std::iter::repeat_n(Bind::Var(()), values);
    values
        .chain(std::iter::repeat_n(Bind::Fun(()), filters))
        .collect()
}

/// What the program runs in.
pub(super) fn host<'a>(cv: &Cv<'a, D>) -> &'a dyn Host {
    cv.0.data().host
}
