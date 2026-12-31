//! The mathematical functions of the C library.

use jaq_core::native::v as values;
use jaq_json::{Error, Val, ValR};

use super::errors::unary;
use super::native::{D, Fun, one, value};
use super::number::{c_int, double, num};

/// The biases of a double's exponent.
const EXPONENT_BITS: u64 = 0x7ff;
const EXPONENT_OF_HALF: u64 = 0x3fe;

fn number(v: &Val) -> Result<f64, Error> {
    double(v).ok_or_else(|| unary(v, "number required"))
}

fn map(v: &Val, f: impl FnOnce(f64) -> f64) -> ValR {
    Ok(num(f(number(v)?)))
}

fn map2(l: &Val, r: &Val, f: impl FnOnce(f64, f64) -> f64) -> ValR {
    Ok(num(f(number(l)?, number(r)?)))
}

/// `x` times two to the power of `n`.
fn scale(mut x: f64, n: i64) -> f64 {
    let mut n = n.clamp(-2200, 2200) as i32;
    while n > 1000 {
        x *= 2_f64.powi(1000);
        n -= 1000;
    }
    // Some bits are kept back, so that a number that gets subnormal is
    // rounded once.
    while n < -900 {
        x *= 2_f64.powi(-900);
        n += 900;
    }
    x * 2_f64.powi(n)
}

/// A fraction from a half to one and a power of two that make `x`.
fn split(x: f64) -> (f64, i32) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let (x, shift) = match x.is_subnormal() {
        true => (x * 2_f64.powi(64), 64),
        false => (x, 0),
    };
    let exponent = (x.to_bits() >> 52) & EXPONENT_BITS;
    let fraction = x.to_bits() & !(EXPONENT_BITS << 52) | EXPONENT_OF_HALF << 52;
    let power = exponent as i32 - EXPONENT_OF_HALF as i32 - shift;
    (f64::from_bits(fraction), power)
}

fn exponent(x: f64) -> f64 {
    match x {
        0.0 => f64::NEG_INFINITY,
        x if x.is_infinite() => f64::INFINITY,
        x if x.is_nan() => x,
        x => f64::from(split(x).1 - 1),
    }
}

fn significand(x: f64) -> f64 {
    match x == 0.0 || !x.is_finite() {
        true => x,
        false => split(x).0 * 2.0,
    }
}

fn whole_and_rest(x: f64) -> (f64, f64) {
    let rest = if x.is_infinite() { 0.0 } else { x.fract() };
    (rest.copysign(x), x.trunc())
}

/// The sign of the gamma function at `x`.
fn gamma_sign(x: f64) -> f64 {
    match x < 0.0 && x.floor() % 2.0 != 0.0 {
        true => -1.0,
        false => 1.0,
    }
}

fn pair(first: f64, second: f64) -> Val {
    [num(first), num(second)].into_iter().collect()
}

fn bounded_max(x: f64, y: f64) -> f64 {
    if x.is_nan() || x < y { y } else { x }
}

fn bounded_min(x: f64, y: f64) -> f64 {
    if x.is_nan() || x > y { y } else { x }
}

/// The functions jaq has from its own C library in Rust, by the names they
/// go by here.
fn borrowed(name: &str) -> Option<&'static str> {
    Some(match name {
        "acosh" => "acosh",
        "asinh" => "asinh",
        "atanh" => "atanh",
        "erf" => "erf",
        "erfc" => "erfc",
        "j0" => "j0",
        "j1" => "j1",
        "y0" => "y0",
        "y1" => "y1",
        "lgamma" => "lgamma",
        "tgamma" => "tgamma",
        "jn" => "_jn",
        "yn" => "_yn",
        "nextafter" => "_nextafter",
        "remainder" => "_remainder",
        _ => return None,
    })
}

macro_rules! unary {
    ($name:literal, $f:expr) => {
        value!($name, values(0), |cv| one(map(&cv.1, $f)))
    };
}

macro_rules! binary {
    ($name:literal, $f:expr) => {
        value!($name, values(2), |mut cv| {
            let y = cv.0.pop_var();
            let x = cv.0.pop_var();
            one(map2(&x, &y, $f))
        })
    };
}

