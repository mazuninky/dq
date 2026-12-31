//! What is known about a term before it runs: how many outputs it has, and
//! whether they are places in its input.

use jaq_core::load::lex::StrPart;
use jaq_core::load::parse::{BinaryOp, Term};
use jaq_core::path::{Opt, Part};

use super::{Expr, Lowerer, Want, is_plain};
use crate::compat::builtins::is_builtin;

/// How the outputs of a term come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Outputs {
    /// There is one or an error: never none and never several.
    pub(super) one: bool,
    /// There may be an error.
    pub(super) fails: bool,
    /// It matters when they are taken: something is read or said for them.
    pub(super) acts: bool,
}

impl Outputs {
    /// One, whatever happens.
    pub(super) const SURE: Self = Self {
        one: true,
        fails: false,
        acts: false,
    };
    /// One or an error.
    const ONE: Self = Self {
        fails: true,
        ..Self::SURE
    };
    /// Any number, and maybe an error.
    const ANY: Self = Self {
        one: false,
        ..Self::ONE
    };
    const UNKNOWN: Self = Self {
        acts: true,
        ..Self::ANY
    };

    fn and(self, other: Self) -> Self {
        Self {
            one: self.one && other.one,
            fails: self.fails || other.fails,
            acts: self.acts || other.acts,
        }
    }

    /// One, whatever happens, and whenever it is taken.
    pub(super) fn is_sure(self) -> bool {
        self == Self::SURE
    }

    /// Those of a built-in filter whose arguments have the outputs `args`.
    fn of_builtin(name: &str, args: &[Self]) -> Self {
        let acts = args.iter().any(|arg| arg.acts);
        let own = match name {
            "null"
            | "true"
            | "false"
            | "not"
            | "type"
            | "tojson"
            | "tostring"
            | "now"
            | "env"
            | "builtins"
            | "infinite"
            | "nan"
            | "have_decnum"
            | "have_literal_numbers" => Self::SURE,
            // What they give depends on what was read, or they say something.
            "input" | "input_filename" | "input_line_number" | "debug" | "stderr" | "halt"
            | "halt_error" => Self {
                acts: true,
                ..Self::ONE
            },
            "inputs" => Self::UNKNOWN,
            "arrays" | "booleans" | "capture" | "combinations" | "empty" | "finites"
            | "fromstream" | "INDEX" | "iterables" | "JOIN" | "limit" | "match" | "normals"
            | "nulls" | "numbers" | "objects" | "paths" | "range" | "recurse" | "repeat"
            | "scalars" | "scan" | "select" | "skip" | "splits" | "strings" | "tostream"
            | "truncate_stream" | "values" | "while" => Self::ANY,
            "nth" if args.len() == 2 => Self::ANY,
            // One, although their arguments may have several or none.
            "add" | "all" | "any" | "del" | "group_by" | "isempty" | "map" | "map_values"
            | "max_by" | "min_by" | "sort_by" | "unique_by" | "with_entries" => {
                return Self { acts, ..Self::ONE };
            }
            _ => Self::ONE,
        };
        args.iter().copied().fold(own, Self::and)
    }
}

/// Which arguments of a built-in lead to the places it gives. `None` for one
/// that gives values.
pub(super) fn leading(name: &str, arity: usize) -> Option<&'static [usize]> {
    Some(match (name, arity) {
        (
            "arrays" | "booleans" | "empty" | "error" | "finites" | "first" | "halt" | "iterables"
            | "last" | "normals" | "nulls" | "numbers" | "objects" | "recurse" | "scalars"
            | "stderr" | "strings" | "values",
            0,
        )
        | ("debug", _)
        | ("error" | "getpath" | "nth" | "select", 1) => &[],
        ("first" | "last" | "recurse" | "repeat", 1) | ("recurse", 2) => &[0],
        ("limit" | "nth" | "skip" | "until" | "while", 2) => &[1],
        _ => return None,
    })
}

