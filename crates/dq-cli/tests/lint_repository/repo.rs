//! A temporary git repository `dq` runs in, with nothing of the developer's
//! own git or home in reach.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;

/// A run takes milliseconds; one that never ends must not hang the suite.
const DEADLINE: Duration = Duration::from_secs(60);

/// A YAML file the [`BAD_RULE`] reports, on line 1.
pub const BAD: &str = "bad: true\n";
/// A YAML file it has nothing to say about.
pub const GOOD: &str = "bad: false\n";
/// A YAML file that does not parse.
pub const BROKEN: &str = "a: [1,\n";

/// `.dq/rules/bad.yml`: `bad: true` in any YAML file.
pub const BAD_RULE: &str = r#"id: t.bad
description: d
severity: error
match: {format: yaml, glob: "**/*.yaml"}
check: {jq: 'select(type == "object" and .bad == true)', message: bad}
loc: {pointer: '"/bad"'}
"#;

/// The config of [`Repo::standard`]: the rules of `.dq/rules` alone.
pub const OWN_RULES: &str = "rules: [.dq/rules]\n";

/// What one `dq` run left.
#[derive(Debug)]
pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Run {
    /// The `-F json` report.
    pub fn report(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|e| {
            panic!(
                "no JSON report ({e}), exit {}\nstdout: {}\nstderr: {}",
                self.code, self.stdout, self.stderr
            )
        })
    }

    /// The results of the report as `rule path:line`, sorted.
    pub fn found(&self) -> Vec<String> {
        let report = self.report();
        let mut found: Vec<String> = report["diagnostics"]
            .as_array()
            .expect("diagnostics")
            .iter()
            .map(|d| {
                format!(
                    "{} {}:{}",
                    d["rule_id"].as_str().unwrap_or("-"),
                    d["path"].as_str().unwrap_or("-"),
                    d["line"].as_u64().unwrap_or(0)
                )
            })
            .collect();
        found.sort();
        found
    }

    /// The exit code and what was found, with stderr in the failure message.
    #[track_caller]
    pub fn is(&self, code: i32, found: &[&str]) {
        assert_eq!(self.code, code, "stderr: {}", self.stderr);
        assert_eq!(self.found(), found, "stderr: {}", self.stderr);
    }

    /// Exit `code`, and stderr holds every one of `words`, in any case.
    #[track_caller]
    pub fn fails(&self, code: i32, words: &[&str]) {
        assert_eq!(
            self.code, code,
            "stdout: {}\nstderr: {}",
            self.stdout, self.stderr
        );
        let stderr = self.stderr.to_lowercase();
        for word in words {
            assert!(
                stderr.contains(&word.to_lowercase()),
                "no {word:?} in stderr: {}",
                self.stderr
            );
        }
    }
}

/// `repo/` is the work tree, `home/` the home of git and dq.
pub struct Repo {
    dir: TempDir,
}

impl Repo {
    /// A directory with no repository in it.
    pub fn bare_directory() -> Self {
        let repo = Self {
            dir: TempDir::new().expect("tempdir"),
        };
        std::fs::create_dir_all(repo.root()).expect("mkdir");
        std::fs::create_dir_all(repo.outside("home")).expect("mkdir");
        repo
    }

    /// An empty repository on `master`.
    pub fn empty() -> Self {
        let repo = Self::bare_directory();
        repo.git(&["init", "-q", "-b", "master"]);
        repo
    }

    /// The [`BAD_RULE`] and a config that leaves `@std` out, committed, with
    /// `files`.
    pub fn standard(files: &[(&str, &str)]) -> Self {
        let repo = Self::empty();
        repo.write(".dq/rules/bad.yml", BAD_RULE);
        repo.write(".dq/config.yaml", OWN_RULES);
        for (path, text) in files {
            repo.write(path, text);
        }
        repo.commit("base");
        repo
    }

    pub fn root(&self) -> PathBuf {
        self.dir.path().join("repo")
    }

    pub fn path(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.root().join(relative)
    }

