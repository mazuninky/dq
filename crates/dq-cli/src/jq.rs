//! `dq jq ARGS…`: dq in the place of jq.
//!
//! A script that calls jq gets from here what jq 1.8 gives it: the same
//! options, bytes, messages and exit codes. It is also what a link named `jq`
//! runs, and `dq EXPR [FILE…]` ([`is_short_call`]), which differs in one line:
//! a tip behind the message about an option that dq has and jq has not, or
//! about a program that does not compile and is the name of a file dq reads.
//! Nothing else of dq takes part: no global options, no log, no update
//! of the skill. What is added is that a file of another format is read by
//! its name.
//!
//! Exit codes are those of jq and not of `crate::exit_code`: 0, or with `-e`
//! 1 for a last output of `false` or `null` and 4 for no output; 2 for a wrong
//! command line, a file that cannot be read and output that cannot be
//! written; 3 for a program that does not compile; 5 for an error of the
//! program or in an input.

mod args;
mod inputs;
mod output;
mod short_call;

use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use dq_transform::compat::{
    Colors, Host, Library, Program, Stop, Val, on_deep_stack, text, to_json,
};

use args::{Call, Files, Options, UsageError};
use inputs::{InputError, Inputs, read_file, read_text, read_values};
use output::{Console, reason};

pub use short_call::{is_short_call, with_tip};

/// The version of jq this behaves as; the end tells the two apart.
const VERSION: &str = "jq-1.8.2-dq";

const HELP: &str = include_str!("jq/help.txt");

const HINT: &str = "\
Use jq --help for help with command-line options,
or see the jq manpage, or online docs at https://jqlang.org
";

/// A wrong command line, a file that cannot be read.
const SYSTEM: i32 = 2;
/// A program that does not compile.
const COMPILE: i32 = 3;
/// An error while a program runs, or in an input.
const RUNTIME: i32 = 5;

/// What a call has around it.
pub struct Surroundings<'a> {
    /// Where `-` and no file at all is read from.
    pub stdin: &'a mut (dyn Read + Send),
    /// Where outputs go.
    pub stdout: &'a mut (dyn Write + Send),
    /// Where messages go.
    pub stderr: &'a mut (dyn Write + Send),
    /// Whether somebody types the input.
    pub stdin_is_terminal: bool,
    /// Whether somebody sees the output.
    pub stdout_is_terminal: bool,
    /// The environment.
    pub variable: &'a (dyn Fn(&str) -> Option<OsString> + Sync),
    /// The directory of the binary.
    pub origin: PathBuf,
    /// Whether dq was called without the word `jq`.
    pub is_short_call: bool,
}

/// The words for jq, when a command line is one: `dq jq ARGS…`, or any words
/// behind a link with this name. `dq EXPR` is told by [`is_short_call`].
///
/// ```
/// let words = |line: &str| {
///     dq::jq::words(line.split(' ').map(Into::into)).map(Vec::from_iter)
/// };
/// assert_eq!(words("dq jq -n 1").unwrap(), ["-n", "1"]);
/// assert_eq!(words("/usr/bin/jq jq").unwrap(), ["jq"]);
/// assert!(words("dq query . a.json").is_none());
/// ```
pub fn words(line: impl IntoIterator<Item = OsString>) -> Option<impl Iterator<Item = OsString>> {
    let mut line = line.into_iter();
    let program = line.next()?;
    // A caller may leave the name empty; then the first word still counts.
    let name = Path::new(&program).file_name().and_then(OsStr::to_str);
    let name = name.unwrap_or_default();
    let suffix = std::env::consts::EXE_SUFFIX;
    let is_jq = if cfg!(windows) {
        let name = name.to_ascii_lowercase();
        name.strip_suffix(suffix).unwrap_or(&name) == "jq"
    } else {
        name == "jq"
    };
    if !is_jq && line.next()? != "jq" {
        return None;
    }
    Some(line)
}

