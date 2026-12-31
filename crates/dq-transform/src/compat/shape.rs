//! What a program says in full before it runs: the keys of `.a.b`, the fields
//! of `{id, name: .b}` and the 5 of `. < 5`.
//!
//! The engine makes the texts of such keys anew for every input, and adds an
//! object up from objects of one field. Here a lowered program has the
//! numbers of its places and objects, and the natives look them up.

use jaq_core::box_iter::box_once;
use jaq_core::native::v as values;
use jaq_core::{Bind, Ctx, Cv, Exn, Native, PathsPtr, RunPtr};
use jaq_json::{Error, Map, Val};

use super::collect::object_key;
use super::native::{D, Fun, Outs, among_paths, check_place, filters, one, value};
use super::ops::Operation;
use super::{errors, path};

/// The places, objects and constant operands of a program.
#[derive(Debug, Default)]
pub(super) struct Shapes {
    places: Vec<Vec<Val>>,
    objects: Vec<Object>,
    /// Operators with what is on their right side.
    operations: Vec<(Operation, Val)>,
}

impl Shapes {
    /// Keeps the keys of a path and gives its number.
    pub(super) fn place(&mut self, keys: Vec<Val>) -> usize {
        self.places.push(keys);
        self.places.len() - 1
    }

    /// Keeps an object and gives its number.
    pub(super) fn object(&mut self, fields: Vec<Field>) -> usize {
        self.objects.push(Object::new(fields));
        self.objects.len() - 1
    }

    /// Keeps an operator with its right side and gives the name of the native
    /// for it, if there is one left.
    pub(super) fn operation(&mut self, f: Operation, r: Val) -> Option<&'static str> {
        let numbered = NUMBERED.get(self.operations.len())?;
        self.operations.push((f, r));
        Some(numbered.operation_name)
    }

    /// The natives that look these up.
    pub(super) fn funs(&self) -> impl Iterator<Item = Fun> {
        let places = NUMBERED.iter().take(self.places.len()).map(|numbered| {
            let native = Native::<D>::new(numbered.place).with_paths(numbered.place_paths);
            (numbered.place_name, values(0), native)
        });
        let objects = NUMBERED
            .iter()
            .zip(&self.objects)
            .map(|(numbered, object)| {
                let native = Native::<D>::new(numbered.object).with_paths(numbered.object_paths);
                (numbered.object_name, filters(object.filters), native)
            });
        let operations = NUMBERED.iter().take(self.operations.len()).map(|numbered| {
            let native = Native::<D>::new(numbered.operation).with_paths(numbered.operation_paths);
            (numbered.operation_name, values(0), native)
        });
        // A native has one number of arguments.
        let rest = self.objects.iter().skip(NUMBERED.len());
        let mut arities: Vec<_> = rest.map(|object| object.filters).collect();
        arities.sort_unstable();
        arities.dedup();
        let rest = arities.into_iter().map(|n| {
            let arguments = filters(n).into_iter().chain([Bind::Var(())]).collect();
            value!("_object", arguments, |mut cv| {
                let number = at(&cv.0.pop_var());
                object(number, cv)
            })
        });
        places.chain(objects).chain(operations).chain(rest)
    }
}

/// How the place with this number is written in a lowered program.
pub(super) fn place_call(number: usize) -> String {
    match NUMBERED.get(number) {
        Some(numbered) => numbered.place_name.to_owned(),
        None => format!("_place({number})"),
    }
}

/// How the object with this number is written, with the printed arguments
/// `filters` in the order in which they are used.
pub(super) fn object_call(number: usize, mut filters: Vec<String>) -> String {
    // A native takes its last argument first.
    filters.reverse();
    let name = match NUMBERED.get(number) {
        Some(numbered) => numbered.object_name,
        None => {
            filters.push(number.to_string());
            "_object"
        }
    };
    if filters.is_empty() {
        return name.to_owned();
    }
    format!("{name}({})", filters.join("; "))
}

