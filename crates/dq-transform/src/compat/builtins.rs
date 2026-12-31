//! The functions a program can call: natives, and definitions on top of them
//! in `prelude.jq`.
//!
//! Names that begin with `_` are for the lowered program and the prelude
//! only.

use std::iter::from_fn;

use jaq_core::box_iter::box_once;
use jaq_core::native::v as values;
use jaq_core::{Exn, Native};
use jaq_json::{Map, Val, ValR};

use super::errors::{message, unary};
use super::native::{D, Fun, host, one, value};
use super::number::double;
use super::print::to_json;
use super::{collect, math, ops, path, regex, shape, strings, time};

/// Definitions in jq, as the lowering would have made them.
pub(super) const PRELUDE: &str = include_str!("prelude.jq");

/// What `builtins` lists.
const NAMES: &str = "\
IN/1 IN/2 INDEX/1 INDEX/2 JOIN/2 JOIN/3 JOIN/4 abs/0 acos/0 acosh/0 add/0 add/1 all/0 all/1 all/2 \
any/0 any/1 any/2 arrays/0 ascii_downcase/0 ascii_upcase/0 asin/0 asinh/0 atan/0 atan2/2 atanh/0 \
booleans/0 bsearch/1 builtins/0 capture/1 capture/2 cbrt/0 ceil/0 combinations/0 combinations/1 \
contains/1 copysign/2 cos/0 cosh/0 debug/0 debug/1 del/1 delpaths/1 drem/2 empty/0 endswith/1 \
env/0 erf/0 erfc/0 error/0 error/1 exp/0 exp10/0 exp2/0 explode/0 expm1/0 fabs/0 fdim/2 finites/0 \
first/0 first/1 flatten/0 flatten/1 floor/0 fma/3 fmax/2 fmin/2 fmod/2 format/1 frexp/0 \
from_entries/0 fromdate/0 fromdateiso8601/0 fromjson/0 fromstream/1 gamma/0 get_jq_origin/0 \
get_prog_origin/0 get_search_list/0 getpath/1 gmtime/0 group_by/1 gsub/2 gsub/3 halt/0 \
halt_error/0 halt_error/1 has/1 have_decnum/0 have_literal_numbers/0 hypot/2 implode/0 in/1 \
index/1 indices/1 infinite/0 input/0 input_filename/0 input_line_number/0 inputs/0 inside/1 \
isempty/1 isfinite/0 isinfinite/0 isnan/0 isnormal/0 iterables/0 j0/0 j1/0 jn/2 join/1 keys/0 \
keys_unsorted/0 last/0 last/1 ldexp/2 length/0 lgamma/0 lgamma_r/0 limit/2 localtime/0 log/0 \
log10/0 log1p/0 log2/0 logb/0 ltrim/0 ltrimstr/1 map/1 map_values/1 match/1 match/2 max/0 \
max_by/1 min/0 min_by/1 mktime/0 modf/0 modulemeta/0 nan/0 nearbyint/0 nextafter/2 nexttoward/2 \
normals/0 not/0 now/0 nth/1 nth/2 nulls/0 numbers/0 objects/0 path/1 paths/0 paths/1 pick/1 \
pow/2 range/1 range/2 range/3 recurse/0 recurse/1 recurse/2 remainder/2 repeat/1 reverse/0 \
rindex/1 rint/0 round/0 rtrim/0 rtrimstr/1 scalars/0 scalb/2 scalbln/2 scan/1 scan/2 select/1 \
setpath/2 significand/0 sin/0 sinh/0 skip/2 sort/0 sort_by/1 split/1 split/2 splits/1 splits/2 \
sqrt/0 startswith/1 stderr/0 strflocaltime/1 strftime/1 strings/0 strptime/1 sub/2 sub/3 tan/0 \
tanh/0 test/1 test/2 tgamma/0 to_entries/0 toboolean/0 todate/0 todateiso8601/0 tojson/0 \
tonumber/0 tostream/0 tostring/0 transpose/0 trim/0 trimstr/1 trunc/0 truncate_stream/1 type/0 \
unique/0 unique_by/1 until/2 utf8bytelength/0 values/0 walk/1 while/2 with_entries/1 y0/0 y1/0 \
yn/2";

