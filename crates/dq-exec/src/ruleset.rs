//! Multi-rule containers and the three loaders.
//!
//! `RuleSet` is "a vector of `Rule`s with provenance" — the `source` field
//! tells `dq explain` and the loader's de-duplication step where the rules
//! came from. Three loaders cover the inputs the CLI needs:
//!
//! - [`RuleSet::from_str`] — inline YAML (a rule, a list of rules, or a
//!   `---`-separated stream of either).
//! - [`RuleSet::from_path`] — single file or directory tree (`.yml` / `.yaml`,
//!   excluding `*.test.yml` / `*.test.yaml` fixtures).
//! - [`RuleSet::from_std`] — `@std/<name>` namespace lookup (M8 stub; the
//!   real `dq-lint` wiring lands in §4.4 of `add-exec-engine/tasks.md`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use camino::{Utf8Path, Utf8PathBuf};
use serde::Deserialize;
use serde::de::{Deserializer as _, Error as _, IgnoredAny, SeqAccess, Visitor};
use serde_norway::Value as YamlValue;

use crate::error::{ExecError, Result};
use crate::rule::{Check, CheckParseError, NO_FORMAT, Rule, RuleMatch};
use crate::rule_dir::{self, WalkedFile};
use crate::schema_check::resolve_schema_file_path;

/// Provenance marker for a [`RuleSet`].
///
/// Recorded at construction time so the loader's de-duplication step and
/// the CLI's `rules list` / `dq explain` output can attribute each rule
/// back to its origin.
#[derive(Debug, Clone)]
pub enum RuleSource {
    /// Embedded standard ruleset — the `&'static str` is the namespace
    /// name (`"k8s"`, `"dockerfile"`, …) without the `@std/` prefix.
    Std(&'static str),
    /// A rule file or directory on disk.
    Local(Utf8PathBuf),
    /// Inline YAML supplied via `--inline` or a CLI argument.
    Inline,
}

/// A vector of rules with a [`RuleSource`] provenance tag.
///
/// `RuleSet` does no jq compilation by itself — that's the evaluator's
/// job. Construction is cheap enough that the loader can throw away
/// candidates that don't apply to the current run.
#[derive(Debug, Clone)]
pub struct RuleSet {
    /// Where the rules came from.
    pub source: RuleSource,
    /// Parsed rules, in source order.
    pub rules: Vec<Rule>,
}

impl RuleSet {
    /// Parse `yaml`: a document, or a `---`-separated stream of them, each
    /// a rule or a list of rules.
    ///
    /// The rules of a list load as if each were a document of its own, and
    /// an error counts a rule over the whole text. The resulting `RuleSet`
    /// records `source` verbatim (callers usually pass [`RuleSource::Inline`]
    /// or [`RuleSource::Std`]).
    ///
    /// ## Sentinel-recovered structured errors (M11 Phase 3)
    ///
    /// `Deserialize for Check` cannot construct
    /// [`ExecError::CheckMutuallyExclusive`] / [`ExecError::CheckMissing`]
    /// / [`ExecError::CompositeIncomplete`] directly because those need
    /// the rule id and the `Deserialize` impl runs while the id is still
    /// being parsed. Instead, the impl encodes the structured payload
    /// into a sentinel string and emits it through
    /// `serde::de::Error::custom`. This loader runs the typed
    /// deserialize first; on a sentinel-encoded failure it re-parses
    /// the same document as a [`YamlValue`] (which allows it to recover
    /// the rule id) and maps the error to the matching [`ExecError`]
    /// variant. Non-sentinel errors fall through to [`ExecError::Parse`]
    /// unchanged.
    ///
    /// A [`RuleSource::Local`] is the file `yaml` was read from: each rule has
    /// it as its [`Rule::file`], and an error names it.
    ///
    /// # Errors
    ///
    /// Each in an [`ExecError::InRuleFile`] for a [`RuleSource::Local`]:
    ///
    /// - The errors above for a document that is not a rule or a list of
    ///   rules, and for an empty list.
    /// - [`ExecError::NoFormat`] for an empty `match.format`, and
    ///   [`ExecError::UnknownFormat`] for a name in it dq has no format of,
    ///   in a rule, in a source of it or in a rule nested in it.
    /// - [`ExecError::InvalidCollect`] for `check.collect` without a `jq` or a
    ///   source, in a nested rule, or in one with a `match`, `loc` or `fix`.
    /// - [`ExecError::InvalidPattern`] for `check.pattern` in a nested rule or
    ///   in one with a `match.filter`, `loc` or `fix`, and for `absent` or
    ///   `secret` without it.
    /// - [`ExecError::InvalidExcept`] for an `except` entry that has no
    ///   `reason`, or neither `path` nor `where`, and for `except` in a
    ///   nested rule.
    pub fn from_str(yaml: &str, source: RuleSource) -> Result<Self> {
        let file = match &source {
            // `./b.yml` and `b.yml` are one file, and have one name.
            RuleSource::Local(file) => Some(file.strip_prefix(".").unwrap_or(file).to_path_buf()),
            RuleSource::Std(_) | RuleSource::Inline => None,
        };
        let mut rules = parse_rules(yaml).map_err(|err| err.in_rule_file(file.as_deref()))?;
        for rule in &mut rules {
            rule.file.clone_from(&file);
        }
        let mut set = Self { source, rules };
        if let RuleSource::Local(file) = &set.source {
            let dir = directory_of(file);
            set.look_for_schemas_in(&dir);
        }
        Ok(set)
    }

    /// Load rules from a file or a directory tree.
    ///
    /// Behaviour:
    ///
    /// - When `path` is a file: parse it as a rule (or a list or a stream of rules).
    /// - When `path` is a directory: walk recursively, links followed
    ///   ([`rule_dir::files_under`]), picking up every `.yml` / `.yaml`
    ///   file (in any case) that is no `*.test.yml` / `*.test.yaml`
    ///   fixture. Each file is parsed independently and the rules are
    ///   concatenated, in name order. A file that several links lead to is
    ///   loaded once, under the first path that reaches it.
    ///
    /// # Errors
    ///
    /// - [`ExecError::Io`] for what cannot be read, for a link in the
    ///   directory that leads nowhere, and for a FIFO, socket or device named
    ///   as a rule file or a fixture.
    /// - The errors of [`RuleSet::from_str`] for a file that does not load.
    pub fn from_path(path: &Utf8Path) -> Result<Self> {
        let metadata = std::fs::metadata(path).map_err(|err| ExecError::Io {
            path: path.to_path_buf(),
            source: err,
        })?;

        if metadata.is_file() {
            return Self::from_file(path, path.as_std_path());
        }

        let files = rule_dir::files_under(path, rule_dir::DanglingLinks::Refuse)?;
        Self::from_walk(path, &files)
    }

    /// Load the rule files among `files`, which
    /// [`files_under`](rule_dir::files_under) found in the directory `path`:
    /// what [`RuleSet::from_path`] does on it.
    ///
    /// # Errors
    ///
    /// Those of [`RuleSet::from_path`] for a directory.
    pub fn from_walk(path: &Utf8Path, files: &[WalkedFile]) -> Result<Self> {
        let mut rules = Vec::new();
        // Collect first, then parse, so the loader's de-duplication step
        // sees a deterministic order.
        let mut entries: Vec<(Utf8PathBuf, &Path)> = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        for file in files {
            let utf8 = Utf8PathBuf::from_path_buf(file.path.clone()).map_err(|entry| {
                // A non-UTF-8 path under a rules directory is an
                // operational anomaly — surface it through the existing
                // Io variant so the user sees the offending path.
                ExecError::Io {
                    path: path.to_path_buf(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("non-UTF-8 path in rules directory: {entry:?}"),
                    ),
                }
            })?;
            // A rule file two links lead to is one rule file.
            if rule_dir::is_rule_file(&utf8) && seen.insert(file.real()?) {
                entries.push((utf8, &file.location));
            }
        }

        for (entry, location) in &entries {
            rules.extend(Self::from_file(entry, location)?.rules);
        }

        Ok(Self {
            source: RuleSource::Local(path.to_path_buf()),
            rules,
        })
    }