/// Runs jq with `words` and gives the exit code.
pub fn run(words: impl Iterator<Item = OsString>, around: Surroundings<'_>) -> i32 {
    let words: Vec<OsString> = words.collect();
    let Surroundings {
        stdin,
        stdout,
        stderr,
        ..
    } = around;
    let on_stack = Surroundings {
        stdin,
        stdout,
        stderr: &mut *stderr,
        ..around
    };
    let run = || run_on_stack(words, on_stack);
    on_deep_stack(run).unwrap_or_else(|e| {
        let _ = writeln!(stderr, "jq: error: cannot start a thread: {}", reason(&e));
        SYSTEM
    })
}

fn run_on_stack(words: Vec<OsString>, around: Surroundings<'_>) -> i32 {
    let line = around.is_short_call.then(|| words.clone());
    match args::read(words, &Disk) {
        Ok(Call::Run(options)) => run_program(&options, around),
        Ok(Call::Help) => print(around.stdout, HELP),
        Ok(Call::Version) => print(around.stdout, &format!("{VERSION}\n")),
        Ok(Call::BuildConfiguration) => print(around.stdout, &build_configuration()),
        Err(e) => {
            // A file is no matter of how jq is called.
            let hint = match e {
                UsageError::BadFile { .. } => "",
                _ => HINT,
            };
            let tip = match (&e, &line) {
                (UsageError::UnknownOption(option), Some(line)) => {
                    short_call::refused_tip(line, option)
                }
                _ => None,
            };
            let tip = tip.map_or_else(String::new, tip_line);
            let _ = write!(around.stderr, "{e}\n{hint}{tip}");
            SYSTEM
        }
    }
}

/// A tip behind the messages of jq.
fn tip_line(tip: &str) -> String {
    format!("tip: {tip}\n")
}

/// The files of `--rawfile` and `--slurpfile`.
struct Disk;

impl Files for Disk {
    fn text(&self, path: &OsStr) -> Result<Val, String> {
        read_text(path).map_err(|e| e.to_string())
    }

    fn values(&self, path: &OsStr) -> Result<Val, String> {
        read_values(path)
    }
}

fn print(to: &mut dyn Write, text: &str) -> i32 {
    match to.write_all(text.as_bytes()).and_then(|()| to.flush()) {
        Ok(()) => 0,
        Err(_) => SYSTEM,
    }
}

fn build_configuration() -> String {
    format!(
        "dq {} for {}-{}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH,
        std::env::consts::OS,
    )
}

/// A message and the exit code it goes with.
#[derive(Debug)]
struct Refusal(i32, String);

/// The variables the command line gives a program.
fn variables(options: &Options) -> Vec<(String, Val)> {
    let mut named = options.named.clone();
    let text = |s: &str| Val::from(s.to_owned());
    let object = |entries: Vec<(Val, Val)>| Val::obj(entries.into_iter().collect());
    let all = object(vec![
        (
            text("positional"),
            options.positional.iter().cloned().collect(),
        ),
        (
            text("named"),
            object(named.iter().map(|(k, v)| (text(k), v.clone())).collect()),
        ),
    ]);
    if !named
        .iter()
        .any(|(name, _)| name == "JQ_BUILD_CONFIGURATION")
    {
        let configuration = build_configuration();
        named.push((
            "JQ_BUILD_CONFIGURATION".to_owned(),
            text(configuration.trim_end()),
        ));
    }
    // These two are the program's own, whatever the command line calls so.
    named.retain(|(name, _)| name != "ARGS" && name != "ENV");
    named.push(("ARGS".to_owned(), all));
    named
}

