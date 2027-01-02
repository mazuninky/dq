//! Checking one file of a `lint` or `check` run.
//!
//! [`FileCheck::check`] may run on any thread. What it finds goes into a
//! [`CheckedFile`] and nowhere else, so that the run can put the files together
//! in their order, whichever is done first. What it logs is about the file.

use camino::Utf8Path;
use dq_exec::{
    Diagnostic, Evaluation, Evaluator, FileFacts, RuleError, RuleInput, RuleReach, Severity,
};

use crate::cli::{Cli, DocSelector};
use crate::commands::io_helpers::{checked_index, parse_for_lint, skip_out_of_range};
use crate::commands::lint_files::{Disk, LintFile};
use crate::commands::plugin_loader::LoadedPlugins;
use crate::commands::rule_coverage::FileReach;
use crate::error::DocOutOfRange;

/// What checks the files of a run.
pub(crate) struct FileCheck<'e> {
    pub(crate) cli: &'e Cli,
    pub(crate) evaluator: &'e Evaluator,
    /// `None` when there is not one.
    pub(crate) plugins: Option<&'e LoadedPlugins>,
    /// Where a file is read from whose content did not come with it.
    pub(crate) disk: Disk,
    /// The user named the files: each is parsed even if no rule is for it.
    pub(crate) named: bool,
    /// The run has more than one file, or is over a repository.
    pub(crate) several: bool,
    /// `--allow-rule-errors`: a rule that raises is a warning.
    pub(crate) allow_rule_errors: bool,
    /// A rule has an `except` entry.
    pub(crate) has_exceptions: bool,
}

/// A file to check.
pub(crate) struct FileToCheck<'e> {
    pub(crate) listed: &'e LintFile,
    /// What the rules over several files take from it, when there are any and it
    /// is no link.
    pub(crate) facts: Option<FileFacts<'e>>,
    /// What was read of it; `None` when it is still to be read from the disk.
    pub(crate) content: Option<anyhow::Result<Vec<u8>>>,
}

/// What checking a file gave.
pub(crate) struct CheckedFile<'e> {
    pub(crate) listed: &'e LintFile,
    /// The findings, in the order of the report.
    pub(crate) found: Vec<Found>,
    /// A plugin has checked a document.
    pub(crate) plugins_ran: bool,
    /// How far the rules got.
    pub(crate) reach: FileReach,
    /// The facts of the file, with what is wrong with it.
    pub(crate) facts: Option<FileFacts<'e>>,
    pub(crate) end: End,
}

/// Something a file holds.
pub(crate) enum Found {
    /// What the rules say of the text or one document; left out when it is
    /// nothing.
    Rules(Evaluation),
    /// A rule over several files raised on a document.
    RuleError(RuleError),
    /// What a plugin says of a document.
    Plugin(Vec<Diagnostic>),
    /// `--doc N` left out a document the `except` entries of a rule may be
    /// about. The reach of the rules before a document is read.
    LeftOut(Vec<RuleReach>),
}

/// How the work on a file ended.
pub(crate) enum End {
    /// No document of it was needed.
    NotParsed,
    /// Every document there was to check is.
    Checked,
    /// It has no document `--doc N`.
    Lacks(DocOutOfRange),
    /// It does not parse or cannot be read.
    Faulty(Fault),
    /// The run cannot go on.
    Failed(anyhow::Error),
}

/// What is wrong with a file.
pub(crate) struct Fault {
    /// The result it is in a structured report.
    pub(crate) diagnostic: Diagnostic,
    pub(crate) err: anyhow::Error,
    /// How far each rule got, had it been able to go on.
    pub(crate) about: Vec<RuleReach>,
}

/// What there is to do with a file, from its name and format.
struct Plan {
    without_document: Vec<RuleReach>,
    /// A rule on text is for it.
    on_text: bool,
    /// A rule, or a plugin, is for its documents.
    checks: bool,
    /// Its documents are to be parsed, to check them or for their facts.
    parses: bool,
}

impl<'e> FileCheck<'e> {
    /// Whether anything of the file is to be read.
    pub(crate) fn needs_content(&self, listed: &LintFile, facts: Option<&FileFacts<'_>>) -> bool {
        let plan = self.plan(listed, facts);
        plan.on_text || plan.parses
    }