impl<'s> Lowerer<'s, '_> {
    /// How the outputs of `t` come.
    pub(super) fn outputs(&self, t: &Expr<'s>) -> Outputs {
        let of = |t: &Expr<'s>| self.outputs(t);
        let of_all = |own: Outputs, terms: &mut dyn Iterator<Item = &Expr<'s>>| {
            terms.map(of).fold(own, Outputs::and)
        };
        match t {
            Term::Id | Term::Num(_) | Term::Arr(None) | Term::Var(_) => Outputs::SURE,
            Term::Arr(Some(t)) => Outputs { one: true, ..of(t) },
            Term::Str(format, parts) => {
                let own = match format {
                    None => Outputs::SURE,
                    Some(_) => Outputs::ONE,
                };
                of_all(own, &mut parts.iter().filter_map(interpolated))
            }
            Term::Obj(entries) => entries.iter().fold(Outputs::SURE, |all, (key, v)| {
                let (key, v) = self.entry_outputs(key, v.as_ref());
                all.and(key).and(v)
            }),
            Term::Neg(t) if matches!(**t, Term::Num(_)) => Outputs::SURE,
            Term::Neg(t) => Outputs::ONE.and(of(t)),
            Term::BinOp(l, op, r) => match op {
                BinaryOp::Comma => Outputs {
                    one: false,
                    ..of(l).and(of(r))
                },
                BinaryOp::Update => Outputs {
                    one: true,
                    fails: true,
                    acts: of(l).acts || of(r).acts,
                },
                BinaryOp::Assign | BinaryOp::UpdateMath(_) | BinaryOp::UpdateAlt => Outputs {
                    one: of(r).one,
                    fails: true,
                    acts: of(l).acts || of(r).acts,
                },
                BinaryOp::Math(_) | BinaryOp::Pipe(Some(_)) => Outputs::ONE.and(of(l)).and(of(r)),
                BinaryOp::Pipe(None)
                | BinaryOp::Alt
                | BinaryOp::Or
                | BinaryOp::And
                | BinaryOp::Cmp(_) => of(l).and(of(r)),
            },
            Term::IfThenElse(branches, otherwise) => {
                let branches = branches.iter().flat_map(|(c, t)| [c, t]);
                of_all(Outputs::SURE, &mut branches.chain(otherwise.as_deref()))
            }
            Term::Fold("reduce", source, _, args) => {
                let all = of_all(of(source), &mut args.iter());
                Outputs {
                    one: args.first().is_some_and(|init| of(init).one),
                    fails: true,
                    ..all
                }
            }
            Term::Path(head, parts) if parts.0.is_empty() => of(head),
            Term::Path(head, parts) => {
                parts
                    .0
                    .iter()
                    .fold(Outputs::ONE.and(of(head)), |all, (part, opt)| {
                        let own = match (part, opt) {
                            (Part::Range(None, None), _) | (_, Opt::Optional) => Outputs::ANY,
                            _ => Outputs::ONE,
                        };
                        let keys = match part {
                            Part::Index(t) => [Some(t), None],
                            Part::Range(from, to) => [from.as_ref(), to.as_ref()],
                        };
                        all.and(of_all(own, &mut keys.into_iter().flatten()))
                    })
            }
            Term::Call("@text" | "@json", _) => Outputs::SURE,
            Term::Call(name, _) if name.starts_with('@') => Outputs::ONE,
            Term::Call(name, args) if is_constant(name, args.len()) => Outputs::SURE,
            Term::Call(name, args) => {
                if self.filter(name, args.len()).is_some() || !is_builtin(name, args.len()) {
                    return Outputs::UNKNOWN;
                }
                let args: Vec<_> = args.iter().map(of).collect();
                Outputs::of_builtin(name, &args)
            }
            // Definitions here give names a meaning that is not known yet.
            _ => Outputs::UNKNOWN,
        }
    }

    /// The same for the key and the value of an entry of an object.
    pub(super) fn entry_outputs(&self, key: &Expr<'s>, v: Option<&Expr<'s>>) -> (Outputs, Outputs) {
        let of_key = match key {
            Term::Var(_) if v.is_none() => return (Outputs::SURE, Outputs::SURE),
            Term::Str(_, parts) if is_plain(parts) => Outputs::SURE,
            Term::Str(..) => self.outputs(key),
            key => Outputs::ONE.and(self.outputs(key)),
        };
        (of_key, v.map_or(Outputs::ONE, |v| self.outputs(v)))
    }

    /// Whether `t` is one value whatever its input is.
    pub(super) fn is_closed(&self, t: &Expr<'s>) -> bool {
        match t {
            Term::Num(_) | Term::Var(_) | Term::Arr(None) => true,
            Term::Str(_, parts) => is_plain(parts),
            Term::Neg(t) => matches!(**t, Term::Num(_)),
            Term::Arr(Some(t)) => self.is_closed(t),
            Term::Obj(entries) => entries.iter().all(|(key, v)| match (key, v) {
                (Term::Var(_), None) => true,
                (key, Some(v)) => self.is_closed(key) && self.is_closed(v),
                _ => false,
            }),
            Term::Call(name, args) => is_constant(name, args.len()),
            _ => false,
        }
    }

    pub(super) fn is_closed_part(&self, part: &Part<Expr<'s>>) -> bool {
        match part {
            Part::Index(t) => self.is_closed(t),
            Part::Range(from, to) => [from, to].into_iter().flatten().all(|t| self.is_closed(t)),
        }
    }

    /// Whether the outputs of `t` are values, computed or known, and not
    /// places in its input.
    pub(super) fn gives_values(&self, t: &Expr<'s>) -> bool {
        match t {
            Term::Num(_)
            | Term::Str(..)
            | Term::Arr(_)
            | Term::Obj(_)
            | Term::Neg(_)
            | Term::Var(_) => true,
            Term::BinOp(_, op, _) => matches!(
                op,
                BinaryOp::Math(_) | BinaryOp::Cmp(_) | BinaryOp::Or | BinaryOp::And
            ),
            Term::Call(name, args) => {
                name.starts_with('@')
                    || is_constant(name, args.len())
                    || (self.filter(name, args.len()).is_none()
                        && is_builtin(name, args.len())
                        && leading(name, args.len()).is_none())
            }
            _ => false,
        }
    }

    /// Whether the outputs of `t` are surely places, `want` saying what its
    /// input is.
    pub(super) fn stays(&self, t: &Expr<'s>, want: Want) -> bool {
        let stays = |t: &Expr<'s>| self.stays(t, want);
        let input = want == Want::Paths;
        match t {
            Term::Id | Term::Recurse => input,
            Term::Path(head, parts) => !parts.0.is_empty() || stays(head),
            Term::BinOp(l, BinaryOp::Pipe(None), r) => self.stays(r, self.behind(l, want)),
            Term::BinOp(_, BinaryOp::Pipe(Some(_)), r) => stays(r),
            Term::BinOp(l, BinaryOp::Comma | BinaryOp::Alt, r) => stays(l) && stays(r),
            Term::Label(_, t) | Term::TryCatch(t, None) => stays(t),
            Term::IfThenElse(branches, otherwise) => {
                branches.iter().all(|(_, t)| stays(t)) && otherwise.as_deref().map_or(input, stays)
            }
            Term::Call(name, args) => {
                self.filter(name, args.len()).is_none()
                    && is_builtin(name, args.len())
                    && leading(name, args.len())
                        .is_some_and(|leading| input && leading.iter().all(|&i| stays(&args[i])))
            }
            _ => false,
        }
    }

    /// What is wanted of a term that gets the outputs of `t`.
    pub(super) fn behind(&self, t: &Expr<'s>, want: Want) -> Want {
        match want {
            Want::Values => Want::Values,
            want if self.stays(t, want) => Want::Paths,
            _ => Want::Steps,
        }
    }
}

/// These are words of the language: nobody can define them anew.
pub(super) fn is_constant(name: &str, arity: usize) -> bool {
    arity == 0 && matches!(name, "null" | "true" | "false")
}

/// The term in a part of a string.
pub(super) fn interpolated<'t, 's>(part: &'t StrPart<&'s str, Expr<'s>>) -> Option<&'t Expr<'s>> {
    match part {
        StrPart::Term(t) => Some(t),
        _ => None,
    }
}
