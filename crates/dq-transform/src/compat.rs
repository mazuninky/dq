//! Programs that behave as they do in jq 1.8, down to the bytes.
//!
//! [`JqEngine`](crate::JqEngine) runs jq expressions the way the rest of dq
//! wants them: values in, values out, no way to the world outside. This is
//! the other engine, for calls that a script made for jq makes. It reads
//! JSON straight into the values it computes with ([`Reader`]), prints them
//! as jq does ([`Printer`]), and gives a program what jq gives it: variables,
//! further inputs, the environment, modules and an early end ([`Host`]).
//!
//! Both run on `jaq`. What a program means to jq and not to jaq is brought
//! together by rewriting it before it is compiled.
//!
//! # Example
//!
//! ```
//! use dq_transform::compat::{Host, Library, Printer, Program, Val, parse};
//!
//! /// A program that has one input and says nothing.
//! struct Alone;
//!
//! impl Host for Alone {
//!     fn input(&self) -> Option<Result<Val, String>> {
//!         None
//!     }
//!     fn input_filename(&self) -> Option<String> {
//!         None
//!     }
//!     fn input_line_number(&self) -> u64 {
//!         0
//!     }
//!     fn debug(&self, _: &Val) {}
//!     fn stderr(&self, _: &Val) {}
//!     fn halt_error(&self, _: &Val) {}
//! }
//!
//! let program = Program::compile(".a + $n", vec![("n".into(), parse(b"1").unwrap())], Library::default())
//!     .unwrap();
//! let input = parse(br#"{"a": 1.50}"#).unwrap();
//! let mut out = Vec::new();
//! for v in program.run(input, &Alone) {
//!     Printer::default().write(&mut out, &v.unwrap(), &mut |_| {});
//! }
//! assert_eq!(out, b"2.5");
//! ```

mod builtins;
mod collect;
mod errors;
mod lower;
mod math;
mod modules;
mod native;
mod number;
mod ops;
mod order;
mod path;
mod print;
mod read;
mod regex;
mod shape;
mod source;
mod strings;
mod time;

use std::sync::atomic::AtomicUsize;

use jaq_core::data::HasLut;
use jaq_core::load::{self, Arena, File, Loader};
use jaq_core::{Compiler, Ctx, Filter, Lut, Vars};

pub use jaq_json::Val;

pub use modules::Library;
pub use print::{Colors, Indent, Printer, to_json};
pub use read::{Mode, Reader, Source, parse, parse_all, string, text};

use native::D;
use shape::Shapes;

/// A value another format was read as.
///
/// A number keeps what tells it from others: `1.0` stays a fraction, and a
/// long one keeps its digits.
#[must_use]
pub fn value(v: &dq_core::Value) -> Val {
    use dq_core::Value;

    match v {
        Value::Null => Val::Null,
        Value::Bool(b) => Val::Bool(*b),
        Value::Int(i) => literal(&i.to_string()),
        Value::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => literal(&format!("{f:.1}")),
        Value::Float(f) => Val::from(*f),
        Value::BigInt(s) | Value::BigFloat(s) => match v.non_finite_float() {
            Some(f) => Val::from(f),
            None => literal(s),
        },
        Value::String(s) => Val::from(s.clone()),
        Value::Array(items) => items.iter().map(value).collect(),
        Value::Map(map) => {
            let entries = map.iter();
            Val::obj(
                entries
                    .map(|(k, v)| (Val::from(k.clone()), value(v)))
                    .collect(),
            )
        }
    }
}

/// The number `text` spells; what is none stays a text.
fn literal(text: &str) -> Val {
    number::literal(text.as_bytes()).unwrap_or_else(|| Val::from(text.to_owned()))
}

/// The events `v` is read as with [`Mode::stream`].
pub fn events(v: Val) -> impl Iterator<Item = Val> {
    collect::events(v)
}

/// What a program can ask for and say while it runs.
pub trait Host {
    /// The next input: `None` after the last one, an error for one that
    /// cannot be read.
    fn input(&self) -> Option<Result<Val, String>>;

    /// The file the last input came from.
    fn input_filename(&self) -> Option<String>;

    /// How many lines of that file were read.
    fn input_line_number(&self) -> u64;

    /// A value given to `debug`.
    fn debug(&self, v: &Val);

    /// A value given to `stderr`.
    fn stderr(&self, v: &Val);

    /// The last words of a program that ends with `halt_error`.
    fn halt_error(&self, v: &Val);
}

