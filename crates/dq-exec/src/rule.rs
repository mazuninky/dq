//! Parsed rule schema.
//!
//! `Rule` is the load-bearing public contract: the first user who writes
//! a rule locks in the `id` / `match` / `check` / `fix` field names for a
//! long time. Schema changes after M8 land as additive `#[serde(default)]`
//! fields. `#[serde(deny_unknown_fields)]` on every struct turns typos
//! into structured errors instead of silent no-ops.
//!
//! Phase 3 of `add-validation-and-extended-formats` reshaped `check` from
//! a single struct into a four-variant [`Check`] enum: `Jq` (legacy),
//! `Schema` / `SchemaFile` (JSON Schema 2020-12), and `Composite`
//! (recursive cross-format checks — Phase 4 turns the parser-side stub
//! into a runtime). The custom [`Deserialize`] impl on [`Check`] enforces
//! mutual exclusion at parse time (per design D1) so rule authors get a
//! crisp error pointing at the offending fields rather than the opaque
//! "no untagged variant matched" message `serde(untagged)` would emit.

use std::fmt;

use camino::Utf8PathBuf;
use indexmap::{IndexMap, IndexSet};
use serde::de::value::MapAccessDeserializer;
use serde::de::{Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::diagnostic::Severity;
use crate::error::ExecError;
pub use crate::schema_value::SchemaNotes;

/// One rule, parsed from a YAML document.
///
/// See `docs/reference/lint-engine.md` for
/// the full schema. The fields below mirror that document one-for-one.
///
/// M10 typed the `fix` field as [`RuleFix`] — a whole-document jq
/// transformation. See `docs/reference/lint-engine.md`.
#[derive(Debug, Clone)]
pub struct Rule {
    /// Stable identifier — `<namespace>.<rule-name>` by convention. Used
    /// as the lookup key by `dq explain` and the diagnostic's `rule_id`.
    pub id: String,
    /// Multi-line description shown by `dq explain`.
    pub description: String,
    /// Default severity for diagnostics emitted by this rule.
    pub severity: Severity,
    /// The severity of `<id>.parse-failed`, the finding of a composite about a
    /// text that does not parse. A rule file has no key for it: it is an error
    /// whatever `severity` says, until [`Rule::set_severity`].
    pub(crate) parse_failed_severity: Severity,
    /// Applicability filter — format match, optional jq pre-filter,
    /// optional path globs. Renamed from `match` to `match_` because
    /// `match` is a Rust keyword. A rule on text ([`Check::Pattern`]) may be
    /// written without one, and then takes every file.
    ///
    /// A rule over several files ([`Check::Collect`]) is written without
    /// one: here it has the formats of all its sources and neither glob nor
    /// filter, so it says which formats the rule reads, not which files.
    /// Each [`CollectSource::match_`] says that.
    pub match_: RuleMatch,
    /// The violation finder — variant-specific; see [`Check`].
    pub check: Check,
    /// M10 autofix payload. When present, [`crate::Fixer`] runs the
    /// `fix.jq` transform against the whole document.
    pub fix: Option<RuleFix>,
    /// External references (URLs, RFC numbers) shown by `dq explain`.
    pub references: Vec<String>,
    /// Optional override for the per-violation diagnostic location.
    pub loc: Option<RuleLoc>,
    /// The findings of this rule that are accepted. `Some` of an empty list is
    /// a rule that has the key and accepts nothing. [`crate::RuleSet`]'s
    /// loaders refuse it in the `nested:` rule of a composite.
    pub except: Option<Vec<RuleException>>,
    /// The file the rule is from, as the loader found it: under the directory
    /// or link it was given. `None` for a rule of `@std`, for an inline one, and
    /// for the `nested:` rule of a composite, which is in the file of the
    /// composite.
    pub file: Option<Utf8PathBuf>,
    /// The directory a `check.schema_file` is relative to: the one the file of
    /// the rule is in, or the link that led to the file. Not always the
    /// directory of [`Rule::file`], whose path may go by way of more links than
    /// a system follows. `None` for a rule that is not on the disk; a `nested:`
    /// rule has that of its composite.
    pub schema_dir: Option<Utf8PathBuf>,
}

/// Wire-shape for [`Rule`]: which of `match`, `loc` and `fix` a rule takes
/// depends on its `check`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    id: String,
    description: String,
    severity: Severity,
    #[serde(default, rename = "match", deserialize_with = "present")]
    match_: Option<RawRuleMatch>,
    #[serde(default, deserialize_with = "present")]
    check: Option<Check>,
    #[serde(default)]
    fix: Option<RuleFix>,
    #[serde(default)]
    references: Vec<String>,
    #[serde(default)]
    loc: Option<RuleLoc>,
    #[serde(default)]
    except: Option<Vec<RuleException>>,
}

impl RawRule {
    /// The rule, once `match`, `loc` and `fix` are known to go with `check`.
    fn into_rule<E: serde::de::Error>(self) -> Result<Rule, E> {
        let Some(check) = self.check else {
            // Of two missing keys the first is named.
            let missing = if self.match_.is_none() {
                "match"
            } else {
                "check"
            };
            return Err(E::missing_field(missing));
        };
        let match_ = match (&check, self.match_) {
            (Check::Collect { .. }, Some(_)) => return Err(CollectProblem::Match.to_error()),
            (Check::Collect { .. }, None) if self.loc.is_some() => {
                return Err(CollectProblem::Loc.to_error());
            }
            (Check::Collect { .. }, None) if self.fix.is_some() => {
                return Err(CollectProblem::Fix.to_error());
            }
            (Check::Collect { sources, .. }, None) => formats_of(sources),
            (Check::Pattern { .. }, match_) => {
                let match_ = match_.unwrap_or_default();
                let no_format = match_.format.as_ref().is_some_and(Vec::is_empty);
                for (there, problem) in [
                    (no_format, PatternProblem::NoFormat),
                    (match_.filter.is_some(), PatternProblem::Filter),
                    (self.loc.is_some(), PatternProblem::Loc),
                    (self.fix.is_some(), PatternProblem::Fix),
                ] {
                    if there {
                        return Err(problem.to_error());
                    }
                }
                match_.with_format(Vec::new())
            }
            (_, Some(mut match_)) => match match_.format.take() {
                Some(format) => match_.with_format(format),
                None => return Err(E::custom(format!("match: {NO_FORMAT}"))),
            },
            (_, None) => return Err(E::missing_field("match")),
        };
        Ok(Rule {
            id: self.id,
            description: self.description,
            severity: self.severity,
            parse_failed_severity: Severity::Error,
            match_,
            check,
            fix: self.fix,
            references: self.references,
            loc: self.loc,
            except: self.except,
            // The loader knows it, not the text.
            file: None,
            schema_dir: None,
        })
    }
}

/// [`Rule::match_`] of a rule with `sources`.
fn formats_of(sources: &IndexMap<String, CollectSource>) -> RuleMatch {
    let formats: IndexSet<&String> = sources.values().flat_map(|s| &s.match_.format).collect();
    RuleMatch {
        format: formats.into_iter().cloned().collect(),
        ..RuleMatch::default()
    }
}

/// Reads a rule out of a mapping, so that an error of [`RawRule::into_rule`]
/// has the place of the mapping, as one of its fields has.
struct RuleVisitor {
    /// The rule is the `nested:` one of a composite.
    nested: bool,
}

impl<'de> Visitor<'de> for RuleVisitor {
    type Value = Rule;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("struct Rule")
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Rule, A::Error> {
        let raw = RawRule::deserialize(MapAccessDeserializer::new(map))?;
        match raw.check {
            Some(Check::Collect { .. }) if self.nested => Err(CollectProblem::Nested.to_error()),
            Some(Check::Pattern { .. }) if self.nested => Err(PatternProblem::Nested.to_error()),
            _ => raw.into_rule(),
        }
    }
}

