//! What the tests of rules over several files share
//! (`cli_rules_over_files.rs`, `cli_rules_over_files_fixtures.rs`): how a
//! rule is written and how a `-F json` report is read.

use serde_json::Value;

use crate::scratch::Run;

/// A rule over several files. `sources` are `(name, mapping)`: the name of a
/// source and its keys, as the inside of a YAML flow mapping.
pub fn over(id: &str, severity: &str, sources: &[(&str, &str)], jq: &str, message: &str) -> String {
    let collect: String = sources
        .iter()
        .map(|(name, body)| format!("    {name}: {{{body}}}\n"))
        .collect();
    format!(
        "id: {id}\ndescription: d\nseverity: {severity}\ncheck:\n  collect:\n{collect}  \
         jq: |\n    {jq}\n  message: '{}'\n",
        message.replace('\'', "''")
    )
}

/// An ordinary rule on YAML files that reports what `jq` gives.
pub fn plain(id: &str, severity: &str, jq: &str) -> String {
    format!(
        "{{id: {id}, description: d, severity: {severity}, match: {{format: yaml}}, \
         check: {{jq: '{jq}', message: m}}}}\n"
    )
}

/// The routes that lead to a job no file defines. The items are passed on
/// with a field added.
pub const DANGLING: &str = "([.declared[].value]) as $known \
     | .wanted[] | select(.value.job as $job | $known | index($job) | not) \
     | . + {extra: true}";

pub const DANGLING_MESSAGE: &str = "route leads to '{{ .value.job }}', which no job file defines";

/// The `-F json` report; `null` when stdout is not one, so that the
/// assertion of the test fails and not this helper.
pub fn report(run: &Run) -> Value {
    serde_json::from_str(&run.stdout).unwrap_or(Value::Null)
}

/// A string of a report, with `/` separators; `-` for what is no string.
pub fn text(value: &Value) -> String {
    value.as_str().unwrap_or("-").replace('\\', "/")
}
