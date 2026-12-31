//! Turns a jq program into one that means the same to jaq.
//!
//! The two read nearly the same language and differ in what it does: in the
//! order in which several outputs combine, in updates, indices, sums and
//! errors. So a program is parsed, and printed again with those written as
//! calls of the natives here.
//!
//! What a name means is settled here as well. Every definition and variable
//! gets a name of its own, so that modules, shadowed built-ins and helpers do
//! not get in each other's way, and the result is one program without
//! imports.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use jaq_core::load::lex::StrPart;
use jaq_core::load::parse::{BinaryOp, Def, Pattern, Term};
use jaq_core::ops::{Cmp, Math};
use jaq_core::path::{Opt, Part};
use jaq_json::{Map, Val};

use super::builtins::is_builtin;
use super::errors::{describe, kind};
use super::modules::{Library, Wanted, read_data, read_text};
use super::number::{self, literal};
use super::ops::{self, Operation};
use super::print::to_json;
use super::shape::{Shapes, Source, object_call, place_call};
use super::source::{Fault, Parsed, as_written, data_name, line_of, parse, place, prepare};

mod known;

use known::{Outputs, is_constant};

/// The variable that says where it stands. It is a word of the language.
const PLACE: &str = "$__loc__";

/// How the main program is called in messages.
const TOP_LEVEL: &str = "<top-level>";

/// Built-ins that take paths as arguments. One that is missing here gets its
/// argument lowered for values: add to it whatever calls `path` on an argument.
const TAKE_PATHS: [&str; 3] = ["path", "del", "pick"];

/// A program for jaq and the values of its global variables.
#[derive(Debug, Default)]
pub(super) struct Lowered {
    pub(super) text: String,
    pub(super) globals: Vec<(String, Val)>,
    pub(super) shapes: Shapes,
}

/// What a name stands for.
#[derive(Clone, Debug)]
enum Meaning {
    /// A filter with so many arguments: a definition by its number, or an
    /// argument of one.
    Filter(usize, Option<usize>),
    Variable,
    Label,
}

/// A name of the program and the one it gets.
#[derive(Clone, Debug)]
struct Binding {
    name: String,
    meaning: Meaning,
    text: String,
}

/// A module that was read: its definitions, or `None` while it is being read.
struct Module {
    path: PathBuf,
    exports: Option<Vec<Binding>>,
}

/// What a term is printed for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Want {
    Values,
    /// Its paths, and its input is a place.
    Paths,
    /// Its paths, but its input may be a value that is no place: that is an
    /// error for the first step from there.
    Steps,
}

/// The names of a program with its modules.
#[derive(Default)]
struct Names {
    /// How many were given.
    count: usize,
    /// Which definition calls which, the main program being 0.
    calls: Vec<(usize, usize)>,
    /// What is wrong in a definition. jq drops what nobody calls before it
    /// looks at the names in it.
    faults: Vec<(usize, String)>,
    shapes: Shapes,
    /// Whether the labels of the engine will do: nothing sees what a `break`
    /// raises.
    own_labels: bool,
}

impl Names {
    /// The faults in all that the main program needs.
    fn verdict(self) -> Result<Shapes, Vec<String>> {
        if self.faults.is_empty() {
            return Ok(self.shapes);
        }
        let mut called = vec![false; self.count + 1];
        let mut open = vec![0];
        while let Some(caller) = open.pop() {
            if !std::mem::replace(&mut called[caller], true) {
                let calls = self.calls.iter().filter(|(from, _)| *from == caller);
                open.extend(calls.map(|(_, to)| *to));
            }
        }
        let faults = self.faults.into_iter();
        let faults: Vec<_> = faults
            .filter_map(|(definition, fault)| called[definition].then_some(fault))
            .collect();
        if faults.is_empty() {
            Ok(self.shapes)
        } else {
            Err(faults)
        }
    }
}

/// Puts a program and its modules together.
struct Linker<'l> {
    library: &'l Library,
    modules: Vec<Module>,
    lowered: Lowered,
    names: Names,
    /// The variables of the command line: every module sees them.
    variables: Vec<Binding>,
}

/// Lowers a main program. `variables` are its global ones, without `$`.
pub(super) fn lower(
    program: &str,
    variables: Vec<(String, Val)>,
    library: &Library,
) -> Result<Lowered, Vec<String>> {
    let mut linker = Linker {
        library,
        modules: Vec::new(),
        lowered: Lowered::default(),
        names: Names::default(),
        variables: Vec::new(),
    };
    for (name, v) in variables {
        let variable = linker.global(format!("${name}"), v);
        linker.variables.push(variable);
    }
    let mut scope = linker.variables.clone();
    if let Some(path) = library.personal() {
        scope.extend(linker.module(&path)?);
    }

    let text = prepare(program);
    let parsed = parse(&text, false).map_err(|fault| vec![fault.render(&text, TOP_LEVEL)])?;
    scope.extend(linker.imports(&parsed, library.program.as_deref())?);
    let mut out = std::mem::take(&mut linker.lowered.text);
    // What a module or an argument asks for is not looked for in the text.
    let bodies = if linker.modules.is_empty() && !takes_paths(&text) {
        Want::Values
    } else {
        Want::Steps
    };
    linker.names.own_labels = linker.modules.is_empty() && !catches(&text);
    let mut lowerer = Lowerer::new(&text, TOP_LEVEL, scope, bodies, &mut linker.names);
    lowerer.defs(&parsed.defs, &mut out);
    lowerer.term(&parsed.main, Want::Values, &mut out);
    linker.lowered.shapes = linker.names.verdict()?;
    linker.lowered.text = out;
    Ok(linker.lowered)
}

/// Whether `program` may ask for the paths of anything: it has a word for that
/// or an assignment.
fn takes_paths(program: &str) -> bool {
    let assigns = |(at, _): (usize, &str)| {
        !program[..at].ends_with(['=', '!', '<', '>']) && !program[at + 1..].starts_with('=')
    };
    TAKE_PATHS.iter().any(|name| program.contains(name)) || program.match_indices('=').any(assigns)
}

/// Whether `program` may see that a `break` is an error, or make such an error
/// itself: it has a word for that.
fn catches(program: &str) -> bool {
    ["?", "try", "error"]
        .iter()
        .any(|word| program.contains(word))
}