    /// The files the `check.schema_file` of the rules name, those of nested
    /// rules too, there or not. None for rules that are not on the disk.
    pub fn schema_files(&self) -> Vec<Utf8PathBuf> {
        let named = self.rules.iter().filter_map(schema_named_by);
        named.map(|(_, dir, name)| dir.join(name)).collect()
    }

    /// The files of [`RuleSet::schema_files`], each found on the disk as when
    /// its rule is compiled.
    ///
    /// # Errors
    ///
    /// [`ExecError::Io`] for one that is not there, and
    /// [`ExecError::SchemaFileAbsolutePath`] or
    /// [`ExecError::SchemaFileEscapesRuleDir`] for one a rule may not name, in
    /// an [`ExecError::InRuleFile`].
    pub fn find_schema_files(&self) -> Result<Vec<FoundSchema>> {
        let mut found = Vec::new();
        for rule in &self.rules {
            let (Some((named_by, dir, name)), Some(rule_file)) =
                (schema_named_by(rule), &rule.file)
            else {
                continue;
            };
            let real = resolve_schema_file_path(&named_by.id, name, Some(dir))
                .map_err(|err| err.in_rule_file(Some(rule_file)))?;
            found.push(FoundSchema {
                rule_file: rule_file.clone(),
                name: name.to_path_buf(),
                path: dir.join(name),
                real,
            });
        }
        Ok(found)
    }

    /// Make `dir` the [`Rule::schema_dir`] of every rule, nested ones too.
    fn look_for_schemas_in(&mut self, dir: &Utf8Path) {
        for mut rule in &mut self.rules {
            rule.schema_dir = Some(dir.to_path_buf());
            while let Check::Composite { nested, .. } = &mut rule.check {
                rule = nested;
                rule.schema_dir = Some(dir.to_path_buf());
            }
        }
    }

    /// Load the rule file at `location`, which the caller calls `path`: a walk
    /// finds a file under a name that may go by way of more links than a system
    /// follows. A `schema_file` is looked up at `location`; one that is not
    /// UTF-8 is no base for it, and the directory of `path` is.
    ///
    /// # Errors
    ///
    /// [`ExecError::Io`] on `path` when it cannot be read, and the errors of
    /// [`RuleSet::from_str`].
    pub(crate) fn from_file(path: &Utf8Path, location: &Path) -> Result<Self> {
        let yaml = std::fs::read_to_string(location).map_err(|source| ExecError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let mut set = Self::from_str(&yaml, RuleSource::Local(path.to_path_buf()))?;
        if let Some(location) = Utf8Path::from_path(location) {
            set.look_for_schemas_in(&directory_of(location));
        }
        Ok(set)
    }

    /// Resolve `name` against the embedded `@std/<name>` ruleset table.
    ///
    /// Looks up the namespace in the `dq-lint` crate's embedding table.
    /// On unknown namespaces, returns [`ExecError::UnknownRule`] with an
    /// empty `did_you_mean` (the loader attaches typo suggestions because
    /// it owns the candidate set).
    ///
    /// The `&'static str` for [`RuleSource::Std`] is recovered by finding
    /// the matching entry in `dq_lint::list_std_rulesets()` — that slice
    /// already holds `'static` references, so no allocation or
    /// `Box::leak` is required.
    pub fn from_std(name: &str) -> Result<Self> {
        let static_name: &'static str = dq_lint::list_std_rulesets()
            .iter()
            .find(|n| **n == name)
            .copied()
            .ok_or_else(|| ExecError::UnknownRule {
                id: format!("@std/{name}"),
                did_you_mean: Vec::new(),
            })?;
        let yaml =
            dq_lint::std_ruleset(static_name).expect("namespace verified by list_std_rulesets");
        Self::from_str(yaml, RuleSource::Std(static_name))
    }
}

/// A schema file a rule names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundSchema {
    /// The [`Rule::file`] of the rule, or of the composite it is nested in.
    pub rule_file: Utf8PathBuf,
    /// Its `check.schema_file`: the path from the rule file's directory.
    pub name: Utf8PathBuf,
    /// Where that leads, links as they are.
    pub path: Utf8PathBuf,
    /// The file itself, by an absolute path without a link.
    pub real: Utf8PathBuf,
}

/// The rule that has a `check.schema_file`, `rule` or the innermost nested in
/// it, with the directory it is looked up in and its path from there.
fn schema_named_by(mut rule: &Rule) -> Option<(&Rule, &Utf8Path, &Utf8Path)> {
    while let Check::Composite { nested, .. } = &rule.check {
        rule = nested;
    }
    match (&rule.check, &rule.schema_dir) {
        (Check::SchemaFile { schema_file, .. }, Some(dir)) => Some((rule, dir, schema_file)),
        _ => None,
    }
}

/// The directory `file` is in. That of a bare `rule.yml` is the current one:
/// its parent `""` names none.
fn directory_of(file: &Utf8Path) -> Utf8PathBuf {
    let parent = file.parent().filter(|dir| !dir.as_str().is_empty());
    parent.map_or_else(|| Utf8PathBuf::from("."), Utf8Path::to_path_buf)
}

/// The rules of `yaml`, as [`RuleSet::from_str`] reads them.
///
/// # Errors
///
/// Those of [`RuleSet::from_str`], with no file.
fn parse_rules(yaml: &str) -> Result<Vec<Rule>> {
    let mut rules = Vec::new();
    // A document's deserializer can be read only once, so one that is no
    // rule is read as a list from a second walk, which goes on from the
    // last such document. It parses nothing until it is asked.
    let mut second_walk = serde_norway::Deserializer::from_str(yaml);
    let mut walked = 0;
    for (document, de) in serde_norway::Deserializer::from_str(yaml).enumerate() {
        let first = rules.len();
        let mut item = None;
        let mut failure = None;
        match Rule::deserialize(de) {
            Ok(rule) => rules.push(rule),
            Err(not_a_rule) => {
                let mut list = RuleList::default();
                let read = second_walk
                    .nth(document - walked)
                    .map(|de| de.deserialize_any(&mut list));
                walked = document + 1;
                if list.found {
                    item = Some(list.rules.len());
                    failure = read.and_then(std::result::Result::err);
                    rules.append(&mut list.rules);
                } else {
                    failure = Some(not_a_rule);
                }
            }
        }
        // Before the failure, which is of a later rule.
        for rule in &rules[first..] {
            rule.check_formats()?;
            rule.check_except()?;
        }
        if let Some(err) = failure {
            let err = place_of_no_format(err, yaml, document, item);
            let rule_id = recover_rule_id(yaml, document, item);
            return Err(map_rule_parse_error(err, rule_id, rules.len() + 1));
        }
    }
    exact_schemas(yaml, &mut rules);
    Ok(rules)
}

/// Reads a document that is a list of rules.
#[derive(Default)]
struct RuleList {
    /// Whether the document is a list.
    found: bool,
    /// Its rules, up to the first that does not parse.
    rules: Vec<Rule>,
}

impl<'de> Visitor<'de> for &mut RuleList {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a list of rules")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> std::result::Result<(), A::Error> {
        self.found = true;
        while let Some(rule) = items.next_element()? {
            self.rules.push(rule);
        }
        if self.rules.is_empty() {
            return Err(A::Error::custom("the list holds no rule"));
        }
        Ok(())
    }
}

