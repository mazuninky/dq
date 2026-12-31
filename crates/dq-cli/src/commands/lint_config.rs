//! `.dq/config.yaml`: what `dq lint` over a repository checks with, and which
//! files it leaves out. A run over named files does not read it.
//!
//! ```yaml
//! rules: [.dq/rules, "@std/github-actions"] # as --rules, from the root
//! ignore: ["**/testdata/**"] # globs: no rule sees these files
//! override: # a rule by its id: `off`, or another severity
//!   markdown.no-inline-html: warn
//! ```

use camino::{Utf8Component, Utf8Path};
use dq_exec::{Check, Rule, RuleSet, RuleSource, Severity};
use indexmap::{IndexMap, IndexSet};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};

use crate::commands::io_helpers::name_source;
use crate::commands::lint_core::NOTHING_CHECKED;
use crate::commands::lint_files::RunFiles;
use crate::commands::{rule_coverage, rule_errors, rule_exceptions};
use crate::git::GitError;

/// Where the settings and rules of a repository are, from its root.
pub(crate) const DIRECTORY: &str = ".dq";
/// Where the config is, from the root of the repository.
pub(crate) const PATH: &str = ".dq/config.yaml";
/// What the config is taken for when it is spelled so.
const MISSPELLED: &str = ".dq/config.yml";
/// The ids of the results that are dq's own, not a rule's.
const OWN_RESULTS: [&str; 6] = [
    "lint.parse",
    "lint.templated_file",
    rule_errors::RULE_ID,
    rule_coverage::RULE_ID,
    rule_exceptions::RULE_ID,
    NOTHING_CHECKED,
];

/// The settings of a repository. No file, and an empty one, leaves every one at
/// its default.
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct LintConfig {
    /// The rule sources when `--rules` names none; `None` for the automatic
    /// ones.
    pub(crate) rules: Option<Vec<String>>,
    /// Globs of the files no rule sees.
    pub(crate) ignore: Vec<String>,
    /// The rules that are off, or have another severity.
    #[serde(rename = "override")]
    pub(crate) overrides: Overrides,
}

/// `override`: what becomes of a rule, by its id.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Overrides(IndexMap<String, Override>);

/// What an entry of `override` makes of a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Override {
    /// It does not run.
    Off,
    /// It has this severity in place of its own.
    Severity(Severity),
}

impl Override {
    fn from_word(word: &str) -> Option<Self> {
        Some(match word {
            "off" => Self::Off,
            "error" => Self::Severity(Severity::Error),
            "warn" => Self::Severity(Severity::Warn),
            "info" => Self::Severity(Severity::Info),
            _ => return None,
        })
    }
}

impl<'de> Deserialize<'de> for Overrides {
    /// Reads the entries one by one, so that an error names its entry.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let settings = match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::Object(settings) => settings,
            // Every entry is commented out.
            serde_json::Value::Null => return Ok(Self::default()),
            _ => {
                return Err(D::Error::custom(
                    "`override` must be a mapping of the ids of rules to `off`, `error`, `warn` \
                     or `info`",
                ));
            }
        };
        let mut entries = IndexMap::new();
        for (id, value) in settings {
            let Some(entry) = value.as_str().and_then(Override::from_word) else {
                return Err(D::Error::custom(format!(
                    "override '{id}': {value} is none of `off`, `error`, `warn` and `info`"
                )));
            };
            entries.insert(id, entry);
        }
        Ok(Self(entries))
    }
}

/// What is wrong with the config. Exit code 3 (`PARSE_ERROR`), as for a rule
/// that cannot be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ConfigError {
    /// It has the other extension of YAML.
    #[error("'{MISSPELLED}' is not read; rename it to '{PATH}'")]
    Misspelled,
    /// It, or its directory, is a symbolic link, which may lead anywhere.
    #[error("'{PATH}' is not read: '{link}' is a symbolic link; put a regular file there")]
    Linked {
        /// Which of the two.
        link: &'static str,
    },
    /// It is there, and its content cannot be had.
    #[error("cannot read '{PATH}': {reason}")]
    Unread {
        /// Why.
        reason: String,
    },
    /// It holds something else than the settings.
    #[error("'{PATH}': {reason}")]
    Invalid {
        /// What.
        reason: String,
    },
    /// A source of `rules` is outside the repository, or may be.
    #[error(
        "'{PATH}': rules '{entry}': name a path below the root of the repository, without '..'; \
         --rules takes any"
    )]
    OutsideRules {
        /// As written.
        entry: String,
    },
    /// An entry of `ignore` is no glob.
    #[error("'{PATH}': ignore '{entry}': {source}")]
    Glob {
        /// As written.
        entry: String,
        /// What is wrong with it.
        #[source]
        source: globset::Error,
    },
    /// Entries of `ignore` match nothing.
    #[error(
        "'{PATH}': no file of the repository matches '{}' of `ignore`; remove or correct it",
        entries.join("', '")
    )]
    UnusedIgnore {
        /// As written.
        entries: Vec<String>,
    },
    /// An entry of `override` is for a result that is not a rule's.
    #[error("'{PATH}': override '{entry}': a result of dq itself cannot be overridden")]
    OwnResult {
        /// As written.
        entry: String,
    },
    /// Entries of `override` are for rules there are not.
    #[error(
        "'{PATH}': override: no loaded rule and none of @std has the id {}; correct or remove it",
        entries.join(", ")
    )]
    UnknownRules {
        /// Each id in quotes, with the ones that are close.
        entries: Vec<String>,
    },
    /// The entries of `ignore` match every file.
    #[error("'{PATH}': `ignore` leaves no file of the repository to check")]
    AllIgnored,
}