impl Linker<'_> {
    fn global(&mut self, name: String, v: Val) -> Binding {
        let text = format!("$g{}", self.lowered.globals.len());
        self.lowered.globals.push((text.clone(), v));
        Binding {
            name,
            meaning: Meaning::Variable,
            text,
        }
    }

    /// What the imports of a module in the directory `from` bring in.
    fn imports(
        &mut self,
        parsed: &Parsed<'_>,
        from: Option<&Path>,
    ) -> Result<Vec<Binding>, Vec<String>> {
        let mut scope = Vec::new();
        for import in &parsed.header.imports {
            let wanted = Wanted::new(import.meta.as_ref());
            let data = import.name.filter(|name| name.starts_with('$'));
            let extension = if data.is_some() { "json" } else { "jq" };
            let search = wanted.search.as_deref();
            let found = self.library.find(&import.path, search, extension, from);
            let path = match found {
                Ok(path) => path,
                Err(_) if wanted.optional => continue,
                Err(e) => return Err(vec![format!("{e}\n")]),
            };
            if let Some(name) = data {
                match read_data(&path, wanted.raw) {
                    Ok(v) => {
                        let mut data = self.global(name.to_owned(), v);
                        scope.push(data.clone());
                        data.name = data_name(&name[1..], &name[1..]);
                        scope.push(data);
                    }
                    Err(_) if wanted.optional => {}
                    Err(e) => return Err(vec![format!("{e}\n")]),
                }
                continue;
            }
            let exports = self.module(&path)?;
            scope.extend(exports.into_iter().map(|mut binding| {
                if let Some(module) = import.name {
                    binding.name = format!("{module}::{}", binding.name);
                }
                binding
            }));
        }
        Ok(scope)
    }

    /// Lowers the module at `path`, once, and says what it defines.
    fn module(&mut self, path: &Path) -> Result<Vec<Binding>, Vec<String>> {
        if let Some(module) = self.modules.iter().find(|module| module.path == path) {
            let circular = || vec![format!("circular import of {}\n", path.display())];
            return module.exports.clone().ok_or_else(circular);
        }
        let at = self.modules.len();
        self.modules.push(Module {
            path: path.to_owned(),
            exports: None,
        });

        let file = path.to_string_lossy();
        let text = prepare(&read_text(path).map_err(|e| vec![e])?);
        let parsed = parse(&text, true).map_err(|fault| vec![fault.render(&text, &file)])?;
        let mut scope = self.variables.clone();
        scope.extend(self.imports(&parsed, path.parent())?);
        let imported = scope.len();
        let mut lowerer = Lowerer::new(&text, &file, scope, Want::Steps, &mut self.names);
        lowerer.defs(&parsed.defs, &mut self.lowered.text);
        let exports = lowerer.scope.split_off(imported);
        self.modules[at].exports = Some(exports.clone());
        Ok(exports)
    }
}

/// Prints one text with every name replaced.
struct Lowerer<'s, 'n> {
    text: &'s str,
    /// The file it is from.
    file: &'n str,
    /// The names that can be used, the last one first.
    scope: Vec<Binding>,
    /// What the bodies of definitions are printed for: paths may be taken of
    /// them wherever they are called.
    bodies: Want,
    names: &'n mut Names,
    /// The definition that is printed, 0 for the main program.
    inside: usize,
    /// The arguments that were called, by the names they got.
    called: Vec<String>,
}

type Expr<'s> = Term<&'s str>;
type Parts<'s> = [StrPart<&'s str, Expr<'s>>];

impl<'s, 'n> Lowerer<'s, 'n> {
    fn new(
        text: &'s str,
        file: &'n str,
        scope: Vec<Binding>,
        bodies: Want,
        names: &'n mut Names,
    ) -> Self {
        Self {
            text,
            file,
            scope,
            bodies,
            names,
            inside: 0,
            called: Vec::new(),
        }
    }

    /// Something wrong wherever it stands.
    fn fault(&mut self, message: String, at: Option<(usize, usize)>) {
        let fault = Fault { message, at };
        let fault = (0, fault.render(self.text, self.file));
        // A pattern may be printed twice.
        if !self.names.faults.contains(&fault) {
            self.names.faults.push(fault);
        }
    }

    /// `name`, a part of the text, stands for nothing. That is only wrong in
    /// what is called.
    fn undefined(&mut self, what: &str, name: &str) {
        let fault = Fault {
            message: format!("{what} is not defined"),
            at: Some(place(self.text, name)),
        };
        let fault = fault.render(self.text, self.file);
        self.names.faults.push((self.inside, fault));
    }

    fn fresh(&mut self, kind: &str) -> String {
        self.names.count += 1;
        format!("{kind}{}", self.names.count)
    }

    fn bind(&mut self, name: &str, meaning: Meaning, text: &str) {
        self.scope.push(Binding {
            name: name.to_owned(),
            meaning,
            text: text.to_owned(),
        });
    }

    /// Names the variable `name` anew.
    fn bind_variable(&mut self, name: &str) -> String {
        let text = self.fresh("$v");
        self.bind(name, Meaning::Variable, &text);
        text
    }

    /// Runs `f`, then forgets what was bound in it.
    fn scoped(&mut self, f: impl FnOnce(&mut Self)) {
        let bound = self.scope.len();
        f(self);
        self.scope.truncate(bound);
    }

    fn filter(&self, name: &str, arity: usize) -> Option<&Binding> {
        let is_it = |binding: &&Binding| {
            matches!(binding.meaning, Meaning::Filter(n, _) if n == arity) && binding.name == name
        };
        self.scope.iter().rev().find(is_it)
    }

    fn variable(&self, name: &str) -> Option<&str> {
        let is_it = |binding: &&Binding| {
            matches!(binding.meaning, Meaning::Variable) && binding.name == name
        };
        self.scope.iter().rev().find(is_it).map(|b| &*b.text)
    }

    fn label(&self, name: &str) -> Option<&str> {
        let is_it =
            |binding: &&Binding| matches!(binding.meaning, Meaning::Label) && binding.name == name;
        self.scope.iter().rev().find(is_it).map(|b| &*b.text)
    }