/// Finds the program and compiles it.
fn prepare(
    options: &Options,
    program: &OsStr,
    around: &Surroundings<'_>,
) -> Result<Program, Refusal> {
    let variables = variables(options);
    let source = if options.from_file {
        let source = read_file(program).map_err(|e| Refusal(SYSTEM, format!("jq: {e}\n")))?;
        if source.contains(&0) {
            let message = "jq: program file contains NUL bytes\n".to_owned();
            return Err(Refusal(SYSTEM, message));
        }
        text(&source)
    } else {
        args::text(program)
    };
    let elsewhere = || (around.variable)("USERPROFILE").filter(|_| cfg!(windows));
    let home = (around.variable)("HOME").or_else(elsewhere);
    let library = Library {
        program: options
            .from_file
            .then(|| Path::new(program).parent())
            .flatten()
            .map(Path::to_path_buf),
        dirs: options.library.as_ref().map(|dirs| {
            let real = |dir: &OsString| {
                let path = Path::new(dir).canonicalize();
                let path = path.unwrap_or_else(|_| PathBuf::from(dir));
                path.to_string_lossy().into_owned()
            };
            dirs.iter().map(real).collect()
        }),
        home: home.map(PathBuf::from),
        origin: Some(around.origin.clone()),
    };
    Program::compile(&source, variables, library).map_err(|e| {
        let mut message = String::new();
        for error in &e.0 {
            message += &format!("jq: error: {error}\n");
        }
        let n = e.0.len();
        let s = if n == 1 { "" } else { "s" };
        message += &format!("jq: {n} compile error{s}\n");
        Refusal(COMPILE, message)
    })
}

fn run_program(options: &Options, around: Surroundings<'_>) -> i32 {
    let is_alone = around.stdin_is_terminal && around.stdout_is_terminal;
    let program = match &options.program {
        Some(program) => program.clone(),
        None if options.from_file || is_alone => {
            let (short, _) = HELP.split_once("Command options:").unwrap_or((HELP, ""));
            let hint = "For listing the command options, use jq --help.\n";
            let _ = write!(around.stderr, "{short}{hint}");
            return SYSTEM;
        }
        None => ".".into(),
    };

    let var = |name: &str| (around.variable)(name).filter(|v| !v.is_empty());
    let on_terminal = around.stdout_is_terminal && var("NO_COLOR").is_none();
    let mut colors = Colors::default();
    if let Some(spec) = var("JQ_COLORS") {
        match Colors::parse(&spec.to_string_lossy()) {
            Some(own) => colors = own,
            None => {
                let _ = writeln!(around.stderr, "Failed to set $JQ_COLORS");
            }
        }
    }
    let colored = !options.monochrome && (options.color || on_terminal);

    let program = match prepare(options, &program, &around) {
        Ok(program) => program,
        Err(Refusal(code, message)) => {
            let is_mistaken = around.is_short_call && code == COMPILE && !options.from_file;
            let tip = is_mistaken.then(|| short_call::file_tip(&program));
            let tip = tip.flatten().map_or_else(String::new, |tip| tip_line(&tip));
            let _ = write!(around.stderr, "{message}{tip}");
            return code;
        }
    };
    let eager = options.unbuffered || around.stdout_is_terminal;
    let console = Console::new(
        around.stdout,
        around.stderr,
        options,
        colored.then_some(colors),
        eager,
    );
    let session = Session {
        inputs: RefCell::new(Inputs::new(options, around.stdin, &console)),
        console: &console,
    };
    let code = session.run(&program, options);
    match console.flush() {
        Ok(()) => code,
        // Whoever read this is gone and wants to hear nothing.
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => SYSTEM,
        Err(e) => {
            let message = format!("jq: error: writing output failed: {}\n", reason(&e));
            console.say(message.as_bytes());
            SYSTEM
        }
    }
}

/// How a run on one input ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// Without any output.
    Silent,
    /// With `false` or `null` last.
    Falsy,
    /// With another output last.
    Fine,
    /// With an error.
    Failed,
    /// By `halt`, with this exit code.
    Halted(i32),
}

