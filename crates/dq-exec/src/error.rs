//! Domain error type for `dq-exec`.
//!
//! Variants carry enough structured context that downstream renderers (the
//! CLI's reporters and exit-code mapper) can produce diagnostics with a
//! stable category string via [`ExecError::kind_name`].

use camino::{Utf8Path, Utf8PathBuf};
use thiserror::Error;

/// Result alias for the `dq-exec` crate. Mirrors the `dq-core` /
/// `dq-transform` convention so `?` works ergonomically through the
/// rule-runtime pipeline.
pub type Result<T> = std::result::Result<T, ExecError>;

/// Errors surfaced by the rule runtime — schema parse failures, jq
/// compilation, unknown `@std/` ids, I/O against rule sources, and test
/// fixture problems.
///
/// The variant set is intentionally narrow: each carries the minimum
/// context required for the CLI's reporter and exit-code mapper to render
/// a useful diagnostic. New variants land alongside the spec scenario
/// that requires them.
#[derive(Debug, Error)]
pub enum ExecError {
    /// Any other variant about a rule from a file, with that file: the text
    /// is the path and then the error's own.
    ///
    /// It is no `source` of this one: the text says all of it, and a chain
    /// would print it twice.
    #[error("{path}: {}", .error.text_in_file())]
    InRuleFile {
        /// The rule file, as the loader found it.
        path: Utf8PathBuf,
        /// What is wrong with the rule.
        error: Box<ExecError>,
    },

    /// A rule YAML document failed to deserialize against the [`crate::rule::Rule`]
    /// schema (typo in a field name, missing required field, type mismatch).
    /// `hint` is a short human-readable summary; `source` is the underlying
    /// `serde_norway` error for callers that want the parser-level details.
    #[error("rule parse error: {hint}")]
    Parse {
        /// Underlying `serde_norway` deserialization error.
        #[source]
        source: serde_norway::Error,
        /// Short human-readable summary of what went wrong.
        hint: String,
    },

    /// A jq expression of a rule could not be compiled by the
    /// jq engine. The `rule_id` lets the reporter point the user at the
    /// offending rule without re-parsing the source YAML.
    #[error("rule {rule_id} failed to compile: {source}")]
    RuleCompile {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// Underlying `dq_transform::JqError` (Compile / Runtime / etc.).
        #[source]
        source: dq_transform::JqError,
    },

    /// A `@std/<name>` identifier (or path / id) didn't resolve to any
    /// known ruleset. `did_you_mean` is the (possibly empty) list of
    /// Levenshtein-2 suggestions that the loader computed.
    #[error("unknown rule {id}")]
    UnknownRule {
        /// The unresolved identifier as provided by the caller.
        id: String,
        /// Suggestions for typo-tolerant resolution.
        did_you_mean: Vec<String>,
    },

    /// A directory named as a rule source holds no rule file: none at all,
    /// or only `*.test.yml` fixtures. Nothing would be checked.
    #[error("no rules in '{path}'")]
    NoRules {
        /// The directory as the caller named it.
        path: Utf8PathBuf,
    },

    /// Something else is where a directory of rules is looked for; the
    /// rules it should hold would be left out without a word.
    #[error("{path} is not a directory")]
    NotADirectory {
        /// What is there, as dq names it: `./.dq` or `./.dq/rules`.
        path: Utf8PathBuf,
    },

    /// A rule (or the `nested:` rule of a composite) lists no format in
    /// `match.format`, so the rule could never apply.
    #[error("rule {rule_id}: match.format lists no format")]
    NoFormat {
        /// The `id:` field of the offending rule.
        rule_id: String,
    },