    /// Prints definitions; they stay bound.
    fn defs(&mut self, defs: &[Def<&'s str>], out: &mut String) {
        for def in defs {
            let text = self.fresh("f");
            let number = self.names.count;
            let meaning = Meaning::Filter(def.args.len(), Some(number));
            self.bind(def.name, meaning, &text);
            let outside = std::mem::replace(&mut self.inside, number);
            out.push_str("def ");
            out.push_str(&text);
            self.scoped(|this| this.definition(def, out));
            out.push_str("; ");
            self.inside = outside;
        }
    }

    /// Prints the arguments and the body of a definition. An argument `$a` is
    /// the filter `a` as well, which sees another input in the body: when it
    /// is called there, all variables are taken from filters at the start,
    /// `def f(a): a as $a | …`. Else they are arguments of the engine, which
    /// takes them in the same order.
    fn definition(&mut self, def: &Def<&'s str>, out: &mut String) {
        let mut arguments = Vec::new();
        for arg in &def.args {
            self.check_name(arg, "IDENT or BINDING");
            let filter = self.fresh("a");
            let variable = arg.strip_prefix('$').map(|_| self.bind_variable(arg));
            self.bind(
                arg.trim_start_matches('$'),
                Meaning::Filter(0, None),
                &filter,
            );
            arguments.push((filter, variable));
        }
        let mut body = String::new();
        self.term(&def.body, self.bodies, &mut body);

        let as_filters = arguments
            .iter()
            .any(|(filter, variable)| variable.is_some() && self.called.contains(filter));
        for (i, (filter, variable)) in arguments.iter().enumerate() {
            out.push_str(if i == 0 { "(" } else { "; " });
            let variable = variable.as_ref().filter(|_| !as_filters);
            out.push_str(variable.unwrap_or(filter));
        }
        out.push_str(if arguments.is_empty() { ": " } else { "): " });
        if as_filters {
            for (filter, variable) in &arguments {
                if let Some(variable) = variable {
                    let _ = write!(out, "{filter} as {variable} | ");
                }
            }
        }
        out.push_str(&body);
    }

    /// Prints `t` so that it can stand anywhere.
    fn term(&mut self, t: &Expr<'s>, want: Want, out: &mut String) {
        if want != Want::Values && self.gives_values(t) {
            let constant = matches!(
                t,
                Term::Num(_) | Term::Neg(_) | Term::Call("fromjson" | "length", _)
            );
            out.push_str(if constant { "_constant(" } else { "_value(" });
            self.term(t, Want::Values, out);
            out.push(')');
            return;
        }
        match t {
            Term::Id => out.push('.'),
            Term::Recurse => out.push_str(".."),
            Term::Num(n) => print_number(n, out),
            Term::Str(format, parts) => self.string(*format, parts, out),
            Term::Arr(None) => out.push_str("[]"),
            Term::Arr(Some(t)) => {
                out.push('[');
                self.term(t, Want::Values, out);
                out.push(']');
            }
            Term::Obj(entries) => self.object(entries, out),
            Term::Neg(t) => {
                if let Term::Num(n) = &**t
                    && n.len() <= 15
                    && !n.starts_with('0')
                    && n.bytes().all(|c| c.is_ascii_digit())
                {
                    let _ = write!(out, "(-{n})");
                    return;
                }
                out.push('(');
                self.term(t, Want::Values, out);
                out.push_str(" | _neg)");
            }
            Term::BinOp(l, op, r) => self.operation(l, op, r, want, out),
            Term::Label(name, t) => self.scoped(|this| {
                let text = this.fresh("$l");
                this.bind(name, Meaning::Label, &text);
                if this.names.own_labels {
                    let _ = write!(out, "(label {text} | ");
                    this.term(t, want, out);
                    out.push(')');
                } else {
                    let _ = write!(out, "(_new_label as {text} | _label({text}; ");
                    this.term(t, want, out);
                    out.push_str("))");
                }
            }),
            Term::Break(name) => match self.label(name) {
                Some(text) => {
                    let text = text.to_owned();
                    let _ = if self.names.own_labels {
                        write!(out, "break {text}")
                    } else {
                        write!(out, "_break({text})")
                    };
                }
                None => {
                    self.undefined(&format!("$*label-{}", &name[1..]), name);
                    out.push_str("empty");
                }
            },
            Term::Fold(name, source, pattern, args) => {
                self.fold(name, source, pattern, args, want, out);
            }
            Term::TryCatch(t, None) => {
                out.push_str("_try(");
                self.term(t, want, out);
                out.push_str("; empty)");
            }
            Term::TryCatch(t, Some(handler)) => {
                out.push_str("_try(");
                self.term(t, want, out);
                out.push_str("; ");
                // What it gets is no place.
                let want = match want {
                    Want::Values => want,
                    _ => Want::Steps,
                };
                self.term(handler, want, out);
                out.push(')');
            }
            Term::IfThenElse(branches, otherwise) => {
                for (i, (condition, then)) in branches.iter().enumerate() {
                    out.push_str(if i == 0 { "if " } else { " elif " });
                    self.term(condition, Want::Values, out);
                    out.push_str(" then ");
                    self.term(then, want, out);
                }
                if let Some(otherwise) = otherwise {
                    out.push_str(" else ");
                    self.term(otherwise, want, out);
                }
                out.push_str(" end");
            }
            Term::Def(defs, t) => self.scoped(|this| {
                out.push('(');
                this.defs(defs, out);
                this.term(t, want, out);
                out.push(')');
            }),
            Term::Call(name, args) => self.call(name, args, want, out),
            Term::Var(name) => self.read_variable(name, out),
            Term::Path(head, parts) => self.path(head, &parts.0, want, out),
        }
    }

    fn read_variable(&mut self, name: &'s str, out: &mut String) {
        if name == PLACE {
            let line = line_of(self.text, place(self.text, name).0);
            let file =
                String::from_utf8_lossy(&to_json(&Val::from(self.file.to_owned()))).into_owned();
            let _ = write!(out, r#"{{"file": {file}, "line": {line}}}"#);
        } else if let Some(text) = self.variable(name) {
            out.push_str(text);
        } else if name == "$ENV" {
            out.push_str("env");
        } else {
            self.undefined(&as_written(name), name);
            out.push_str("null");
        }
    }

    fn call(&mut self, name: &'s str, args: &[Expr<'s>], want: Want, out: &mut String) {
        if let Some(format) = name.strip_prefix('@') {
            let _ = write!(out, "format(\"{format}\")");
            return;
        }
        // What the arguments that lead to its places are printed for.
        let mut leading = Vec::new();
        let mut inner = want;
        let arity = args.len();
        if is_constant(name, arity) {
            out.push_str(name);
        } else if let Some(filter) = self.filter(name, arity) {
            out.push_str(&filter.text);
            match filter.meaning {
                Meaning::Filter(_, Some(definition)) => {
                    self.names.calls.push((self.inside, definition));
                }
                _ => {
                    let text = filter.text.clone();
                    self.called.push(text);
                }
            }
            // They may be the paths of it.
            leading = (0..arity).collect();
            inner = match want {
                Want::Values => self.bodies,
                want => self.want_of(args, want),
            };
        } else if is_builtin(name, arity) {
            out.push_str(name);
            if TAKE_PATHS.contains(&name) {
                (leading, inner) = ((0..arity).collect(), Want::Paths);
            } else if let Some(args_of_places) = known::leading(name, arity) {
                leading = args_of_places.to_vec();
                if matches!(name, "recurse" | "repeat" | "until" | "while") {
                    // These get what they gave.
                    inner = self.want_of(leading.iter().map(|&i| &args[i]), want);
                }
            }
        } else {
            self.undefined(&format!("{name}/{arity}"), name);
            // The arguments are looked at all the same.
            let mut rest = String::new();
            for arg in args {
                self.term(arg, Want::Values, &mut rest);
            }
            out.push_str("empty");
            return;
        }
        for (i, arg) in args.iter().enumerate() {
            out.push_str(if i == 0 { "(" } else { "; " });
            let leads = leading.contains(&i);
            self.term(arg, if leads { inner } else { Want::Values }, out);
        }
        if !args.is_empty() {
            out.push(')');
        }
    }

    /// What the arguments of a filter are printed for, when places come out of
    /// them: one may get what another one gave.
    fn want_of<'t>(&self, args: impl IntoIterator<Item = &'t Expr<'s>>, want: Want) -> Want
    where
        's: 't,
    {
        match want {
            Want::Paths if !args.into_iter().all(|arg| self.stays(arg, want)) => Want::Steps,
            want => want,
        }
    }

    fn string(&mut self, format: Option<&str>, parts: &Parts<'s>, out: &mut String) {
        let format = match format {
            None => "tostring".to_owned(),
            Some(name) => format!("format(\"{}\")", &name[1..]),
        };
        // The last part is taken first, which shows if two of them are not
        // sure.
        let is_bound = |this: &Self, t: &Expr<'s>| !this.outputs(t).is_sure();
        let terms = parts.iter().filter_map(known::interpolated);
        let bound = terms.filter(|t| is_bound(self, t)).count() > 1;
        let mut names = Vec::new();
        if bound {
            out.push('(');
            for t in parts.iter().rev().filter_map(known::interpolated) {
                if is_bound(self, t) {
                    let name = self.fresh("$s");
                    out.push('(');
                    self.term(t, Want::Values, out);
                    let _ = write!(out, " | {format}) as {name} | ");
                    names.push(name);
                }
            }
        }
        out.push('"');
        for part in parts {
            match part {
                StrPart::Str(s) => out.push_str(s),
                StrPart::Char(c) => print_char(*c, out),
                StrPart::Term(t) => match names.pop_if(|_| is_bound(self, t)) {
                    Some(name) => {
                        let _ = write!(out, "\\({name})");
                    }
                    None => {
                        out.push_str("\\(");
                        self.term(t, Want::Values, out);
                        let _ = write!(out, " | {format})");
                    }
                },
            }
        }
        out.push('"');
        if bound {
            out.push(')');
        }
    }

    /// Prints the call that makes an object. It takes the keys and values in
    /// their order, for every output of one all of the next.
    fn object(&mut self, entries: &[(Expr<'s>, Option<Expr<'s>>)], out: &mut String) {
        let mut filters = Vec::new();
        let mut fields = Vec::new();
        for (key, v) in entries {
            fields.push(match (key, v) {
                (Term::Var(name), None) => {
                    let mut text = String::new();
                    self.read_variable(name, &mut text);
                    filters.push(text);
                    let key = Val::from(name[1..].to_owned());
                    (Source::Known(key), Some(Source::Filter))
                }
                (key, v) => {
                    let key = self.object_key(key, &mut filters);
                    let v = v.as_ref().map(|v| self.object_value(v, &mut filters));
                    (key, v)
                }
            });
        }
        let number = self.names.shapes.object(fields);
        out.push_str(&object_call(number, filters));
    }

    /// The key of a field. If it is not known, its filter goes to `filters`.
    fn object_key(&mut self, key: &Expr<'s>, filters: &mut Vec<String>) -> Source {
        if let Term::Str(_, parts) = key {
            if let Some(text) = plain_text(parts) {
                return Source::Known(Val::from(text));
            }
        } else {
            self.check_key(key);
        }
        let mut text = String::new();
        self.term(key, Want::Values, &mut text);
        filters.push(text);
        Source::Filter
    }

    /// The value of a field. If it cannot be looked up, its filter goes to
    /// `filters`.
    fn object_value(&mut self, v: &Expr<'s>, filters: &mut Vec<String>) -> Source {
        if let Some(v) = constant(v) {
            return Source::Known(v);
        }
        let place = match v {
            Term::Id => Some(Vec::new()),
            Term::Path(head, parts) if matches!(**head, Term::Id) => {
                let keys = known_keys(&parts.0);
                (keys.len() == parts.0.len()).then_some(keys)
            }
            _ => None,
        };
        if let Some(keys) = place {
            return Source::At(keys);
        }
        let mut text = String::new();
        self.term(v, Want::Values, &mut text);
        filters.push(text);
        Source::Filter
    }

    /// Gives the outputs of the printed term `text` to a new variable.
    fn bound(&mut self, kind: &str, text: &str, out: &mut String) -> String {
        let name = self.fresh(kind);
        let _ = write!(out, "{text} as {name} | ");
        name
    }

    /// The place of a fault whose term does not say where it is.
    fn whole(&self) -> Option<(usize, usize)> {
        Some((0, self.text.len()))
    }

    fn operation(
        &mut self,
        l: &Expr<'s>,
        op: &BinaryOp<&'s str>,
        r: &Expr<'s>,
        want: Want,
        out: &mut String,
    ) {
        out.push('(');
        let mut infix = |this: &mut Self, op: &str, left: Want, right: Want| {
            this.term(l, left, out);
            let _ = write!(out, " {op} ");
            this.term(r, right, out);
        };
        match op {
            BinaryOp::Pipe(None) => {
                let behind = self.behind(l, want);
                infix(self, "|", want, behind);
            }
            BinaryOp::Comma => infix(self, ",", want, want),
            BinaryOp::Alt if want == Want::Values => infix(self, "//", want, want),
            BinaryOp::Alt => {
                out.push_str("_alt(");
                self.term(l, want, out);
                out.push_str("; ");
                self.term(r, want, out);
                out.push(')');
            }
            BinaryOp::Or => infix(self, "or", Want::Values, Want::Values),
            BinaryOp::And => infix(self, "and", Want::Values, Want::Values),
            // With a constant that has no number in it the engine does the same.
            BinaryOp::Cmp(op) if is_word(l) || is_word(r) => {
                infix(self, op.as_str(), Want::Values, Want::Values);
            }
            BinaryOp::Cmp(op) => self.infix_call(l, comparison(*op), r, out),
            BinaryOp::Pipe(Some(pattern)) => self.scoped(|this| {
                this.term(l, Want::Values, out);
                let start = this.scope.len();
                let name = this.pattern_name(pattern, start);
                let _ = write!(out, " as {name} | ");
                this.destructure(pattern, &name, start, out);
                this.term(r, want, out);
            }),
            BinaryOp::Math(op) => self.infix_call(l, native(*op), r, out),
            BinaryOp::Assign => {
                let r = self.operand(r, out);
                let _ = write!(out, "_assign({r}; ");
                self.term(l, Want::Paths, out);
                out.push(')');
            }
            BinaryOp::Update => {
                let one = self.outputs(r).one;
                self.update(l, one, out, |this, out| this.term(r, Want::Values, out));
            }
            BinaryOp::UpdateMath(op) => {
                let f = native(*op);
                if let Some(call) = self.known_call(f, r) {
                    self.update(l, true, out, |_, out| out.push_str(call));
                } else {
                    let r = self.operand(r, out);
                    self.update(l, true, out, |_, out| {
                        let _ = write!(out, "{}({r})", f.0);
                    });
                }
            }
            BinaryOp::UpdateAlt => {
                let r = self.operand(r, out);
                self.update(l, true, out, |_, out| {
                    let _ = write!(out, "(. // {r})");
                });
            }
        }
        out.push(')');
    }

    /// Prints the call of `f`, which gets the left side and takes the right one.
    fn infix_call(&mut self, l: &Expr<'s>, f: Named, r: &Expr<'s>, out: &mut String) {
        if let Some(call) = self.known_call(f, r) {
            if !matches!(l, Term::Id) {
                self.term(l, Want::Values, out);
                out.push_str(" | ");
            }
            out.push_str(call);
            return;
        }
        if matches!(l, Term::Id) {
            let _ = write!(out, "{}(", f.0);
            self.term(r, Want::Values, out);
        } else {
            let r = self.operand(r, out);
            self.term(l, Want::Values, out);
            let _ = write!(out, " | {}({r}", f.0);
        }
        out.push(')');
    }

    /// The native for `f` with `r` on its right side, when that is known now.
    fn known_call(&mut self, f: Named, r: &Expr<'s>) -> Option<&'static str> {
        let r = constant(r)?;
        self.names.shapes.operation(f.1, r)
    }

    /// Binds what `t` gives to a new variable.
    fn source(&mut self, t: &Expr<'s>, out: &mut String) -> String {
        let name = self.fresh("$m");
        self.term(t, Want::Values, out);
        let _ = write!(out, " as {name} | ");
        name
    }

    /// The right side of an operation: it is taken before the left one. What
    /// depends on nothing stays where it is.
    fn operand(&mut self, t: &Expr<'s>, out: &mut String) -> String {
        if !self.is_closed(t) {
            return self.source(t, out);
        }
        let mut text = String::new();
        self.term(t, Want::Values, &mut text);
        text
    }

    /// Prints an update. `one` says that `update` surely has an output, or
    /// fails.
    fn update(
        &mut self,
        paths: &Expr<'s>,
        one: bool,
        out: &mut String,
        update: impl FnOnce(&mut Self, &mut String),
    ) {
        let items = match paths {
            Term::Path(head, parts) => {
                matches!(**head, Term::Id)
                    && matches!(parts.0[..], [(Part::Range(None, None), Opt::Essential)])
            }
            _ => false,
        };
        if items {
            out.push_str("_modify_items(");
        } else {
            out.push_str(if one { "_modify_all(" } else { "_modify(" });
            self.term(paths, Want::Paths, out);
            out.push_str("; ");
        }
        update(self, out);
        out.push(')');
    }

    /// The variable that takes what a pattern is matched with. What was bound
    /// since `start` is from the same pattern: there the first one with a name
    /// keeps it.
    fn pattern_name(&mut self, pattern: &Pattern<&'s str>, start: usize) -> String {
        match pattern {
            Pattern::Var(name) if self.scope[start..].iter().any(|b| b.name == *name) => {
                self.fresh("$p")
            }
            Pattern::Var(name) => {
                self.check_name(name, "BINDING or '[' or '{'");
                self.bind_variable(name)
            }
            _ => self.fresh("$p"),
        }
    }

    /// Nothing else can have the name of the place.
    fn check_name(&mut self, name: &str, expected: &str) {
        if name == PLACE {
            let message = format!("syntax error, unexpected {PLACE}, expecting {expected}");
            self.fault(message, Some(place(self.text, name)));
        }
    }

    /// A key that is known now must be a string.
    fn check_key(&mut self, key: &Term<&'s str>) {
        if let Some(key) = constant(key).filter(|key| !matches!(key, Val::TStr(_))) {
            let message = format!("Cannot use {} as object key", describe(&key));
            self.fault(message, self.whole());
        }
    }

    /// Prints bindings for the parts of `pattern`, matched with `from`: those
    /// of an array from the last one on, those of an object in their order.
    /// `start` is where the names of the whole pattern begin.
    fn destructure(
        &mut self,
        pattern: &Pattern<&'s str>,
        from: &str,
        start: usize,
        out: &mut String,
    ) {
        let part = |this: &mut Self, key: &str, pattern: &Pattern<&'s str>, out: &mut String| {
            let name = this.pattern_name(pattern, start);
            let _ = write!(out, "({from} | _index({key})) as {name} | ");
            this.destructure(pattern, &name, start, out);
        };
        match pattern {
            Pattern::Var(_) => {}
            Pattern::Arr(items) => {
                for (i, pattern) in items.iter().enumerate().rev() {
                    part(self, &i.to_string(), pattern, out);
                }
            }
            Pattern::Obj(entries) => {
                for (key, pattern) in entries {
                    self.check_key(key);
                    // A key does not see the names of its pattern.
                    let names = self.scope.split_off(start);
                    let key = self.operand(key, out);
                    self.scope.extend(names);
                    part(self, &key, pattern, out);
                }
            }
        }
    }

    fn fold(
        &mut self,
        name: &'s str,
        source: &Expr<'s>,
        pattern: &Pattern<&'s str>,
        args: &[Expr<'s>],
        want: Want,
        out: &mut String,
    ) {
        let (init, update, extract) = match (name, args) {
            (_, [init, update]) => (init, update, None),
            ("foreach", [init, update, extract]) => (init, update, Some(extract)),
            _ => {
                let at = place(self.text, name);
                self.fault("syntax error, unexpected arguments".to_owned(), Some(at));
                return;
            }
        };
        let single = self.outputs(update).one;
        // An update gets what the start or another update gave.
        let inside = self.want_of([init, update], want);
        if name == "foreach" && !single {
            self.foreach(source, pattern, [init, update], extract, out);
            return;
        }
        // The start is taken first, and the source anew for each of its
        // outputs. The engine takes the source once, and its first output early.
        let start = self.outputs(init);
        let apart = self.outputs(source).acts && !start.is_sure();
        out.push('(');
        if apart {
            let input = self.fresh("$i");
            let _ = write!(out, ". as {input} | ");
            self.term(init, want, out);
            let _ = write!(out, " | {name} ({input} | ");
            self.term(source, Want::Values, out);
            out.push(')');
        } else {
            let _ = write!(out, "{name} ");
            self.term(source, Want::Values, out);
        }
        self.scoped(|this| {
            let bound = this.scope.len();
            let from = this.pattern_name(pattern, bound);
            let _ = write!(out, " as {from} (");
            if apart {
                out.push('.');
            } else {
                let inner = this.scope.split_off(bound);
                this.term(init, want, out);
                this.scope.extend(inner);
            }
            out.push_str("; ");

            this.scoped(|this| {
                this.destructure(pattern, &from, bound, out);
                if single {
                    this.term(update, inside, out);
                } else {
                    out.push_str("_last_or_null(");
                    this.term(update, inside, out);
                    out.push(')');
                }
            });
            if let Some(extract) = extract {
                out.push_str("; ");
                this.destructure(pattern, &from, bound, out);
                this.term(extract, inside, out);
            }
        });
        out.push_str("))");
    }

    /// `foreach` when an update may have any number of outputs.
    fn foreach(
        &mut self,
        source: &Expr<'s>,
        pattern: &Pattern<&'s str>,
        [init, update]: [&Expr<'s>; 2],
        extract: Option<&Expr<'s>>,
        out: &mut String,
    ) {
        out.push_str("(_foreach(");
        self.term(source, Want::Values, out);
        out.push_str("; ");
        self.term(init, Want::Values, out);
        out.push_str("; ");
        self.of_item(pattern, update, out);
        out.push_str(") | ");
        match extract {
            Some(extract) => self.of_item(pattern, extract, out),
            None => out.push_str("_index(0)"),
        }
        out.push(')');
    }

    /// Prints `t` for a pair of its input and the item that `pattern` takes.
    fn of_item(&mut self, pattern: &Pattern<&'s str>, t: &Expr<'s>, out: &mut String) {
        self.scoped(|this| {
            let start = this.scope.len();
            let from = this.pattern_name(pattern, start);
            let _ = write!(out, "_index(1) as {from} | _index(0) | ");
            this.destructure(pattern, &from, start, out);
            this.term(t, Want::Values, out);
        });
    }

    fn path(
        &mut self,
        head: &Expr<'s>,
        parts: &[(Part<Expr<'s>>, Opt)],
        want: Want,
        out: &mut String,
    ) {
        out.push('(');
        // Keys see what the whole term gets, and later ones are taken first.
        // A single key of `.` is just where it is taken.
        let direct = matches!(head, Term::Id) && parts.len() == 1;
        let mut keys: Vec<Option<String>> = Vec::new();
        for (part, _) in parts.iter().rev() {
            keys.push(match part {
                Part::Range(None, None) => None,
                Part::Index(Term::Str(None, parts)) if is_plain(parts) => None,
                part if direct || self.is_closed_part(part) => {
                    let mut text = String::new();
                    self.key(part, &mut text);
                    Some(text)
                }
                part => {
                    let name = self.fresh("$k");
                    self.key(part, out);
                    let _ = write!(out, " as {name} | ");
                    Some(name)
                }
            });
        }
        let mut bare = matches!(head, Term::Id);
        // Whether the next step may go on from a value that is no place.
        let mut stray = self.behind(head, want) == Want::Steps;
        if !bare {
            out.push('(');
            self.term(head, want, out);
            out.push(')');
        }
        // The first part that no `_place` took.
        let mut next = 0;
        for (i, (part, opt)) in parts.iter().enumerate() {
            let key = keys.pop().flatten();
            if i < next {
                continue;
            }
            let known = known_keys(&parts[i..]);
            if !known.is_empty() {
                next = i + known.len();
                let number = self.names.shapes.place(known);
                out.push_str(if bare { "" } else { " | " });
                out.push_str(&place_call(number));
                (bare, stray) = (false, false);
                continue;
            }
            let optional = matches!(opt, Opt::Optional);
            match (key, part) {
                (Some(key), _) => {
                    if !bare {
                        out.push_str(" | ");
                    }
                    let f = if optional { "_index_opt" } else { "_index" };
                    let _ = write!(out, "{f}({key})");
                }
                (None, part) if stray => {
                    if !bare {
                        out.push_str(" | ");
                    }
                    let opt = if optional { "_opt" } else { "" };
                    if let Part::Index(Term::Str(_, parts)) = part {
                        let _ = write!(out, "_index{opt}(");
                        self.string(None, parts, out);
                        out.push(')');
                    } else {
                        let _ = write!(out, "_each{opt}");
                    }
                }
                (None, part) => {
                    if let Part::Index(Term::Str(_, parts)) = part {
                        out.push('.');
                        self.string(None, parts, out);
                    } else {
                        out.push_str(if bare { ".[]" } else { "[]" });
                    }
                    if optional {
                        out.push('?');
                    }
                }
            }
            bare = false;
            stray = false;
        }
        out.push(')');
    }

    fn key(&mut self, part: &Part<Expr<'s>>, out: &mut String) {
        let (from, to) = match part {
            Part::Index(t) => return self.term(t, Want::Values, out),
            Part::Range(from, to) => (from, to),
        };
        let outputs = [from, to].map(|t| t.as_ref().map(|t| self.outputs(t)));
        let bound = shows_order(&outputs.map(|o| o.unwrap_or(Outputs::SURE)));
        let mut before = String::new();
        let [from, to] = [from, to].map(|t| {
            let mut text = String::new();
            match t {
                Some(t) => self.term(t, Want::Values, &mut text),
                None => text.push_str("null"),
            }
            if bound {
                text = self.bound("$b", &text, &mut before);
            }
            text
        });
        let _ = write!(out, "({before}{{\"start\": {from}, \"end\": {to}}})");
    }
}

/// Whether it shows that parts are taken in their order: the engine looks at
/// the later ones first, and an empty one hides the error of another.
fn shows_order(parts: &[Outputs]) -> bool {
    let mut before = false;
    parts.iter().any(|part| {
        let shows = before && (!part.one || part.acts);
        before |= part.fails || part.acts;
        shows
    })
}

/// The name of the native for an operator, and what it does.
type Named = (&'static str, Operation);

/// The native for an operator.
fn native(op: Math) -> Named {
    match op {
        Math::Add => ("_add", ops::add),
        Math::Sub => ("_sub", ops::sub),
        Math::Mul => ("_mul", ops::mul),
        Math::Div => ("_div", ops::div),
        Math::Rem => ("_rem", ops::rem),
    }
}

/// The native for a comparison.
fn comparison(op: Cmp) -> Named {
    match op {
        Cmp::Lt => ("_lt", ops::lt),
        Cmp::Le => ("_le", ops::le),
        Cmp::Gt => ("_gt", ops::gt),
        Cmp::Ge => ("_ge", ops::ge),
        Cmp::Eq => ("_eq", ops::eq),
        Cmp::Ne => ("_ne", ops::ne),
    }
}

/// Whether `t` is a string, `null`, `true` or `false`.
fn is_word(t: &Term<&str>) -> bool {
    match t {
        Term::Str(None, parts) => is_plain(parts),
        Term::Call(name, args) => is_constant(name, args.len()),
        _ => false,
    }
}

fn is_plain(parts: &Parts<'_>) -> bool {
    !parts.iter().any(|part| matches!(part, StrPart::Term(_)))
}

/// Prints a literal in jq's spelling, which jaq keeps.
fn print_number(text: &str, out: &mut String) {
    let Some(Val::Num(n)) = literal(text.as_bytes()) else {
        out.push_str(text);
        return;
    };
    let mut bytes = Vec::new();
    number::write(&mut bytes, &n);
    out.push_str(&String::from_utf8_lossy(&bytes));
}

fn print_char(c: char, out: &mut String) {
    match c {
        '"' => out.push_str("\\\""),
        '\\' => out.push_str("\\\\"),
        c if u32::from(c) < 0x20 => {
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        }
        c => out.push(c),
    }
}

/// The text of a string with nothing to compute in it.
fn plain_text(parts: &Parts<'_>) -> Option<String> {
    let mut text = String::new();
    for part in parts {
        match part {
            StrPart::Str(s) => text.push_str(s),
            StrPart::Char(c) => text.push(*c),
            StrPart::Term(_) => return None,
        }
    }
    Some(text)
}

/// The keys of the steps `parts` begins with that are known now and must be
/// there.
fn known_keys(parts: &[(Part<Expr<'_>>, Opt)]) -> Vec<Val> {
    let known = |(part, opt): &(Part<Expr<'_>>, Opt)| match (part, opt) {
        (Part::Index(key @ (Term::Str(..) | Term::Num(_))), Opt::Essential) => constant(key),
        _ => None,
    };
    parts.iter().map_while(known).collect()
}

/// The value of a term that is a constant.
pub(super) fn constant(t: &Term<&str>) -> Option<Val> {
    Some(match t {
        Term::Num(n) => literal(n.as_bytes())?,
        Term::Str(None, parts) => Val::from(plain_text(parts)?),
        Term::Arr(None) => Vec::new().into_iter().collect(),
        Term::Arr(Some(t)) => {
            let mut items = Vec::new();
            let mut rest = &**t;
            while let Term::BinOp(l, BinaryOp::Comma, r) = rest {
                items.push(constant(r)?);
                rest = l;
            }
            items.push(constant(rest)?);
            items.into_iter().rev().collect()
        }
        Term::Obj(entries) => {
            let entries = entries.iter().map(|(key, v)| {
                let key = constant(key).filter(|key| kind(key) == "string")?;
                Some((key, constant(v.as_ref()?)?))
            });
            Val::obj(entries.collect::<Option<Map>>()?)
        }
        Term::Call("null", args) if args.is_empty() => Val::Null,
        Term::Call("true", args) if args.is_empty() => Val::Bool(true),
        Term::Call("false", args) if args.is_empty() => Val::Bool(false),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lowered(program: &str) -> String {
        lower(program, Vec::new(), &Library::default())
            .unwrap()
            .text
    }

    #[test]
    fn plain_paths_stay() {
        for program in [".", "..", "(.[]?)", "[(.[])]"] {
            assert_eq!(lowered(program), program);
        }
    }

    #[test]
    fn known_keys_are_looked_up_at_once() {
        for (program, expected) in [
            (".a.b[]", "(_place0[])"),
            (".a[0].\"b\"", "(_place0)"),
            (".a?.b", "(.\"a\"? | _place0)"),
            (
                ".a[.b].c.d",
                "((_place0) as $k1 | _place1 | _index($k1) | _place2)",
            ),
            (
                ".a.b[1:].c",
                "(_place0 | _index(({\"start\": 1, \"end\": null})) | _place1)",
            ),
        ] {
            assert_eq!(lowered(program), expected, "{program}");
        }
        let program = vec![".a"; 40].join(", ");
        assert!(lowered(&program).ends_with("(_place(38))) , (_place(39)))"));
    }

    #[test]
    fn objects_take_what_is_not_known() {
        for (program, expected) in [
            ("{a: 1, b: \"x\", c: .}", "_object0"),
            ("{a: .a, b: .c.d, e}", "_object0"),
            ("{a: (. + 1), b: input}", "_object0(input; (_with0))"),
            ("{a, (.k): empty}", "_object0(empty; (_place0))"),
            ("{\"\\(1, 2)\"}", "_object0(\"\\((1 , 2) | tostring)\")"),
            ("1 as $x | {$x}", "(1 as $v1 | _object0($v1))"),
            ("{a: {b: (1, 2)}}", "_object1(_object0((1 , 2)))"),
        ] {
            assert_eq!(lowered(program), expected, "{program}");
        }
        let program = vec!["{a: input}"; 40].join(", ");
        assert!(lowered(&program).ends_with("_object(input; 39))"));
    }

    #[test]
    fn operations_become_calls() {
        for (program, expected) in [
            (". + 1", "(_with0)"),
            (".a - .b", "((_place0) as $m1 | (_place1) | _sub($m1))"),
            (".[0]", "(_place0)"),
            (
                ".a[1:]?",
                "(_place0 | _index_opt(({\"start\": 1, \"end\": null})))",
            ),
            (".[] |= 1", "(_modify_items(1))"),
            (".a += 1", "(_modify_all((_place0); _with0))"),
            (".a |= .b", "(_modify_all((_place0); (_place1)))"),
            (".a |= empty", "(_modify((_place0); empty))"),
            (".a = 1", "(_assign(1; (_place0)))"),
            ("-1, -1.0", "((-1) , (1.0 | _neg))"),
            ("\"a\\(1)\"", "\"a\\(1 | tostring)\""),
            ("1e1000", "1E+1000"),
        ] {
            let text = lowered(program);
            assert_eq!(text, expected, "{program}");
        }
    }

    #[test]
    fn names_are_replaced() {
        assert_eq!(
            lowered("def map(f): f; def g($a): a + $a; map(g(1))"),
            "def f1(a2): a2; \
             def f3(a4): a4 as $v5 | (a4 | _add($v5)); \
             f1(f3(1))"
        );
        assert_eq!(
            lowered("def f($a; $b): $a; f(1; 2)"),
            "def f1($v3; $v5): $v3; f1(1; 2)"
        );
        assert_eq!(lowered("1 as $ENV | $ENV"), "(1 as $v1 | $v1)");
        assert_eq!(lowered("$ENV"), "env");
    }

    #[test]
    fn the_order_of_parts_is_kept() {
        for (program, expected) in [
            // One part, or parts that cannot show it, stay where they are.
            (
                "\"\\(.a) \\(1)\"",
                "\"\\((_place0) | tostring) \\(1 | tostring)\"",
            ),
            (
                "\"\\(.a)\\(.b)\"",
                "(((_place0) | tostring) as $s1 | ((_place1) | tostring) as $s2 | \"\\($s2)\\($s1)\")",
            ),
            (".a < 1", "((_place0) | _with0)"),
            (".a < .b", "((_place0) as $m1 | (_place1) | _lt($m1))"),
            (". == 1", "(_with0)"),
            (". < [.a]", "(_lt([(_place0)]))"),
            (".a == \"b\"", "((_place0) == \"b\")"),
            ("null != .a", "(null != (_place0))"),
            (
                ".[.a:empty]",
                "(_index(((_place0) as $b1 | empty as $b2 | {\"start\": $b1, \"end\": $b2})))",
            ),
        ] {
            assert_eq!(lowered(program), expected, "{program}");
        }
    }

    #[test]
    fn a_fold_takes_its_start_first() {
        for (program, expected) in [
            ("reduce input as $x (0; .)", "(reduce input as $v1 (0; .))"),
            (
                "reduce .[] as $x (.a; .)",
                "(reduce (.[]) as $v1 ((_place0); .))",
            ),
            (
                "reduce input as $x (.a; .)",
                "(. as $i1 | (_place0) | reduce ($i1 | input) as $v2 (.; .))",
            ),
            (
                "foreach input as $x ((1, 2); .; $x)",
                "(. as $i1 | (1 , 2) | foreach ($i1 | input) as $v2 (.; .; $v2))",
            ),
        ] {
            assert_eq!(lowered(program), expected, "{program}");
        }
    }

    #[test]
    fn the_first_of_two_names_in_a_pattern_counts() {
        for (program, expected) in [
            (
                ". as [$a, $a] | $a",
                "(. as $p1 | ($p1 | _index(1)) as $v2 | ($p1 | _index(0)) as $p3 | $v2)",
            ),
            (
                ". as {a: $x, b: $x} | $x",
                "(. as $p1 | ($p1 | _index(\"a\")) as $v2 | ($p1 | _index(\"b\")) as $p3 | $v2)",
            ),
            (
                "1 as $x | . as [$x] | $x",
                "(1 as $v1 | (. as $p2 | ($p2 | _index(0)) as $v3 | $v3))",
            ),
        ] {
            assert_eq!(lowered(program), expected, "{program}");
        }
    }

    #[test]
    fn labels_are_errors_of_their_own() {
        assert_eq!(
            lowered("label $f | 1, (break $f)?"),
            "(_new_label as $l1 | _label($l1; (1 , _try(_break($l1); empty))))"
        );
        // Nothing here could tell the difference.
        assert_eq!(
            lowered("label $f | 1, break $f"),
            "(label $l1 | (1 , break $l1))"
        );
    }

    #[test]
    fn values_among_paths() {
        for (program, expected) in [
            ("path(.a | .b)", "path(((_place0) | (_place1)))"),
            ("path(1 | .a)", "path((_constant(1) | (_place0)))"),
            ("path($ENV[])", "path(((_value(env)) | _each))"),
            ("path(null)", "path(_value(null))"),
            ("path(floor)", "path(_value(floor))"),
            ("path(.a // .b)", "path((_alt((_place0); (_place1))))"),
            (
                "path(first(.a, 1) | .[]?)",
                "path((first(((_place0) , _constant(1))) | (_each_opt)))",
            ),
        ] {
            assert_eq!(lowered(program), expected, "{program}");
        }
    }

    #[test]
    fn programs_that_may_take_paths() {
        for program in [".a = 1", ".a |= 1", ".a //= 1", "path(.a)", "del(.a)"] {
            assert!(takes_paths(program), "{program}");
        }
        for program in [".a == 1", ".a <= 1 or .b >= 2", ".a != 1", ". as $x | $x"] {
            assert!(!takes_paths(program), "{program}");
        }
        assert_eq!(lowered("def f: 1; f"), "def f1: 1; f1");
        assert_eq!(
            lowered("def f: 1; f = 2"),
            "def f1: _constant(1); (_assign(2; f1))"
        );
    }

    #[test]
    fn a_name_that_is_none_matters_where_it_is_called() {
        for program in [
            "def f: nope; 1",
            "def f: $x; 1",
            "def f: def g: nope; 1; f",
            "def f: g; def g: nope; 1",
        ] {
            assert!(
                lower(program, Vec::new(), &Library::default()).is_ok(),
                "{program}"
            );
        }
        let program = "def f: nope; def g: f; def h: other; g";
        let errors = lower(program, Vec::new(), &Library::default()).unwrap_err();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].starts_with("nope/0 is not defined"));
    }

    #[test]
    fn constants_are_words_of_the_language() {
        assert_eq!(lowered("def null: 1; null"), "def f1: 1; null");
        assert_eq!(lowered("def not: 1; not"), "def f1: 1; f1");
    }

    #[test]
    fn names_that_are_none() {
        for (program, message) in [
            ("nope", "nope/0 is not defined"),
            ("1 | f(1; 2)", "f/2 is not defined"),
            ("$x", "$x is not defined"),
            ("$a::b", "$a::b is not defined"),
            ("break $x", "$*label-x is not defined"),
            ("def f(g): g; g", "g/0 is not defined"),
            ("{(1): 2}", "Cannot use number (1) as object key"),
            (
                "1 as $__loc__ | 1",
                "syntax error, unexpected $__loc__, expecting BINDING or '[' or '{'",
            ),
            (
                "foreach 1 as [$__loc__] (0; 1, 2; .)",
                "syntax error, unexpected $__loc__",
            ),
            (
                "def f($__loc__): 1; 2",
                "syntax error, unexpected $__loc__, expecting IDENT or BINDING",
            ),
            (". as {a: $k, ($k): $v} | 1", "$k is not defined"),
        ] {
            let errors = lower(program, Vec::new(), &Library::default()).unwrap_err();
            assert_eq!(errors.len(), 1, "{program}");
            assert!(errors[0].starts_with(message), "{}", errors[0]);
        }
    }

    #[test]
    fn constants() {
        let text = "{a: [1, 2.50, null], \"b\": {}}";
        let parsed = parse(text, false).unwrap();
        let v = constant(&parsed.main).unwrap();
        assert_eq!(to_json(&v), br#"{"a":[1,2.50,null],"b":{}}"#);
        let negative = parse("[-1]", false).unwrap();
        assert_eq!(constant(&negative.main), None);
    }
}