impl<'de> Deserialize<'de> for Rule {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(RuleVisitor { nested: false })
    }
}

/// The `nested:` rule of a composite.
#[derive(Debug)]
struct NestedRule(Rule);

impl<'de> Deserialize<'de> for NestedRule {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_map(RuleVisitor { nested: true })
            .map(Self)
    }
}

/// Read a key that is there as a value of its type: a null is one only if the
/// type takes it, not a missing key.
pub(crate) fn present<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// One entry of `except`: accepted findings, and why they are.
///
/// An entry covers a finding when its `path` matches the file and its `where`
/// holds, each if given. [`crate::RuleSet`]'s loaders refuse an entry with
/// neither, a blank one of them, and one without a `reason`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleException {
    /// Shell-glob pattern matched against the file under check as
    /// [`RuleMatch::glob`] is.
    #[serde(default, deserialize_with = "text_if_present")]
    pub path: Option<String>,
    /// jq predicate over the violation value, as the `loc.*` expressions see
    /// it; holds when its first output is neither `false` nor `null`. Renamed
    /// from `where` because `where` is a Rust keyword.
    #[serde(default, rename = "where", deserialize_with = "text_if_present")]
    pub where_: Option<String>,
    /// Why the finding is accepted.
    #[serde(default, deserialize_with = "text_or_blank")]
    pub reason: String,
}

impl RuleException {
    /// Whether `path` names one file: it is set and has no glob
    /// metacharacter. What `\` is depends on the platform, as in `globset`: a
    /// separator on Windows, an escape elsewhere.
    #[must_use]
    pub fn names_one_file(&self) -> bool {
        self.path.as_deref().is_some_and(|path| {
            !path.contains(|c| {
                matches!(c, '*' | '?' | '[' | '{') || (c == '\\' && !std::path::is_separator(c))
            })
        })
    }

    /// What is wrong with the entry, or `None`.
    fn problem(&self) -> Option<&'static str> {
        let blank = |text: &Option<String>| text.as_deref().is_some_and(|t| t.trim().is_empty());
        if self.path.is_none() && self.where_.is_none() {
            Some("needs a `path` or a `where`")
        } else if blank(&self.path) {
            Some("has a blank `path`")
        } else if blank(&self.where_) {
            Some("has a blank `where`")
        } else if self.reason.trim().is_empty() {
            Some("needs a `reason`")
        } else {
            None
        }
    }
}

/// Read a key that is there: one without a value is a blank text, which the
/// entry is refused for. Taken for a missing key, it would leave an entry that
/// covers more than its author meant.
fn text_if_present<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    text_or_blank(deserializer).map(Some)
}

/// Read a text, and a null as a blank one: a plain `String` would take the
/// spelling of the null (`~`) for the text.
fn text_or_blank<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// Autofix payload — either a whole-document jq transform (`jq`,
/// M10 legacy) or a per-violation [`crate::EditScript`]-emitting jq
/// expression (`ops`, Phase 4 of `add-ir-foundation`).
///
/// At least one of `jq` / `ops` MUST be set. Both unset is a parse
/// error surfaced by the custom [`Deserialize`] impl below; both set is
/// allowed (`ops` wins at runtime, with a `tracing::warn!` log line).
///
/// ## `jq` (legacy, deprecated)
///
/// Whole-document jq transformation: the expression is evaluated
/// against the entire parsed document and must produce **exactly one**
/// output that becomes the post-fix document. Comment preservation is
/// **none** — the re-emit path routes through
/// `Format::write_with_options`, same trade-off as `dq set --jq`.
///
/// ## `ops` (Phase 4, preferred)
///
/// jq expression that returns a JSON Patch array (RFC 6902 subset:
/// `add`, `replace`, `remove`). The patch is applied via
/// [`crate::EditScript::apply`] against the parsed document, preserving
/// comments and surrounding bytes. The expression must produce **exactly
/// one** output (the array). Empty arrays are accepted and treated as
/// a no-op.
///
/// ## Idempotency
///
/// The runtime [`crate::Fixer`] requires that applying the fix twice
/// produces the same result as applying it once. Non-idempotent fixes
/// are a rule-author bug and are skipped at runtime with a
/// `tracing::warn!` log line; the document is restored to its pre-apply
/// state for the offending rule.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleFix {
    /// Legacy whole-document jq transform. **Deprecated** — prefer
    /// [`RuleFix::ops`] for new rules so comments are preserved.
    pub jq: Option<String>,
    /// Phase 4 per-violation patch expression. The jq output must be a
    /// JSON Patch array (RFC 6902 subset: `add` / `replace` / `remove`).
    pub ops: Option<String>,
}

/// Wire-shape for [`RuleFix`]. Mirrors the public struct one-for-one;
/// the manual [`Deserialize`] impl on `RuleFix` deserializes through
/// this and then enforces the at-least-one-of validation.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRuleFix {
    #[serde(default)]
    jq: Option<String>,
    #[serde(default)]
    ops: Option<String>,
}

impl Rule {
    /// Give every finding of the rule this severity. Those of a composite have
    /// that of the rule nested in it, at any depth, or are its
    /// `<id>.parse-failed`. Its `<id>.composite-extract-…` and
    /// `<id>.composite-error` stay errors: they are faults of the rule, not
    /// findings about a file.
    pub fn set_severity(&mut self, severity: Severity) {
        self.severity = severity;
        self.parse_failed_severity = severity;
        if let Check::Composite { nested, .. } = &mut self.check {
            nested.set_severity(severity);
        }
    }

    /// Whether a finding of the rule about a file can have the id `id`. That of
    /// a composite has the id of the innermost rule nested in it, or
    /// `<id>.parse-failed` of the composite or of one nested in it; its own id
    /// is on none.
    #[must_use]
    pub fn reports_as(&self, id: &str) -> bool {
        match &self.check {
            Check::Composite { nested, .. } => {
                id.strip_suffix(".parse-failed") == Some(self.id.as_str()) || nested.reports_as(id)
            }
            _ => self.id == id,
        }
    }

    /// Every `match` the rule is written with: its own or, for one over
    /// several files, that of each source, in their order. Those of a
    /// `nested:` rule are not among them.
    pub(crate) fn matches(&self) -> Vec<&RuleMatch> {
        match &self.check {
            Check::Collect { sources, .. } => sources.values().map(|s| &s.match_).collect(),
            _ => vec![&self.match_],
        }
    }

    /// Check that `match.format` lists a format, but for a rule on text, and
    /// that every name in it is one dq reads — in this rule, in the sources of
    /// one over several files and in the `nested:` rules of a composite. A rule
    /// without a format, or with a name that is none, would never apply to a
    /// file.
    ///
    /// # Errors
    ///
    /// [`ExecError::NoFormat`], or [`ExecError::UnknownFormat`] for the
    /// first unknown name; the outer rule's before a nested one's.
    pub(crate) fn check_formats(&self) -> crate::error::Result<()> {
        for match_ in self.matches() {
            if match_.format.is_empty() && !matches!(self.check, Check::Pattern { .. }) {
                return Err(ExecError::NoFormat {
                    rule_id: self.id.clone(),
                });
            }
            for format in &match_.format {
                if dq_core::by_name(format).is_none() {
                    return Err(ExecError::UnknownFormat {
                        rule_id: self.id.clone(),
                        format: format.clone(),
                        did_you_mean: dq_core::pointer::did_you_mean(format, &format_names()),
                    });
                }
            }
        }
        match &self.check {
            Check::Composite { nested, .. } => nested.check_formats(),
            _ => Ok(()),
        }
    }