impl LintConfig {
    /// The config of the repository of `files`, read from where the files are.
    ///
    /// # Errors
    ///
    /// [`ConfigError`]; a [`dq_core::Error::Parse`] when it is no YAML. Exit
    /// code 3 for both. A [`GitError`] (exit 6) when git fails to hand it out.
    pub(crate) fn load(files: &mut RunFiles) -> anyhow::Result<Self> {
        // A git that fails says nothing of the config.
        let unread = |err: anyhow::Error| match err.downcast::<GitError>() {
            Ok(err) => anyhow::Error::new(err),
            Err(err) => anyhow::Error::new(ConfigError::Unread {
                reason: err.to_string(),
            }),
        };
        for link in [DIRECTORY, PATH] {
            if files.is_link(Utf8Path::new(link)) {
                return Err(ConfigError::Linked { link }.into());
            }
        }
        let misspelled = files.find(Utf8Path::new(MISSPELLED)).map_err(unread)?;
        if misspelled.is_some() {
            return Err(ConfigError::Misspelled.into());
        }
        match files.find(Utf8Path::new(PATH)).map_err(unread)? {
            Some(bytes) => Self::parse(&bytes),
            None => Ok(Self::default()),
        }
    }

    fn parse(bytes: &[u8]) -> anyhow::Result<Self> {
        let document = dq_core::parse_yaml_stream_with_spans(bytes)
            .map_err(|err| name_source(err, Utf8Path::new(PATH)))?;
        let invalid = |reason: String| ConfigError::Invalid { reason };
        let config: Self = match document.value().to_serde_json() {
            serde_json::Value::Null => Self::default(),
            settings @ serde_json::Value::Object(_) => {
                serde_json::from_value(settings).map_err(|err| invalid(err.to_string()))?
            }
            _ => {
                let reason = "it must be a mapping with the keys `rules`, `ignore` and `override`";
                return Err(invalid(reason.to_owned()).into());
            }
        };
        let mut rules = config.rules.iter().flatten();
        if let Some(entry) = rules.find(|entry| may_leave(entry)) {
            let entry = entry.clone();
            return Err(ConfigError::OutsideRules { entry }.into());
        }
        Ok(config)
    }
}

impl Overrides {
    /// Take the rules that are off out of `sets`, the loaded ones, and give the
    /// others their severity. With `unknown_allowed` an id no rule has is no
    /// error: the rules are not those the config was written for.
    ///
    /// # Errors
    ///
    /// Exit 3 for an id no loaded rule has: [`ConfigError::OwnResult`] for one
    /// of dq's own results, and else [`ConfigError::UnknownRules`] unless one of
    /// `@std` has it.
    pub(crate) fn apply(
        &self,
        sets: &mut [RuleSet],
        unknown_allowed: bool,
    ) -> Result<TurnedOff, ConfigError> {
        self.ensure_known(sets, unknown_allowed)?;
        let mut off = TurnedOff::default();
        for set in &mut *sets {
            let is_own = !matches!(set.source, RuleSource::Std(_));
            set.rules.retain_mut(|rule| match self.0.get(&rule.id) {
                None => true,
                Some(Override::Off) => {
                    off.ids.insert(rule.id.clone());
                    off.has_own |= is_own;
                    false
                }
                Some(Override::Severity(severity)) => {
                    rule.set_severity(*severity);
                    true
                }
            });
        }
        self.warn_of_nested(sets);
        Ok(off)
    }