/// Give every inline `check.schema` of `rules` — parsed from `yaml` by
/// `serde_norway`, which rounds a float to an `f64`, reads `1e400` as a
/// string and refuses an integer past `u128` — the value dq's own YAML
/// reader reads there, every number exact (see
/// [`crate::rule::Check::Schema`]).
///
/// The YAML reader sees the same documents as `serde_norway`; should the
/// two ever disagree on how many rules there are, or where a schema sits, the
/// rule keeps the schema `serde_norway` read.
///
/// A number keeps the rule's spelling too (`0.00000000001`, `2.50`), and a
/// limit its source text (`1e2`), so a message prints a limit as the rule
/// writes it: see [`Literals`] and
/// [`crate::schema_value::note_limit_spellings`].
fn exact_schemas(yaml: &str, rules: &mut [Rule]) {
    if !rules.iter().any(has_inline_schema) {
        return;
    }
    let Some(format) = dq_core::by_name("yaml") else {
        return;
    };
    let doc = match format.parse(yaml.as_bytes()) {
        Ok(doc) => doc,
        Err(err) => {
            tracing::debug!(error = %err, "rule schemas keep serde_norway's numbers");
            return;
        }
    };
    let documents = doc
        .values()
        .unwrap_or_else(|| std::slice::from_ref(doc.value()));
    // The span parse keys a stream's documents `/N/...`, a lone one `/...`;
    // the rules of a list are one level further down.
    let mut places: Vec<(dq_core::Pointer, &dq_core::Value)> = Vec::new();
    for (index, document) in documents.iter().enumerate() {
        let mut at = dq_core::Pointer::default();
        if documents.len() > 1 {
            at.push_segment(dq_core::Segment::Index(index));
        }
        if let dq_core::Value::Array(items) = document {
            for (index, item) in items.iter().enumerate() {
                let mut at = at.clone();
                at.push_segment(dq_core::Segment::Index(index));
                places.push((at, item));
            }
        } else {
            places.push((at, document));
        }
    }
    if places.len() != rules.len() {
        tracing::debug!(
            read = places.len(),
            rules = rules.len(),
            "rule schemas keep serde_norway's numbers"
        );
        return;
    }
    let spans = dq_core::parse_yaml_with_spans(yaml.as_bytes()).ok();
    let literals = spans.as_ref().map(|doc| Literals::new(yaml, doc));
    for (rule, (mut at, value)) in rules.iter_mut().zip(places) {
        exact_schema(rule, value, literals.as_ref(), &mut at);
    }
}

/// The text of every number in a rule file, by where it sits.
struct Literals<'a> {
    yaml: &'a str,
    /// The rule file as the span parse reads it.
    doc: &'a dq_core::Document,
    /// Each YAML alias of the rule file and the anchored node it repeats,
    /// as canonical pointers ([`dq_core::Document::yaml_aliases`]), indexed
    /// by the alias so a lookup walks the ancestors of a place.
    aliases: HashMap<String, String>,
}

impl<'a> Literals<'a> {
    fn new(yaml: &'a str, doc: &'a dq_core::Document) -> Self {
        let aliases = doc
            .yaml_aliases()
            .iter()
            .map(|(alias, anchored)| (alias.as_canonical(), anchored.as_canonical()))
            .collect();
        Self { yaml, doc, aliases }
    }

    /// The source text of the value at `at`. A value at or below an alias
    /// (`x: *lim`) is written where the anchored node is (`&lim`), at the
    /// same place below it: its own span is the `*lim`, or none.
    fn text_at(&self, at: &dq_core::Pointer) -> Option<String> {
        let span = self.doc.span_at(&self.written_at(at)?)?;
        self.yaml.get(span.value_range.clone()).map(str::to_owned)
    }

    /// Where the value at `at` is written: `at`, or its place under the
    /// anchored node of the alias at or above it, aliases inside anchored
    /// nodes followed. `None` when that place is no pointer dq reads.
    fn written_at(&self, at: &dq_core::Pointer) -> Option<dq_core::Pointer> {
        if self.aliases.is_empty() {
            return Some(at.clone());
        }
        let mut place = at.as_canonical();
        // An alias has no node below it in the source, so at most one alias
        // is at or above a place; each step moves into an anchored node
        // written before the alias, so the steps end. The bound guards it.
        for _ in 0..=self.aliases.len() {
            let Some(written) = self.alias_at_or_above(&place) else {
                break;
            };
            place = written;
        }
        dq_core::Pointer::parse(&place).ok()
    }

    /// `place` with its alias (or the prefix of it naming one) replaced by
    /// the alias's anchored node, if an alias sits at or above `place`. Walks
    /// the ancestors of `place` (`/a/b/c`, `/a/b`, `/a`, ``) against the
    /// index, never every alias. A canonical pointer escapes `/` inside a
    /// key, so each `/` starts a segment.
    fn alias_at_or_above(&self, place: &str) -> Option<String> {
        let mut end = place.len();
        loop {
            let prefix = &place[..end];
            if let Some(anchored) = self.aliases.get(prefix) {
                return Some(format!("{anchored}{}", &place[end..]));
            }
            end = prefix.rfind('/')?;
        }
    }

    /// `json`, a schema read from the rule file at `at`, with every number
    /// spelled as the file spells it — when that text is a JSON number of
    /// the same value. Any other text (`+5`, `.5`, `0x10`) keeps the
    /// number's own spelling.
    fn respell(&self, json: &mut serde_json::Value, at: &mut dq_core::Pointer) {
        match json {
            serde_json::Value::Number(number) => {
                let Some(text) = self.text_at(at) else {
                    return;
                };
                let Ok(literal) = text.parse::<serde_json::Number>() else {
                    return;
                };
                let read =
                    dq_core::Value::from_serde_json(&serde_json::Value::Number(literal.clone()));
                let held =
                    dq_core::Value::from_serde_json(&serde_json::Value::Number(number.clone()));
                if read.same_number(&held) {
                    *number = literal;
                }
            }
            serde_json::Value::Array(items) => {
                for (index, item) in items.iter_mut().enumerate() {
                    at.push_segment(dq_core::Segment::Index(index));
                    self.respell(item, at);
                    at.pop_segment();
                }
            }
            serde_json::Value::Object(members) => {
                for (key, member) in members.iter_mut() {
                    at.push_segment(dq_core::Segment::Key(key.clone()));
                    self.respell(member, at);
                    at.pop_segment();
                }
            }
            _ => {}
        }
    }
}

/// Whether `rule`, or a rule `nested:` in it, has an inline schema.
fn has_inline_schema(rule: &Rule) -> bool {
    match &rule.check {
        Check::Schema { .. } => true,
        Check::Composite { nested, .. } => has_inline_schema(nested),
        _ => false,
    }
}

/// [`exact_schemas`] for one rule, the YAML reader's value of it, and
/// where that value sits in the rule file.
fn exact_schema(
    rule: &mut Rule,
    document: &dq_core::Value,
    literals: Option<&Literals<'_>>,
    at: &mut dq_core::Pointer,
) {
    let Some(check) = member(document, "check") else {
        return;
    };
    at.push_segment(dq_core::Segment::Key("check".to_owned()));
    match &mut rule.check {
        Check::Schema { schema, notes, .. } => {
            if let Some(exact) = member(check, "schema") {
                let mut noted = crate::rule::SchemaNotes::default();
                *schema = crate::schema_value::schema_json(exact, &mut noted);
                if let Some(literals) = literals {
                    at.push_segment(dq_core::Segment::Key("schema".to_owned()));
                    literals.respell(schema, at);
                    crate::schema_value::note_limit_spellings(
                        schema,
                        at,
                        &|place| literals.text_at(place),
                        &mut noted,
                    );
                    at.pop_segment();
                }
                *notes = noted;
            }
        }
        Check::Composite { nested, .. } => {
            if let Some(nested_document) = member(check, "nested") {
                at.push_segment(dq_core::Segment::Key("nested".to_owned()));
                exact_schema(nested, nested_document, literals, at);
                at.pop_segment();
            }
        }
        _ => {}
    }
    at.pop_segment();
}