/// A run with its inputs and its console.
struct Session<'a> {
    inputs: RefCell<Inputs<'a>>,
    console: &'a Console<'a>,
}

impl Session<'_> {
    /// Runs `program` on every input and gives the exit code.
    fn run(&self, program: &Program, options: &Options) -> i32 {
        // What the last input came to, and what the last one with an output.
        let mut last = End::Silent;
        let mut last_output = End::Silent;
        if options.null_input {
            last = self.run_on(program, Val::Null);
        } else {
            while !self.console.has_failed() && self.inputs.borrow().failures() == 0 {
                let input = self.inputs.borrow_mut().next();
                match input {
                    None => break,
                    Some(Ok(input)) => {
                        last = self.run_on(program, input);
                        if matches!(last, End::Falsy | End::Fine) {
                            last_output = last;
                        }
                        if matches!(last, End::Halted(_)) {
                            break;
                        }
                    }
                    Some(Err(InputError::Json(e))) if options.seq => {
                        self.say(&format!("jq: ignoring parse error: {e}\n"));
                    }
                    Some(Err(e)) => {
                        let what = match e {
                            InputError::Json(_) => "parse error",
                            InputError::Other(_) => "error",
                        };
                        self.say(&format!("jq: {what}: {e}\n"));
                        last = End::Failed;
                        break;
                    }
                }
            }
        }
        if self.inputs.borrow().failures() > 0 {
            return SYSTEM;
        }
        if options.exit_status && last == End::Silent {
            last = last_output;
        }
        match last {
            // A negative one is no failure, unless the code is asked for.
            End::Halted(code) if options.exit_status => code.wrapping_abs() & 0xff,
            End::Halted(code) => code.max(0) & 0xff,
            End::Failed => RUNTIME,
            End::Silent if options.exit_status => 4,
            End::Falsy if options.exit_status => 1,
            End::Silent | End::Falsy | End::Fine => 0,
        }
    }

    fn say(&self, message: &str) {
        self.console.say(message.as_bytes());
    }

    fn run_on(&self, program: &Program, input: Val) -> End {
        let mut end = End::Silent;
        for out in program.run(input, self) {
            let error = match out {
                Ok(v) => match self.console.output(&v) {
                    Ok(()) => {
                        end = match v {
                            Val::Null | Val::Bool(false) => End::Falsy,
                            _ => End::Fine,
                        };
                        if self.console.has_failed() {
                            return end;
                        }
                        continue;
                    }
                    Err(e) => Val::from(e.to_string()),
                },
                Err(Stop::Halt(code)) => return End::Halted(code),
                Err(Stop::Error(e)) => e,
            };
            let at = self.inputs.borrow_mut().position();
            let mut message = format!("jq: error (at {at})").into_bytes();
            match &error {
                Val::TStr(text) => {
                    message.extend_from_slice(b": ");
                    message.extend_from_slice(text);
                }
                other => {
                    message.extend_from_slice(b" (not a string): ");
                    message.extend_from_slice(&to_json(other));
                }
            }
            message.push(b'\n');
            self.console.say(&message);
            return End::Failed;
        }
        end
    }
}