    fn ensure_known(&self, loaded: &[RuleSet], unknown_allowed: bool) -> Result<(), ConfigError> {
        let has = |sets: &[RuleSet], id: &str| {
            let mut rules = sets.iter().flat_map(|set| &set.rules);
            rules.any(|rule| rule.id == id)
        };
        let mut unknown: Vec<&String> = self.0.keys().collect();
        unknown.retain(|id| !has(loaded, id));
        if let Some(entry) = unknown.iter().find(|id| OWN_RESULTS.contains(&id.as_str())) {
            let entry = (*entry).clone();
            return Err(ConfigError::OwnResult { entry });
        }
        if unknown.is_empty() || unknown_allowed {
            return Ok(());
        }
        // Reading all of `@std` takes a while, and most runs need none of it.
        let namespaces = dq_lint::list_std_rulesets().iter();
        let std: Vec<RuleSet> = namespaces
            .filter_map(|name| RuleSet::from_std(name).ok())
            .collect();
        unknown.retain(|id| !has(&std, id));
        if unknown.is_empty() {
            return Ok(());
        }
        let known: Vec<&Rule> = loaded.iter().chain(&std).flat_map(|s| &s.rules).collect();
        let entries = unknown.iter().map(|id| {
            let close = close_ids(id, &known);
            if close.is_empty() {
                format!("'{id}'")
            } else {
                format!("'{id}' (did you mean: {})", close.join(", "))
            }
        });
        Err(ConfigError::UnknownRules {
            entries: entries.collect(),
        })
    }

    /// Name each entry that leaves findings under its id as they are: those of
    /// a composite in `sets` that has another id.
    fn warn_of_nested(&self, sets: &[RuleSet]) {
        for id in self.0.keys() {
            let rules = sets.iter().flat_map(|set| &set.rules);
            let outer: IndexSet<&str> = rules
                .filter(|rule| rule.id != *id && reports_as(rule, id))
                .map(|rule| rule.id.as_str())
                .collect();
            for outer in outer {
                tracing::warn!(
                    rule_id = %id,
                    composite = %outer,
                    "`override` in {PATH} leaves the findings a composite rule reports under this \
                     id as they are; override the composite",
                );
            }
        }
    }
}

/// The rules [`Overrides::apply`] took out.
#[derive(Debug, Default)]
pub(crate) struct TurnedOff {
    /// Their ids.
    pub(crate) ids: IndexSet<String>,
    /// One of them is not of `@std`.
    pub(crate) has_own: bool,
}

/// The rules of `known` whose id may be meant by `id`: the composite that
/// reports under it, else those spelled alike.
fn close_ids(id: &str, known: &[&Rule]) -> Vec<String> {
    if let Some(outer) = known.iter().find(|rule| reports_as(rule, id)) {
        return vec![outer.id.clone()];
    }
    let ids: IndexSet<&str> = known.iter().map(|rule| rule.id.as_str()).collect();
    dq_core::pointer::did_you_mean(id, &ids.into_iter().collect::<Vec<_>>())
}

/// Whether `rule` is a composite with findings under `id`, which is not its
/// own: that of the innermost rule, or `<id>.parse-failed` of it or of a
/// composite nested in it.
fn reports_as(rule: &Rule, id: &str) -> bool {
    let Check::Composite { nested, .. } = &rule.check else {
        return false;
    };
    let is_leaf = !matches!(nested.check, Check::Composite { .. });
    id.strip_suffix(".parse-failed") == Some(rule.id.as_str())
        || is_leaf && nested.id == id
        || reports_as(nested, id)
}