/// The member `key` of a map value.
fn member<'v>(value: &'v dq_core::Value, key: &str) -> Option<&'v dq_core::Value> {
    match value {
        dq_core::Value::Map(map) => map.get(key),
        _ => None,
    }
}

/// Recover the `id:` of a rule that did not parse: the document `document`
/// (from 0) of the stream `yaml`, or its item `item` when it is a list.
///
/// Materialises the document into a [`YamlValue`] instead of a typed
/// [`Rule`]. Returns `None` when the rule is not a mapping, when its `id` is
/// missing or no string, or when there is no such rule; the caller names the
/// rule by its position then.
fn recover_rule_id(yaml: &str, document: usize, item: Option<usize>) -> Option<String> {
    let de = serde_norway::Deserializer::from_str(yaml).nth(document)?;
    let value = YamlValue::deserialize(de).ok()?;
    let rule = match item {
        Some(item) => value.as_sequence()?.get(item)?,
        None => &value,
    };
    rule.as_mapping()?.get("id")?.as_str().map(str::to_owned)
}

/// `err`, with the place of the `match` when that is without the `format` its
/// rule needs.
///
/// Whether a rule needs one is known only after its `check`, when the place of
/// the `match` is gone. So the rule, found as in [`recover_rule_id`], is read
/// again with a `match` that always needs one.
fn place_of_no_format(
    err: serde_norway::Error,
    yaml: &str,
    document: usize,
    item: Option<usize>,
) -> serde_norway::Error {
    /// The `match` of a rule and of those nested in it.
    #[derive(Deserialize)]
    struct Matches {
        #[serde(rename = "match")]
        _match: Option<RuleMatch>,
        #[serde(rename = "check")]
        _check: Option<Nested>,
    }

    #[derive(Deserialize)]
    struct Nested {
        #[serde(rename = "nested")]
        _nested: Option<Box<Matches>>,
    }

    /// Reads the rule at this place of a list.
    struct Item(usize);

    impl<'de> Visitor<'de> for Item {
        type Value = ();

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a list of rules")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> std::result::Result<(), A::Error> {
            for _ in 0..self.0 {
                items.next_element::<IgnoredAny>()?;
            }
            items.next_element::<Matches>()?;
            Ok(())
        }
    }

    let no_format = |err: &serde_norway::Error| err.to_string().contains(NO_FORMAT);
    if !no_format(&err) {
        return err;
    }
    let placed = serde_norway::Deserializer::from_str(yaml)
        .nth(document)
        .and_then(|de| match item {
            Some(item) => de.deserialize_seq(Item(item)).err(),
            None => Matches::deserialize(de).err(),
        });
    // A source of `collect` has its place already, and is not read here.
    placed.filter(no_format).unwrap_or(err)
}

/// Translate a `serde_norway::Error` produced by `Rule::deserialize` into
/// the appropriate [`ExecError`] variant.
///
/// Sentinel-encoded [`CheckParseError`] payloads become structured
/// [`ExecError::CheckMutuallyExclusive`] / [`ExecError::CheckMissing`]
/// / [`ExecError::CompositeIncomplete`] / [`ExecError::InvalidCollect`]
/// / [`ExecError::InvalidPattern`]
/// errors. Everything else falls
/// through to [`ExecError::Parse`].
fn map_rule_parse_error(
    err: serde_norway::Error,
    rule_id: Option<String>,
    rule_index: usize,
) -> ExecError {
    let formatted = format!("{err}");
    if let Some(parsed) = extract_sentinel(&formatted) {
        let rule_id = rule_id.unwrap_or_else(|| format!("#{rule_index}"));
        return match parsed {
            CheckParseError::MutuallyExclusive { present_fields } => {
                ExecError::CheckMutuallyExclusive {
                    rule_id,
                    present_fields,
                }
            }
            CheckParseError::Missing => ExecError::CheckMissing { rule_id },
            CheckParseError::CompositeIncomplete { missing_field } => {
                ExecError::CompositeIncomplete {
                    rule_id,
                    missing_field,
                }
            }
            CheckParseError::Collect(problem) => ExecError::InvalidCollect {
                rule_id,
                message: problem.message(),
            },
            CheckParseError::Pattern(problem) => ExecError::InvalidPattern {
                rule_id,
                message: problem.message().to_owned(),
            },
        };
    }
    let id = rule_id.map_or_else(String::new, |id| format!(" (rule {id})"));
    ExecError::Parse {
        hint: format!("rule #{rule_index} failed to parse: {err}{id}"),
        source: err,
    }
}