    /// Check every entry of `except`, and that no `nested:` rule of a
    /// composite has the key.
    ///
    /// # Errors
    ///
    /// [`ExecError::InvalidExcept`] for the first problem.
    pub(crate) fn check_except(&self) -> crate::error::Result<()> {
        for (index, entry) in self.except.iter().flatten().enumerate() {
            if let Some(problem) = entry.problem() {
                return Err(ExecError::InvalidExcept {
                    rule_id: self.id.clone(),
                    message: format!("except #{} {problem}", index + 1),
                });
            }
        }
        let mut rule = self;
        while let Check::Composite { nested, .. } = &rule.check {
            if nested.except.is_some() {
                return Err(ExecError::InvalidExcept {
                    rule_id: nested.id.clone(),
                    message: "a nested rule takes no `except`: write it in the outer rule"
                        .to_owned(),
                });
            }
            rule = nested;
        }
        Ok(())
    }
}

/// The format names `match.format` takes: those of dq's parsers, as
/// [`dq_core::Format::name`] gives them.
pub(crate) fn format_names() -> Vec<&'static str> {
    dq_core::parsers::registry()
        .iter()
        .map(|format| format.name())
        .collect()
}

impl<'de> Deserialize<'de> for RuleFix {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawRuleFix::deserialize(deserializer)?;
        if raw.jq.is_none() && raw.ops.is_none() {
            return Err(serde::de::Error::custom(
                "fix block requires at least one of `jq` or `ops` to be set",
            ));
        }
        Ok(Self {
            jq: raw.jq,
            ops: raw.ops,
        })
    }
}

/// Applicability filter for a rule.
///
/// `format`, `glob` and `not` accept either a single string (`format: yaml`)
/// or an array (`format: [yaml, json]`).
#[derive(Debug, Clone, Default)]
pub struct RuleMatch {
    /// One or more format names that this rule applies to, as dq's parsers
    /// name themselves ([`dq_core::by_name`]). [`crate::RuleSet`]'s loaders
    /// refuse a name dq does not have, and an empty list. Empty here is a file
    /// of any format and of none: only a rule on text ([`Check::Pattern`]) can
    /// be written so, without the key.
    pub format: Vec<String>,
    /// Optional jq predicate over the parsed document — the rule applies
    /// when this expression evaluates to a truthy value.
    pub filter: Option<String>,
    /// Shell-glob patterns matched against the file's path as the run names
    /// it, a leading `./` of either left out: one of them must match. Without
    /// any the rule takes a file at any path.
    pub glob: Vec<String>,
    /// Patterns as those of `glob`: a file that one of them matches is left
    /// out.
    pub not: Vec<String>,
    /// Whether `*` and `?` in `glob` and `not` stay within a directory, as in
    /// the globs of the command line. Without it they cross a `/`.
    pub segments: bool,
}

/// Wire-shape for [`RuleMatch`]: whether `format` may be missing depends on
/// the `check` of the rule.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, expecting = "a mapping")]
struct RawRuleMatch {
    #[serde(default, deserialize_with = "formats_if_present")]
    format: Option<Vec<String>>,
    #[serde(default)]
    filter: Option<String>,
    #[serde(default, deserialize_with = "glob_if_present")]
    glob: Vec<String>,
    #[serde(default, deserialize_with = "not_if_present")]
    not: Vec<String>,
    #[serde(default)]
    segments: bool,
}

impl RawRuleMatch {
    /// The `match`, `format` being that of one without the key.
    fn with_format(self, format: Vec<String>) -> RuleMatch {
        RuleMatch {
            format: self.format.unwrap_or(format),
            filter: self.filter,
            glob: self.glob,
            not: self.not,
            segments: self.segments,
        }
    }
}

/// What is wrong with a [`RuleMatch`] that has to have a `format`.
pub(crate) const NO_FORMAT: &str = "missing field `format`";

impl<'de> Deserialize<'de> for RuleMatch {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        /// Reads a `match` out of a mapping, so that the error of one without
        /// a `format` has its place.
        struct MatchVisitor;

        impl<'de> Visitor<'de> for MatchVisitor {
            type Value = RuleMatch;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a mapping")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<RuleMatch, A::Error> {
                let mut raw = RawRuleMatch::deserialize(MapAccessDeserializer::new(map))?;
                let format = raw.format.take();
                let format = format.ok_or_else(|| A::Error::custom(NO_FORMAT))?;
                Ok(raw.with_format(format))
            }
        }

        deserializer.deserialize_map(MatchVisitor)
    }
}

impl RuleMatch {
    /// Whether `format` lists the format named `name`, or is not there.
    pub(crate) fn takes_format(&self, name: &str) -> bool {
        self.format.is_empty() || self.format.iter().any(|format| format == name)
    }
}

/// One source of a rule over several files: which documents it reads, and the
/// facts it takes from each.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectSource {
    /// The documents the source reads, as the `match` of an ordinary rule
    /// says which it checks. Renamed from `match` as [`Rule::match_`] is.
    #[serde(rename = "match")]
    pub match_: RuleMatch,
    /// jq expression over the document; every output is one fact.
    #[serde(deserialize_with = "source_jq")]
    pub jq: String,
    /// jq expression over a fact that gives the JSON Pointer of its place in
    /// the document. Without it, or when it gives none that has a position,
    /// the fact stands at the start of the document.
    #[serde(default)]
    pub pointer: Option<String>,
}

/// Read the `jq` of a source: one without a value is missing, as it is in a
/// `check`.
fn source_jq<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Option::deserialize(deserializer)?.ok_or_else(|| D::Error::missing_field("jq"))
}

/// Read `collect`, whose names must differ: of two sources under one name the
/// first would be dropped without a word.
fn collect_sources<'de, D>(
    deserializer: D,
) -> Result<Option<IndexMap<String, CollectSource>>, D::Error>
where
    D: Deserializer<'de>,
{
    struct Sources;

    impl<'de> Visitor<'de> for Sources {
        type Value = IndexMap<String, CollectSource>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a map of sources")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut sources = IndexMap::new();
            while let Some(name) = map.next_key::<String>()? {
                if sources.contains_key(&name) {
                    return Err(A::Error::custom(format!("duplicate source `{name}`")));
                }
                sources.insert(name, map.next_value()?);
            }
            Ok(sources)
        }
    }

    deserializer.deserialize_map(Sources).map(Some)
}

