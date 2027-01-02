//! One document as the rules see it.

use std::cell::OnceCell;

use dq_core::{Ir, Value};
use dq_transform::{JqEngine, JqError, JqInput};

/// A document and its value for the jq expressions of the rules, which is made
/// when the first of them asks for it and shared by all: making it costs more
/// than most expressions do. That of a JSON document is made from the text, so
/// no [`Value`] of it is made unless a rule asks for that one.
#[derive(Debug)]
pub struct RuleInput<'d> {
    ir: Ir<'d>,
    jq: OnceCell<JqInput>,
}

impl<'d> RuleInput<'d> {
    /// The document `ir` is of.
    #[must_use]
    pub fn new(ir: Ir<'d>) -> Self {
        Self {
            ir,
            jq: OnceCell::new(),
        }
    }

    /// The document.
    #[must_use]
    pub fn ir(&self) -> &Ir<'d> {
        &self.ir
    }

    /// Run `engine` — a `match.filter`, a `check.jq`, a composite `extract`, a
    /// source of a rule over several files — over the value of the document.
    ///
    /// The document does not go to jq as JSON, so a NaN or an infinity in the
    /// file is a jq number there (`type == "number"`, `isnan`), not the string
    /// `serde_json::Value` would make of it, and a big number keeps its exact
    /// literal. The outputs stay [`Value`]s for the same reason: they feed
    /// `loc.*` expressions, messages, `extract:` items and truthiness checks,
    /// and a NaN a check returns is a number for `loc.*` too.
    pub(crate) fn run(&self, engine: &JqEngine) -> Result<Vec<Value>, JqError> {
        engine.run_input(self.jq.get_or_init(|| JqInput::of(&self.ir)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_see_json_as_its_value_and_make_none() {
        // A key that is there twice, and numbers no `f64` and no `i64` holds.
        let text = br#"{"a": 1, "b": [123456789012345678901, 1e400, 1.10], "a": {"c": "\u00e9"}}"#;
        let doc = dq_core::by_name("json")
            .expect("known format")
            .parse(text)
            .expect("parses");
        let input = RuleInput::new(doc.as_ir());
        let programs = [
            ".",
            "keys_unsorted",
            ".a.c",
            ".b[0] + 1",
            ".b | map(tojson)",
        ];
        let run = |program: &str| {
            let engine = JqEngine::compile(program).expect("compiles");
            let of_rule = input.run(&engine).expect("runs");
            (engine, of_rule)
        };
        let ran: Vec<_> = programs.into_iter().map(run).collect();
        assert!(doc.as_ir().read_as::<Value>().is_some(), "no value is made");
        for ((engine, of_rule), program) in ran.iter().zip(programs) {
            let of_value = engine.run_value(doc.value()).expect("runs");
            assert_eq!(*of_rule, of_value, "{program}");
        }
    }
}