/// Scan a formatted serde error message for the `dq:check-error:` sentinel
/// emitted by `Deserialize for Check`. Returns the structured payload
/// if found, otherwise `None`.
fn extract_sentinel(formatted: &str) -> Option<CheckParseError> {
    let idx = formatted.find(CheckParseError::SENTINEL_PREFIX)?;
    let tail = &formatted[idx..];
    // The sentinel runs until the next whitespace character — serde
    // typically appends source-position info on the same line after a
    // space, so we cut there.
    let end = tail.find(['\n', ' ']).unwrap_or(tail.len());
    CheckParseError::from_sentinel(&tail[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rule_dir::is_rule_file;
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    /// Three minimal rules used by stream-parsing and directory-walk
    /// tests — kept as one constant so each test reads short.
    const RULE_A: &str = "id: a.one\ndescription: A1\nseverity: error\nmatch:\n  format: yaml\ncheck:\n  jq: '.'\n  message: m\n";
    const RULE_B: &str = "id: a.two\ndescription: A2\nseverity: warn\nmatch:\n  format: json\ncheck:\n  jq: '.'\n  message: m\n";
    const RULE_C: &str = "id: a.three\ndescription: A3\nseverity: info\nmatch:\n  format: yaml\ncheck:\n  jq: '.'\n  message: m\n";

    #[test]
    fn a_wrong_match_is_an_error_with_its_place() {
        let head = "description: d\nseverity: warn\n";
        let jq = "check: {jq: ., message: m}\n";
        let rule = format!("id: a\n{head}match: {{glob: x}}\n{jq}");
        let text = "{id: p, description: d, severity: warn, check: {pattern: x, message: m}}";
        let nested = format!(
            "id: c\n{head}match: {{format: yaml}}\ncheck:\n  extract: .\n  message: m\n  nested:\n    id: n\n    description: d\n    severity: warn\n    match:\n      glob: x\n    {jq}"
        );
        let source = format!(
            "id: s\n{head}check:\n  collect:\n    s: {{match: {{glob: x}}, jq: .}}\n  jq: .\n  message: m\n"
        );
        for (yaml, problem) in [
            (
                rule.clone(),
                "rule #1 failed to parse: match: missing field `format` at line 4 column 8 (rule a)",
            ),
            (
                format!("{text}\n---\n{rule}"),
                "rule #2 failed to parse: match: missing field `format` at line 6 column 8 (rule a)",
            ),
            (
                format!("- {text}\n- {}", rule.trim_end().replace('\n', "\n  ")),
                "match: missing field `format` at line 5 column 10 (rule a)",
            ),
            (
                nested,
                "match: missing field `format` at line 13 column 7 (rule c)",
            ),
            (
                source,
                "match: missing field `format` at line 6 column 16 (rule s)",
            ),
            (
                rule.replace("{glob: x}", "null"),
                "match: invalid type: unit value, expected a mapping at line 4 column 8 (rule a)",
            ),
        ] {
            let err = RuleSet::from_str(&yaml, RuleSource::Inline)
                .expect_err(&yaml)
                .to_string();
            assert!(err.ends_with(problem), "{err}\n{problem}");
        }
    }

    #[test]
    fn a_rule_has_the_file_it_is_from_and_its_errors_name_it() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = Utf8Path::from_path(tmp.path()).expect("utf-8");
        let rule = |id: &str, jq: &str| {
            format!(
                "id: {id}\ndescription: d\nseverity: warn\nmatch: {{format: yaml}}\n\
                 check: {{jq: '{jq}', message: m}}\n"
            )
        };
        let (a, b) = (dir.join("a.yml"), dir.join("b.yml"));
        std::fs::write(&a, rule("a", ".x")).expect("write");
        std::fs::write(&b, rule("b", ".[")).expect("write");

        let set = RuleSet::from_path(dir).expect("rules");
        let files: Vec<_> = set.rules.iter().map(|rule| rule.file.clone()).collect();
        assert_eq!(files, [Some(a), Some(b.clone())]);
        assert!(matches!(&set.source, RuleSource::Local(source) if source == dir));
        let err = crate::Evaluator::new(vec![set]).expect_err("must not compile");
        assert_eq!(err.kind_name(), "rule_compile");
        let start = format!("{b}: rule b failed to compile: ");
        assert!(err.to_string().starts_with(&start), "{err}");

        std::fs::write(&b, "id: b\n").expect("write");
        let err = RuleSet::from_path(dir).expect_err("must not load");
        assert_eq!(err.kind_name(), "parse");
        let start = format!("{b}: rule #1 failed to parse: ");
        assert!(err.to_string().starts_with(&start), "{err}");

        let inline = RuleSet::from_str("id: b\n", RuleSource::Inline).expect_err("no rule");
        assert!(inline.to_string().starts_with("rule parse error: "));
    }

    /// A rule in a directory of a walk, and the rule nested in another, look
    /// for the schema where their file is.
    #[test]
    fn a_rule_of_a_directory_has_its_schema_beside_it() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let dir = Utf8Path::from_path(temp.path()).expect("UTF-8 path");
        let dir = dir.canonicalize_utf8().expect("the directory itself");
        let rule = |id: &str, check: &str| {
            format!(
                "{{id: {id}, description: d, severity: error, match: {{format: yaml}}, \
                 check: {check}}}"
            )
        };
        let nested = rule("n", "{schema_file: ./n.json}");
        let composite = format!("{{extract: ., message: m, nested: {nested}}}");
        std::fs::create_dir_all(dir.join("set/sub")).expect("directories");
        std::fs::write(
            dir.join("set/sub/a.yml"),
            rule("a", "{schema_file: s.json}"),
        )
        .expect("rule");
        std::fs::write(dir.join("set/sub/b.yml"), rule("b", &composite)).expect("rule");
        // Not where the walk begins.
        std::fs::write(dir.join("set/s.json"), "{").expect("schema");

        let load = || RuleSet::from_path(&dir.join("set")).expect("rules");
        let missing = crate::Evaluator::new(vec![load()]).expect_err("no schema");
        let place = dir.join("set/sub/s.json");
        assert!(
            missing
                .to_string()
                .contains(&format!("io error reading {place}: ")),
            "{missing}"
        );
        for name in ["s.json", "n.json"] {
            std::fs::write(dir.join("set/sub").join(name), "{}").expect("schema");
        }
        crate::Evaluator::new(vec![load()]).expect("both schemas are there");
        let files = load().schema_files();
        let files: Vec<_> = files.iter().flat_map(|f| f.canonicalize_utf8()).collect();
        assert_eq!(files, [place, dir.join("set/sub/n.json")]);
    }

    #[test]
    fn schema_files_are_beside_the_rule_file_and_those_of_nested_rules_too() {
        let yaml = r#"
- {id: a, description: d, severity: error, match: {format: yaml}, check: {schema_file: s/a.json}}
- {id: b, description: d, severity: error, match: {format: yaml}, check: {jq: ., message: m}}
- id: c
  description: d
  severity: error
  match: {format: yaml}
  check:
    extract: .
    message: m
    nested: {id: n, description: d, severity: error, match: {format: json}, check: {schema_file: n.json}}
"#;
        let files = |source| {
            let set = RuleSet::from_str(yaml, source).expect("rules");
            set.schema_files()
        };
        let local = files(RuleSource::Local("rules/r.yml".into()));
        assert_eq!(local, ["rules/s/a.json", "rules/n.json"]);
        assert!(files(RuleSource::Inline).is_empty());
    }

    #[test]
    fn from_str_parses_single_rule() {
        let set = RuleSet::from_str(RULE_A, RuleSource::Inline).expect("parse single rule");
        assert_eq!(set.rules.len(), 1);
        assert_eq!(set.rules[0].id, "a.one");
        assert!(matches!(set.source, RuleSource::Inline));
    }

    /// `rule` as an item of a list.
    fn item(rule: &str) -> String {
        format!("- {}", rule.trim_end().replace('\n', "\n  ") + "\n")
    }

    #[test]
    fn from_str_loads_a_list_as_the_stream_of_its_rules() {
        let (a, b, c) = (item(RULE_A), item(RULE_B), item(RULE_C));
        for yaml in [
            format!("{a}{b}{c}"),
            format!("{a}{b}---\n{RULE_C}"),
            format!("{RULE_A}---\n{b}{c}"),
            format!("{a}---\n{b}---\n{c}"),
        ] {
            let set = RuleSet::from_str(&yaml, RuleSource::Inline).expect("load");
            let ids: Vec<&str> = set.rules.iter().map(|r| r.id.as_str()).collect();
            assert_eq!(ids, ["a.one", "a.two", "a.three"], "{yaml}");
        }
    }

    #[test]
    fn from_str_names_a_broken_rule_of_a_list_by_its_place_in_the_file() {
        let load = |yaml: &str| {
            RuleSet::from_str(yaml, RuleSource::Inline)
                .expect_err("load")
                .to_string()
        };
        let (a, b) = (item(RULE_A), item(RULE_B));
        let err = load(&format!("{a}{b}---\n{RULE_C}---\n{a}- bogus: 1\n"));
        assert!(err.contains("rule #5 failed to parse"), "{err}");
        let err = load(&format!("{RULE_A}---\n[]\n"));
        assert!(err.contains("rule #2 failed to parse"), "{err}");
        assert!(err.contains("the list holds no rule"), "{err}");
        // By its id, and by its place when it has none.
        let empty = "- id: x.y\n  description: d\n  severity: error\n  match: { format: yaml }\n  \
                     check: {}\n";
        assert!(load(&format!("{a}{empty}")).starts_with("rule x.y check is empty"));
        let empty = empty.replace("id: x.y\n  ", "");
        assert!(load(&format!("{a}{empty}")).starts_with("rule #2 check is empty"));
        // The first broken rule, whatever breaks it.
        let unknown = b.replace("format: json", "format: jsn");
        assert!(
            load(&format!("{unknown}- bogus: 1\n")).starts_with("rule a.two has unknown format")
        );
    }

    #[test]
    fn a_schema_in_a_list_is_read_as_one_in_its_own_document() {
        let rule = "id: n.one\ndescription: x\nseverity: error\nmatch: { format: yaml }\n\
                    check:\n  schema: { $defs: { l: &l { maximum: 1e400 } }, minimum: 2.50, \
                    const: 18446744073709551616, not: *l }\n";
        let read = |yaml: &str, index: usize| {
            let set = RuleSet::from_str(yaml, RuleSource::Inline).expect("load");
            let Check::Schema { schema, notes, .. } = &set.rules[index].check else {
                panic!("expected a schema check");
            };
            assert_eq!(notes.spelling_at("/not/maximum"), Some("1e400"), "{yaml}");
            schema.to_string()
        };
        let alone = read(rule, 0);
        assert!(alone.contains("18446744073709551616"), "{alone}");
        let list = format!("{}{}", item(RULE_A), item(rule));
        assert_eq!(read(&list, 1), alone);
        assert_eq!(read(&format!("{RULE_A}---\n{list}"), 2), alone);
    }

    #[test]
    fn from_str_keeps_the_exact_numbers_of_a_schema() {
        let stream = format!(
            "{RULE_A}---\n\
             id: n.one\ndescription: x\nseverity: error\nmatch: {{ format: yaml }}\n\
             check:\n  schema: {{ const: 18446744073709551616, maximum: 1e400, \
             minimum: 0.10000000000000000001, enum: [.inf], multipleOf: 2.50 }}\n---\n\
             id: n.two\ndescription: x\nseverity: error\nmatch: {{ format: yaml }}\n\
             check:\n  extract: '[]'\n  message: m\n  nested:\n    id: n.inner\n    \
             description: x\n    severity: error\n    match: {{ format: json }}\n    \
             check:\n      schema: {{ const: 340282366920938463463374607431768211456, \
             items: [{{ maximum: 0.00000000001 }}, {{ minimum: +5 }}] }}\n"
        );
        let set = RuleSet::from_str(&stream, RuleSource::Inline).expect("parse rule stream");
        let Check::Schema { schema, notes, .. } = &set.rules[1].check else {
            panic!("expected a schema check: {:?}", set.rules[1].check);
        };
        assert_eq!(
            schema.to_string(),
            r#"{"const":18446744073709551616,"maximum":1e+400,"minimum":0.10000000000000000001,"enum":[".inf"],"multipleOf":2.50}"#
        );
        // What the JSON cannot hold is noted beside it, by place.
        assert_eq!(notes.spelling_at("/maximum"), Some("1e400"));
        assert_eq!(notes.non_finite_at("/enum/0"), Some(".inf"));
        assert_eq!(notes.spelling_at("/minimum"), None);
        let Check::Composite { nested, .. } = &set.rules[2].check else {
            panic!("expected a composite check: {:?}", set.rules[2].check);
        };
        let Check::Schema { schema, notes, .. } = &nested.check else {
            panic!("expected a nested schema check: {:?}", nested.check);
        };
        assert_eq!(
            schema.to_string(),
            r#"{"const":340282366920938463463374607431768211456,"items":[{"maximum":0.00000000001},{"minimum":5}]}"#
        );
        assert!(notes.is_empty());
    }

    #[test]
    fn from_str_reads_a_limit_behind_an_alias_where_the_anchor_writes_it() {
        let rule = "id: n.alias\ndescription: x\nseverity: error\nmatch: { format: yaml }\n\
                    check:\n  schema:\n    x-m: &m 2E1\n    $defs:\n      \
                    lim: &lim { maximum: 1E2 }\n      outer: &outer { properties: { q: *lim } }\n    \
                    properties:\n      x: *lim\n      y: { not: *outer }\n      z: { minimum: *m }\n";
        let set = RuleSet::from_str(rule, RuleSource::Inline).expect("parse rule");
        let Check::Schema { schema, notes, .. } = &set.rules[0].check else {
            panic!("expected a schema check: {:?}", set.rules[0].check);
        };
        // Each copy keeps the anchored literal (`1e+2`, not the `100.0`
        // serde_norway read) and its source text.
        let at = |place: &str| {
            (
                schema.pointer(place).map(ToString::to_string),
                notes.spelling_at(place),
            )
        };
        let written = (Some("1e+2".to_owned()), Some("1E2"));
        assert_eq!(at("/$defs/lim/maximum"), written);
        assert_eq!(at("/properties/x/maximum"), written);
        assert_eq!(at("/properties/y/not/properties/q/maximum"), written);
        assert_eq!(
            at("/properties/z/minimum"),
            (Some("2e+1".to_owned()), Some("2E1"))
        );
    }

    #[test]
    fn from_str_reads_limits_behind_many_aliases_and_a_slash_in_a_key() {
        // Each alias is found by walking the ancestors of the place, so a
        // key holding `/` (escaped `~1` in a pointer) and a deep place
        // under an alias still resolve to the anchored node's text.
        let mut rule = String::from(
            "id: n.many\ndescription: x\nseverity: error\nmatch: { format: yaml }\n\
             check:\n  schema:\n    $defs:\n      lim: &lim { maximum: 1E2, items: { minimum: 5E0 } }\n    \
             properties:\n      \"a/b\": *lim\n",
        );
        for n in 0..300 {
            rule.push_str(&format!("      p{n}: *lim\n"));
        }
        let set = RuleSet::from_str(&rule, RuleSource::Inline).expect("parse rule");
        let Check::Schema { notes, .. } = &set.rules[0].check else {
            panic!("expected a schema check: {:?}", set.rules[0].check);
        };
        assert_eq!(notes.spelling_at("/properties/a~1b/maximum"), Some("1E2"));
        assert_eq!(notes.spelling_at("/properties/p299/maximum"), Some("1E2"));
        assert_eq!(
            notes.spelling_at("/properties/p0/items/minimum"),
            Some("5E0")
        );
    }

    #[test]
    fn from_str_parses_three_rule_stream() {
        let stream = format!("{RULE_A}---\n{RULE_B}---\n{RULE_C}");
        let set = RuleSet::from_str(&stream, RuleSource::Inline).expect("parse rule stream");
        let ids: Vec<&str> = set.rules.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["a.one", "a.two", "a.three"]);
    }

    #[test]
    fn from_str_takes_every_registered_format_name() {
        for format in dq_core::parsers::registry() {
            let name = format.name();
            let rule = RULE_A.replace("format: yaml", &format!("format: [{name}]"));
            let set = RuleSet::from_str(&rule, RuleSource::Inline).expect(name);
            assert_eq!(set.rules[0].match_.format, [name]);
        }
    }

    #[test]
    fn from_str_refuses_an_unknown_format_of_a_rule_or_a_nested_rule() {
        let composite = r#"
id: a.outer
description: outer
severity: error
match:
  format: yaml
check:
  extract: '[]'
  message: outer
  nested:
    id: a.inner
    description: inner
    severity: error
    match:
      format: [json, dot-env]
    check:
      jq: '.'
      message: inner
"#;
        let second = RULE_B.replace("format: json", "format: YAML");
        let stream = format!("{RULE_A}---\n{second}");
        for (yaml, id, name, close) in [
            (composite, "a.inner", "dot-env", vec!["dotenv"]),
            (&stream, "a.two", "YAML", vec![]),
        ] {
            match RuleSet::from_str(yaml, RuleSource::Inline) {
                Err(ExecError::UnknownFormat {
                    rule_id,
                    format,
                    did_you_mean,
                }) => {
                    assert_eq!((rule_id.as_str(), format.as_str()), (id, name));
                    assert_eq!(did_you_mean, close);
                }
                other => panic!("{id}: expected UnknownFormat, got {other:?}"),
            }
        }
    }

    #[test]
    fn from_str_refuses_a_rule_or_a_nested_rule_without_a_format() {
        let empty = RULE_A.replace("format: yaml", "format: []");
        let nested: String = empty.lines().map(|l| format!("    {l}\n")).collect();
        let outer = format!(
            "id: a.outer\ndescription: d\nseverity: error\nmatch:\n  format: yaml\ncheck:\n  \
             extract: '[]'\n  message: m\n  nested:\n{nested}"
        );
        for yaml in [&empty, &outer] {
            match RuleSet::from_str(yaml, RuleSource::Inline) {
                Err(ExecError::NoFormat { rule_id }) => assert_eq!(rule_id, "a.one"),
                other => panic!("expected NoFormat, got {other:?}"),
            }
        }
    }

    #[test]
    fn from_str_refuses_an_invalid_exception_under_the_rule_id() {
        for (entries, problem) in [
            ("[{reason: r}]", "except #1 needs a `path` or a `where`"),
            (
                "[{path: a, reason: r}, {path: a}]",
                "except #2 needs a `reason`",
            ),
            ("[{path: a, reason: ' '}]", "except #1 needs a `reason`"),
            ("[{path: a, reason: ~}]", "except #1 needs a `reason`"),
            ("[{path: a, reason: null}]", "except #1 needs a `reason`"),
            ("[{path: a, reason: }]", "except #1 needs a `reason`"),
            (
                "[{path: , where: 'true', reason: r}]",
                "except #1 has a blank `path`",
            ),
            (
                "[{path: a, where: ' ', reason: r}]",
                "except #1 has a blank `where`",
            ),
        ] {
            let yaml = format!("{RULE_A}except: {entries}\n");
            match RuleSet::from_str(&yaml, RuleSource::Inline) {
                Err(ExecError::InvalidExcept { rule_id, message }) => {
                    assert_eq!((rule_id.as_str(), message.as_str()), ("a.one", problem));
                }
                other => panic!("{entries}: expected InvalidExcept, got {other:?}"),
            }
        }
        let unknown = format!("{RULE_A}except: [{{path: a, reason: r, wherre: x}}]\n");
        let err = RuleSet::from_str(&unknown, RuleSource::Inline).expect_err("unknown field");
        assert!(err.to_string().contains("wherre"), "{err}");
    }

    #[test]
    fn from_str_refuses_a_pattern_rule_that_says_what_it_cannot() {
        let error_of = |rest: &str| {
            let yaml = format!("{{id: t.p, description: d, severity: error, {rest}}}");
            match RuleSet::from_str(&yaml, RuleSource::Inline) {
                Err(ExecError::InvalidPattern { rule_id, message }) => {
                    assert_eq!(rule_id, "t.p");
                    message
                }
                other => panic!("{rest}: expected InvalidPattern, got {other:?}"),
            }
        };
        let check = "check: {pattern: x, message: m}";
        for (rest, word) in [
            (format!("match: {{format: []}}, {check}"), "match.format"),
            (format!("match: {{filter: .a}}, {check}"), "filter"),
            (format!("loc: {{pointer: /a}}, {check}"), "loc"),
            (format!("fix: {{jq: .}}, {check}"), "fix"),
            (
                "match: {format: yaml}, check: {jq: ., message: m, secret: true}".to_owned(),
                "pattern",
            ),
        ] {
            let message = error_of(&rest);
            assert!(message.contains(word), "{rest}: {message}");
        }
    }

    #[test]
    fn from_str_reads_a_pattern_rule_without_a_match() {
        let yaml = "{id: t.p, description: d, severity: error, check: {pattern: x, message: m}}";
        let set = RuleSet::from_str(yaml, RuleSource::Inline).expect("parse");
        assert!(set.rules[0].match_.takes_format(""));
        let data = "{id: t.d, description: d, severity: error, match: {glob: a}, \
                     check: {jq: ., message: m}}";
        let err = RuleSet::from_str(data, RuleSource::Inline).expect_err("no format");
        assert!(err.to_string().contains("missing field `format`"), "{err}");
    }

    /// A rule over several files: `check` is the inside of its `check`, and
    /// `rest` further keys, both in flow style.
    fn over_files(check: &str, rest: &str) -> Result<RuleSet> {
        let yaml = format!(
            "{{id: t.r, description: d, severity: error, check: {{{check}, message: m}}{rest}}}"
        );
        RuleSet::from_str(&yaml, RuleSource::Inline)
    }

    const SOURCE: &str = "s: {match: {format: yaml}, jq: .a}";

    #[test]
    fn from_str_reads_the_sources_of_a_rule_over_several_files() {
        let sources = "b: {match: {format: [json, yaml], glob: x/*}, jq: .b, pointer: .p}, \
                       a: {match: {format: [yaml, toml]}, jq: .a}";
        let set = over_files(&format!("collect: {{{sources}}}, jq: '.b[]'"), "").expect("parse");
        let rule = &set.rules[0];
        assert_eq!(rule.match_.format, ["json", "yaml", "toml"]);
        assert!(rule.match_.glob.is_empty());
        match &rule.check {
            Check::Collect { sources, jq, .. } => {
                let names: Vec<_> = sources.keys().map(String::as_str).collect();
                assert_eq!((names, jq.as_str()), (vec!["b", "a"], ".b[]"));
                assert_eq!(sources["b"].pointer.as_deref(), Some(".p"));
            }
            other => panic!("expected a check over several files, got {other:?}"),
        }
    }

    #[test]
    fn from_str_refuses_a_check_over_several_files_that_cannot_be() {
        let good = format!("collect: {{{SOURCE}}}, jq: .");
        let nested = format!(
            "extract: ., nested: {{id: t.n, description: d, severity: error, match: {{format: \
             yaml}}, check: {{{good}, message: m}}}}"
        );
        for (check, rest, needle) in [
            (format!("collect: {{{SOURCE}}}"), "", "`jq`"),
            ("collect: {}, jq: .".to_owned(), "", "no source"),
            (good.clone(), ", match: {format: yaml}", "`match`"),
            (good.clone(), ", loc: {line: .l}", "`loc`"),
            (good.clone(), ", fix: {jq: .}", "`fix`"),
            (nested, "", "nested"),
        ] {
            match over_files(&check, rest) {
                Err(ExecError::InvalidCollect { rule_id, message }) => {
                    assert_eq!(rule_id, "t.r");
                    assert!(message.contains(needle), "{check}{rest}: {message}");
                }
                other => panic!("{check}{rest}: expected InvalidCollect, got {other:?}"),
            }
        }
    }

    #[test]
    fn from_str_refuses_a_bad_source_and_a_second_kind_of_check() {
        for (source, needle) in [
            ("jq: .", "missing field `match`"),
            ("match: {}, jq: .", "missing field `format`"),
            ("match: {format: yaml}", "missing field `jq`"),
            ("match: {format: yaml}, jq: ", "missing field `jq`"),
            ("match: {format: yaml}, jq: ., bogus: 1", "bogus"),
            ("match: {format: yml}, jq: .", "yml"),
            ("match: {format: []}, jq: .", "format"),
        ] {
            let err = over_files(&format!("collect: {{s: {{{source}}}}}, jq: ."), "")
                .expect_err(source)
                .to_string();
            assert!(err.contains(needle), "{source}: {err}");
        }
        let err = over_files(&format!("collect: {{{SOURCE}, {SOURCE}}}, jq: ."), "")
            .expect_err("one name twice");
        assert!(err.to_string().contains("duplicate source `s`"), "{err}");
        let nested = "extract: ., nested: {id: t.n, description: d, severity: error, match: \
                      {format: yaml}, check: {jq: ., message: m}}";
        for other in ["schema: {}", nested] {
            match over_files(&format!("collect: {{{SOURCE}}}, jq: ., {other}"), "") {
                Err(ExecError::CheckMutuallyExclusive { present_fields, .. }) => {
                    let field = other.split(':').next().unwrap_or_default();
                    assert_eq!(present_fields, ["collect", field]);
                }
                result => panic!("{other}: expected CheckMutuallyExclusive, got {result:?}"),
            }
        }
    }

    #[test]
    fn from_str_requires_a_match_with_a_value_of_every_other_rule() {
        let without = RULE_A.replace("match:\n  format: yaml\n", "");
        let err = RuleSet::from_str(&without, RuleSource::Inline).expect_err("no match");
        assert!(err.to_string().contains("missing field `match`"), "{err}");
        let null = RULE_A.replace("match:\n  format: yaml\n", "match:\n");
        RuleSet::from_str(&null, RuleSource::Inline).expect_err("a match without a value");
        // The first missing key is named, as when `match` was the only way.
        let neither = "{id: a.one, description: d, severity: error}";
        for (rule, key) in [
            (neither.to_owned(), "`match`"),
            (neither.replace('}', ", match: {format: yaml}}"), "`check`"),
        ] {
            let err = RuleSet::from_str(&rule, RuleSource::Inline).expect_err("a missing key");
            assert!(
                err.to_string().contains(&format!("missing field {key}")),
                "{err}"
            );
        }
    }

    #[test]
    fn from_str_refuses_except_in_a_nested_rule_at_any_depth() {
        let within = |inner: &str, id: &str| {
            let nested: String = inner.lines().map(|l| format!("    {l}\n")).collect();
            format!(
                "id: {id}\ndescription: d\nseverity: error\nmatch:\n  format: yaml\ncheck:\n  \
                 extract: '[]'\n  message: m\n  nested:\n{nested}"
            )
        };
        let once = within(&format!("{RULE_A}except: []\n"), "a.outer");
        let twice = within(&once, "a.outermost");
        for yaml in [once, twice] {
            match RuleSet::from_str(&yaml, RuleSource::Inline) {
                Err(ExecError::InvalidExcept { rule_id, message }) => {
                    assert_eq!(rule_id, "a.one");
                    assert!(message.contains("nested"), "{message}");
                }
                other => panic!("expected InvalidExcept, got {other:?}"),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn from_path_loads_linked_rules_once_and_any_yaml_extension() {
        use std::os::unix::fs::symlink;
        let temp = TempDir::new().expect("tempdir");
        let dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8");
        let rules = dir.join("rules");
        std::fs::create_dir_all(dir.join("shared")).expect("mkdir");
        std::fs::create_dir(&rules).expect("mkdir");
        std::fs::write(dir.join("shared/two.YAML"), RULE_B).expect("write");
        std::fs::write(dir.join("shared/two.TEST.YML"), "tests: []\n").expect("write");
        std::fs::write(dir.join("one.yml"), RULE_A).expect("write");
        std::fs::write(rules.join("three.Yml"), RULE_C).expect("write");
        symlink("../one.yml", rules.join("a.yml")).expect("link");
        symlink("../one.yml", rules.join("b.yml")).expect("link");
        symlink("../shared", rules.join("shared")).expect("link");
        // Not a rule file by its name, so it does not stand in for one.
        symlink("../one.yml", rules.join("0.txt")).expect("link");
        let set = RuleSet::from_path(&rules).expect("load");
        let ids: Vec<&str> = set.rules.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["a.one", "a.two", "a.three"]);
    }

    #[test]
    fn from_str_propagates_parse_error_with_hint() {
        // A rule with an unknown top-level field — `deny_unknown_fields`
        // turns this into a `serde_norway::Error` that `from_str` wraps in
        // the `Parse` variant. The `hint` field must surface the rule
        // index so authors with a 40-rule file know which entry failed.
        let bad = format!("{RULE_A}---\n{RULE_B}---\nbogus_field: 1\n");
        let err = RuleSet::from_str(&bad, RuleSource::Inline)
            .expect_err("parse should fail on bogus_field");
        match &err {
            ExecError::Parse { hint, .. } => {
                assert!(
                    hint.contains("rule #3"),
                    "hint must mention which rule failed, got: {hint}",
                );
            }
            other => panic!("expected ExecError::Parse, got {other:?}"),
        }
    }

    #[test]
    fn from_path_reads_single_file() {
        let temp = TempDir::new().expect("tempdir");
        let path =
            Utf8PathBuf::from_path_buf(temp.path().join("rule.yml")).expect("temp path is UTF-8");
        std::fs::write(&path, RULE_A).expect("write rule file");

        let set = RuleSet::from_path(&path).expect("load single-file ruleset");
        assert_eq!(set.rules.len(), 1);
        assert_eq!(set.rules[0].id, "a.one");
        match &set.source {
            RuleSource::Local(p) => assert_eq!(p, &path),
            other => panic!("expected Local source, got {other:?}"),
        }
    }

    #[test]
    fn from_path_walks_directory_excluding_test_fixtures() {
        let temp = TempDir::new().expect("tempdir");
        let dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 temp path");

        // Two real rules + one test fixture (must be excluded).
        std::fs::write(dir.join("alpha.yml"), RULE_A).expect("write alpha");
        std::fs::write(dir.join("beta.yaml"), RULE_B).expect("write beta");
        std::fs::write(dir.join("alpha.test.yml"), "tests: []\n").expect("write fixture");

        let set = RuleSet::from_path(&dir).expect("load directory ruleset");
        let ids: Vec<&str> = set.rules.iter().map(|r| r.id.as_str()).collect();
        // The walk orders alpha.yml before beta.yaml,
        // and the .test.yml file is filtered out before parsing.
        assert_eq!(ids, vec!["a.one", "a.two"]);
    }

    #[test]
    fn from_path_walks_nested_subdirectories() {
        let temp = TempDir::new().expect("tempdir");
        let dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 temp path");

        let nested = dir.join("nested");
        std::fs::create_dir_all(&nested).expect("create nested");
        std::fs::write(dir.join("top.yml"), RULE_A).expect("write top");
        std::fs::write(nested.join("inner.yml"), RULE_B).expect("write inner");

        let set = RuleSet::from_path(&dir).expect("load nested ruleset");
        assert_eq!(set.rules.len(), 2);
        let ids: Vec<&str> = set.rules.iter().map(|r| r.id.as_str()).collect();
        // sort_by_file_name orders nested/inner.yml after top.yml because
        // the walk descends after emitting siblings; we just assert both
        // are present.
        assert!(ids.contains(&"a.one"), "expected a.one in {ids:?}");
        assert!(ids.contains(&"a.two"), "expected a.two in {ids:?}");
    }

    #[test]
    fn from_path_returns_io_error_for_missing_file() {
        let temp = TempDir::new().expect("tempdir");
        let path =
            Utf8PathBuf::from_path_buf(temp.path().join("missing.yml")).expect("UTF-8 temp path");
        let err = RuleSet::from_path(&path).expect_err("expected IO error");
        match err {
            ExecError::Io { path: p, .. } => {
                assert_eq!(p, path);
            }
            other => panic!("expected ExecError::Io, got {other:?}"),
        }
    }

    #[test]
    fn from_std_loads_known_namespace_from_dq_lint() {
        let set = RuleSet::from_std("k8s").expect("k8s namespace must resolve");
        assert!(
            !set.rules.is_empty(),
            "expected at least one rule in the k8s std ruleset",
        );
        match set.source {
            RuleSource::Std(ns) => assert_eq!(ns, "k8s"),
            other => panic!("expected RuleSource::Std(\"k8s\"), got {other:?}"),
        }
    }

    #[test]
    fn from_std_returns_unknown_rule_for_missing_namespace() {
        // The loader owns the did_you_mean payload; `from_std` returns
        // an empty list and lets the caller attach suggestions.
        let err = RuleSet::from_std("nope").expect_err("from_std must return UnknownRule");
        match err {
            ExecError::UnknownRule { id, did_you_mean } => {
                assert_eq!(id, "@std/nope");
                assert!(did_you_mean.is_empty());
            }
            other => panic!("expected ExecError::UnknownRule, got {other:?}"),
        }
    }

    #[test]
    fn is_rule_file_accepts_yml_and_yaml_excludes_test_fixtures() {
        // Direct unit test of the helper. Each branch corresponds to a
        // case that the directory walk above relies on; testing them in
        // isolation makes regressions point at the helper rather than the
        // walker.
        assert!(is_rule_file(Utf8Path::new("rule.yml")));
        assert!(is_rule_file(Utf8Path::new("rule.yaml")));
        assert!(!is_rule_file(Utf8Path::new("rule.test.yml")));
        assert!(!is_rule_file(Utf8Path::new("rule.test.yaml")));
        assert!(!is_rule_file(Utf8Path::new("README.md")));
        assert!(!is_rule_file(Utf8Path::new("no-extension")));
    }
}