/// The violation finder.
///
/// Phase 3 of `add-validation-and-extended-formats` turned this into a
/// four-variant enum; a rule over several files is the fifth and one on text
/// the sixth. Existing `check: { jq: ..., message: ... }` rules
/// continue to parse — they land in [`Check::Jq`]. The `Schema` /
/// `SchemaFile` variants drive JSON Schema 2020-12 validation; the
/// `Composite` variant is the parser-side stub for cross-format checks
/// (Phase 4 fills in the runtime).
///
/// The custom [`Deserialize`] impl below enforces mutual exclusion at
/// parse time: exactly one of `jq` / `schema` / `schema_file` /
/// `extract+nested` / `collect+jq` / `pattern` MUST be present. Rule authors that
/// mix variants get a [`CheckParseError`] tagged with the offending field names; the
/// loader (`RuleSet::from_str`) maps that to a structured
/// [`crate::error::ExecError`] in a follow-up pass once it has the rule
/// id in hand.
///
/// `PartialEq` is intentionally NOT derived: `Rule` itself has no
/// `PartialEq` impl, and the `serde_json::Value` carried by `Schema`
/// already provides one if a caller ever needs structural comparison.
#[derive(Debug, Clone)]
pub enum Check {
    /// Variant 1: jq-driven check. The `jq` expression emits a stream
    /// of violation values; each one becomes a [`crate::Diagnostic`]
    /// rendered through `message` (mustache-lite templating).
    Jq {
        /// jq expression that emits a stream of violation values.
        jq: String,
        /// Message template — supports `{{ .field }}` substitution from
        /// the violation value.
        message: String,
    },
    /// Variant 2: inline JSON Schema 2020-12 document. `schema` is an
    /// arbitrary YAML/JSON value that compiles into a
    /// `jsonschema::Validator` at `Evaluator::new`.
    Schema {
        /// Inline JSON Schema 2020-12 document, as JSON. A rule loaded
        /// through [`crate::RuleSet::from_str`] holds the schema dq's own
        /// YAML reader read: every number keeps its exact literal
        /// (`18446744073709551616`, `1e400`, `0.10000000000000000001`), and
        /// a NaN or an infinity, which JSON has no number for, stands as
        /// its spelling (`".inf"`), told from that string by `notes`. A
        /// `Rule` deserialized on its own holds what `serde_norway` read,
        /// which rounds a float to an `f64` and reads `1e400` as a string.
        schema: serde_json::Value,
        /// Optional message prefix — when set, prepended to the
        /// auto-generated `keywordLocation`-based message.
        message: Option<String>,
        /// What `schema`'s JSON cannot hold, by place in it: where a NaN or
        /// an infinity stands, and the source text of a limit serde_json
        /// spells otherwise (`1e2`, read as `1e+2`), which a message
        /// quotes. Empty for a `Rule` deserialized on its own; filled by
        /// [`crate::RuleSet::from_str`].
        notes: SchemaNotes,
    },
    /// Variant 3: schema document loaded from a file sibling of the
    /// rule's `.yml` source. The path is resolved relative to the
    /// rule directory; absolute paths and `..` escapes are rejected at
    /// `Evaluator::new`.
    SchemaFile {
        /// Path relative to the rule directory.
        schema_file: Utf8PathBuf,
        /// Optional message prefix — same semantics as
        /// [`Check::Schema::message`].
        message: Option<String>,
    },
    /// Variant 4 (Phase 4 of M11): composite cross-format check.
    /// `extract` returns an array of items the runtime re-parses
    /// according to a per-item `format`; `nested` is recursively
    /// applied to each parsed value.
    ///
    /// Phase 3 ships the parser-side shape only — the evaluator emits a
    /// `tracing::warn!` and returns no diagnostics. The full runtime
    /// (recursion bound, coordinate projection) lands in Phase 4.
    Composite {
        /// jq expression returning an array of `{value, format, anchor}`
        /// items.
        extract: String,
        /// Recursively typed nested rule, applied to each extracted
        /// item.
        nested: Box<Rule>,
        /// Required message template — same `{{ .field }}` semantics
        /// as [`Check::Jq::message`].
        message: String,
    },
    /// A check over several files: every source gathers facts from each
    /// document it matches, and `jq` runs once over all of them. Such a rule
    /// has no `match`, `loc` or `fix`, and is no `nested` rule.
    /// [`crate::RunFacts`] runs it.
    Collect {
        /// The sources by name, in the order of the rule; at least one.
        sources: IndexMap<String, CollectSource>,
        /// jq expression over an object with an array of facts per source,
        /// each `{file, dir, line, col, value}`. Every output is a violation
        /// and stands at its own `file`, `line` and `col`.
        jq: String,
        /// Message template — same `{{ .field }}` semantics as
        /// [`Check::Jq::message`].
        message: String,
    },
    /// A check of the text of a file, line by line, whatever its format: the
    /// file is not parsed. Such a rule has no `match.filter`, `loc` or `fix`,
    /// and is no `nested` rule. [`crate::Evaluator::evaluate_text_reporting`]
    /// runs it.
    Pattern {
        /// Regular expression in the syntax of the `regex` crate. Every match
        /// that is not empty is a violation at its line and column.
        pattern: String,
        /// Turns the check round: one violation at 1:1 for a file in which no
        /// line matches, and none for any other.
        absent: bool,
        /// Keep what matched out of every report: the message and
        /// `except.where` get `***` in its place.
        secret: bool,
        /// Message template — `{{ .match }}` is the text that matched, and
        /// every named group is a field.
        message: String,
    },
}

/// Why a rule with `check.pattern` cannot be one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PatternProblem {
    /// `absent` or `secret` without a `pattern`.
    NoPattern,
    /// `match.format` is an empty list.
    NoFormat,
    /// `match` has a `filter`.
    Filter,
    /// The rule has a `loc`.
    Loc,
    /// The rule has a `fix`.
    Fix,
    /// The rule is the `nested:` one of a composite.
    Nested,
}

impl PatternProblem {
    const ALL: [Self; 6] = [
        Self::NoPattern,
        Self::NoFormat,
        Self::Filter,
        Self::Loc,
        Self::Fix,
        Self::Nested,
    ];

    /// The name of the problem in a [`CheckParseError`] sentinel.
    fn code(self) -> &'static str {
        match self {
            Self::NoPattern => "pattern",
            Self::NoFormat => "format",
            Self::Filter => "filter",
            Self::Loc => "loc",
            Self::Fix => "fix",
            Self::Nested => "nested",
        }
    }

    /// What the rule author reads.
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::NoPattern => "check.absent and check.secret go with a `pattern` only",
            Self::NoFormat => "match.format lists no format: leave it out to take files of any",
            Self::Filter => {
                "a rule with check.pattern takes no `match.filter`: the file is not parsed"
            }
            Self::Loc => {
                "a rule with check.pattern takes no `loc`: a violation stands where the pattern \
                 matches"
            }
            Self::Fix => "a rule with check.pattern takes no `fix`: the file is not parsed",
            Self::Nested => "a nested rule takes no check.pattern: it sees a document, not a text",
        }
    }

    fn to_error<E: serde::de::Error>(self) -> E {
        E::custom(CheckParseError::Pattern(self).to_sentinel())
    }
}

/// Why a rule with `check.collect` cannot be one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CollectProblem {
    /// No `jq` beside it.
    NoJq,
    /// It names no source.
    NoSource,
    /// The rule has a `match`.
    Match,
    /// The rule has a `loc`.
    Loc,
    /// The rule has a `fix`.
    Fix,
    /// The rule is the `nested:` one of a composite.
    Nested,
}

impl CollectProblem {
    const ALL: [Self; 6] = [
        Self::NoJq,
        Self::NoSource,
        Self::Match,
        Self::Loc,
        Self::Fix,
        Self::Nested,
    ];

    /// The name of the problem in a [`CheckParseError`] sentinel.
    fn code(self) -> &'static str {
        match self {
            Self::NoJq => "jq",
            Self::NoSource => "source",
            Self::Match => "match",
            Self::Loc => "loc",
            Self::Fix => "fix",
            Self::Nested => "nested",
        }
    }

    /// What the rule author reads.
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::NoJq => "check.collect needs a `jq` beside it, which checks what was collected",
            Self::NoSource => "check.collect names no source",
            Self::Match => {
                "a rule with check.collect takes no `match`: every source has one of its own"
            }
            Self::Loc => {
                "a rule with check.collect takes no `loc`: a violation stands at its `file`, \
                 `line` and `col`"
            }
            Self::Fix => "a rule with check.collect takes no `fix`: it is about several files",
            Self::Nested => "a nested rule takes no check.collect: it sees one document",
        }
    }

    fn to_error<E: serde::de::Error>(self) -> E {
        E::custom(CheckParseError::Collect(self).to_sentinel())
    }
}

/// Parser-side error variants emitted by `Deserialize for Check`.
///
/// These are converted to [`crate::error::ExecError`] variants by
/// [`RuleSet::from_str`] (which has the rule id in hand) — the
/// [`Deserialize`] impl can't emit those directly because it doesn't
/// know the id. Surfaced as `serde::de::Error::custom` strings prefixed
/// with `dq:check-error:<kind>:<payload>` so the loader can recover the
/// structured information without a fragile string-parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CheckParseError {
    /// More than one of the mutually-exclusive variants is set.
    MutuallyExclusive { present_fields: Vec<String> },
    /// None of the variants is set.
    Missing,
    /// `extract` is set but `nested` is not (or vice versa).
    CompositeIncomplete { missing_field: String },
    /// `collect` is set in a rule that cannot have it as it is.
    Collect(CollectProblem),
    /// `pattern` is set in a rule that cannot have it as it is, or a key that
    /// goes with it is there alone.
    Pattern(PatternProblem),
}

