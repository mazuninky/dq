//! `dq test RULES_DIR` — run rule fixture tests under a directory.
//!
//! The handler bypasses the lint-engine [`crate::output::Reporter`] trait
//! because test results have their own shape (`{ "results": [...] }`) that
//! doesn't fit the canonical `{ "diagnostics": [...] }` envelope the lint
//! reporters expect. Instead, the handler matches on `cli.format` directly
//! and writes a per-format rendering. Supported formats:
//!
//! - `Console` (default) — TAP-like one-line-per-test.
//! - `Json` — machine-readable `{"results": [...]}` envelope.
//! - `Tap` — proper TAP 13 with YAML diagnostic blocks for failures.
//!
//! Other formats produce an `InvalidInput` rejection so the user gets a
//! clear error rather than malformed output.
//!
//! A failed case lists its `missing` and `extra` violations and the rule
//! expressions that `raised` a jq runtime error on the input — a rule
//! that raises fails its case even when no violation is expected. A rule no
//! case expects a finding of is an error on its rule file. YAML that holds no
//! rule is passed over, and counted under `-v`.
//!
//! Exit-code policy:
//! - Zero failures → exit 0.
//! - Any fail/error → exit 4 via [`crate::error::LintFail`].
//! - Neither rules nor fixtures found → exit 6 via [`crate::error::InvalidInput`].

use std::io::Write;

use dq_exec::{RuleTester, TestOutcome};

use crate::cli::{Cli, TestArgs};
use crate::error::{InvalidInput, LintFail};
use crate::output::tap::yaml_escape_double_quoted;
use crate::output::{OutputFormat, terminal_text};

/// Run the `test` command.
///
/// # Errors
///
/// - [`InvalidInput`] (exit 6) when the rules directory does not exist or
///   contains neither rules nor fixtures, or when an unsupported output format is set.
/// - [`LintFail`] (exit 4) when at least one test outcome is `Fail` or
///   `Error`.
/// - `dq_exec::ExecError` when the directory walk itself fails, or
///   `UnknownRule` (exit 6) for an `@std/<ns>` that does not exist.
pub fn run(cli: &Cli, args: &TestArgs, out: &mut dyn Write) -> anyhow::Result<()> {
    let outcomes = collect_outcomes(args)?;

    if outcomes.is_empty() {
        return Err(anyhow::Error::new(InvalidInput::new(format!(
            "neither rules nor fixtures under {dir}",
            dir = args.rules_dir,
        ))));
    }

    match cli.format {
        OutputFormat::Console => render_console(&outcomes, out)?,
        OutputFormat::Json => render_json(&outcomes, out)?,
        OutputFormat::Tap => render_tap(&outcomes, out)?,
        other => {
            return Err(anyhow::Error::new(InvalidInput::new(format!(
                "format '{other:?}' is not supported by `dq test` (use console / json / tap)"
            ))));
        }
    }

    let failures = outcomes
        .iter()
        .filter(|o| !matches!(o, TestOutcome::Pass { .. }))
        .count();
    if failures > 0 {
        return Err(anyhow::Error::new(LintFail { count: failures }));
    }
    Ok(())
}

/// Run the fixtures `args.rules_dir` names: `@std` (every standard
/// namespace, in order), `@std/<ns>` (one), or a directory on disk. The
/// `@std` prefix wins over a directory of that name, as in `--rules`.
fn collect_outcomes(args: &TestArgs) -> anyhow::Result<Vec<TestOutcome>> {
    let arg = args.rules_dir.as_str();
    if arg == "@std" {
        let mut outcomes = Vec::new();
        for ns in dq_lint::list_std_rulesets() {
            outcomes.extend(RuleTester::run_std(ns).map_err(anyhow::Error::new)?);
        }
        return Ok(outcomes);
    }
    if let Some(ns) = arg.strip_prefix("@std/") {
        return RuleTester::run_std(ns).map_err(anyhow::Error::new);
    }
    if !args.rules_dir.as_std_path().is_dir() {
        return Err(anyhow::Error::new(InvalidInput::new(format!(
            "rules directory does not exist or is not a directory: {dir}",
            dir = args.rules_dir,
        ))));
    }
    RuleTester::run_dir(&args.rules_dir).map_err(anyhow::Error::new)
}

