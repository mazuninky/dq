//! `.dq/config.yaml`: what `dq lint` over a repository checks with, and which
//! files it leaves out. A run over named files does not read it.
//!
//! ```yaml
//! rules: [.dq/rules, "@std/github-actions"] # as --rules, from the root
//! ignore: ["**/testdata/**"] # globs: no rule sees these files
//! ```

use camino::{Utf8Component, Utf8Path};
use serde::Deserialize;

use crate::commands::io_helpers::name_source;
use crate::commands::lint_files::RunFiles;
use crate::git::GitError;

/// Where the settings and rules of a repository are, from its root.
pub(crate) const DIRECTORY: &str = ".dq";
/// Where the config is, from the root of the repository.
pub(crate) const PATH: &str = ".dq/config.yaml";
/// What the config is taken for when it is spelled so.
const MISSPELLED: &str = ".dq/config.yml";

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
                let reason = "it must be a mapping with the keys `rules` and `ignore`";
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
            (
                "rules: [a, '@std/k8s']\n",
                LintConfig {
                    rules,
                    ignore: Vec::new(),
                },
            ),
            (
                "rules: []\nignore: [x/**]\n",
                LintConfig {
                    rules: Some(Vec::new()),
                    ignore,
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
        ] {
            let err = LintConfig::parse(text.as_bytes()).expect_err(text);
            assert_eq!(exit_code_for_error(&err), PARSE_ERROR, "{text}");
            let shown = err.to_string();
            assert!(shown.contains(PATH) && shown.contains(word), "{shown}");
        }
    }
}
