//! `dq lint` over a git repository, driven through the real binary: which
//! files a run checks and opens, `--staged` and `--changed`, rules over
//! several files, `.dq/config.yaml`, and what the report names.

#[path = "lint_repository/changed.rs"]
mod changed;
#[path = "lint_repository/collect.rs"]
mod collect;
#[path = "lint_repository/config.rs"]
mod config;
#[path = "lint_repository/console.rs"]
mod console;
#[cfg(unix)]
#[path = "lint_repository/environment.rs"]
mod environment;
#[path = "lint_repository/listing.rs"]
mod listing;
#[path = "lint_repository/min_version.rs"]
mod min_version;
#[path = "lint_repository/names.rs"]
mod names;
#[path = "lint_repository/opening.rs"]
mod opening;
#[path = "lint_repository/outcome.rs"]
mod outcome;
#[path = "lint_repository/override_rules.rs"]
mod override_rules;
#[path = "lint_repository/parallel.rs"]
mod parallel;
mod parallel_corpus;
#[path = "lint_repository/repo.rs"]
mod repo;
#[path = "lint_repository/reports.rs"]
mod reports;
#[path = "lint_repository/rule_files.rs"]
mod rule_files;
#[path = "lint_repository/staged.rs"]
mod staged;
#[path = "lint_repository/text_rules.rs"]
mod text_rules;
#[cfg(unix)]
#[path = "lint_repository/unreadable.rs"]
mod unreadable;
