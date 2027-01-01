//! Which files a rule takes by their paths: `match.glob` and `match.not`, for
//! a rule, a source of one over several files and a nested rule alike.

use globset::{GlobBuilder, GlobMatcher};

use crate::error::{ExecError, Result};
use crate::rule::RuleMatch;

/// The globs of one `match`, compiled.
#[derive(Debug, Clone)]
pub(crate) struct FileGlobs {
    /// One of these must match; without any, every path will do.
    takes: Vec<GlobMatcher>,
    /// None of these may match.
    leaves_out: Vec<GlobMatcher>,
}

impl FileGlobs {
    /// Compile the globs of `match_`, of the rule `rule_id`.
    ///
    /// # Errors
    ///
    /// [`ExecError::GlobCompile`] for the first that is no glob.
    pub(crate) fn compile(match_: &RuleMatch, rule_id: &str) -> Result<Self> {
        let compile = |globs: &[String]| {
            globs
                .iter()
                .map(|glob| compile_glob(glob, match_.segments, rule_id))
                .collect::<Result<_>>()
        };
        Ok(Self {
            takes: compile(&match_.glob)?,
            leaves_out: compile(&match_.not)?,
        })
    }

    /// Whether the file at `path` is taken. `./k8s/a.yaml` and `k8s/a.yaml`
    /// name one file, so a leading `./` does not count.
    pub(crate) fn admit(&self, path: &str) -> bool {
        let path = without_current_dir(path);
        let one_of = |globs: &[GlobMatcher]| globs.iter().any(|glob| glob.is_match(path));
        (self.takes.is_empty() || one_of(&self.takes)) && !one_of(&self.leaves_out)
    }
}

/// Compile a glob of a rule that is matched against the file under check. The
/// paths have no leading `./` ([`without_current_dir`]), so the pattern's does
/// not count either. With `segments`, `*` and `?` do not cross a `/`.
pub(crate) fn compile_glob(pattern: &str, segments: bool, rule_id: &str) -> Result<GlobMatcher> {
    let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
    let glob = GlobBuilder::new(pattern)
        .literal_separator(segments)
        .build()
        .map_err(|err| ExecError::GlobCompile {
            rule_id: rule_id.to_owned(),
            source: err,
        })?;
    Ok(glob.compile_matcher())
}

/// `path` without a leading `./` (`.\` too, where that is a separator).
pub(crate) fn without_current_dir(path: &str) -> &str {
    path.strip_prefix('.')
        .and_then(|rest| rest.strip_prefix(std::path::is_separator))
        .unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn globs(glob: &[&str], not: &[&str], segments: bool) -> Result<FileGlobs> {
        let owned = |globs: &[&str]| globs.iter().map(|g| (*g).to_owned()).collect();
        let match_ = RuleMatch {
            glob: owned(glob),
            not: owned(not),
            segments,
            ..RuleMatch::default()
        };
        FileGlobs::compile(&match_, "t.r")
    }

    #[test]
    fn a_path_needs_one_of_the_globs_and_none_of_those_left_out() {
        type List = &'static [&'static str];
        let cases: [(List, List, bool, &str, bool); 9] = [
            (&[], &[], false, "a/b.sh", true),
            (&["*.md", "a/*"], &[], false, "a/b.sh", true),
            (&["*.md", "c/*"], &[], false, "a/b.sh", false),
            (&["a/*"], &["*.sh"], false, "a/b.sh", false),
            (&[], &["c/**"], false, "a/b.sh", true),
            (&["*.sh"], &[], false, "a/b.sh", true),
            (&["*.sh"], &[], true, "a/b.sh", false),
            (&["./a/*.sh"], &[], true, "./a/b.sh", true),
            (&[], &["*.sh"], true, "a/b.sh", true),
        ];
        for (glob, not, segments, path, taken) in cases {
            let globs = globs(glob, not, segments).expect("globs");
            assert_eq!(globs.admit(path), taken, "{glob:?} {not:?} {segments}");
        }
    }

    #[test]
    fn a_bad_glob_in_either_list_is_an_error() {
        for (glob, not) in [(&["a", "b["][..], &[][..]), (&[][..], &["b["][..])] {
            let err = globs(glob, not, false).expect_err("no glob");
            assert!(matches!(err, ExecError::GlobCompile { .. }), "{err}");
            assert!(err.to_string().contains("b["), "{err}");
        }
    }
}