/// What stands for the name of a case in an error that is about a file.
const NO_CASE: &str = "<file>";

/// A fixture's path, a case's name or an expected or actual diagnostic as
/// the console and TAP lines print it: one line, its controls escaped
/// ([`terminal_text`]) — they come from the fixture files.
fn shown<S: AsRef<str> + ?Sized>(text: &S) -> std::borrow::Cow<'_, str> {
    terminal_text(text.as_ref())
}

fn render_console(outcomes: &[TestOutcome], out: &mut dyn Write) -> std::io::Result<()> {
    let total = outcomes.len();
    let mut pass = 0;
    let mut fail = 0;
    let mut errors = 0;
    for outcome in outcomes {
        match outcome {
            TestOutcome::Pass { fixture, name } => {
                pass += 1;
                writeln!(out, "ok {}: {}", shown(fixture), shown(name))?;
            }
            TestOutcome::Fail {
                fixture,
                name,
                missing,
                extra,
                raised,
            } => {
                fail += 1;
                writeln!(out, "FAIL {}: {}", shown(fixture), shown(name))?;
                for m in missing {
                    writeln!(out, "  missing: {}", shown(m))?;
                }
                for e in extra {
                    writeln!(out, "  extra: {}", shown(e))?;
                }
                for r in raised {
                    writeln!(out, "  raised: {}", shown(r))?;
                }
            }
            TestOutcome::Error {
                fixture,
                name,
                error,
            } => {
                errors += 1;
                let (fixture, error) = (shown(fixture), shown(error));
                match name {
                    Some(name) => writeln!(out, "ERROR {fixture}: {} ({error})", shown(name))?,
                    None => writeln!(out, "ERROR {fixture}: {error}")?,
                }
            }
        }
    }
    writeln!(
        out,
        "summary: {pass} passed, {fail} failed, {errors} errored, {total} total"
    )?;
    Ok(())
}

fn render_json(outcomes: &[TestOutcome], out: &mut dyn Write) -> anyhow::Result<()> {
    let arr: Vec<serde_json::Value> = outcomes.iter().map(outcome_to_json).collect();
    let envelope = serde_json::json!({ "results": arr });
    serde_json::to_writer_pretty(&mut *out, &envelope)?;
    out.write_all(b"\n")?;
    Ok(())
}

fn outcome_to_json(outcome: &TestOutcome) -> serde_json::Value {
    match outcome {
        TestOutcome::Pass { fixture, name } => serde_json::json!({
            "fixture": fixture.as_str(),
            "name": name,
            "outcome": "pass",
        }),
        TestOutcome::Fail {
            fixture,
            name,
            missing,
            extra,
            raised,
        } => serde_json::json!({
            "fixture": fixture.as_str(),
            "name": name,
            "outcome": "fail",
            "missing": missing,
            "extra": extra,
            "raised": raised,
        }),
        TestOutcome::Error {
            fixture,
            name,
            error,
        } => serde_json::json!({
            "fixture": fixture.as_str(),
            "name": name.as_deref().unwrap_or(NO_CASE),
            "outcome": "error",
            "error": error,
        }),
    }
}