impl Host for Session<'_> {
    fn input(&self) -> Option<Result<Val, String>> {
        let input = self.inputs.borrow_mut().next()?;
        Some(input.map_err(|e| e.to_string()))
    }

    fn input_filename(&self) -> Option<String> {
        self.inputs.borrow().file_name()
    }

    fn input_line_number(&self) -> u64 {
        self.inputs.borrow_mut().line_number()
    }

    fn debug(&self, v: &Val) {
        self.console.debug(v);
    }

    fn stderr(&self, v: &Val) {
        match v {
            Val::TStr(text) => self.console.say(text),
            v => self.console.say(&to_json(v)),
        }
    }

    fn halt_error(&self, v: &Val) {
        match v {
            Val::Null => {}
            Val::TStr(text) => self.console.say(text),
            v => {
                let mut line = to_json(v);
                line.push(b'\n');
                self.console.say(&line);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs jq with `args` and `stdin`: the exit code, stdout and stderr.
    fn jq(args: &[&str], mut stdin: &[u8]) -> (i32, String, String) {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let around = Surroundings {
            stdin: &mut stdin,
            stdout: &mut stdout,
            stderr: &mut stderr,
            stdin_is_terminal: false,
            stdout_is_terminal: false,
            variable: &|_| None,
            origin: PathBuf::from("."),
            is_short_call: false,
        };
        let code = run(args.iter().map(OsString::from), around);
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (code, text(stdout), text(stderr))
    }

    #[test]
    fn a_line_without_a_name_still_counts() {
        let line = |line: &[&str]| words(line.iter().map(OsString::from)).map(Iterator::count);
        assert_eq!(line(&["", "jq", "."]), Some(1));
        assert_eq!(line(&["", "query", "."]), None);
        assert_eq!(line(&["jq"]), Some(0));
        assert_eq!(line(&["dq"]), None);
        assert_eq!(line(&[]), None);
    }

    /// The first line `program` gives for `{"a":1}`, or the error.
    fn first_line(program: &str) -> String {
        let (_, out, err) = jq(&["-c", program], b"{\"a\":1}\n");
        let line = if out.is_empty() { err } else { out };
        line.lines().next().unwrap_or_default().to_owned()
    }

    #[test]
    fn a_value_is_no_path() {
        let error = |text: &str| format!("jq: error (at <stdin>:1): {text}");
        for (program, expected) in [
            ("path(1)", "Invalid path expression with result 1"),
            (
                "path(\"x\" | .b)",
                "Invalid path expression near attempt to access element \"b\" of \"x\"",
            ),
            (
                "path([2] | .[]?)",
                "Invalid path expression near attempt to iterate through [2]",
            ),
            (
                "path(def f: 2; .a | f)",
                "Invalid path expression with result 2",
            ),
            (
                "path(try error(\"x\") catch .b)",
                "Invalid path expression near attempt to access element \"b\" of \"x\"",
            ),
            ("path(error(\"E\"))", "E"),
        ] {
            assert_eq!(first_line(program), error(expected), "{program}");
        }
        for (program, expected) in [
            ("path(1 | empty), 3", "3"),
            ("path(. as $x | $x)", "[]"),
            ("path(null as $x | .a)", "[\"a\"]"),
            ("def f: .a; f = 2", "{\"a\":2}"),
        ] {
            assert_eq!(first_line(program), expected, "{program}");
        }
    }

    #[test]
    fn arguments_of_the_wrong_kind() {
        let error = |text: &str| format!("jq: error (at <stdin>:1): {text}");
        let subtracted = "string (\"b\") and number (1) cannot be subtracted";
        for (program, expected) in [
            ("limit(\"b\"; .)", subtracted),
            ("[[1]] | flatten(\"b\")", subtracted),
            (
                ".a % \"b\"",
                "number (1) and string (\"b\") cannot be divided (remainder)",
            ),
            ("null | .[null]", "Cannot index null with null (null)"),
            ("{(-1): 1}", "Cannot use number (-1) as object key"),
            (
                "fromstream([1, 2])",
                "array ([\"x\"]) and number (1) cannot be added",
            ),
        ] {
            assert_eq!(first_line(program), error(expected), "{program}");
        }
        assert_eq!(first_line("[1] | flatten(\"b\")"), "[1]");
        assert_eq!(
            first_line("{a: [1, 2], b: []} | transpose"),
            "[[1,null],[2,null]]"
        );
        assert_eq!(first_line("fromstream([null, 1])"), "1");
    }

    #[test]
    fn a_break_is_caught_like_an_error() {
        for (program, expected) in [
            ("label $f | (1, break $f, 2)?", "1"),
            ("[label $f | foreach (1, 2) as $x (0; ., break $f)?]", "[0]"),
            ("[label $f | try (1, break $f) catch 3]", "[1,3]"),
        ] {
            assert_eq!(first_line(program), expected, "{program}");
        }
    }

    #[test]
    fn what_runs_prints_and_ends_with_zero() {
        let out = jq(&["-c", ".a, input"], b"{\"a\":1.50} [2]");
        assert_eq!(out, (0, "1.50\n[2]\n".to_owned(), String::new()));
        assert_eq!(jq(&[], b"[1]").1, "[\n  1\n]\n");
        assert_eq!(
            jq(&["-n", "$ARGS.named.x", "--arg", "x", "1"], b"").1,
            "\"1\"\n"
        );
    }

    #[test]
    fn each_failure_has_its_code() {
        for (args, stdin, code, message) in [
            (&["--foo"][..], "", SYSTEM, "jq: Unknown option --foo\n"),
            (&["."], "}", RUNTIME, "jq: parse error: Unmatched '}'"),
            (
                &["-n", "error(\"x\")"],
                "",
                RUNTIME,
                "jq: error (at <unknown>): x\n",
            ),
            (
                &["error([1])"],
                "1\n",
                RUNTIME,
                "jq: error (at <stdin>:1) (not a string): [1]\n",
            ),
            (
                &["-n", "nope"],
                "",
                COMPILE,
                "jq: error: nope/0 is not defined",
            ),
            (&["-n", "\"x\"|halt_error(7)"], "", 7, "x"),
            (&["-n", "{}|halt_error"], "", RUNTIME, "{}\n"),
            (
                &["-f", "/no/such"],
                "",
                SYSTEM,
                "jq: Could not open /no/such: ",
            ),
            (
                &["-n", "--slurpfile", "x", "/no/such", "$x"],
                "",
                SYSTEM,
                "jq: Bad JSON in --slurpfile x /no/such: Could not open /no/such: ",
            ),
            (
                &["--raw-output0", "."],
                "\"\\u0000\"",
                RUNTIME,
                "jq: error (at <stdin>:0): Cannot dump a string containing NUL",
            ),
        ] {
            let (got, _, stderr) = jq(args, stdin.as_bytes());
            assert_eq!(got, code, "{args:?}: {stderr}");
            assert!(stderr.starts_with(message), "{args:?}: {stderr}");
        }
    }

    #[test]
    fn the_exit_status_is_that_of_the_last_output() {
        for (program, stdin, code) in [
            (".", "null 1", 0),
            (".", "1 null", 1),
            ("empty", "1", 4),
            ("select(.)", "1 false", 0),
            ("error", "1", RUNTIME),
            ("halt", "1", 0),
        ] {
            let (got, ..) = jq(&["-e", program], stdin.as_bytes());
            assert_eq!(got, code, "{program} on {stdin}");
        }
    }

    #[test]
    fn an_input_nested_too_deep_is_refused() {
        let deep = "[".repeat(1 << 20);
        let (code, _, stderr) = jq(&["."], deep.as_bytes());
        assert_eq!(code, RUNTIME);
        assert_eq!(
            stderr,
            "jq: parse error: Exceeds depth limit for parsing at line 1, column 10001\n"
        );
    }

    /// Fails when it is written to.
    struct Full;

    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("full"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn output_that_is_not_taken_ends_the_run() {
        let mut stderr = Vec::new();
        let around = Surroundings {
            stdin: &mut std::io::empty(),
            stdout: &mut Full,
            stderr: &mut stderr,
            stdin_is_terminal: false,
            stdout_is_terminal: false,
            variable: &|_| None,
            origin: PathBuf::from("."),
            is_short_call: false,
        };
        let args = ["-n", "--unbuffered", "repeat(1)"];
        assert_eq!(run(args.iter().map(OsString::from), around), SYSTEM);
        assert_eq!(stderr, b"jq: error: writing output failed: full\n");
    }
}