    /// A rule (or the `nested:` rule of a composite) names a format in
    /// `match.format` that dq does not read, so the rule could never
    /// apply. `did_you_mean` holds the close names; without one the
    /// message lists every name.
    #[error(
        "rule {rule_id} has unknown format '{format}' in match.format ({})",
        format_hint(did_you_mean)
    )]
    UnknownFormat {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// The name as the rule spells it.
        format: String,
        /// Close format names, nearest first.
        did_you_mean: Vec<String>,
    },

    /// An `except` entry of a rule cannot be one — it says neither what it
    /// covers nor why — or a `nested:` rule has the key.
    #[error("rule {rule_id}: {message}")]
    InvalidExcept {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// The entry, by its place in the list, and what is wrong with it.
        message: String,
    },

    /// A rule with `check.collect` cannot be one: `collect` has no `jq` beside
    /// it or no source, the rule has a key that only a rule on one document
    /// takes, or it is a `nested:` rule.
    #[error("rule {rule_id}: {message}")]
    InvalidCollect {
        /// The `id:` field of the offending rule; of the outermost one for a
        /// `nested:` rule.
        rule_id: String,
        /// What is wrong with it.
        message: &'static str,
    },

    /// A rule with `check.pattern` cannot be one: the pattern does not compile
    /// or can match no text, `absent` has a message about a match, the rule has
    /// a key that only a rule on a document takes, or it is a `nested:` rule.
    #[error("rule {rule_id}: {message}")]
    InvalidPattern {
        /// The `id:` field of the offending rule; of the outermost one for a
        /// `nested:` rule.
        rule_id: String,
        /// What is wrong with it; for a pattern that does not compile, over
        /// several lines, with a `^` under the place.
        message: String,
    },

    /// I/O failure reading a rule file or directory entry. Distinct from
    /// `dq_core::Error::Io` because the failing artifact is a *rule*
    /// source — the exit-code mapper can route this differently.
    #[error("io error reading {path}: {source}")]
    Io {
        /// Path being read when the failure happened.
        path: Utf8PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// A `*.test.yml` fixture had a structural problem (missing `tests:`
    /// array, malformed `expected.violations`, etc.). The `path` points at
    /// the fixture file; the `message` is a fixture-author-facing summary.
    #[error("test fixture {path}: {message}")]
    TestFixture {
        /// Fixture file path.
        path: Utf8PathBuf,
        /// Human-readable description of the structural problem.
        message: String,
    },

    /// A rule's `match.glob` or `match.not` or an `except` entry's `path` failed to compile
    /// in the `globset` crate. The `rule_id` lets the reporter point the user at the
    /// offending rule without re-parsing the source YAML; `source` carries
    /// the underlying parse error from `globset`.
    #[error("rule {rule_id} has invalid glob pattern: {source}")]
    GlobCompile {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// Underlying `globset::Error`.
        #[source]
        source: globset::Error,
    },

    /// M10: a rule's `fix.jq` failed at runtime — parse / evaluate /
    /// conversion error, or wrong-arity output (zero or more than one
    /// stream value).
    ///
    /// Compile failures of `fix.jq` are reported as
    /// [`ExecError::RuleCompile`] instead, mirroring the `check.jq`
    /// path — runtime errors and arity violations land here so the CLI's
    /// exit-code mapper can route them distinctly from compile errors.
    ///
    /// Non-idempotent fixes are NOT a hard error — the runtime
    /// [`crate::Fixer`] logs and skips them at `tracing::warn!`.
    #[error("rule {rule_id} fix failed: {message}")]
    FixApply {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// Human-readable description of the failure (jq runtime error,
        /// wrong-arity output, etc.).
        message: String,
    },

    /// M11 Phase 3: rule `check` block contains more than one of the
    /// mutually-exclusive variants (`jq`, `schema`, `schema_file`,
    /// `extract`+`nested`, `collect`+`jq`, `pattern`). `present_fields` lists
    /// the offending field names so the CLI can render an actionable error.
    #[error("rule {rule_id} check has mutually exclusive fields: {}", present_fields.join(", "))]
    CheckMutuallyExclusive {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// Names of the discriminator fields that were all set.
        present_fields: Vec<String>,
    },

    /// M11 Phase 3: rule `check` block declares none of the
    /// variants. The block must contain one of `jq`, `schema`,
    /// `schema_file`, `extract`+`nested`, `collect`+`jq`, or `pattern`.
    #[error(
        "rule {rule_id} check is empty (need one of jq, schema, schema_file, extract+nested, \
         collect+jq, pattern)"
    )]
    CheckMissing {
        /// The `id:` field of the offending rule.
        rule_id: String,
    },

    /// M11 Phase 3: composite check declares only one of `extract` /
    /// `nested`. Both must be set together (per design D3).
    #[error("rule {rule_id} composite check is missing `{missing_field}`")]
    CompositeIncomplete {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// Which of `extract` / `nested` is missing.
        missing_field: String,
    },

    /// M11 Phase 4 (placeholder, runtime): composite `extract` jq did
    /// not return an array.
    #[error("rule {rule_id} composite extract did not return an array")]
    CompositeExtractNotArray {
        /// The `id:` field of the offending rule.
        rule_id: String,
    },

    /// M11 Phase 4 (placeholder, runtime): composite extract item is
    /// missing one of the required fields (`value`, `format`, `anchor`).
    #[error("rule {rule_id} composite extract item missing field `{missing_field}`")]
    CompositeExtractMalformed {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// Name of the missing field.
        missing_field: String,
    },

    /// M11 Phase 4 (placeholder, runtime): composite extract item
    /// declared a `format` name that doesn't resolve to a known
    /// [`dq_core::FormatTag`].
    #[error("rule {rule_id} composite extract item names unknown format `{format}`")]
    CompositeExtractUnknownFormat {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// The unrecognized format name.
        format: String,
    },

    /// M11 Phase 4 (placeholder, runtime): composite recursion exceeded
    /// the configured depth bound (default `MAX_EXTRACT_DEPTH = 4`).
    #[error("rule {rule_id} composite recursion exceeded depth bound (depth={depth}, max={max})")]
    CompositeDepthExceeded {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// Recursion depth reached when the bound tripped.
        depth: usize,
        /// Configured maximum depth.
        max: usize,
    },

    /// M11 Phase 3: a rule's inline `check.schema` or sibling
    /// `check.schema_file` failed to compile into a
    /// `jsonschema::Validator`. Common causes: malformed schema,
    /// unresolvable `$ref`, unsupported keyword. `message` carries the
    /// upstream error rendered to a string.
    #[error("rule {rule_id} schema failed to compile: {message}")]
    SchemaCompile {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// Stringified upstream `jsonschema::ValidationError`. Stored as
        /// a plain `String` because `jsonschema::ValidationError`
        /// borrows from the input by default; flattening to a string
        /// at construction time keeps the variant `'static` and
        /// `Send + Sync`.
        message: String,
    },

    /// M11 Phase 3: `check.schema_file` resolved to an absolute path.
    /// Schema-file paths must stay inside the rule directory tree
    /// (per the spec scenario "Absolute path rejected").
    #[error("rule {rule_id} schema_file path is absolute: {path}")]
    SchemaFileAbsolutePath {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// The offending path verbatim from the rule.
        path: Utf8PathBuf,
    },

    /// M11 Phase 3: `check.schema_file` resolved (after canonicalisation)
    /// to a path outside the rule directory. Per design D2 the schema
    /// file must live as a sibling of the rule's `.yml` source — `..`
    /// escape attempts are rejected.
    #[error("rule {rule_id} schema_file escapes rule directory: {path}")]
    SchemaFileEscapesRuleDir {
        /// The `id:` field of the offending rule.
        rule_id: String,
        /// The offending path verbatim from the rule.
        path: Utf8PathBuf,
    },
}