/// How much of the stack a call may take, the most first. Pages nobody
/// touches cost nothing.
const STACKS: [usize; 3] = [1 << 30, 256 << 20, 64 << 20];

/// Calls `f` with a stack that is deep enough for values nested as deep as jq
/// lets them be, to read them, to work on them and to drop them.
///
/// # Errors
///
/// Fails if the system gives no thread.
pub fn on_deep_stack<T: Send>(f: impl FnOnce() -> T + Send) -> std::io::Result<T> {
    use std::panic::resume_unwind;
    use std::sync::Mutex;
    use std::thread::{Builder, scope};

    // A thread that does not start takes nothing, so the next one can.
    let f = Mutex::new(Some(f));
    let call = || {
        let f = f.lock().ok().and_then(|mut f| f.take());
        f.map(|f| f())
    };
    let mut refusal = None;
    for size in STACKS {
        let done = scope(|s| {
            let thread = Builder::new().stack_size(size).spawn_scoped(s, call)?;
            thread.join().map_or_else(|panic| resume_unwind(panic), Ok)
        });
        match done {
            Ok(Some(out)) => return Ok(out),
            Ok(None) => break,
            Err(e) => refusal = Some(e),
        }
    }
    Err(refusal.unwrap_or_else(|| std::io::Error::other("no thread was started")))
}

/// What natives see of the run they are part of.
#[derive(Clone, Copy)]
struct Data<'a> {
    lut: &'a Lut<D>,
    host: &'a dyn Host,
    library: &'a Library,
    shapes: &'a Shapes,
    labels: &'a AtomicUsize,
}

impl<'a> HasLut<'a, D> for Data<'a> {
    fn lut(&self) -> &'a Lut<D> {
        self.lut
    }
}

/// Why a program did not go on.
#[derive(Debug)]
pub enum Stop {
    /// An error nobody caught: a text, or whatever the program raised.
    Error(Val),
    /// `halt` or `halt_error`, with the exit code.
    Halt(i32),
}

/// What is wrong with a program: one message or several, as jq words them.
#[derive(Debug, thiserror::Error)]
#[error("{}", .0.join("\n"))]
pub struct CompileError(pub Vec<String>);

/// A compiled program with its variables.
pub struct Program {
    filter: Filter<D>,
    vars: Vars<Val>,
    library: Library,
    shapes: Shapes,
    /// How many labels were set, in all runs together.
    labels: AtomicUsize,
}

impl Program {
    /// Compiles `program`. `variables` are the global ones, by their names
    /// without `$`; of two with one name the last one counts.
    ///
    /// # Errors
    ///
    /// Fails for a program that does not parse, uses a name nobody defined,
    /// or imports what is not there.
    pub fn compile(
        program: &str,
        variables: Vec<(String, Val)>,
        library: Library,
    ) -> Result<Self, CompileError> {
        let lowered = lower::lower(program, variables, &library).map_err(CompileError)?;
        let (names, values): (Vec<_>, Vec<_>) = lowered.globals.into_iter().unzip();

        // The program was understood once, so what goes wrong here is a
        // fault of the lowering; it is told all the same.
        let internal = |what: &str| CompileError(vec![format!("cannot compile: {what}")]);
        let prelude =
            load::parse(builtins::PRELUDE, |p| p.defs()).ok_or_else(|| internal("prelude"))?;
        let arena = Arena::default();
        let main = File {
            code: &*lowered.text,
            path: (),
        };
        let modules = Loader::new(prelude)
            .load(&arena, main)
            .map_err(|_| internal(&lowered.text))?;
        let filter = Compiler::default()
            .with_funs(builtins::funs().chain(lowered.shapes.funs()))
            .with_global_vars(names.iter().map(|name| &**name))
            .compile(modules)
            .map_err(|errors| {
                let names = errors.iter().flat_map(|(_, errors)| errors);
                let names: Vec<_> = names.map(|(name, _)| *name).collect();
                internal(&names.join(", "))
            })?;
        Ok(Self {
            filter,
            vars: Vars::new(values),
            library,
            shapes: lowered.shapes,
            labels: AtomicUsize::new(0),
        })
    }