    fn plan(&self, listed: &LintFile, facts: Option<&FileFacts<'_>>) -> Plan {
        let without_document = self
            .evaluator
            .reach_before_documents(&listed.path, listed.format_name());
        let on_text = listed.checked && without_document.contains(&RuleReach::NoText);
        let checks = listed.checked
            && (self.named && !on_text
                || without_document.contains(&RuleReach::NoDocument)
                || self.plugins.is_some() && listed.format.is_some());
        let gathers = facts.is_some_and(FileFacts::is_wanted);
        Plan {
            without_document,
            on_text,
            checks,
            parses: listed.format.is_some() && (checks || gathers),
        }
    }

    /// Check `file`. It is read once, for the rules on text and the others, and
    /// not parsed for the former alone.
    pub(crate) fn check(&self, file: FileToCheck<'e>) -> CheckedFile<'e> {
        let FileToCheck {
            listed,
            facts,
            content,
        } = file;
        let plan = self.plan(listed, facts.as_ref());
        let mut checked = CheckedFile {
            listed,
            found: Vec::new(),
            plugins_ran: false,
            reach: FileReach::before_documents(Vec::new()),
            facts,
            end: End::NotParsed,
        };
        checked.end = self
            .check_into(&mut checked, plan, content)
            .unwrap_or_else(End::Failed);
        checked
    }

    /// [`Self::check`] into `checked`.
    fn check_into(
        &self,
        checked: &mut CheckedFile<'e>,
        plan: Plan,
        content: Option<anyhow::Result<Vec<u8>>>,
    ) -> anyhow::Result<End> {
        let listed = checked.listed;
        let (path, format_name) = (&*listed.path, listed.format_name());
        let read = match content {
            Some(read) => read,
            None if plan.on_text || plan.parses => self.disk.read_listed(listed),
            None => Ok(Vec::new()),
        };
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(err) => {
                // No rule has seen the text either: to those on it the file is
                // as unknown as to the others.
                let unseen = plan.without_document.iter().map(|reach| match reach {
                    RuleReach::NoText => RuleReach::NoDocument,
                    other => *other,
                });
                let unseen: Vec<_> = unseen.collect();
                checked.reach = FileReach::before_documents(unseen.clone());
                let fault = Fault::of(path, err, unseen)?;
                if let Some(facts) = &mut checked.facts {
                    facts.mark_unread();
                }
                return Ok(End::Faulty(fault));
            }
        };
        let mut evaluation = self
            .evaluator
            .file(path, format_name, self.allow_rule_errors);
        checked.reach = FileReach::before_documents(if plan.on_text {
            self.record(&mut checked.found, evaluation.text(&bytes))
        } else {
            plan.without_document.clone()
        });
        let Some(format) = listed.format.filter(|_| plan.parses) else {
            return Ok(End::NotParsed);
        };
        // The document knows where its nodes stand, which is how a finding
        // at a pointer gets its line and column.
        let doc = match parse_for_lint(path, format, bytes.into(), self.cli.template_mode()) {
            Ok(doc) => doc,
            Err(err) => {
                let fault = Fault::of(path, err, plan.without_document)?;
                if let Some(facts) = &mut checked.facts {
                    facts.mark_unparsed();
                }
                return Ok(End::Faulty(fault));
            }
        };
        // Over several files, one without document N is skipped with a note on
        // stderr; a single file without it — or a run where no file holds it —
        // is exit 2.
        let only = match self.cli.doc {
            Some(DocSelector::Index(index)) => {
                match skip_out_of_range(checked_index(&doc, index, path), self.several)? {
                    Ok(index) => Some(index),
                    Err(reason) => return Ok(End::Lacks(reason)),
                }
            }
            Some(DocSelector::All) | None => None,
        };
        // Each document of a multi-document stream is linted as a document
        // of its own — `match.filter`, `check`, `loc.*`, composite
        // `extract` and plugins all see one document, as they would in a
        // file of its own. `--doc N` keeps only document N.
        let parts = doc.stream_documents();
        if plan.checks
            && only.is_some()
            && self.has_exceptions
            && parts.as_ref().is_some_and(|parts| parts.len() > 1)
        {
            let left_out = Found::LeftOut(plan.without_document.clone());
            checked.found.push(left_out);
        }
        let mut check_document = |ir: &dq_core::Ir<'_>| -> anyhow::Result<()> {
            // Made once, whatever number of rules ask for it.
            let input = RuleInput::new(*ir);
            if plan.checks {
                let reached = self.record(&mut checked.found, evaluation.document(&input));
                checked.reach.add_document(reached);
            }
            if let Some(facts) = &mut checked.facts {
                for error in facts.add_document(&input) {
                    if self.allow_rule_errors {
                        error.warn();
                    } else {
                        checked.found.push(Found::RuleError(error));
                    }
                }
            }
            if let Some(loaded) = self.plugins.filter(|_| plan.checks)
                && let Some(runtime) = loaded.runtime.as_ref()
            {
                for handle in &loaded.handles {
                    let found = runtime.invoke_lint(handle, ir, Some(path));
                    let found = found.map_err(anyhow::Error::new)?;
                    checked.found.push(Found::Plugin(found));
                    checked.plugins_ran = true;
                }
            }
            Ok(())
        };
        match parts {
            Some(parts) => {
                for part in parts.iter().filter(|p| only.is_none_or(|i| p.index() == i)) {
                    check_document(&part.as_ir())?;
                }
            }
            None => check_document(&doc.as_ir())?,
        }
        Ok(End::Checked)
    }

    /// Keep what the rules say of the text or a document. Returns how far each
    /// rule got ([`Evaluation::reached`]).
    fn record(&self, found: &mut Vec<Found>, evaluation: Evaluation) -> Vec<RuleReach> {
        let reached = evaluation.reached.clone();
        // A stream may have very many documents, most without a finding.
        let is_empty = evaluation.diagnostics.is_empty()
            && evaluation.suppressed.is_empty()
            && evaluation.rule_errors.is_empty();
        if self.has_exceptions || !is_empty {
            found.push(Found::Rules(evaluation));
        }
        reached
    }
}