/// What [`ExecError::UnknownFormat`] says after the bad name: the close
/// names, else every format name.
fn format_hint(did_you_mean: &[String]) -> String {
    if did_you_mean.is_empty() {
        format!("formats: {}", crate::rule::format_names().join(", "))
    } else {
        format!("did you mean: {}", did_you_mean.join(", "))
    }
}

impl ExecError {
    /// This error with the rule file it is in, when the rule is from one: an
    /// [`ExecError::InRuleFile`]. One that names its file already stays.
    pub(crate) fn in_rule_file(self, file: Option<&Utf8Path>) -> Self {
        match (self, file) {
            (err @ Self::InRuleFile { .. }, _) | (err, None) => err,
            (err, Some(path)) => Self::InRuleFile {
                path: path.to_path_buf(),
                error: Box::new(err),
            },
        }
    }

    /// The text of this error after the path of the rule file: `rule #1
    /// failed to parse` needs no `rule parse error` before it there.
    fn text_in_file(&self) -> String {
        match self {
            Self::Parse { hint, .. } => hint.clone(),
            _ => self.to_string(),
        }
    }

    /// Stable, lowercase string identifying the error category.
    ///
    /// Used by the CLI's exit-code mapper and by JSON output formats that
    /// want a stable key independent of the diagnostic message. Each
    /// variant resolves to a snake-case identifier that is part of the
    /// public CLI contract; [`ExecError::InRuleFile`] to that of the error it
    /// holds.
    #[must_use]
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::InRuleFile { error, .. } => error.kind_name(),
            Self::Parse { .. } => "parse",
            Self::RuleCompile { .. } => "rule_compile",
            Self::UnknownRule { .. } => "unknown_rule",
            Self::NoRules { .. } => "no_rules",
            Self::NotADirectory { .. } => "not_a_directory",
            Self::NoFormat { .. } => "no_format",
            Self::UnknownFormat { .. } => "unknown_format",
            Self::InvalidExcept { .. } => "invalid_except",
            Self::InvalidCollect { .. } => "invalid_collect",
            Self::InvalidPattern { .. } => "invalid_pattern",
            Self::Io { .. } => "io",
            Self::TestFixture { .. } => "test_fixture",
            Self::GlobCompile { .. } => "glob_compile",
            Self::FixApply { .. } => "fix_apply",
            Self::CheckMutuallyExclusive { .. } => "check_mutually_exclusive",
            Self::CheckMissing { .. } => "check_missing",
            Self::CompositeIncomplete { .. } => "composite_incomplete",
            Self::CompositeExtractNotArray { .. } => "composite_extract_not_array",
            Self::CompositeExtractMalformed { .. } => "composite_extract_malformed",
            Self::CompositeExtractUnknownFormat { .. } => "composite_extract_unknown_format",
            Self::CompositeDepthExceeded { .. } => "composite_depth_exceeded",
            Self::SchemaCompile { .. } => "schema_compile",
            Self::SchemaFileAbsolutePath { .. } => "schema_file_absolute_path",
            Self::SchemaFileEscapesRuleDir { .. } => "schema_file_escapes_rule_dir",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// Force a `serde_norway::Error` so the Parse variant can be constructed
    /// without coupling tests to private parser internals.
    fn sample_yaml_error() -> serde_norway::Error {
        // Parsing a non-mapping into a mapping-shaped target produces a
        // typed error — the exact wording is irrelevant; we just need the
        // value.
        serde_norway::from_str::<std::collections::BTreeMap<String, String>>("- not a map\n")
            .expect_err("parse should fail")
    }