pub(super) fn funs() -> Vec<Fun> {
    let borrowed = jaq_std::extra_funs::<D>()
        .filter_map(|(name, args, f)| borrowed(name).map(|name| (name, args, f)));
    let own = [
        unary!("acos", f64::acos),
        unary!("asin", f64::asin),
        unary!("atan", f64::atan),
        unary!("cbrt", f64::cbrt),
        unary!("ceil", f64::ceil),
        unary!("cos", f64::cos),
        unary!("cosh", f64::cosh),
        unary!("exp", f64::exp),
        unary!("exp10", |x| 10_f64.powf(x)),
        unary!("exp2", f64::exp2),
        unary!("expm1", f64::exp_m1),
        unary!("fabs", f64::abs),
        unary!("floor", f64::floor),
        unary!("log", f64::ln),
        unary!("log10", f64::log10),
        unary!("log1p", f64::ln_1p),
        unary!("log2", f64::log2),
        unary!("logb", exponent),
        unary!("nearbyint", f64::round_ties_even),
        unary!("rint", f64::round_ties_even),
        unary!("round", f64::round),
        unary!("significand", significand),
        unary!("sin", f64::sin),
        unary!("sinh", f64::sinh),
        unary!("sqrt", f64::sqrt),
        unary!("tan", f64::tan),
        unary!("tanh", f64::tanh),
        unary!("trunc", f64::trunc),
        unary!("_gamma_sign", gamma_sign),
        value!("frexp", values(0), |cv| one(number(&cv.1).map(|x| {
            let (fraction, power) = split(x);
            pair(fraction, f64::from(power))
        }))),
        value!("modf", values(0), |cv| one(number(&cv.1).map(|x| {
            let (rest, whole) = whole_and_rest(x);
            pair(rest, whole)
        }))),
        binary!("_atan2", f64::atan2),
        binary!("_copysign", f64::copysign),
        binary!("_fdim", |x, y| if x <= y { 0.0 } else { x - y }),
        binary!("_fmax", bounded_max),
        binary!("_fmin", bounded_min),
        binary!("_fmod", |x, y| x % y),
        binary!("_hypot", f64::hypot),
        binary!("_ldexp", |x, n| scale(x, c_int(n))),
        binary!("_pow", f64::powf),
        value!("_fma", values(3), |mut cv| {
            let z = cv.0.pop_var();
            let y = cv.0.pop_var();
            let x = cv.0.pop_var();
            one(number(&z).and_then(|z| map2(&x, &y, |x, y| x.mul_add(y, z))))
        }),
        value!("infinite", values(0), |_| one(Ok(num(f64::INFINITY)))),
        value!("nan", values(0), |_| one(Ok(num(f64::NAN)))),
        value!("isinfinite", values(0), |cv| {
            one(Ok(double(&cv.1).is_some_and(f64::is_infinite).into()))
        }),
        value!("isnan", values(0), |cv| {
            one(Ok(double(&cv.1).is_some_and(f64::is_nan).into()))
        }),
        value!("isnormal", values(0), |cv| {
            one(Ok(double(&cv.1).is_some_and(f64::is_normal).into()))
        }),
    ];
    own.into_iter().chain(borrowed).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_split_and_put_together() {
        for (x, fraction, power) in [
            (8.5, 0.53125, 4),
            (-1.0, -0.5, 1),
            (0.0, 0.0, 0),
            (f64::from_bits(1), 0.5, -1073),
            (f64::MAX, 1.0 - f64::EPSILON / 2.0, 1024),
        ] {
            assert_eq!(split(x), (fraction, power));
            assert_eq!(scale(fraction, i64::from(power)), x);
        }
        assert_eq!(scale(1.0, 5000), f64::INFINITY);
        assert_eq!(scale(1.0, -5000), 0.0);
    }

    #[test]
    fn exponents() {
        assert_eq!((exponent(8.5), significand(8.5)), (3.0, 1.0625));
        assert_eq!(exponent(0.0), f64::NEG_INFINITY);
    }

    #[test]
    fn the_sign_of_gamma() {
        assert_eq!([0.5, -0.5, -1.5].map(gamma_sign), [1.0, -1.0, 1.0]);
    }

    #[test]
    fn a_number_is_required() {
        let error = map(&Val::Null, f64::sin);
        assert_eq!(error, Err(unary(&Val::Null, "number required")));
    }
}