impl Fault {
    /// `err`, which kept `file` from loading, when that is a fault of the file:
    /// `lint.<kind>` — `lint.parse`, `lint.templated_file`
    /// (exit 3) as `validate` reports under `validate.<kind>`, at the error's line
    /// and column — line 1 for one about the whole file — and `lint.io`
    /// (exit 5), on line 1.
    ///
    /// # Errors
    ///
    /// Any other error as it is.
    fn of(file: &Utf8Path, err: anyhow::Error, about: Vec<RuleReach>) -> anyhow::Result<Self> {
        let Some(core) = err.downcast_ref::<dq_core::Error>() else {
            return Err(err);
        };
        let (line, col, message) = match core {
            dq_core::Error::Parse { message, .. } => {
                let (line, col) = core.place().unwrap_or((1, 1));
                (line, col, message.clone())
            }
            dq_core::Error::TemplatedFile { line, .. } => (*line, 0, core.to_string()),
            dq_core::Error::Io { source, .. } => (1, 1, format!("cannot be read: {source}")),
            _ => return Err(err),
        };
        let diagnostic = Diagnostic {
            rule_id: format!("lint.{}", core.kind_name()),
            severity: Severity::Error,
            message,
            file: Some(file.to_path_buf()),
            line,
            col,
            references: Vec::new(),
        };
        Ok(Self {
            diagnostic,
            err,
            about,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8PathBuf;
    use pretty_assertions::assert_eq;

    #[test]
    fn a_file_that_cannot_be_read_is_a_result_of_its_own() {
        let err = anyhow::Error::new(dq_core::Error::Io {
            path: Utf8PathBuf::from("b.yaml"),
            source: std::io::Error::other("no access"),
        });
        let fault = Fault::of(Utf8Path::new("b.yaml"), err, Vec::new()).expect("a fault");
        let diagnostic = fault.diagnostic;
        assert_eq!(diagnostic.rule_id, "lint.io");
        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(diagnostic.message, "cannot be read: no access");
        assert_eq!((diagnostic.line, diagnostic.col), (1, 1));
    }

    #[test]
    fn a_file_that_does_not_parse_as_a_whole_is_a_result_on_its_first_line() {
        let err = anyhow::Error::new(dq_core::Error::Parse {
            file: Some(Utf8PathBuf::from("b.json")),
            line: 0,
            col: 0,
            span: 0..0,
            snippet: String::new(),
            message: "too large".to_owned(),
        });
        let fault = Fault::of(Utf8Path::new("b.json"), err, Vec::new()).expect("a fault");
        let diagnostic = fault.diagnostic;
        assert_eq!(diagnostic.rule_id, "lint.parse");
        assert_eq!(diagnostic.message, "too large");
        assert_eq!((diagnostic.line, diagnostic.col), (1, 1));
    }

    #[test]
    fn what_is_no_fault_of_the_file_ends_the_run() {
        let err = Fault::of(Utf8Path::new("a"), anyhow::anyhow!("git"), Vec::new());
        assert_eq!(err.err().map(|err| err.to_string()), Some("git".to_owned()));
    }
}