    /// Force a `dq_transform::JqError::Compile` so the RuleCompile variant
    /// can be constructed without coupling to jq engine internals.
    fn sample_jq_error() -> dq_transform::JqError {
        dq_transform::JqEngine::compile("...invalid syntax(((")
            .expect_err("compile should fail with a syntax error")
    }

    #[test]
    fn kind_name_covers_parse_variant() {
        let err = ExecError::Parse {
            source: sample_yaml_error(),
            hint: "missing 'id' field".to_owned(),
        };
        assert_eq!(err.kind_name(), "parse");
    }

    #[test]
    fn an_error_in_a_rule_file_starts_with_the_file_and_keeps_its_kind() {
        let parse = ExecError::Parse {
            source: sample_yaml_error(),
            hint: "rule #1 failed to parse: bad".to_owned(),
        };
        let err = parse.in_rule_file(Some("rules/b.yml".into()));
        assert_eq!(err.to_string(), "rules/b.yml: rule #1 failed to parse: bad");
        assert_eq!(err.kind_name(), "parse");
        // Once: the file stays the one it was found in.
        let err = err.in_rule_file(Some("other.yml".into()));
        assert_eq!(err.to_string(), "rules/b.yml: rule #1 failed to parse: bad");

        let no_format = || ExecError::NoFormat {
            rule_id: "a.b".to_owned(),
        };
        assert_eq!(
            no_format().in_rule_file(Some("b.yml".into())).to_string(),
            "b.yml: rule a.b: match.format lists no format"
        );
        assert_eq!(
            no_format().in_rule_file(None).to_string(),
            no_format().to_string()
        );
    }