/// Whether a program may call `name` with `arity` arguments.
pub(super) fn is_builtin(name: &str, arity: usize) -> bool {
    let is_it = |builtin: &str| {
        let (builtin, n) = builtin.rsplit_once('/').unwrap_or_default();
        builtin == name && n.parse() == Ok(arity)
    };
    let unlisted = [("true", 0), ("false", 0), ("null", 0), ("_strindices", 1)];
    unlisted.contains(&(name, arity)) || NAMES.split(' ').any(is_it)
}

/// The environment. What is no Unicode in it is replaced.
fn environment() -> Val {
    let text = |s: std::ffi::OsString| Val::from(s.to_string_lossy().into_owned());
    let vars = std::env::vars_os().map(|(name, v)| (text(name), text(v)));
    Val::obj(vars.collect::<Map>())
}

fn now() -> f64 {
    let now = std::time::SystemTime::now();
    now.duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |now| now.as_secs_f64())
}

/// The natives of jaq that are used as they are, by the names they go by
/// here.
fn borrowed(name: &str, arity: usize) -> Option<&'static str> {
    Some(match (name, arity) {
        ("first", 1) => "first",
        ("last", 1) => "last",
        ("limit", 2) => "_limit",
        ("skip", 2) => "_skip",
        ("localtime", 0) => "_localtime",
        ("strflocaltime", 1) => "_zone",
        _ => return None,
    })
}

macro_rules! map {
    ($name:literal, $f:expr) => {
        value!($name, values(0), |cv| {
            let f: fn(Val) -> ValR = $f;
            one(f(cv.1))
        })
    };
}

macro_rules! map_with {
    ($name:literal, $f:expr) => {
        value!($name, values(1), |mut cv| {
            let arg = cv.0.pop_var();
            let f: fn(Val, Val) -> ValR = $f;
            one(f(cv.1, arg))
        })
    };
}

/// A native that says its input and gives it on, a path as well.
macro_rules! said {
    ($name:literal, $say:ident) => {
        (
            $name,
            values(0),
            Native::<D>::new(|cv| {
                host(&cv).$say(&cv.1);
                one(Ok(cv.1))
            })
            .with_paths(|cv| {
                cv.0.data().host.$say(&cv.1.0);
                box_once(Ok(cv.1))
            }),
        )
    };
}