impl CheckParseError {
    /// Sentinel prefix used when round-tripping the error through
    /// `serde::de::Error::custom`. The loader recovers the structured
    /// payload by stripping this prefix.
    pub(crate) const SENTINEL_PREFIX: &'static str = "dq:check-error:";

    /// Encode `self` as a sentinel-prefixed string suitable for
    /// `serde::de::Error::custom`.
    pub(crate) fn to_sentinel(&self) -> String {
        match self {
            Self::MutuallyExclusive { present_fields } => {
                format!(
                    "{}mutually_exclusive:{}",
                    Self::SENTINEL_PREFIX,
                    present_fields.join(",")
                )
            }
            Self::Missing => format!("{}missing", Self::SENTINEL_PREFIX),
            Self::CompositeIncomplete { missing_field } => {
                format!(
                    "{}composite_incomplete:{}",
                    Self::SENTINEL_PREFIX,
                    missing_field
                )
            }
            Self::Collect(problem) => {
                format!("{}collect:{}", Self::SENTINEL_PREFIX, problem.code())
            }
            Self::Pattern(problem) => {
                format!("{}pattern:{}", Self::SENTINEL_PREFIX, problem.code())
            }
        }
    }

    /// Decode a sentinel string produced by [`to_sentinel`].
    ///
    /// Returns `None` when `s` is not a sentinel-prefixed
    /// [`CheckParseError`] payload (the loader then treats the error as
    /// a generic `ExecError::Parse`).
    pub(crate) fn from_sentinel(s: &str) -> Option<Self> {
        let body = s.strip_prefix(Self::SENTINEL_PREFIX)?;
        let (kind, rest) = body.split_once(':').unwrap_or((body, ""));
        match kind {
            "mutually_exclusive" => {
                let present_fields = if rest.is_empty() {
                    Vec::new()
                } else {
                    rest.split(',').map(|s| s.to_owned()).collect()
                };
                Some(Self::MutuallyExclusive { present_fields })
            }
            "missing" => Some(Self::Missing),
            "composite_incomplete" => Some(Self::CompositeIncomplete {
                missing_field: rest.to_owned(),
            }),
            "collect" => CollectProblem::ALL
                .into_iter()
                .find(|problem| problem.code() == rest)
                .map(Self::Collect),
            "pattern" => PatternProblem::ALL
                .into_iter()
                .find(|problem| problem.code() == rest)
                .map(Self::Pattern),
            _ => None,
        }
    }
}

/// Wire-shape for [`Check`]. Every variant-discriminating field is
/// optional so `serde` can surface "0 or many fields present" as a
/// validation error rather than a missing-field error from the variant
/// itself.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCheck {
    #[serde(default, deserialize_with = "collect_sources")]
    collect: Option<IndexMap<String, CollectSource>>,
    #[serde(default)]
    jq: Option<String>,
    #[serde(default)]
    schema: Option<serde_json::Value>,
    #[serde(default)]
    schema_file: Option<Utf8PathBuf>,
    #[serde(default)]
    extract: Option<String>,
    #[serde(default)]
    nested: Option<NestedRule>,
    #[serde(default)]
    pattern: Option<String>,
    #[serde(default)]
    absent: Option<bool>,
    #[serde(default)]
    secret: Option<bool>,
    #[serde(default)]
    message: Option<String>,
}

impl<'de> Deserialize<'de> for Check {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawCheck::deserialize(deserializer)?;

        // Composite is encoded as `extract + nested`. Either one alone
        // is a `CompositeIncomplete` error; both together count as one
        // discriminator slot for mutual-exclusion bookkeeping.
        let composite_incomplete = match (raw.extract.is_some(), raw.nested.is_some()) {
            (true, false) => Some("nested"),
            (false, true) => Some("extract"),
            _ => None,
        };
        if let Some(missing) = composite_incomplete {
            return Err(serde::de::Error::custom(
                CheckParseError::CompositeIncomplete {
                    missing_field: missing.to_owned(),
                }
                .to_sentinel(),
            ));
        }

        // Count the discriminators that ARE set. `extract+nested`
        // counts once.
        let mut present_fields: Vec<String> = Vec::new();
        if raw.collect.is_some() {
            // `jq` is paired with `collect`, as `nested` is with `extract`.
            present_fields.push("collect".to_owned());
        } else if raw.jq.is_some() {
            present_fields.push("jq".to_owned());
        }
        if raw.schema.is_some() {
            present_fields.push("schema".to_owned());
        }
        if raw.schema_file.is_some() {
            present_fields.push("schema_file".to_owned());
        }
        if raw.extract.is_some() {
            // `nested` is paired with `extract` and counted under the
            // same `extract+nested` discriminator slot below.
            present_fields.push("extract".to_owned());
        }
        if raw.pattern.is_some() {
            present_fields.push("pattern".to_owned());
        } else if raw.absent.is_some() || raw.secret.is_some() {
            return Err(PatternProblem::NoPattern.to_error());
        }

        match present_fields.len() {
            0 => Err(serde::de::Error::custom(
                CheckParseError::Missing.to_sentinel(),
            )),
            1 => build_one_variant(raw),
            _ => Err(serde::de::Error::custom(
                CheckParseError::MutuallyExclusive { present_fields }.to_sentinel(),
            )),
        }
    }
}

/// Build the appropriate [`Check`] variant from a [`RawCheck`] that
/// has already passed the "exactly one discriminator" gate.
fn build_one_variant<E: serde::de::Error>(raw: RawCheck) -> Result<Check, E> {
    if let Some(sources) = raw.collect {
        let Some(jq) = raw.jq else {
            return Err(CollectProblem::NoJq.to_error());
        };
        if sources.is_empty() {
            return Err(CollectProblem::NoSource.to_error());
        }
        let message = raw
            .message
            .ok_or_else(|| serde::de::Error::custom("check.collect requires `message`"))?;
        return Ok(Check::Collect {
            sources,
            jq,
            message,
        });
    }
    if let Some(jq) = raw.jq {
        let message = raw
            .message
            .ok_or_else(|| serde::de::Error::custom("check.jq requires `message`"))?;
        return Ok(Check::Jq { jq, message });
    }
    if let Some(schema) = raw.schema {
        return Ok(Check::Schema {
            schema,
            message: raw.message,
            notes: SchemaNotes::default(),
        });
    }
    if let Some(schema_file) = raw.schema_file {
        return Ok(Check::SchemaFile {
            schema_file,
            message: raw.message,
        });
    }
    if let (Some(extract), Some(nested)) = (raw.extract, raw.nested) {
        let message = raw
            .message
            .ok_or_else(|| serde::de::Error::custom("check.extract+nested requires `message`"))?;
        return Ok(Check::Composite {
            extract,
            nested: Box::new(nested.0),
            message,
        });
    }
    if let Some(pattern) = raw.pattern {
        let message = raw
            .message
            .ok_or_else(|| serde::de::Error::custom("check.pattern requires `message`"))?;
        return Ok(Check::Pattern {
            pattern,
            absent: raw.absent.unwrap_or_default(),
            secret: raw.secret.unwrap_or_default(),
            message,
        });
    }
    // The discriminator-counting gate above guarantees this branch is
    // unreachable, but emitting an explicit error keeps the function
    // total without an `unwrap`.
    Err(serde::de::Error::custom(
        "internal: build_one_variant called with no discriminator",
    ))
}

/// Backward-compat alias for the pre-Phase-3 `RuleCheck` struct name.
///
/// External callers that imported `dq_exec::RuleCheck` still see the
/// type, but it now points at the [`Check`] enum. The alias will be
/// removed in a follow-up cleanup once downstream consumers migrate to
/// the new name.
pub type RuleCheck = Check;