    #[test]
    fn rules_that_can_never_apply_say_what_is_wrong() {
        let unknown = |did_you_mean: &[&str]| ExecError::UnknownFormat {
            rule_id: "a.b".to_owned(),
            format: "jsn".to_owned(),
            did_you_mean: did_you_mean.iter().map(|s| (*s).to_owned()).collect(),
        };
        assert_eq!(unknown(&[]).kind_name(), "unknown_format");
        assert_eq!(
            unknown(&["json", "jsonl"]).to_string(),
            "rule a.b has unknown format 'jsn' in match.format (did you mean: json, jsonl)"
        );
        let no_format = ExecError::NoFormat {
            rule_id: "a.b".to_owned(),
        };
        assert_eq!(no_format.kind_name(), "no_format");
        assert_eq!(
            no_format.to_string(),
            "rule a.b: match.format lists no format"
        );
        // Nothing close: every name.
        assert_eq!(
            unknown(&[]).to_string(),
            "rule a.b has unknown format 'jsn' in match.format (formats: json, yaml, toml, \
             jsonl, hcl, ini, dotenv, csv, tsv, dockerfile, ignore-list, markdown, frontmatter, \
             xml)"
        );
        let none = ExecError::NoRules { path: "d".into() };
        assert_eq!(none.kind_name(), "no_rules");
        assert_eq!(none.to_string(), "no rules in 'd'");
        let file = ExecError::NotADirectory { path: "d".into() };
        assert_eq!(file.kind_name(), "not_a_directory");
        assert_eq!(file.to_string(), "d is not a directory");
    }

    #[test]
    fn kind_name_covers_rule_compile_variant() {
        let err = ExecError::RuleCompile {
            rule_id: "k8s.no-latest-tag".to_owned(),
            source: sample_jq_error(),
        };
        assert_eq!(err.kind_name(), "rule_compile");
    }

    #[test]
    fn kind_name_covers_unknown_rule_variant() {
        let err = ExecError::UnknownRule {
            id: "@std/k8z".to_owned(),
            did_you_mean: vec!["@std/k8s".to_owned()],
        };
        assert_eq!(err.kind_name(), "unknown_rule");
    }