fn own() -> Vec<Fun> {
    vec![
        value!("empty", values(0), |_| Box::new(std::iter::empty())),
        value!("error", values(0), |cv| one(Err(jaq_json::Error::new(
            cv.1
        )))),
        value!("_error", values(1), |mut cv| one(Err(
            jaq_json::Error::new(cv.0.pop_var())
        ))),
        map!("true", |_| Ok(Val::Bool(true))),
        map!("false", |_| Ok(Val::Bool(false))),
        map!("null", |_| Ok(Val::Null)),
        map!("not", |v| Ok(Val::Bool(matches!(
            v,
            Val::Null | Val::Bool(false)
        )))),
        map_with!("_add", ops::add),
        map_with!("_sub", ops::sub),
        map_with!("_mul", ops::mul),
        map_with!("_div", ops::div),
        map_with!("_rem", ops::rem),
        map!("_neg", |v| ops::neg(&v)),
        map_with!("_eq", ops::eq),
        map_with!("_ne", ops::ne),
        map_with!("_lt", ops::lt),
        map_with!("_le", ops::le),
        map_with!("_gt", ops::gt),
        map_with!("_ge", ops::ge),
        map!("ascii_downcase", |v| strings::ascii_case(&v, false)),
        map!("ascii_upcase", |v| strings::ascii_case(&v, true)),
        map!("explode", |v| strings::explode(&v)),
        map!("implode", |v| strings::implode(&v)),
        map!("fromjson", |v| strings::from_json(&v)),
        map!("tojson", |v| Ok(Val::utf8_str(to_json(&v)))),
        map!("tostring", |v| Ok(strings::to_string(v))),
        map!("tonumber", strings::to_number),
        map!("toboolean", strings::to_boolean),
        map!("length", |v| strings::length(&v)),
        map!("utf8bytelength", |v| strings::byte_length(&v)),
        map!("ltrim", |v| strings::trim(&v, true, false)),
        map!("rtrim", |v| strings::trim(&v, false, true)),
        map!("trim", |v| strings::trim(&v, true, true)),
        map_with!("ltrimstr", |v, part| strings::trim_start_part(v, &part)),
        map_with!("rtrimstr", |v, part| strings::trim_end_part(v, &part)),
        map_with!("startswith", |v, part| strings::starts_with(&v, &part)),
        map_with!("endswith", |v, part| strings::ends_with(&v, &part)),
        map_with!("split", |v, by| strings::split(&v, &by)),
        map_with!("_strindices", |v, part| strings::indices_in_string(
            &v, &part
        )),
        map_with!("indices", |v, part| strings::indices(&v, &part)),
        map_with!("format", |v, name| strings::format(v, &name)),
        map!("gmtime", |v| time::from_seconds(&v)),
        map!("mktime", |v| time::to_seconds(&v)),
        map_with!("strftime", |v, spec| time::format(&v, &spec, None)),
        map_with!("strptime", |v, spec| time::parse(&v, &spec)),
        map!("_askable", |v| time::askable(&v)),
        map_with!("_restore", |v, seconds| time::restore(&v, &seconds)),
        value!("_strflocaltime", values(2), |mut cv| {
            let zone = cv.0.pop_var();
            let spec = cv.0.pop_var();
            let zone = String::from_utf8_lossy(super::print::bytes(&zone));
            one(time::format(&cv.1, &spec, Some(&zone)))
        }),
        map!("now", |_| Ok(Val::from(now()))),
        map!("env", |_| Ok(environment())),
        map!("builtins", |_| Ok(NAMES
            .split(' ')
            .map(|name| Val::from(name.to_owned()))
            .collect())),
        map!("have_decnum", |_| Ok(Val::Bool(true))),
        map!("have_literal_numbers", |_| Ok(Val::Bool(true))),
        value!("get_jq_origin", values(0), |cv| {
            let origin = cv.0.data().library.origin.as_ref();
            one(Ok(origin.map_or(Val::Null, |dir| {
                Val::from(dir.to_string_lossy().into_owned())
            })))
        }),
        map!("get_prog_origin", |_| Ok(match std::env::current_dir() {
            Ok(dir) => Val::from(dir.to_string_lossy().into_owned()),
            Err(_) => Val::Null,
        })),
        value!("get_search_list", values(0), |cv| {
            one(Ok(cv.0.data().library.search_list()))
        }),
        value!("modulemeta", values(0), |cv| {
            one(cv.0.data().library.describe(&cv.1).map_err(message))
        }),
        value!("input", values(0), |cv| one(match host(&cv).input() {
            Some(input) => input.map_err(message),
            None => Err(message("break")),
        })),
        value!("inputs", values(0), |cv| {
            let host = host(&cv);
            let mut failed = false;
            Box::new(from_fn(move || {
                if failed {
                    return None;
                }
                let input = host.input()?.map_err(|e| Exn::from(message(e)));
                failed = input.is_err();
                Some(input)
            }))
        }),
        value!("input_filename", values(0), |cv| one(Ok(
            match host(&cv).input_filename() {
                Some(name) => Val::from(name),
                None => Val::Null,
            }
        ))),
        value!("input_line_number", values(0), |cv| {
            let n = host(&cv).input_line_number();
            one(Ok(Val::from(usize::try_from(n).unwrap_or(usize::MAX))))
        }),
        said!("debug", debug),
        said!("stderr", stderr),
        value!("halt", values(0), |_| box_once(Err(Exn::halt(0)))),
        value!("halt_error", values(1), |mut cv| {
            let code = cv.0.pop_var();
            box_once(match double(&code) {
                Some(code) => {
                    host(&cv).halt_error(&cv.1);
                    Err(Exn::halt(code as i32))
                }
                None => Err(unary(&cv.1, "halt_error/1: number required").into()),
            })
        }),
    ]
}

pub(super) fn funs() -> impl Iterator<Item = Fun> {
    let borrowed = jaq_core::funs::<D>()
        .chain(jaq_std::extra_funs::<D>())
        .filter_map(|(name, args, f)| borrowed(name, args.len()).map(|name| (name, args, f)));
    own()
        .into_iter()
        .chain(path::funs())
        .chain(collect::funs())
        .chain(math::funs())
        .chain(regex::funs())
        .chain(shape::funs())
        .chain(borrowed)
}