    /// A path of the temporary directory, beside the work tree.
    pub fn outside(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    pub fn write(&self, relative: impl AsRef<Path>, text: &str) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    pub fn remove(&self, relative: &str) {
        std::fs::remove_file(self.path(relative)).expect("remove");
    }

    /// An executable shell script. A child writes it, so that this process
    /// never holds a write descriptor another test's fork could keep open.
    #[cfg(unix)]
    pub fn script(&self, path: &Path, body: &str) {
        let status = Command::new("/bin/sh")
            .args([
                "-c",
                r#"printf '#!/bin/sh\n%s\n' "$1" > "$0" && chmod +x "$0""#,
            ])
            .arg(path)
            .arg(body)
            .status()
            .expect("sh");
        assert!(status.success());
    }

    fn clean(&self, program: impl AsRef<OsStr>) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("HOME", self.outside("home"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            // No repository above the temporary directory is ever found.
            .env("GIT_CEILING_DIRECTORIES", self.dir.path())
            .current_dir(self.root());
        for name in ["PATH", "SystemRoot", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        cmd
    }

    /// The binary, with the home of the test.
    fn dq_program(&self) -> Command {
        let mut cmd = self.clean(assert_cmd::cargo::cargo_bin("dq"));
        cmd.env("HOME", self.outside("home"));
        cmd
    }

    /// Where the binary is, for a hook to start it: git hands a hook its own
    /// environment, which has the home of the test.
    #[cfg(unix)]
    pub fn dq_path(&self) -> PathBuf {
        self.dq_program().get_program().into()
    }

    fn git_command(&self, args: &[&str]) -> Command {
        let mut cmd = self.clean("git");
        cmd.args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "core.autocrlf=false",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args);
        cmd
    }

    /// Run git with `input`, which must succeed, and return what it printed.
    #[track_caller]
    pub fn git_fed(&self, args: &[&str], input: &str) -> String {
        let mut cmd = assert_cmd::Command::from_std(self.git_command(args));
        let out = cmd.write_stdin(input).output().expect("run git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout)
            .expect("UTF-8")
            .trim()
            .to_owned()
    }

    /// Run git, whatever it answers.
    pub fn git_output(&self, args: &[&str]) -> Output {
        self.git_command(args).output().expect("run git")
    }

    /// Run git, which must succeed.
    #[track_caller]
    pub fn git(&self, args: &[&str]) {
        let out = self.git_output(args);
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Stage everything.
    pub fn add(&self) {
        self.git(&["add", "-A"]);
    }

    /// Stage everything and commit it.
    pub fn commit(&self, message: &str) {
        self.add();
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
    }

    /// `dq --no-color ARGS` as it is about to run in `directory`.
    pub fn dq_command(&self, directory: &str, args: &[&str]) -> assert_cmd::Command {
        let mut cmd = self.dq_program();
        cmd.current_dir(self.path(directory))
            .arg("--no-color")
            .args(args)
            .stdin(Stdio::null());
        let mut cmd = assert_cmd::Command::from_std(cmd);
        cmd.timeout(DEADLINE);
        cmd
    }

    pub fn finish(mut cmd: assert_cmd::Command) -> Run {
        let out = cmd.output().expect("run dq");
        Run {
            code: out
                .status
                .code()
                .unwrap_or_else(|| panic!("dq was killed: {:?}", out.status)),
            stdout: String::from_utf8(out.stdout).expect("UTF-8 stdout"),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// `dq --no-color ARGS` in `directory` of the work tree.
    pub fn dq_in(&self, directory: &str, args: &[&str]) -> Run {
        Self::finish(self.dq_command(directory, args))
    }

    pub fn dq(&self, args: &[&str]) -> Run {
        self.dq_in("", args)
    }

    /// `dq -F json lint ARGS` at the root.
    pub fn lint(&self, args: &[&str]) -> Run {
        self.lint_in("", args)
    }

    /// `dq -F json lint ARGS` in `directory`.
    pub fn lint_in(&self, directory: &str, args: &[&str]) -> Run {
        self.dq_in(directory, &[&["-F", "json", "lint"], args].concat())
    }
}