/// Whether the source `entry` of rules, taken from the root of the repository,
/// may be outside it.
fn may_leave(entry: &str) -> bool {
    let is_inner = |part| matches!(part, Utf8Component::Normal(_) | Utf8Component::CurDir);
    !entry.starts_with("@std/") && !Utf8Path::new(entry).components().all(is_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit_code::{PARSE_ERROR, exit_code_for_error};

    #[test]
    fn every_key_is_optional() {
        let rules = Some(vec!["a".to_owned(), "@std/k8s".to_owned()]);
        let ignore = vec!["x/**".to_owned()];
        for (text, expected) in [
            ("", LintConfig::default()),
            ("# nothing\n", LintConfig::default()),
            ("{}\n", LintConfig::default()),
            ("override:\n", LintConfig::default()),
            (
                "rules: [a, '@std/k8s']\n",
                LintConfig {
                    rules,
                    ..LintConfig::default()
                },
            ),
            (
                "rules: []\nignore: [x/**]\n",
                LintConfig {
                    rules: Some(Vec::new()),
                    ignore,
                    ..LintConfig::default()
                },
            ),
        ] {
            let config = LintConfig::parse(text.as_bytes()).expect(text);
            assert_eq!(config, expected, "{text}");
        }
    }

    #[test]
    fn anything_else_is_an_error_that_names_the_file() {
        for (text, word) in [
            ("ignored: [a]\n", "ignored"),
            ("rules: a\n", "expected a sequence"),
            ("ignore: [1]\n", "expected a string"),
            ("- a\n", "mapping"),
            ("[]\n", "mapping"),
            ("a\n", "mapping"),
            ("rules: []\n---\nrules: []\n", "mapping"),
            ("rules: [a\n", ""),
            ("rules: [a, ../b]\n", "'../b'"),
            ("rules: [a/../b]\n", "'a/../b'"),
            ("rules: [/a]\n", "'/a'"),
            ("override: [a.b]\n", "`override` must be a mapping"),
            ("override: {a.b: false}\n", "'a.b': false is none of `off`"),
            ("override: {a.b: true}\n", "'a.b': true is none of `off`"),
            ("override: {a.b: }\n", "'a.b': null is none of `off`"),
            ("override: {a.b: Off}\n", "'a.b': \"Off\" is none of `off`"),
            ("override: {a.b: off, a.b: warn}\n", "\"a.b\""),
            (
                "override: {1: off, '1': warn}\n",
                "duplicate entry with key 1",
            ),
        ] {
            let err = LintConfig::parse(text.as_bytes()).expect_err(text);
            assert_eq!(exit_code_for_error(&err), PARSE_ERROR, "{text}");
            let shown = err.to_string();
            assert!(shown.contains(PATH) && shown.contains(word), "{shown}");
        }
    }

    const RULES: &str = "
- {id: a.one, description: d, severity: error, match: {format: yaml}, check: {jq: ., message: m}}
- {id: a.two, description: d, severity: error, match: {format: yaml}, check: {jq: ., message: m}}
- id: a.outer
  description: d
  severity: error
  match: {format: yaml}
  check:
    extract: .
    message: m
    nested: {id: b.leaf, description: d, severity: error, match: {format: json}, check: {jq: ., message: m}}
";

    fn loaded() -> Vec<RuleSet> {
        // Twice, as two sources may name one rule.
        let set = RuleSet::from_str(RULES, dq_exec::RuleSource::Inline).expect("rules");
        vec![set.clone(), set]
    }

    fn overrides(text: &str) -> Overrides {
        let text = format!("override: {text}\n");
        LintConfig::parse(text.as_bytes())
            .expect("config")
            .overrides
    }

    #[test]
    fn an_override_changes_every_rule_with_its_id() {
        let mut sets = loaded();
        let off = overrides("{a.one: off, a.outer: warn, k8s.no-latest-tag: off}")
            .apply(&mut sets, false)
            .expect("known ids");
        // The rule of `@std` is not loaded, so none is turned off.
        assert_eq!(off.ids.into_iter().collect::<Vec<_>>(), ["a.one"]);
        assert!(off.has_own);
        for set in &sets {
            let rules: Vec<_> = set.rules.iter().map(|r| (&*r.id, r.severity)).collect();
            assert_eq!(
                rules,
                [("a.two", Severity::Error), ("a.outer", Severity::Warn)]
            );
            let Check::Composite { nested, .. } = &set.rules[1].check else {
                panic!("a composite");
            };
            assert_eq!(nested.severity, Severity::Warn);
        }
    }

    #[test]
    fn an_id_no_rule_has_is_an_error_with_the_close_ones() {
        for (id, shown) in [
            ("a.onne", "'a.onne' (did you mean: a.one)"),
            ("k8s.no-latest-tg", "(did you mean: k8s.no-latest-tag)"),
            ("b.leaf", "'b.leaf' (did you mean: a.outer)"),
            ("a.outer.parse-failed", "(did you mean: a.outer)"),
            ("nothing.like-it", "has the id 'nothing.like-it'; correct"),
        ] {
            let overrides = overrides(&format!("{{{id}: off}}"));
            let err = overrides.apply(&mut loaded(), false).expect_err(id);
            let err = err.to_string();
            assert!(err.contains(PATH) && err.contains(shown), "{err}");

            let off = overrides.apply(&mut loaded(), true).expect(id);
            assert!(off.ids.is_empty(), "{id}: {off:?}");
        }
    }

    #[test]
    fn a_result_of_dq_itself_is_refused_unless_a_rule_has_its_id() {
        for id in OWN_RESULTS {
            let overrides = overrides(&format!("{{{id}: off}}"));
            for unknown_allowed in [false, true] {
                let err = overrides.apply(&mut loaded(), unknown_allowed);
                assert!(matches!(err, Err(ConfigError::OwnResult { .. })), "{id}");
            }
            let mut sets = loaded();
            sets[0].rules[0].id = id.to_owned();
            assert!(overrides.apply(&mut sets, false).is_ok(), "{id}");
        }
    }

    #[test]
    fn a_composite_reports_as_its_innermost_rule_and_its_failures() {
        let sets = loaded();
        let reports = |rule: usize, id: &str| reports_as(&sets[0].rules[rule], id);
        assert!(reports(2, "b.leaf") && reports(2, "a.outer.parse-failed"));
        assert!(!reports(2, "a.outer") && !reports(2, "a.outer.x"));
        assert!(!reports(0, "a.one") && !reports(0, "a.one.parse-failed"));
    }
}
