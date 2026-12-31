//! How `lint`, `check`, `fix` and `rules add` spell the file of a rule.
//!
//! The loader finds rules by full paths ([`dq_exec::Rule::file`]). A user reads
//! them from a directory: the results of a report from the one its other paths
//! are relative to ([`shown_from`]), an error on stderr from the working
//! directory ([`error_from`]).

use camino::{Utf8Path, Utf8PathBuf};
use dq_exec::ExecError;

use crate::commands::lint_files::below;

/// `file` as it is named from `dir`: below it, or with the `..` it was given
/// with. A file somewhere else keeps its path.
pub(crate) fn shown_from(file: &Utf8Path, dir: &Utf8Path) -> Utf8PathBuf {
    let shown = below(file, dir).or_else(|| file.strip_prefix(dir).ok().map(Utf8Path::to_owned));
    shown.unwrap_or_else(|| file.to_owned())
}

/// Turns an error of the rules into the command's own, with the rule file it
/// names, if any, as it is named from the working directory `cwd`. `root` is the
/// directory of the run: `cwd` too, or the repository `cwd` is in, whose rules
/// may be above it.
pub(crate) fn error_from(cwd: &Utf8Path, root: &Utf8Path) -> impl Fn(ExecError) -> anyhow::Error {
    move |err| {
        anyhow::Error::new(match err {
            ExecError::InRuleFile { path, error } => ExecError::InRuleFile {
                path: above(&path, cwd, root).unwrap_or_else(|| shown_from(&path, cwd)),
                error,
            },
            err => err,
        })
    }
}

/// `file` of the repository at `root` from `cwd`, which it is not below.
fn above(file: &Utf8Path, cwd: &Utf8Path, root: &Utf8Path) -> Option<Utf8PathBuf> {
    if below(file, cwd).is_some() {
        return None;
    }
    let file = below(file, root)?;
    let mut dir = cwd.strip_prefix(root).ok()?;
    let mut shown = Utf8PathBuf::new();
    while !file.starts_with(dir) {
        shown.push("..");
        dir = dir.parent()?;
    }
    shown.push(file.strip_prefix(dir).ok()?);
    Some(shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_file_is_named_from_the_directory_of_the_report() {
        for (file, shown) in [
            ("/w/rules/a.yml", "rules/a.yml"),
            ("/w/./rules/a.yml", "rules/a.yml"),
            ("/w/sub/../rules/a.yml", "rules/a.yml"),
            ("/w/../shared/a.yml", "../shared/a.yml"),
            ("/etc/a.yml", "/etc/a.yml"),
            ("rules/a.yml", "rules/a.yml"),
        ] {
            assert_eq!(shown_from(file.into(), "/w".into()), shown, "{file}");
        }
    }

    #[test]
    fn an_error_names_the_rule_file_from_the_working_directory() {
        let shown = |file: &str, cwd: &str, root: &str| {
            let err = ExecError::InRuleFile {
                path: file.into(),
                error: Box::new(ExecError::NoFormat {
                    rule_id: "a".to_owned(),
                }),
            };
            let err = error_from(cwd.into(), root.into())(err);
            match err.downcast_ref::<ExecError>() {
                Some(ExecError::InRuleFile { path, .. }) => path.as_str().replace('\\', "/"),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(shown("/w/rules/a.yml", "/w", "/w"), "rules/a.yml");
        // The rules of the repository, from a directory in it.
        assert_eq!(shown("/w/.dq/a.yml", "/w/x/y", "/w"), "../../.dq/a.yml");
        assert_eq!(shown("/w/x/r/a.yml", "/w/x/y", "/w"), "../r/a.yml");
        assert_eq!(shown("/w/x/y/r/a.yml", "/w/x/y", "/w"), "r/a.yml");
        assert_eq!(shown("/etc/a.yml", "/w/x", "/w"), "/etc/a.yml");
    }
}