/// Optional override for the per-violation diagnostic location.
///
/// All three fields are jq expressions evaluated against the violation value;
/// when set, they replace the default "use the violation node's parser
/// position, falling back to line/col 1" behaviour.
///
/// **Resolution precedence for `line/col`** (per
/// `data-query-exec`'s "Location override via `loc:`" requirement):
/// `pointer` (preferred) → `line` (deprecated, M8 fallback) → intrinsic
/// (line 1, col 1 today). The `pointer` expression must produce a
/// non-empty RFC 6901 string the evaluator looks up in the input `Ir`'s
/// provenance map; on a successful span lookup the diagnostic's `line` and
/// `col` come from the source bytes. `loc.file` is independent of this
/// chain and continues to override the diagnostic's file path.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleLoc {
    /// Optional jq expression producing an RFC 6901 JSON Pointer string.
    /// Preferred over [`RuleLoc::line`]; see the struct-level rustdoc for
    /// the resolution precedence.
    #[serde(default)]
    pub pointer: Option<String>,
    /// Optional jq expression producing the file path.
    #[serde(default)]
    pub file: Option<String>,
    /// Optional jq expression producing the 1-based line number.
    ///
    /// **Deprecated**: prefer [`RuleLoc::pointer`]. Kept for backwards
    /// compatibility with M8-era rules; removal is deferred to a future
    /// change.
    #[serde(default)]
    pub line: Option<String>,
}

/// Read `match.format`, when it is there.
fn formats_if_present<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let expecting = "a string or an array of strings naming a format";
    deserializer.deserialize_any(OneOrMany(expecting)).map(Some)
}

/// [`globs_if_present`] of `match.glob`.
fn glob_if_present<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    globs_if_present(deserializer, "glob")
}

/// [`globs_if_present`] of `match.not`.
fn not_if_present<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    globs_if_present(deserializer, "not")
}

/// Read the globs of `key`. An empty list is an error, as it could mean every
/// file or none; a key without a value is as one that is not there.
///
/// A file may be named `1`, so a whole number or a boolean is a glob too, as
/// in a list. A number with a fraction is one only there: alone it comes
/// without its spelling, and the glob `1.10` must not become `1.1`, which
/// silently takes no file.
fn globs_if_present<'de, D>(deserializer: D, key: &'static str) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    /// The key they are of.
    struct Globs(&'static str);

    impl<'de> Visitor<'de> for Globs {
        type Value = Vec<String>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a glob or an array of globs")
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }

        fn visit_str<E>(self, glob: &str) -> Result<Self::Value, E> {
            Ok(vec![glob.to_owned()])
        }

        fn visit_bool<E>(self, glob: bool) -> Result<Self::Value, E> {
            Ok(vec![glob.to_string()])
        }

        fn visit_u64<E>(self, glob: u64) -> Result<Self::Value, E> {
            Ok(vec![glob.to_string()])
        }

        fn visit_i64<E>(self, glob: i64) -> Result<Self::Value, E> {
            Ok(vec![glob.to_string()])
        }

        fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
            let key = self.0;
            Err(E::custom(format!(
                "`{key}` is a number with a fraction or an exponent: put it in quotes"
            )))
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let key = self.0;
            let mut globs = Vec::new();
            // As a `String` a null would be the glob `null`.
            while let Some(glob) = seq.next_element::<Option<String>>()? {
                let glob = glob.ok_or_else(|| {
                    A::Error::custom(format!("`{key}` lists a null, which is no glob"))
                })?;
                globs.push(glob);
            }
            if globs.is_empty() {
                return Err(A::Error::custom(format!("`{key}` lists no glob")));
            }
            Ok(globs)
        }
    }

    deserializer.deserialize_any(Globs(key))
}

/// Reads a string or an array of strings; holds what an error says was
/// expected.
///
/// `serde_norway`'s native enum deserializer can't cleanly express
/// "string-or-list" in a single field, so we hand-roll a `Visitor` that
/// accepts both shapes.
struct OneOrMany(&'static str);

impl<'de> Visitor<'de> for OneOrMany {
    type Value = Vec<String>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(vec![value.to_owned()])
    }

    fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
        Ok(vec![value])
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut texts = Vec::new();
        while let Some(text) = seq.next_element()? {
            texts.push(text);
        }
        Ok(texts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// A minimal valid rule that every test starts from. Each test mutates
    /// one field to exercise its specific failure mode.
    const MINIMAL_RULE: &str = r#"
id: k8s.no-latest-tag
description: |
  Detects Kubernetes containers with the :latest tag.
severity: error
match:
  format: yaml
check:
  jq: '.spec.template.spec.containers[]? | select(.image | test(":latest$"))'
  message: "Container '{{ .name }}' uses :latest tag"
"#;

    fn parse(yaml: &str) -> Rule {
        serde_norway::from_str(yaml)
            .unwrap_or_else(|err| panic!("parse failed: {err}\n----\n{yaml}"))
    }

    #[test]
    fn a_glob_alone_is_what_it_is_in_a_list() {
        let read =
            |keys: &str| serde_norway::from_str::<RuleMatch>(&format!("{{format: yaml, {keys}}}"));
        for (glob, text) in [
            ("a", "a"),
            ("1", "1"),
            ("-1", "-1"),
            ("007", "007"),
            ("true", "true"),
            ("'1.10'", "1.10"),
            ("'null'", "null"),
        ] {
            for keys in [format!("glob: {glob}"), format!("glob: [{glob}]")] {
                assert_eq!(read(&keys).expect(&keys).glob, [text], "{keys}");
            }
        }
        assert_eq!(read("glob: [1.10]").expect("a list").glob, ["1.10"]);
        for absent in ["glob: ", "glob: null", "glob: ~"] {
            assert!(read(absent).expect(absent).glob.is_empty(), "{absent}");
        }
        for (keys, problem) in [
            ("glob: 1.10", "`glob` is a number with a fraction"),
            ("glob: [a, null]", "`glob` lists a null"),
            ("not: [~]", "`not` lists a null"),
            ("not: []", "`not` lists no glob"),
            ("not: {a: 1}", "expected a glob or an array of globs"),
        ] {
            let err = read(keys).expect_err(keys).to_string();
            assert!(err.contains(problem), "{keys}: {err}");
        }
    }

    #[test]
    fn a_severity_set_reaches_every_rule_nested_in_a_composite() {
        let leaf = "{id: t.leaf, description: d, severity: error, match: {format: json}, \
                    check: {jq: ., message: m}}";
        let composite = |id: &str, nested: &str| {
            format!(
                "{{id: {id}, description: d, severity: info, match: {{format: yaml}}, \
                 check: {{extract: ., message: m, nested: {nested}}}}}"
            )
        };
        let mut rule = parse(&composite("t.outer", &composite("t.middle", leaf)));
        assert_eq!(rule.parse_failed_severity, Severity::Error);

        rule.set_severity(Severity::Warn);

        let mut rule = &rule;
        for id in ["t.outer", "t.middle", "t.leaf"] {
            assert_eq!(rule.id, id);
            assert_eq!(rule.severity, Severity::Warn, "{id}");
            assert_eq!(rule.parse_failed_severity, Severity::Warn, "{id}");
            if let Check::Composite { nested, .. } = &rule.check {
                rule = nested;
            }
        }
    }

    fn parse_err(yaml: &str) -> serde_norway::Error {
        serde_norway::from_str::<Rule>(yaml).expect_err("expected parse failure")
    }

    /// Extract a [`CheckParseError`] from a serde error message that
    /// embeds a sentinel string. Returns `None` if the error is not
    /// sentinel-encoded (i.e. it's a regular YAML / serde error).
    fn check_parse_error_from(err: &serde_norway::Error) -> Option<CheckParseError> {
        let formatted = format!("{err}");
        // The formatted error usually wraps the custom message in extra
        // context; scan for the sentinel prefix anywhere in the string.
        let idx = formatted.find(CheckParseError::SENTINEL_PREFIX)?;
        let tail = &formatted[idx..];
        // The sentinel runs until the next whitespace or `\n` (serde
        // appends source-position info on a separate line).
        let end = tail.find(['\n', ' ']).unwrap_or(tail.len());
        CheckParseError::from_sentinel(&tail[..end])
    }

    #[test]
    fn parses_minimal_rule_into_check_jq_variant() {
        let rule = parse(MINIMAL_RULE);
        assert_eq!(rule.id, "k8s.no-latest-tag");
        assert_eq!(rule.severity, Severity::Error);
        match &rule.check {
            Check::Jq { jq, message } => {
                assert!(jq.contains(":latest"));
                assert!(message.contains("uses :latest tag"));
            }
            other => panic!("expected Check::Jq, got {other:?}"),
        }
        assert!(rule.fix.is_none());
    }

    #[test]
    fn rejects_unknown_top_level_field() {
        let yaml = format!("{MINIMAL_RULE}custom_top_level: nope\n");
        let err = parse_err(&yaml);
        let formatted = format!("{err}");
        assert!(
            formatted.contains("custom_top_level") || formatted.contains("unknown"),
            "expected error to mention the offending field, got: {formatted}",
        );
    }

    #[test]
    fn rejects_unknown_field_in_match() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
  bogus: 1
check:
  jq: '.'
  message: m
"#;
        let err = parse_err(yaml);
        let formatted = format!("{err}");
        assert!(
            formatted.contains("bogus") || formatted.contains("unknown"),
            "expected error to mention the offending field, got: {formatted}",
        );
    }

    #[test]
    fn rejects_unknown_field_in_check() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
check:
  jq: '.'
  message: m
  side_effects: yes
"#;
        let err = parse_err(yaml);
        let formatted = format!("{err}");
        assert!(
            formatted.contains("side_effects") || formatted.contains("unknown"),
            "expected error to mention the offending field, got: {formatted}",
        );
    }

    #[test]
    fn rejects_unknown_field_in_loc() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