/// The natives of one number. An argument would cost more than all else
/// they do, so the first places, objects and operators of a program have their
/// own.
struct Numbered {
    place_name: &'static str,
    place: RunPtr<D>,
    place_paths: PathsPtr<D>,
    object_name: &'static str,
    object: RunPtr<D>,
    object_paths: PathsPtr<D>,
    operation_name: &'static str,
    operation: RunPtr<D>,
    operation_paths: PathsPtr<D>,
}

/// The path to a place: jaq does not name the type of one.
macro_rules! place_paths {
    ($number:expr, $cv:expr) => {{
        let (ctx, (v, at)) = $cv;
        let keys = &ctx.data().shapes.places[$number];
        let first = keys.first().unwrap_or(&Val::Null);
        box_once(
            check_place!(at, |v| errors::no_step(v, first))
                .and_then(|()| path::get(&v, keys))
                .map(|found| (found, at.extend(keys.iter().cloned())))
                .map_err(Exn::from),
        )
    }};
}

macro_rules! numbered {
    ($($n:literal)*) => {
        &[$(Numbered {
            place_name: concat!("_place", $n),
            place: |cv| place($n, &cv),
            place_paths: |cv| place_paths!($n, cv),
            object_name: concat!("_object", $n),
            object: |cv| object($n, cv),
            object_paths: |(ctx, input)| {
                let outs = object($n, (ctx, input.0.clone()));
                among_paths!(outs, input)
            },
            operation_name: concat!("_with", $n),
            operation: |cv| operation($n, cv),
            operation_paths: |(ctx, input)| {
                let outs = operation($n, (ctx, input.0.clone()));
                among_paths!(outs, input)
            },
        }),*]
    };
}

static NUMBERED: &[Numbered] = numbered!(
    0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31
);

fn place<'a>(number: usize, (ctx, input): &Cv<'a, D>) -> Outs<'a> {
    one(path::get(input, &ctx.data().shapes.places[number]))
}

fn operation<'a>(number: usize, (ctx, input): Cv<'a, D>) -> Outs<'a> {
    let (f, r) = &ctx.data().shapes.operations[number];
    one(f(input, r.clone()))
}

fn object<'a>(number: usize, (ctx, input): Cv<'a, D>) -> Outs<'a> {
    let object = &ctx.data().shapes.objects[number];
    let making = Making {
        steps: &object.steps,
        ctx,
        input,
        made: object.begin(),
        key: Val::Null,
    };
    making.run()
}

/// Where the key or the value of a field comes from.
#[derive(Clone, Debug)]
pub(super) enum Source {
    Known(Val),
    /// It is at this place in the input.
    At(Vec<Val>),
    /// The next argument gives it.
    Filter,
}

/// A field of an object; without a value it is the one the input has under
/// the key.
pub(super) type Field = (Source, Option<Source>);

/// What is done next for an object.
#[derive(Clone, Debug)]
enum Step {
    /// The value of the field that is already there at this index.
    Put(usize, Source),
    Key(Source),
    Value(Option<Source>),
}

#[derive(Debug)]
struct Object {
    /// The fields, if all their keys are known: a copy of it needs no key
    /// looked up.
    known: Option<Map>,
    steps: Vec<Step>,
    /// How many arguments give keys and values.
    filters: usize,
}

impl Object {
    fn new(fields: Vec<Field>) -> Self {
        let sources = fields
            .iter()
            .flat_map(|(key, v)| [Some(key), v.as_ref()].into_iter().flatten());
        let filters = sources.filter(|source| matches!(source, Source::Filter));
        let filters = filters.count();

        let known = fields.iter().map(|(key, v)| match (key, v) {
            (Source::Known(key), Some(Source::Known(v))) => Some((key.clone(), v.clone())),
            (Source::Known(key), _) => Some((key.clone(), Val::Null)),
            _ => None,
        });
        let known: Option<Map> = known.collect();
        // Of two fields with one key the last one counts, whatever it is.
        if let Some(known) = known.filter(|known| known.len() == fields.len()) {
            let steps = fields.into_iter().enumerate();
            let steps = steps.filter_map(|(i, field)| match field {
                (_, Some(Source::Known(_))) => None,
                (_, Some(source)) => Some(Step::Put(i, source)),
                (Source::Known(key), None) => Some(Step::Put(i, Source::At(vec![key]))),
                (_, None) => None,
            });
            return Self {
                known: Some(known),
                steps: steps.collect(),
                filters,
            };
        }
        let steps = fields
            .into_iter()
            .flat_map(|(key, v)| [Step::Key(key), Step::Value(v)]);
        Self {
            known: None,
            steps: steps.collect(),
            filters,
        }
    }