fn render_tap(outcomes: &[TestOutcome], out: &mut dyn Write) -> std::io::Result<()> {
    writeln!(out, "TAP version 13")?;
    writeln!(out, "1..{}", outcomes.len())?;
    for (i, outcome) in outcomes.iter().enumerate() {
        let n = i + 1;
        match outcome {
            TestOutcome::Pass { fixture, name } => {
                writeln!(out, "ok {n} - {}: {}", shown(fixture), shown(name))?;
            }
            TestOutcome::Fail {
                fixture,
                name,
                missing,
                extra,
                raised,
            } => {
                writeln!(out, "not ok {n} - {}: {}", shown(fixture), shown(name))?;
                writeln!(out, "  ---")?;
                if !missing.is_empty() {
                    writeln!(out, "  missing:")?;
                    for m in missing {
                        writeln!(out, "    - \"{}\"", yaml_escape_double_quoted(m))?;
                    }
                }
                if !extra.is_empty() {
                    writeln!(out, "  extra:")?;
                    for e in extra {
                        writeln!(out, "    - \"{}\"", yaml_escape_double_quoted(e))?;
                    }
                }
                if !raised.is_empty() {
                    writeln!(out, "  raised:")?;
                    for r in raised {
                        writeln!(out, "    - \"{}\"", yaml_escape_double_quoted(r))?;
                    }
                }
                writeln!(out, "  ...")?;
            }
            TestOutcome::Error {
                fixture,
                name,
                error,
            } => {
                writeln!(
                    out,
                    "not ok {n} - {}: {} # ERROR",
                    shown(fixture),
                    shown(name.as_deref().unwrap_or(NO_CASE))
                )?;
                writeln!(out, "  ---")?;
                writeln!(out, "  error: \"{}\"", yaml_escape_double_quoted(error))?;
                writeln!(out, "  ...")?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8PathBuf;
    use clap::Parser;
    use tempfile::TempDir;

    fn cli_no_flags() -> Cli {
        Cli::try_parse_from(["dq", "test", "."]).expect("clap parse")
    }

    fn write_passing_fixture(dir: &Utf8PathBuf) {
        let rule_yaml = r#"
id: test.name-not-empty
description: name must not be empty
severity: error
match:
  format: yaml
check:
  jq: 'select(.name == "") | .'
  message: 'name is empty'
"#;
        let fixture_yaml = r#"
tests:
  - name: empty fires
    input: |
      name: ""
    expected:
      violations:
        - rule: test.name-not-empty
"#;
        std::fs::write(dir.join("name-not-empty.yml"), rule_yaml).expect("write rule");
        std::fs::write(dir.join("name-not-empty.test.yml"), fixture_yaml).expect("write fixture");
    }

    fn write_failing_fixture(dir: &Utf8PathBuf) {
        let rule_yaml = r#"
id: test.name-not-empty
description: x
severity: error
match:
  format: yaml
check:
  jq: 'select(.name == "") | .'
  message: 'name is empty'
"#;
        // expected fires but input doesn't trigger
        let fixture_yaml = r#"
tests:
  - name: rule should fire but does not
    input: |
      name: "ok"
    expected:
      violations:
        - rule: test.name-not-empty
"#;
        std::fs::write(dir.join("name-not-empty.yml"), rule_yaml).expect("write rule");
        std::fs::write(dir.join("name-not-empty.test.yml"), fixture_yaml).expect("write fixture");
    }

    #[test]
    fn missing_rules_dir_returns_invalid_input() {
        let cli = cli_no_flags();
        let args = TestArgs {
            rules_dir: Utf8PathBuf::from("/nope/totally-missing"),
        };
        let mut out: Vec<u8> = Vec::new();
        let err = run(&cli, &args, &mut out).expect_err("missing dir must error");
        assert!(err.downcast_ref::<InvalidInput>().is_some());
    }

    #[test]
    fn empty_rules_dir_returns_invalid_input_no_fixtures() {
        let temp = TempDir::new().expect("tempdir");
        let dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 path");
        let cli = cli_no_flags();
        let args = TestArgs { rules_dir: dir };
        let mut out: Vec<u8> = Vec::new();
        let err = run(&cli, &args, &mut out).expect_err("empty dir must error");
        let invalid = err
            .downcast_ref::<InvalidInput>()
            .expect("empty dir is InvalidInput");
        assert!(format!("{invalid}").contains("neither rules nor fixtures"));
    }

    #[test]
    fn passing_fixture_returns_ok_and_writes_summary() {
        let temp = TempDir::new().expect("tempdir");
        let dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 path");
        write_passing_fixture(&dir);

        let cli = cli_no_flags();
        let args = TestArgs { rules_dir: dir };
        let mut out: Vec<u8> = Vec::new();
        run(&cli, &args, &mut out).expect("passing fixture must return Ok");
        let s = String::from_utf8(out).expect("utf8");
        assert!(
            s.contains("ok "),
            "console output should mark the pass: {s}"
        );
        assert!(s.contains("summary:"));
    }

    #[test]
    fn failing_fixture_returns_lint_fail() {
        let temp = TempDir::new().expect("tempdir");
        let dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 path");
        write_failing_fixture(&dir);

        let cli = cli_no_flags();
        let args = TestArgs { rules_dir: dir };
        let mut out: Vec<u8> = Vec::new();
        let err = run(&cli, &args, &mut out).expect_err("failing fixture must error");
        let fail = err
            .downcast_ref::<LintFail>()
            .expect("failing fixture must produce LintFail");
        assert!(fail.count >= 1);
    }

    #[test]
    fn json_format_emits_results_envelope() {
        let temp = TempDir::new().expect("tempdir");
        let dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 path");
        write_passing_fixture(&dir);

        let cli = Cli::try_parse_from(["dq", "-F", "json", "test", dir.as_str()]).expect("parse");
        let args = TestArgs { rules_dir: dir };
        let mut out: Vec<u8> = Vec::new();
        run(&cli, &args, &mut out).expect("json render must succeed");
        let parsed: serde_json::Value = serde_json::from_slice(&out).expect("valid json");
        assert!(parsed["results"].is_array());
        assert_eq!(parsed["results"][0]["outcome"], "pass");
    }

    #[test]
    fn a_rule_without_a_case_is_an_error_on_its_file_in_every_format() {
        let temp = TempDir::new().expect("tempdir");
        let dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 path");
        write_passing_fixture(&dir);
        std::fs::remove_file(dir.join("name-not-empty.test.yml")).expect("no fixture");
        let error = "rule test.name-not-empty has no case that expects a finding";
        for (format, expected) in [
            (
                "console",
                format!(
                    "ERROR DIR/name-not-empty.yml: {error}\n\
                     summary: 0 passed, 0 failed, 1 errored, 1 total\n"
                ),
            ),
            (
                "tap",
                format!(
                    "TAP version 13\n1..1\nnot ok 1 - DIR/name-not-empty.yml: <file> # ERROR\n  \
                     ---\n  error: \"{error}\"\n  ...\n"
                ),
            ),
        ] {
            let cli =
                Cli::try_parse_from(["dq", "-F", format, "test", dir.as_str()]).expect("parse");
            let args = TestArgs {
                rules_dir: dir.clone(),
            };
            let mut out: Vec<u8> = Vec::new();
            let err = run(&cli, &args, &mut out).expect_err("an error outcome");
            assert_eq!(err.downcast_ref::<LintFail>().expect("LintFail").count, 1);
            let shown = String::from_utf8(out).expect("utf8");
            // The separator of the system is between the two.
            let shown = shown.replace(
                dir.join("name-not-empty.yml").as_str(),
                "DIR/name-not-empty.yml",
            );
            assert_eq!(shown, expected);
        }
        let outcome = RuleTester::run_dir(&dir).expect("run").remove(0);
        assert_eq!(
            outcome_to_json(&outcome),
            serde_json::json!({
                "fixture": dir.join("name-not-empty.yml").as_str(),
                "name": "<file>",
                "outcome": "error",
                "error": error,
            })
        );
    }

    #[test]
    fn unsupported_format_returns_invalid_input() {
        let temp = TempDir::new().expect("tempdir");
        let dir = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 path");
        write_passing_fixture(&dir);

        // YAML output is not supported by `dq test` — only console/json/tap.
        let cli = Cli::try_parse_from(["dq", "-F", "yaml", "test", dir.as_str()]).expect("parse");
        let args = TestArgs { rules_dir: dir };
        let mut out: Vec<u8> = Vec::new();
        let err = run(&cli, &args, &mut out).expect_err("yaml format must be rejected");
        assert!(err.downcast_ref::<InvalidInput>().is_some());
    }
}