check:
  jq: '.'
  message: m
loc:
  file: '.path'
  weird: 1
"#;
        let err = parse_err(yaml);
        let formatted = format!("{err}");
        assert!(
            formatted.contains("weird") || formatted.contains("unknown"),
            "expected error to mention the offending field, got: {formatted}",
        );
    }

    #[test]
    fn accepts_format_as_array() {
        let yaml = r#"
id: a.b
description: x
severity: warn
match:
  format: [yaml, json]
check:
  jq: '.'
  message: m
"#;
        let rule = parse(yaml);
        assert_eq!(
            rule.match_.format,
            vec!["yaml".to_owned(), "json".to_owned()],
        );
    }

    #[test]
    fn rejects_rule_missing_id() {
        let yaml = r#"
description: x
severity: error
match:
  format: yaml
check:
  jq: '.'
  message: m
"#;
        parse_err(yaml);
    }

    #[test]
    fn rejects_rule_missing_check() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
"#;
        parse_err(yaml);
    }

    // -- Check enum variant parsing -------------------------------------

    #[test]
    fn parses_check_schema_inline() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
check:
  schema:
    type: object
    required: [name]
"#;
        let rule = parse(yaml);
        match rule.check {
            Check::Schema {
                schema, message, ..
            } => {
                assert!(message.is_none());
                let mapping = schema.as_object().expect("schema is a mapping");
                assert!(mapping.contains_key("type"));
                assert!(mapping.contains_key("required"));
            }
            other => panic!("expected Check::Schema, got {other:?}"),
        }
    }

    #[test]
    fn parses_check_schema_with_message_prefix() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
check:
  schema:
    type: object
  message: "shape mismatch: "
"#;
        let rule = parse(yaml);
        match rule.check {
            Check::Schema { message, .. } => {
                assert_eq!(message.as_deref(), Some("shape mismatch: "));
            }
            other => panic!("expected Check::Schema, got {other:?}"),
        }
    }

    #[test]
    fn parses_check_schema_file() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
check:
  schema_file: ./shape.schema.json
"#;
        let rule = parse(yaml);
        match rule.check {
            Check::SchemaFile {
                schema_file,
                message,
            } => {
                assert_eq!(schema_file, Utf8PathBuf::from("./shape.schema.json"));
                assert!(message.is_none());
            }
            other => panic!("expected Check::SchemaFile, got {other:?}"),
        }
    }

    #[test]
    fn parses_check_composite_stub() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: markdown
check:
  extract: '.. | objects | select(.type == "code")'
  nested:
    id: a.b.inner
    description: inner
    severity: error
    match:
      format: yaml
    check:
      jq: '.'
      message: 'm'
  message: "outer fail"
"#;
        let rule = parse(yaml);
        match rule.check {
            Check::Composite {
                extract,
                nested,
                message,
            } => {
                assert!(extract.contains("type"));
                assert_eq!(nested.id, "a.b.inner");
                assert_eq!(message, "outer fail");
            }
            other => panic!("expected Check::Composite, got {other:?}"),
        }
    }

    // -- Mutual-exclusion error cases -----------------------------------

    #[test]
    fn rejects_check_jq_plus_schema() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
check:
  jq: '.'
  message: m
  schema:
    type: object
"#;
        let err = parse_err(yaml);
        let kind = check_parse_error_from(&err)
            .unwrap_or_else(|| panic!("expected sentinel CheckParseError, got: {err}"));
        match kind {
            CheckParseError::MutuallyExclusive { present_fields } => {
                assert!(present_fields.contains(&"jq".to_owned()));
                assert!(present_fields.contains(&"schema".to_owned()));
            }
            other => panic!("expected MutuallyExclusive, got {other:?}"),
        }
    }

    #[test]
    fn rejects_check_schema_plus_schema_file() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
check:
  schema:
    type: object
  schema_file: ./x.json
"#;
        let err = parse_err(yaml);
        let kind = check_parse_error_from(&err)
            .unwrap_or_else(|| panic!("expected sentinel CheckParseError, got: {err}"));
        match kind {
            CheckParseError::MutuallyExclusive { present_fields } => {
                assert!(present_fields.contains(&"schema".to_owned()));
                assert!(present_fields.contains(&"schema_file".to_owned()));
            }
            other => panic!("expected MutuallyExclusive, got {other:?}"),
        }
    }

    #[test]
    fn rejects_check_jq_plus_extract() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
check:
  jq: '.'
  message: m
  extract: '.'
  nested:
    id: a.b.inner
    description: i
    severity: warn
    match:
      format: yaml
    check:
      jq: '.'
      message: m2
"#;
        let err = parse_err(yaml);
        let kind = check_parse_error_from(&err)
            .unwrap_or_else(|| panic!("expected sentinel CheckParseError, got: {err}"));
        match kind {
            CheckParseError::MutuallyExclusive { present_fields } => {
                assert!(present_fields.contains(&"jq".to_owned()));
                assert!(present_fields.contains(&"extract".to_owned()));
            }
            other => panic!("expected MutuallyExclusive, got {other:?}"),
        }
    }

    #[test]
    fn rejects_all_four_variants_present() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
check:
  jq: '.'
  message: m
  schema: {type: object}
  schema_file: ./x.json
  extract: '.'
  nested:
    id: a.b.inner
    description: i
    severity: warn
    match:
      format: yaml
    check:
      jq: '.'
      message: m
"#;
        let err = parse_err(yaml);
        let kind = check_parse_error_from(&err)
            .unwrap_or_else(|| panic!("expected sentinel CheckParseError, got: {err}"));
        match kind {
            CheckParseError::MutuallyExclusive { present_fields } => {
                assert!(present_fields.contains(&"jq".to_owned()));
                assert!(present_fields.contains(&"schema".to_owned()));
                assert!(present_fields.contains(&"schema_file".to_owned()));
                assert!(present_fields.contains(&"extract".to_owned()));
            }
            other => panic!("expected MutuallyExclusive, got {other:?}"),
        }
    }

    #[test]
    fn rejects_empty_check_block() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