    /// What an object starts as.
    fn begin(&self) -> Map {
        match &self.known {
            Some(known) => known.clone(),
            // A key and a value for a field.
            None => Map::with_capacity_and_hasher(self.steps.len() / 2, Default::default()),
        }
    }
}

/// An object that is being made.
#[derive(Clone)]
struct Making<'a> {
    /// What is left to do.
    steps: &'a [Step],
    /// The arguments that were not used.
    ctx: Ctx<'a, D>,
    input: Val,
    made: Map,
    /// The key of the field whose value comes next.
    key: Val,
}

impl<'a> Making<'a> {
    /// Takes the sources one after another. For every output of one the later
    /// ones are taken again.
    fn run(mut self) -> Outs<'a> {
        while let [step, rest @ ..] = self.steps {
            self.steps = rest;
            let source = match step {
                Step::Put(_, source) | Step::Key(source) => Some(source),
                Step::Value(source) => source.as_ref(),
            };
            let v = match source {
                Some(Source::Known(v)) => Ok(v.clone()),
                Some(Source::At(keys)) => path::get(&self.input, keys),
                None => path::get(&self.input, std::slice::from_ref(&self.key)),
                Some(Source::Filter) => {
                    let (filter, ctx) = self.ctx.pop_fun();
                    let mut outs = filter.run((ctx, self.input.clone()));
                    if outs.size_hint().1 != Some(1) {
                        // Behind the last source the objects are done.
                        if rest.is_empty() {
                            return Box::new(outs.map(move |out| {
                                let mut made = self.made.clone();
                                put(&mut made, &mut self.key.clone(), step, out?)?;
                                Ok(Val::obj(made))
                            }));
                        }
                        return Box::new(outs.flat_map(move |out| {
                            let mut making = self.clone();
                            let v = match out {
                                Ok(v) => v,
                                Err(e) => return box_once(Err(e)),
                            };
                            match put(&mut making.made, &mut making.key, step, v) {
                                Ok(()) => making.run(),
                                Err(e) => box_once(Err(e.into())),
                            }
                        }));
                    }
                    match outs.next() {
                        Some(Ok(v)) => Ok(v),
                        Some(Err(e)) => return box_once(Err(e)),
                        None => return Box::new(std::iter::empty()),
                    }
                }
            };
            if let Err(e) = v.and_then(|v| put(&mut self.made, &mut self.key, step, v)) {
                return box_once(Err(e.into()));
            }
        }
        box_once(Ok(Val::obj(self.made)))
    }
}

/// Puts `v` where `step` wants it: in the object or in `key`, the key of the
/// next field. What is no key fails once its value is there.
fn put(made: &mut Map, key: &mut Val, step: &Step, v: Val) -> Result<(), Error> {
    match step {
        Step::Put(i, _) => {
            if let Some((_, place)) = made.get_index_mut(*i) {
                *place = v;
            }
        }
        Step::Key(_) => *key = v,
        Step::Value(_) => {
            made.insert(object_key(std::mem::take(key))?, v);
        }
    }
    Ok(())
}

/// The index a native got as its argument.
fn at(number: &Val) -> usize {
    match number {
        Val::Num(jaq_json::Num::Int(n)) => usize::try_from(*n).unwrap_or(usize::MAX),
        _ => usize::MAX,
    }
}

/// The native for the places without one of their own.
pub(super) fn funs() -> Vec<Fun> {
    vec![(
        "_place",
        values(1),
        Native::<D>::new(|mut cv| {
            let number = at(&cv.0.pop_var());
            place(number, &cv)
        })
        .with_paths(|mut cv| {
            let number = at(&cv.0.pop_var());
            place_paths!(number, cv)
        }),
    )]
}
