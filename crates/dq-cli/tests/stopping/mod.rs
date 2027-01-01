//! A repository in which a run stops half way: git has lost the content of one
//! file, so the run fails when it comes to read it (exit 6), with the files
//! before it linted already.

use std::path::Path;
use std::process::Command;

pub fn git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.env_clear()
        .env("HOME", dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"])
        .args(args);
    for name in ["PATH", "SystemRoot", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    let out = cmd.output().expect("run git");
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

/// Remove the object that holds the content of `file` in the index.
pub fn lose(dir: &Path, file: &str) {
    let id = git(dir, &["rev-parse", &format!(":{file}")]);
    let (directory, name) = id.split_at(2);
    let object = dir.join(".git/objects").join(directory).join(name);
    std::fs::remove_file(object).expect("a loose object");
}

/// Make `dir` a repository with everything staged: for `lint --staged`.
pub fn stage(dir: &Path) {
    git(dir, &["init", "-q"]);
    git(dir, &["add", "-A"]);
}
