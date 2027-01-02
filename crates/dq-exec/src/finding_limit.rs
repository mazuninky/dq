//! How many findings of one rule in one file a report shows.
//!
//! A rule that misses what a big file is about finds something on every line
//! of it, and nobody reads the thousandth. So a report shows no more, and says
//! so with one more finding, [`MORE`]. The limit is about that alone: the rule
//! checks the whole file, and what raises there, what an `except` entry covers
//! and the exit code are as without it. `dq test` and `dq fix` count on every
//! finding and have no limit.

use crate::diagnostic::Severity;

/// The findings of one rule in one file that are shown.
const MAX_SHOWN: usize = 1000;

/// The message of the finding in the place of those left out.
pub(crate) const MORE: &str = "more than 1000 findings in this file; the rest are not shown";

/// The findings of one rule in one file, over its text and its documents. Those
/// an `except` entry covers do not count.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FindingLimit {
    /// How many more are shown.
    room: usize,
    /// The severity of the last [`Finding::More`].
    said: Option<Severity>,
}

/// What to do with a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Finding {
    /// Report it.
    Shown,
    /// Report [`MORE`] in its place.
    More,
    /// Nothing: [`MORE`] stands for it.
    LeftOut,
}

impl Default for FindingLimit {
    /// No finding yet.
    fn default() -> Self {
        Self {
            room: MAX_SHOWN,
            said: None,
        }
    }
}

impl FindingLimit {
    /// Count a finding of `severity`.
    pub(crate) fn count(&mut self, severity: Severity) -> Finding {
        if self.room > 0 {
            self.room -= 1;
            Finding::Shown
        } else if self.said.is_none_or(|said| severity.is_worse_than(said)) {
            // The exit code is that of the worst finding, shown or not.
            self.said = Some(severity);
            Finding::More
        } else {
            Finding::LeftOut
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn what_is_past_the_limit_is_said_once() {
        let mut limit = FindingLimit::default();
        for _ in 0..MAX_SHOWN {
            assert_eq!(limit.count(Severity::Warn), Finding::Shown);
        }
        assert_eq!(limit.count(Severity::Warn), Finding::More);
        assert_eq!(limit.count(Severity::Warn), Finding::LeftOut);
    }

    /// An error past the limit must not pass for a warning.
    #[test]
    fn a_worse_finding_past_the_limit_is_said_too() {
        let mut limit = FindingLimit::default();
        for _ in 0..MAX_SHOWN {
            limit.count(Severity::Info);
        }
        assert_eq!(limit.count(Severity::Info), Finding::More);
        assert_eq!(limit.count(Severity::Info), Finding::LeftOut);
        assert_eq!(limit.count(Severity::Error), Finding::More);
        assert_eq!(limit.count(Severity::Warn), Finding::LeftOut);
    }
}