    /// Runs the program on `input`. Nothing comes after a [`Stop`].
    pub fn run<'a>(
        &'a self,
        input: Val,
        host: &'a dyn Host,
    ) -> impl Iterator<Item = Result<Val, Stop>> + 'a {
        let data = Data {
            lut: &self.filter.lut,
            host,
            library: &self.library,
            shapes: &self.shapes,
            labels: &self.labels,
        };
        let ctx = Ctx::<D>::new(data, self.vars.clone());
        let mut outs = self.filter.id.run((ctx, input));
        // The engine would go on behind an error.
        let mut stopped = false;
        std::iter::from_fn(move || {
            if stopped {
                return None;
            }
            Some(outs.next()?.map_err(|stop| {
                stopped = true;
                match stop.get_err() {
                    Ok(error) => Stop::Error(errors::caught(error)),
                    // What is left is a halt; a `break` has its label.
                    Err(stop) => Stop::Halt(stop.get_halt().unwrap_or(5)),
                }
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Gives the numbers from one to three and keeps what is said.
    #[derive(Default)]
    struct Recorder {
        inputs: RefCell<usize>,
        said: RefCell<Vec<String>>,
    }

    impl Recorder {
        fn keep(&self, what: &str, v: &Val) {
            let json = String::from_utf8(to_json(v)).unwrap();
            self.said.borrow_mut().push(format!("{what} {json}"));
        }
    }

    impl Host for Recorder {
        fn input(&self) -> Option<Result<Val, String>> {
            let mut inputs = self.inputs.borrow_mut();
            *inputs += 1;
            match *inputs {
                n @ 1..=3 => Some(Ok(Val::from(n))),
                4 => Some(Err("broken".to_owned())),
                _ => None,
            }
        }

        fn input_filename(&self) -> Option<String> {
            Some("a.json".to_owned())
        }

        fn input_line_number(&self) -> u64 {
            7
        }

        fn debug(&self, v: &Val) {
            self.keep("debug", v);
        }

        fn stderr(&self, v: &Val) {
            self.keep("stderr", v);
        }

        fn halt_error(&self, v: &Val) {
            self.keep("halt", v);
        }
    }

    fn run_with(program: &str, host: &Recorder) -> Vec<String> {
        let program = Program::compile(program, Vec::new(), Library::default()).unwrap();
        let mut outs = Vec::new();
        for out in program.run(Val::Null, host) {
            outs.push(match out {
                Ok(v) => String::from_utf8(to_json(&v)).unwrap(),
                Err(Stop::Error(v)) => {
                    format!("error {}", String::from_utf8(to_json(&v)).unwrap())
                }
                Err(Stop::Halt(code)) => format!("halt {code}"),
            });
        }
        outs
    }

    fn run(program: &str) -> String {
        run_with(program, &Recorder::default()).join(" ")
    }

    #[test]
    fn corners_of_the_operators() {
        for (program, expected) in [
            ("[1,2,3] | .[1.7:-4294967296], .[1.2:2.1]", "[] [2,3]"),
            ("[1,2] | del(.[nan,nan])", "[1,2]"),
            // One number is computed, so both are doubles.
            ("9007199254740993 | . == (. + 0), . == .", "true true"),
            ("9007199254740993 == 9007199254740992", "false"),
            (
                "-9223372036854775808 | -., . + 0",
                "9223372036854775808 -9223372036854776000",
            ),
            (
                "{a:{b:1},c:2} * {a:{d:3},c:{}}",
                r#"{"a":{"b":1,"d":3},"c":{}}"#,
            ),
            (
                "reduce range(10001) as $_ ({}; {a: .}) | . * .",
                r#"error "Object merge too deep""#,
            ),
            ("delpaths([[range(10001)]])", r#"error "Path too deep""#),
            ("[3] | [foreach .[] / .[] as $i (0; . + $i)]", "[1]"),
            (r#""aba" | _strindices("a")"#, "[0,2]"),
        ] {
            let outs = on_deep_stack(|| run(program)).unwrap();
            assert_eq!(outs, expected, "{program}");
        }
    }

    #[test]
    fn objects_are_made_in_order() {
        for (program, expected) in [
            // The first part is the outermost one.
            (
                r#"{(("a", "b") | tostring): (1, 2)}"#,
                r#"{"a":1} {"a":2} {"b":1} {"b":2}"#,
            ),
            (
                "{a: (1, 2), b: 0, c: (3, 4)} | [.a, .b, .c]",
                "[1,0,3] [1,0,4] [2,0,3] [2,0,4]",
            ),
            (
                "[{a: input, b: input}, {b: input}]",
                r#"[{"a":1,"b":2},{"b":3}]"#,
            ),
            // A key that comes twice keeps its place and has the last value.
            (
                "{b: 1, a: 2, b: (3, .)}",
                r#"{"b":3,"a":2} {"b":null,"a":2}"#,
            ),
            (
                r#"{a: 1} | {b: .a, a, "c": .x.y, "d\(1)": 2}"#,
                r#"{"b":1,"a":1,"c":null,"d1":2}"#,
            ),
            (r#"{a1: 5} | {"a\(1, 2)"}"#, r#"{"a1":5} {"a2":null}"#),
            ("[1 as $x | {$x, y: $x}, {}]", r#"[{"x":1,"y":1},{}]"#),
            // What fails or gives nothing ends it there.
            (r#"{a: empty, b: error("x")}"#, ""),
            (r#"{a: error("x"), b: empty}"#, r#"error "x""#),
            (
                r#"{a: (1, error("x")), b: (2, 3)} | [.a, .b]"#,
                r#"[1,2] [1,3] error "x""#,
            ),
            ("1 as $k | {($k): empty}", ""),
            (r#"1 as $k | {($k): error("x"), a: 2}"#, r#"error "x""#),
            (
                "1 as $k | {($k): 2}",
                r#"error "Cannot use number (1) as object key""#,
            ),
            (
                "1 | {a}",
                r#"error "Cannot index number with string (\"a\")""#,
            ),
            // Objects and places without a native of their own.
            (
                &format!("[{}] | map(.a) | add", vec!["{a: (1, 1)}"; 40].join(", ")),
                "80",
            ),
            (
                &format!("{{a: 1}} | [{}] | add", vec![".a"; 40].join(", ")),
                "40",
            ),
        ] {
            assert_eq!(run(program), expected, "{program}");
        }
    }

    #[test]
    fn alternatives_among_paths() {
        for (program, expected) in [
            (
                "[3, null, false, 2] | (.[] // .[0]) |= 9",
                "[9,null,false,9]",
            ),
            (
                "{a: null, b: false, c: 1} | path((.a, .b, .c) // .d)",
                r#"["c"]"#,
            ),
            ("{a: null} | path(.a // (.b, .c))", r#"["b"] ["c"]"#),
            (
                "{a: 1} | path((.b, .a, error(\"x\")) // .c)",
                r#"["a"] error "x""#,
            ),
            (
                "try path(1 // .a) catch .",
                r#""Invalid path expression with result 1""#,
            ),
        ] {
            assert_eq!(run(program), expected, "{program}");
        }
    }

    #[test]
    fn a_start_is_taken_before_the_source() {
        for (program, expected) in [
            ("[reduce input as $x ((10, 20); . + $x)]", "[11,22]"),
            ("[reduce input as $x (empty; .)], input", "[] 1"),
            ("[foreach input as $x ((10, 20); . + $x)]", "[11,22]"),
            ("[foreach input as $x ((10, 20); ., $x; .)]", "[10,1,20,2]"),
            ("reduce input as $x (input; . * 10 + $x)", "12"),
        ] {
            assert_eq!(run(program), expected, "{program}");
        }
    }

    #[test]
    fn an_update_without_output_leaves_the_value_for_later_paths() {
        for (program, expected) in [
            (
                r#"{a: {n: "1", b: {n: "2"}}}
                    | (.. | objects | select(.n)) |= select(.n | tonumber > 1)"#,
                "{}",
            ),
            (
                "[1, 2] | (.[0], .[0]) |= (if . == null then 5 else empty end)",
                "[2]",
            ),
            // Nothing is made where nothing was.
            ("{a: 1} | (.b.c, .a) |= empty", "{}"),
            ("{a: 1} | (.a, .b.c) |= empty", "{}"),
        ] {
            assert_eq!(run(program), expected, "{program}");
        }
    }

    #[test]
    fn a_break_is_an_error_with_a_number() {
        for (program, expected) in [
            (
                "[label $f | (try (break $f) catch error), 5], [label $f | 1, break $f]",
                "[] [1]",
            ),
            (
                "label $a | label $b | try (break $b) catch .",
                r#"{"__jq":1}"#,
            ),
            ("[label $a | 1, (label $b | 2, break $a, 3), 4]", "[1,2]"),
            ("[label $a | 1, (label $b | 2, break $b, 3), 4]", "[1,2,4]"),
            (r#"[label $f | 1, error({"__jq": 0}), 2]"#, "[1]"),
            (r#"label $f | error({"__jq": 1})"#, r#"error {"__jq":1}"#),
            (
                "{a: 1, b: 2} | [path(label $f | .a, break $f, .b)]",
                r#"[["a"]]"#,
            ),
        ] {
            assert_eq!(run(program), expected, "{program}");
        }
    }

    #[test]
    fn a_computed_number_is_no_place() {
        let error = r#""Invalid path expression with result 3""#;
        for filter in [
            "floor",
            ". + 0",
            "length",
            "3",
            "-(-.)",
            "tojson | fromjson",
        ] {
            let program = format!("try (3 | path({filter})) catch .");
            assert_eq!(run(&program), error, "{program}");
        }
        for filter in ["tonumber", "abs", ". + null", "[.] | min", ". as $x | $x"] {
            let program = format!("3 | path({filter})");
            assert_eq!(run(&program), "[]", "{program}");
        }
        assert_eq!(run("1 + 1 | path(floor)"), "[]");
    }

    #[test]
    fn numbers_compare_alike_everywhere() {
        for (program, expected) in [
            ("[5E-400, 0] | min, max, sort", "0 5E-400 [0,5E-400]"),
            (
                "[1E1000, 1E1001] | unique, index(1E1001), . - [1E1000]",
                "[1E+1000,1E+1001] 1 [1E+1001]",
            ),
            (
                "9007199254740993 | [., . + 0] | unique, sort, (.[0] == .[1])",
                "[9007199254740993] [9007199254740993,9007199254740992] true",
            ),
            (
                "[9007199254740992, 9007199254740993] | group_by(.), group_by(. + 0) | length",
                "2 1",
            ),
            // The double of the first one is whole.
            ("5.00000000000000000001 | . == 5, . == . + 0", "false true"),
            (
                "[nan] | . == ., .[0] == .[0], index(nan)",
                "true false null",
            ),
            ("5E-400 | IN(0), . > 0, -. < 0", "false true true"),
            ("[range(0; 5E-400; 1)]", "[0]"),
            (
                "true | contains(true), (try contains(false) catch \"no\")",
                r#"true "no""#,
            ),
        ] {
            assert_eq!(run(program), expected, "{program}");
        }
    }

    #[test]
    fn a_search_halves_as_jq_does() {
        for (program, expected) in [
            ("[1, 1, 1] | bsearch(1)", "1"),
            ("[1, 1, 2, 2, 2, 3] | bsearch(2)", "3"),
            ("[nan] | bsearch(nan)", "-1"),
            ("[1, 3] | bsearch(0, 1, 2, 3, 4)", "-1 0 -2 1 -3"),
            ("[] | bsearch(1)", "-1"),
        ] {
            assert_eq!(run(program), expected, "{program}");
        }
    }

    #[test]
    fn a_group_is_what_equals_its_first_item() {
        let items = "[100000000000000000002, (100000000000000000000 + 0), 100000000000000000001]";
        let program = format!("{items} | (group_by(.), unique, unique_by(.)) | length");
        assert_eq!(run(&program), "2 2 2");
    }

    #[test]
    fn known_places_are_paths() {
        let many = format!("[path({})] | unique", vec![".a[0]"; 40].join(", "));
        for (program, expected) in [
            ("path(.a.b), path(.a[-1].c)", r#"["a","b"] ["a",-1,"c"]"#),
            (".a.b[2].c = 1", r#"{"a":{"b":[null,null,{"c":1}]}}"#),
            (
                "{a: {b: 1}} | del(.a.b), (.a.b |= empty)",
                r#"{"a":{}} {"a":{}}"#,
            ),
            (&many, r#"[["a",0]]"#),
            (
                "{a: 1} | path(.a.b)",
                r#"error "Cannot index number with string (\"b\")""#,
            ),
            (
                "{a: {b: 1}} | path({a} | .a.b)",
                r#"error "Invalid path expression near attempt to access element \"a\" of {\"a\":{\"b\":1}}""#,
            ),
        ] {
            assert_eq!(run(program), expected, "{program}");
        }
    }

    #[test]
    fn all_that_is_listed_compiles() {
        let Val::Arr(names) = strings_of_builtins() else {
            panic!("no array");
        };
        assert_eq!(names.len(), 226);
        for name in names.iter() {
            let name = String::from_utf8_lossy(print::bytes(name)).into_owned();
            let (filter, arity) = name.split_once('/').unwrap();
            let args = vec!["."; arity.parse().unwrap()].join("; ");
            let call = match args.is_empty() {
                true => filter.to_owned(),
                false => format!("{filter}({args})"),
            };
            let result = Program::compile(&call, Vec::new(), Library::default());
            assert!(result.is_ok(), "{call}");
        }
    }

    fn strings_of_builtins() -> Val {
        let program = Program::compile("builtins", Vec::new(), Library::default()).unwrap();
        program
            .run(Val::Null, &Recorder::default())
            .next()
            .unwrap()
            .unwrap()
    }

    #[test]
    fn outputs_combine_in_the_order_of_jq() {
        for (program, expected) in [
            ("[(1,2) - (10,20)]", "[-9,-8,-19,-18]"),
            ("[(1,2) < (0,3)]", "[false,false,true,true]"),
            ("[pow(2,3; 1,2)]", "[2,3,4,9]"),
            ("[range(0,1; 3,4)]", "[0,1,2,0,1,2,3,1,2,1,2,3]"),
            ("[[[1,2],[3,4]] | .[0,1][0,1]]", "[1,3,2,4]"),
            (
                "[@json \"x\\(1,2)y\\(3,4)\"]",
                r#"["x1y3","x2y3","x1y4","x2y4"]"#,
            ),
            (
                "[foreach (1,2,3) as $x (0; (.+$x,.+10); [$x,.])]",
                "[[1,1],[1,10],[2,12],[2,20],[3,23],[3,30]]",
            ),
            ("reduce (1,2) as $x (0; empty)", "null"),
        ] {
            assert_eq!(run(program), expected, "{program}");
        }
    }

    #[test]
    fn updates_and_paths() {
        for (program, expected) in [
            ("[1,2,3] | .[1,2] = 9", "[1,9,9]"),
            ("[1,2,3] | .[1:] |= map(. * 2)", "[1,4,6]"),
            ("[1,2,3] | .[] |= empty", "[]"),
            ("{a:1} | .b += (1,2)", r#"{"a":1,"b":1} {"a":1,"b":2}"#),
            (
                "[path(.a[1:], first(.b,.c))]",
                r#"[["a",{"start":1,"end":null}],["b"]]"#,
            ),
            (
                "try path(1 + 1) catch .",
                r#""Invalid path expression with result 2""#,
            ),
            ("{a:1,b:2,c:3} | del(.a)", r#"{"b":2,"c":3}"#),
        ] {
            assert_eq!(run(program), expected, "{program}");
        }
    }

    #[test]
    fn the_host_is_asked() {
        let host = Recorder::default();
        let out = run_with(
            "input, (try inputs catch .), (try input catch .), input_filename, input_line_number",
            &host,
        );
        assert_eq!(
            out,
            ["1", "2", "3", "\"broken\"", "\"break\"", "\"a.json\"", "7"]
        );
        let out = run_with("1 | debug, stderr, debug(\"m\"), halt_error(3), 5", &host);
        assert_eq!(out, ["1", "1", "1", "halt 3"]);
        assert_eq!(
            *host.said.borrow(),
            ["debug 1", "stderr 1", "debug \"m\"", "halt 1"]
        );
    }

    #[test]
    fn errors_and_ends() {
        for (program, expected) in [
            ("1, error(\"x\"), 2", r#"1 error "x""#),
            ("error({})", "error {}"),
            ("try error(null) catch .", "null"),
            ("1, halt, 2", "1 halt 0"),
            ("(halt_error)?, 2", "halt 5"),
            ("null[\"a\"][0] | .b", "null"),
            ("1[0]", r#"error "Cannot index number with number (0)""#),
        ] {
            assert_eq!(run(program), expected, "{program}");
        }
    }

    #[test]
    fn values_of_other_formats() {
        use dq_core::Value;

        for (v, expected) in [
            (Value::Int(i64::MIN), "-9223372036854775808"),
            (Value::Float(1.0), "1.0"),
            (Value::Float(0.1), "0.1"),
            (Value::Float(f64::NAN), "null"),
            (
                Value::BigInt("12345678901234567890".into()),
                "12345678901234567890",
            ),
            (Value::BigFloat(".inf".into()), "1.7976931348623157e+308"),
            (
                Value::Array(vec![Value::Bool(true), Value::Null]),
                "[true,null]",
            ),
        ] {
            assert_eq!(to_json(&value(&v)), expected.as_bytes(), "{v:?}");
        }
    }

    #[test]
    fn a_program_that_cannot_be_compiled() {
        let error = Program::compile("1 | nope", Vec::new(), Library::default());
        let text = error.err().unwrap().to_string();
        assert_eq!(
            text,
            "nope/0 is not defined at <top-level>, line 1, column 5:\n    1 | nope\n        ^^^^"
        );
    }
}