check: {}
"#;
        let err = parse_err(yaml);
        let kind = check_parse_error_from(&err)
            .unwrap_or_else(|| panic!("expected sentinel CheckParseError, got: {err}"));
        assert!(matches!(kind, CheckParseError::Missing));
    }

    #[test]
    fn rejects_extract_without_nested() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
check:
  extract: '.'
  message: m
"#;
        let err = parse_err(yaml);
        let kind = check_parse_error_from(&err)
            .unwrap_or_else(|| panic!("expected sentinel CheckParseError, got: {err}"));
        match kind {
            CheckParseError::CompositeIncomplete { missing_field } => {
                assert_eq!(missing_field, "nested");
            }
            other => panic!("expected CompositeIncomplete, got {other:?}"),
        }
    }

    #[test]
    fn rejects_nested_without_extract() {
        let yaml = r#"
id: a.b
description: x
severity: error
match:
  format: yaml
check:
  nested:
    id: a.b.inner
    description: i
    severity: warn
    match:
      format: yaml
    check:
      jq: '.'
      message: m2
  message: m
"#;
        let err = parse_err(yaml);
        let kind = check_parse_error_from(&err)
            .unwrap_or_else(|| panic!("expected sentinel CheckParseError, got: {err}"));
        match kind {
            CheckParseError::CompositeIncomplete { missing_field } => {
                assert_eq!(missing_field, "extract");
            }
            other => panic!("expected CompositeIncomplete, got {other:?}"),
        }
    }

    // -- Existing fix / loc tests -- migrated to the Check enum shape ---

    #[test]
    fn parses_fix_jq_field() {
        let yaml = r#"
id: a.b
description: x
severity: warn
match:
  format: yaml
check:
  jq: '.'
  message: m
fix:
  jq: '.fixed = true'
"#;
        let rule = parse(yaml);
        let fix = rule.fix.expect("fix should parse");
        assert_eq!(fix.jq.as_deref(), Some(".fixed = true"));
        assert!(fix.ops.is_none());
    }

    #[test]
    fn parses_fix_ops_field() {
        let yaml = r#"
id: a.b
description: x
severity: warn
match:
  format: yaml
check:
  jq: '.'
  message: m
fix:
  ops: '[{"op":"replace","path":"/x","value":1}]'
"#;
        let rule = parse(yaml);
        let fix = rule.fix.expect("fix should parse");
        assert!(fix.jq.is_none());
        assert_eq!(
            fix.ops.as_deref(),
            Some(r#"[{"op":"replace","path":"/x","value":1}]"#)
        );
    }

    #[test]
    fn parses_fix_with_both_jq_and_ops() {
        let yaml = r#"
id: a.b
description: x
severity: warn
match:
  format: yaml
check:
  jq: '.'
  message: m
fix:
  jq: 'A'
  ops: 'B'
"#;
        let rule = parse(yaml);
        let fix = rule.fix.expect("fix should parse");
        assert_eq!(fix.jq.as_deref(), Some("A"));
        assert_eq!(fix.ops.as_deref(), Some("B"));
    }

    #[test]
    fn rejects_unknown_field_in_fix() {
        let yaml = r#"
id: a.b
description: x
severity: warn
match:
  format: yaml
check:
  jq: '.'
  message: m
fix:
  jq: '.'
  kind: replace
"#;
        let err = parse_err(yaml);
        let formatted = format!("{err}");
        assert!(
            formatted.contains("kind") || formatted.contains("unknown"),
            "expected error to mention the offending field, got: {formatted}",
        );
    }

    #[test]
    fn rejects_fix_missing_jq_and_ops() {
        let yaml = r#"
id: a.b
description: x
severity: warn
match:
  format: yaml
check:
  jq: '.'
  message: m
fix: {}
"#;
        let err = parse_err(yaml);
        let formatted = format!("{err}");
        assert!(
            formatted.contains("jq") && formatted.contains("ops"),
            "expected error to mention both `jq` and `ops`, got: {formatted}",
        );
    }

    #[test]
    fn parses_full_rule_with_loc_and_references() {
        let yaml = r#"
id: k8s.no-latest-tag
description: |
  Detects Kubernetes containers with the :latest tag.
severity: error
match:
  format: yaml
  filter: '.kind == "Deployment"'
  glob: '**/*.yaml'
check:
  jq: '.spec.template.spec.containers[]?'
  message: "Container '{{ .name }}'"
references:
  - https://kubernetes.io/docs/concepts/containers/images/
loc:
  file: '.path'
  line: '.position.line'
"#;
        let rule = parse(yaml);
        assert_eq!(rule.references.len(), 1);
        let loc = rule.loc.as_ref().expect("loc should parse");
        assert_eq!(loc.file.as_deref(), Some(".path"));
        assert_eq!(loc.line.as_deref(), Some(".position.line"));
        assert_eq!(
            rule.match_.filter.as_deref(),
            Some(".kind == \"Deployment\"")
        );
        assert_eq!(rule.match_.glob, ["**/*.yaml"]);
    }

    // -- Sentinel encode / decode round-trip ----------------------------

    #[test]
    fn check_parse_error_sentinel_round_trip() {
        let inputs = [
            CheckParseError::Missing,
            CheckParseError::Collect(CollectProblem::NoJq),
            CheckParseError::Collect(CollectProblem::NoSource),
            CheckParseError::Collect(CollectProblem::Match),
            CheckParseError::Collect(CollectProblem::Loc),
            CheckParseError::Collect(CollectProblem::Fix),
            CheckParseError::Collect(CollectProblem::Nested),
            CheckParseError::MutuallyExclusive {
                present_fields: vec!["jq".to_owned(), "schema".to_owned()],
            },
            CheckParseError::CompositeIncomplete {
                missing_field: "nested".to_owned(),
            },
        ];
        let patterns = PatternProblem::ALL.map(CheckParseError::Pattern);
        for input in inputs.iter().chain(&patterns) {
            let encoded = input.to_sentinel();
            let decoded = CheckParseError::from_sentinel(&encoded)
                .unwrap_or_else(|| panic!("decode failed for {encoded}"));
            assert_eq!(&decoded, input);
        }
    }

    #[test]
    fn check_parse_error_sentinel_rejects_non_sentinel_strings() {
        assert!(CheckParseError::from_sentinel("plain serde error").is_none());
        assert!(CheckParseError::from_sentinel("dq:other-error:foo").is_none());
        assert!(CheckParseError::from_sentinel("dq:check-error:bogus_kind").is_none());
    }

    #[test]
    fn a_composite_reports_as_its_innermost_rule_and_its_failures() {
        let leaf = "{id: a.leaf, description: d, severity: error, match: {format: json}, \
                    check: {jq: ., message: m}}";
        let around = |id: &str, nested: &str| {
            format!(
                "{{id: {id}, description: d, severity: error, match: {{format: yaml}}, \
                 check: {{extract: ., message: m, nested: {nested}}}}}"
            )
        };
        let text = around("a.outer", &around("a.inner", leaf));
        let outer: Rule = serde_norway::from_str(&text).expect("rule");
        for id in ["a.leaf", "a.outer.parse-failed", "a.inner.parse-failed"] {
            assert!(outer.reports_as(id), "{id}");
        }
        for id in ["a.outer", "a.inner", "a.leaf.parse-failed", "a.outer.x"] {
            assert!(!outer.reports_as(id), "{id}");
        }
        let leaf: Rule = serde_norway::from_str(leaf).expect("rule");
        assert!(leaf.reports_as("a.leaf") && !leaf.reports_as("a.leaf.parse-failed"));
    }
}