    #[test]
    fn kind_name_covers_io_variant() {
        let err = ExecError::Io {
            path: Utf8PathBuf::from("/no/such/file.yml"),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "missing"),
        };
        assert_eq!(err.kind_name(), "io");
    }

    #[test]
    fn kind_name_covers_test_fixture_variant() {
        let err = ExecError::TestFixture {
            path: Utf8PathBuf::from("rules/k8s/no-latest-tag.test.yml"),
            message: "missing 'tests' array".to_owned(),
        };
        assert_eq!(err.kind_name(), "test_fixture");
    }

    #[test]
    fn kind_name_covers_glob_compile_variant() {
        // `globset::Glob::new` rejects unbalanced `[` brackets — use that
        // to manufacture a real `globset::Error` without coupling to the
        // crate's private internals.
        let glob_err = globset::Glob::new("[unbalanced").expect_err("expected glob parse failure");
        let err = ExecError::GlobCompile {
            rule_id: "k8s.no-latest-tag".to_owned(),
            source: glob_err,
        };
        assert_eq!(err.kind_name(), "glob_compile");
        let formatted = format!("{err}");
        assert!(
            formatted.contains("k8s.no-latest-tag"),
            "expected display to mention the rule id, got: {formatted}",
        );
    }

    #[test]
    fn kind_name_covers_fix_apply_variant() {
        let err = ExecError::FixApply {
            rule_id: "k8s.no-latest-tag".to_owned(),
            message: "fix.jq produced 2 outputs (expected 1)".to_owned(),
        };
        assert_eq!(err.kind_name(), "fix_apply");
        let formatted = format!("{err}");
        assert!(
            formatted.contains("k8s.no-latest-tag"),
            "expected display to mention the rule id, got: {formatted}",
        );
        assert!(
            formatted.contains("fix"),
            "expected display to call out fix failure, got: {formatted}",
        );
    }

    #[test]
    fn kind_name_covers_check_mutually_exclusive_variant() {
        let err = ExecError::CheckMutuallyExclusive {
            rule_id: "a.b".to_owned(),
            present_fields: vec!["jq".to_owned(), "schema".to_owned()],
        };
        assert_eq!(err.kind_name(), "check_mutually_exclusive");
        let formatted = format!("{err}");
        assert!(formatted.contains("a.b"), "got: {formatted}");
        assert!(formatted.contains("jq"), "got: {formatted}");
        assert!(formatted.contains("schema"), "got: {formatted}");
    }

    #[test]
    fn kind_name_covers_check_missing_variant() {
        let err = ExecError::CheckMissing {
            rule_id: "a.b".to_owned(),
        };
        assert_eq!(err.kind_name(), "check_missing");
    }

    #[test]
    fn kind_name_covers_composite_incomplete_variant() {
        let err = ExecError::CompositeIncomplete {
            rule_id: "a.b".to_owned(),
            missing_field: "nested".to_owned(),
        };
        assert_eq!(err.kind_name(), "composite_incomplete");
        let formatted = format!("{err}");
        assert!(formatted.contains("nested"), "got: {formatted}");
    }

    #[test]
    fn kind_name_covers_composite_extract_not_array_variant() {
        let err = ExecError::CompositeExtractNotArray {
            rule_id: "a.b".to_owned(),
        };
        assert_eq!(err.kind_name(), "composite_extract_not_array");
    }

    #[test]
    fn kind_name_covers_composite_extract_malformed_variant() {
        let err = ExecError::CompositeExtractMalformed {
            rule_id: "a.b".to_owned(),
            missing_field: "anchor".to_owned(),
        };
        assert_eq!(err.kind_name(), "composite_extract_malformed");
    }

    #[test]
    fn kind_name_covers_composite_extract_unknown_format_variant() {
        let err = ExecError::CompositeExtractUnknownFormat {
            rule_id: "a.b".to_owned(),
            format: "klingon".to_owned(),
        };
        assert_eq!(err.kind_name(), "composite_extract_unknown_format");
    }

    #[test]
    fn kind_name_covers_composite_depth_exceeded_variant() {
        let err = ExecError::CompositeDepthExceeded {
            rule_id: "a.b".to_owned(),
            depth: 5,
            max: 4,
        };
        assert_eq!(err.kind_name(), "composite_depth_exceeded");
    }

    #[test]
    fn kind_name_covers_schema_compile_variant() {
        let err = ExecError::SchemaCompile {
            rule_id: "js.bad".to_owned(),
            message: "unresolvable $ref".to_owned(),
        };
        assert_eq!(err.kind_name(), "schema_compile");
        let formatted = format!("{err}");
        assert!(formatted.contains("js.bad"), "got: {formatted}");
    }

    #[test]
    fn kind_name_covers_schema_file_absolute_path_variant() {
        let err = ExecError::SchemaFileAbsolutePath {
            rule_id: "a.b".to_owned(),
            path: Utf8PathBuf::from("/etc/passwd"),
        };
        assert_eq!(err.kind_name(), "schema_file_absolute_path");
    }

    #[test]
    fn kind_name_covers_schema_file_escapes_rule_dir_variant() {
        let err = ExecError::SchemaFileEscapesRuleDir {
            rule_id: "a.b".to_owned(),
            path: Utf8PathBuf::from("../../../etc/passwd"),
        };
        assert_eq!(err.kind_name(), "schema_file_escapes_rule_dir");
    }

    /// Sanity-check the `Display` impl carries the rule id so consumers
    /// that just `format!("{err}")` get a useful message.
    #[test]
    fn display_for_unknown_rule_includes_id() {
        let err = ExecError::UnknownRule {
            id: "@std/k8z".to_owned(),
            did_you_mean: vec!["@std/k8s".to_owned()],
        };
        let formatted = format!("{err}");
        assert!(
            formatted.contains("@std/k8z"),
            "expected display to mention the id, got: {formatted}",
        );
    }
}
