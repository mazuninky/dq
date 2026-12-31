//! What git knows of the repository around the working directory: its files on
//! the disk, those of its index, what changed, and the content of the index.
//!
//! git is run as a program, so its ignore files, its index and the temporary
//! index of `git commit -- PATH` mean what git makes of them. It is given a list
//! of words, never a shell line; it runs in the working directory with the
//! environment dq has, as a hook sets `GIT_DIR` and `GIT_INDEX_FILE`, which may
//! be relative; it writes nothing, the index included, takes no lock and fetches
//! nothing.
//!
//! No program a clone brings along is run: a tracked directory that is itself a
//! git directory is not taken for one. Of the programs of the user's own
//! `.git/config`, fsmonitor and external diffs are not run; a filter
//! (`filter.NAME.clean`) may be, when git compares a file of the disk
//! ([`Git::changed_since`]).
//!
//! Paths are relative to the root of the work tree, whatever the working
//! directory. One that is not UTF-8 is passed over with a warning.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};

use camino::{Utf8Path, Utf8PathBuf};
use indexmap::{IndexMap, IndexSet};

/// Why git did not answer. Exit code 6 (`INVALID_INPUT`): what was asked for
/// cannot be had here.
#[derive(Debug, thiserror::Error)]
pub(crate) enum GitError {
    /// The program did not start.
    #[error("cannot run git: {source}; install it, or name the files to lint")]
    NotStarted {
        /// Why.
        #[source]
        source: std::io::Error,
    },
    /// The working directory is in no work tree git accepts.
    #[error("git finds no repository here: {words}; run dq in one, or name the files to lint")]
    NoRepository {
        /// What git said.
        words: String,
    },
    /// `GIT_DIR` names a repository without its work tree, and from the working
    /// directory git does not find the same one.
    #[error(
        "GIT_DIR is set, and git cannot tell the root of its work tree: {words}; set \
         GIT_WORK_TREE too, or unset GIT_DIR"
    )]
    NoRoot {
        /// What git found instead.
        words: String,
    },
    /// There is no place to keep what git says while it runs.
    #[error("cannot make a temporary file to run git with: {source}")]
    NoTemporaryFile {
        /// Why.
        #[source]
        source: std::io::Error,
    },
    /// `git COMMAND` failed.
    #[error("git {command} failed: {words}")]
    Failed {
        /// The git command.
        command: String,
        /// What git said.
        words: String,
    },
    /// `git COMMAND` answered what dq cannot read.
    #[error("git {command} gave an answer dq does not understand: {answer:?}")]
    Unreadable {
        /// The git command.
        command: &'static str,
        /// The part of the answer.
        answer: String,
    },
    /// The base of `--changed` is no commit git has.
    #[error("--changed: git knows no commit '{base}'; name a branch, a tag or a commit it has")]
    UnknownBase {
        /// As given.
        base: String,
    },
    /// The base of `--changed` and `HEAD` have no common commit.
    #[error(
        "--changed: git finds no merge base of '{base}' and HEAD; in a shallow clone, fetch more \
         of the history"
    )]
    NoMergeBase {
        /// As given.
        base: String,
    },
    /// The index holds a merge conflict: no commit can be made of it.
    #[error("the index has a merge conflict in '{path}'; resolve it and stage the file")]
    Conflict {
        /// The first such file.
        path: Utf8PathBuf,
    },
}

/// A regular file or a symbolic link of the index.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct IndexFile {
    /// Its path from the root.
    pub(crate) path: Utf8PathBuf,
    pub(crate) is_link: bool,
    /// The id of its content.
    id: String,
}

/// The files of the work tree.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct WorkTree {
    /// Those git tracks and those it neither tracks nor ignores, sorted. One
    /// may be gone from the disk, or be no regular file.
    pub(crate) paths: Vec<Utf8PathBuf>,
    /// Those of them a sparse checkout leaves off the disk, unless something
    /// put them there again.
    pub(crate) sparse: Vec<IndexFile>,
}

/// What the next commit will hold.
#[derive(Debug)]
pub(crate) struct Staged {
    /// Its files, sorted, without submodules.
    pub(crate) files: Vec<IndexFile>,
    /// The files that are not as in `HEAD`, deleted ones too; every one before
    /// the first commit.
    pub(crate) changed: IndexSet<Utf8PathBuf>,
}

/// The repository around a working directory.
#[derive(Debug)]
pub(crate) struct Git {
    cwd: Utf8PathBuf,
    root: Utf8PathBuf,
    /// git is to be told the root: with `GIT_DIR` alone it takes the working
    /// directory for it.
    names_root: bool,
}

/// What every `git diff` is given: a rename is a deleted and a new file, the
/// paths are those of the root, and nothing but git itself reads the files.
const DIFF: [&str; 6] = [
    "diff",
    "--no-renames",
    "--no-ext-diff",
    "--no-textconv",
    "--no-relative",
    "--ignore-submodules=all",
];

impl Git {
    /// The repository `cwd`, an absolute path, is in.
    ///
    /// # Errors
    ///
    /// [`GitError::NotStarted`], [`GitError::NoRepository`] and
    /// [`GitError::NoRoot`].
    pub(crate) fn open(cwd: &Utf8Path) -> Result<Self, GitError> {
        let is_set = |name| std::env::var_os(name).is_some();
        let names_root = is_set("GIT_DIR") && !is_set("GIT_WORK_TREE");
        let search = || {
            let mut command = command(cwd);
            if names_root {
                command.env_remove("GIT_DIR");
            }
            command
        };
        // `--show-toplevel` is asked for its failure alone, where there is no
        // work tree. Its answer may spell the way to `cwd` otherwise than
        // `cwd` does.
        let args = ["rev-parse", "--show-cdup", "--show-toplevel"];
        let answer = succeed(args[0], search().args(args)).map_err(|err| match err {
            GitError::Failed { words, .. } if names_root => GitError::NoRoot { words },
            GitError::Failed { words, .. } => GitError::NoRepository { words },
            other => other,
        })?;
        if names_root {
            let (found, given) = (git_dir(search())?, git_dir(command(cwd))?);
            if found != given {
                let words = format!("here it finds the repository {found}");
                return Err(GitError::NoRoot { words });
            }
        }
        let answer = String::from_utf8_lossy(&answer);
        let up = answer.lines().next().unwrap_or_default();
        Ok(Self {
            cwd: cwd.to_owned(),
            root: root_above(cwd, up),
            names_root,
        })
    }

    /// The root of the work tree.
    pub(crate) fn root(&self) -> &Utf8Path {
        &self.root
    }

    /// The files on the disk.
    pub(crate) fn work_tree(&self) -> Result<WorkTree, GitError> {
        let answer = self.ask(&[
            "ls-files",
            "-z",
            "-t",
            "--full-name",
            "--stage",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            ":/",
        ])?;
        let (tree, passed_over) = work_files(&answer)?;
        warn_passed_over(&passed_over);
        Ok(tree)
    }

    /// Whether the index has a file below the directory `place` of the
    /// repository, be it on the disk or not.
    pub(crate) fn has_below(&self, place: &Utf8Path) -> Result<bool, GitError> {
        let place = place.as_str().replace(std::path::MAIN_SEPARATOR, "/");
        let pathspec = format!(":(top,literal){place}/");
        let answer = self.ask(&["ls-files", "-z", "--cached", "--", &pathspec])?;
        Ok(!answer.is_empty())
    }

    /// What is in the index. A file `git add --intent-to-add` holds a place for
    /// is neither there nor a change yet, be it in `HEAD` or not.
    ///
    /// # Errors
    ///
    /// [`GitError::Conflict`] when a file is in conflict.
    pub(crate) fn staged(&self) -> Result<Staged, GitError> {
        let answer = self.ask(&["ls-files", "-z", "--full-name", "--stage", "--", ":/"])?;
        let (mut files, passed_over) = index_files(&answer)?;
        warn_passed_over(&passed_over);
        let options = ["--cached", "--name-status", "-z", "--"];
        let mut changed = name_statuses(&self.ask(&[&DIFF[..], &options].concat())?)?;
        let options = ["--cached", "--name-only", "-z", "--ita-visible-in-index"];
        let with_intended = self.diff_names(&options)?;
        files.retain(|file| {
            // It has an entry, and yet it counts as deleted, or is a change
            // with the option alone.
            let is_intended = match changed.get(&file.path) {
                Some(is_deleted) => *is_deleted,
                None => with_intended.contains(&file.path),
            };
            if is_intended {
                changed.swap_remove(&file.path);
            }
            !is_intended
        });
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(Staged {
            files,
            changed: changed.into_keys().collect(),
        })
    }

    /// The files that differ between the disk and the merge base of `base` and
    /// `HEAD`: deleted ones too, and those git neither tracks nor ignores. One
    /// that was written again as it was may be among them.
    ///
    /// # Errors
    ///
    /// [`GitError::UnknownBase`] and [`GitError::NoMergeBase`].
    pub(crate) fn changed_since(&self, base: &str) -> Result<IndexSet<Utf8PathBuf>, GitError> {
        let merge_base = self.merge_base(base)?;
        // The names alone: to tell a file that is merely touched, git would need
        // the old content, which a partial clone lacks, or write the index.
        let mut changed = self.diff_names(&["--name-only", "-z", &merge_base])?;
        let new = self.ask(&[
            "ls-files",
            "-z",
            "--full-name",
            "--others",
            "--exclude-standard",
            "--",
            ":/",
        ])?;
        changed.extend(utf8_paths(nul_terminated(&new)).0);
        Ok(changed)
    }

    /// The id of the merge base of `base` and `HEAD`.
    fn merge_base(&self, base: &str) -> Result<String, GitError> {
        let commit = format!("{base}^{{commit}}");
        // `--end-of-options`: a base that starts with `-` is no option.
        let args = ["rev-parse", "--verify", "--end-of-options", &commit];
        let id = match self.ask(&args) {
            Ok(answer) => object_id(&answer),
            Err(GitError::Failed { .. }) => None,
            Err(other) => return Err(other),
        };
        let id = id.ok_or_else(|| GitError::UnknownBase {
            base: base.to_owned(),
        })?;
        let out = output(self.command().args(["merge-base", &id, "HEAD"]))?;
        if out.status.code() == Some(1) {
            return Err(GitError::NoMergeBase {
                base: base.to_owned(),
            });
        }
        let answer = checked("merge-base", out)?;
        object_id(&answer).ok_or_else(|| unreadable("merge-base", &answer))
    }

    /// The paths `git diff` with `options` names.
    fn diff_names(&self, options: &[&str]) -> Result<IndexSet<Utf8PathBuf>, GitError> {
        let answer = self.ask(&[&DIFF, options, &["--"]].concat())?;
        Ok(utf8_paths(nul_terminated(&answer)).0.into_iter().collect())
    }

    /// Start to read the contents of `files`.
    pub(crate) fn contents(&self, files: Vec<IndexFile>) -> Result<Contents, GitError> {
        // A file, as a pipe nobody reads would stop git once it is full.
        let words = tempfile::tempfile().and_then(|file| Ok((file.try_clone()?, file)));
        let (stderr, words) = words.map_err(|source| GitError::NoTemporaryFile { source })?;
        let mut child = self
            .command()
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .map_err(|source| GitError::NotStarted { source })?;
        let pipes = child.stdin.take().zip(child.stdout.take());
        let (requests, answers) = pipes.expect("both are piped above");
        let files = files.into_iter().map(|file| (file.path.clone(), file));
        Ok(Contents {
            files: files.collect(),
            child,
            requests,
            answers: BufReader::new(answers),
            words,
        })
    }

    fn command(&self) -> Command {
        let mut command = command(&self.cwd);
        if self.names_root {
            command.env("GIT_WORK_TREE", &self.root);
        }
        command
    }

    /// What git answers to `args`, the first of which is its command.
    fn ask(&self, args: &[&str]) -> Result<Vec<u8>, GitError> {
        succeed(args[0], self.command().args(args))
    }
}

/// git, to be run in `cwd` and to change nothing.
fn command(cwd: &Utf8Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        // `:/`, the root, is to be read as such.
        .env("GIT_LITERAL_PATHSPECS", "0")
        // In a partial clone a missing object is an error, not a download.
        .env("GIT_NO_LAZY_FETCH", "1")
        .arg("--no-optional-locks")
        // The content a commit names, not one put in its place.
        .arg("--no-replace-objects")
        // A git directory among the files of a repository is none.
        .args(["-c", "safe.bareRepository=explicit"])
        .args(["-c", "core.fsmonitor=false"])
        // `git diff` would write the index back, lock or no lock.
        .args(["-c", "diff.autoRefreshIndex=false"])
        // No warning about the line ends a file will get.
        .args(["-c", "core.safecrlf=false"])
        // No hint that a sparse index is slow to list.
        .args(["-c", "advice.sparseIndexExpanded=false"])
        .stdin(Stdio::null());
    command
}

fn output(command: &mut Command) -> Result<Output, GitError> {
    command
        .output()
        .map_err(|source| GitError::NotStarted { source })
}

/// Run `command`, which is `git NAME`, and return what it printed.
fn succeed(name: &str, command: &mut Command) -> Result<Vec<u8>, GitError> {
    checked(name, output(command)?)
}

/// The git directory `git`, a command without arguments, works with.
fn git_dir(mut git: Command) -> Result<String, GitError> {
    let args = ["rev-parse", "--absolute-git-dir"];
    let answer = succeed(args[0], git.args(args))?;
    let path = String::from_utf8_lossy(&answer).trim_end().to_owned();
    // One directory may be spelled in two ways.
    Ok(match std::fs::canonicalize(&path) {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(_) => path,
    })
}

/// What `git COMMAND` printed, when it succeeded. A warning of git — a directory
/// it cannot read, say — is one of dq: the answer may lack something.
fn checked(command: &str, out: Output) -> Result<Vec<u8>, GitError> {
    let words = String::from_utf8_lossy(&out.stderr);
    let words = words.trim();
    if !out.status.success() {
        let words = match words {
            "" => out.status.to_string(),
            said => said.to_owned(),
        };
        return Err(GitError::Failed {
            command: command.to_owned(),
            words,
        });
    }
    if !words.is_empty() {
        tracing::warn!("git {command}: {words}");
    }
    Ok(out.stdout)
}

fn unreadable(command: &'static str, answer: &[u8]) -> GitError {
    GitError::Unreadable {
        command,
        answer: String::from_utf8_lossy(answer).into_owned(),
    }
}

/// The root of the work tree `cwd` is in, given `up`, the way there as
/// `git rev-parse --show-cdup` prints it: `../../`, nothing at the root, a path
/// when `cwd` is outside the work tree the environment names.
fn root_above(cwd: &Utf8Path, up: &str) -> Utf8PathBuf {
    let mut root = cwd.to_owned();
    for step in up.split_terminator('/') {
        if step != ".." || !root.pop() {
            return cwd.join(up);
        }
    }
    root
}

/// The records of `answer`, each of which a NUL ends.
fn nul_terminated(answer: &[u8]) -> impl Iterator<Item = &[u8]> {
    answer.split(|byte| *byte == 0).filter(|r| !r.is_empty())
}

/// The paths among `names`, and the names that are not UTF-8.
fn utf8_paths<'a>(names: impl IntoIterator<Item = &'a [u8]>) -> (Vec<Utf8PathBuf>, Vec<&'a [u8]>) {
    let (mut paths, mut passed_over) = (Vec::new(), Vec::new());
    for name in names {
        match std::str::from_utf8(name) {
            Ok(path) => paths.push(Utf8PathBuf::from(path)),
            Err(_) => passed_over.push(name),
        }
    }
    (paths, passed_over)
}

fn warn_passed_over(names: &[&[u8]]) {
    for name in names {
        tracing::warn!(
            "passed over '{}': its name is not UTF-8",
            name.escape_ascii()
        );
    }
}

/// The files `git ls-files --stage -z` lists, and the names of those that are
/// not UTF-8.
fn index_files(answer: &[u8]) -> Result<(Vec<IndexFile>, Vec<&[u8]>), GitError> {
    let (mut files, mut passed_over) = (Vec::new(), Vec::new());
    for record in nul_terminated(answer) {
        let entry = index_entry(record).ok_or_else(|| unreadable("ls-files", record))?;
        let (_, _, stage, name) = entry;
        if stage != "0" {
            return Err(GitError::Conflict {
                path: String::from_utf8_lossy(name).into_owned().into(),
            });
        }
        match std::str::from_utf8(name) {
            Ok(path) => files.extend(index_file(entry, path)),
            Err(_) => passed_over.push(name),
        }
    }
    Ok((files, passed_over))
}

/// The files `git ls-files -t --stage --others -z` lists, and the names of those
/// that are not UTF-8.
fn work_files(answer: &[u8]) -> Result<(WorkTree, Vec<&[u8]>), GitError> {
    let (mut tree, mut passed_over) = (WorkTree::default(), Vec::new());
    for record in nul_terminated(answer) {
        let not_read = || unreadable("ls-files", record);
        let (tag, rest) = record.split_at_checked(2).ok_or_else(not_read)?;
        // An untracked file has no entry.
        let entry = match tag {
            b"? " => None,
            _ => Some(index_entry(rest).ok_or_else(not_read)?),
        };
        let name = entry.map_or(rest, |(.., name)| name);
        let Ok(path) = std::str::from_utf8(name) else {
            passed_over.push(name);
            continue;
        };
        tree.paths.push(path.into());
        if tag == b"S " {
            let file = entry.and_then(|entry| index_file(entry, path));
            tree.sparse.extend(file);
        }
    }
    // A file in conflict is listed once per side.
    tree.paths.sort_unstable();
    tree.paths.dedup();
    Ok((tree, passed_over))
}

/// Mode, id, stage and name.
type IndexEntry<'a> = (&'a str, &'a str, &'a str, &'a [u8]);

/// The file at `path` that `entry` is; `None` for a submodule.
fn index_file(entry: IndexEntry<'_>, path: &str) -> Option<IndexFile> {
    let (mode, id, ..) = entry;
    let is_link = mode == "120000";
    (is_link || mode.starts_with("100")).then(|| IndexFile {
        path: path.into(),
        is_link,
        id: id.to_owned(),
    })
}

/// The entry `MODE ID STAGE<tab>NAME`.
fn index_entry(record: &[u8]) -> Option<IndexEntry<'_>> {
    let tab = record.iter().position(|byte| *byte == b'\t')?;
    let mut fields = std::str::from_utf8(&record[..tab]).ok()?.split(' ');
    let entry = (fields.next()?, fields.next()?, fields.next()?);
    let (mode, id, stage) = entry;
    fields
        .next()
        .is_none()
        .then_some((mode, id, stage, &record[tab + 1..]))
}

/// The paths of `git diff --name-status -z`, `STATUS<nul>NAME<nul>` each, and
/// whether each is deleted.
fn name_statuses(answer: &[u8]) -> Result<IndexMap<Utf8PathBuf, bool>, GitError> {
    let mut statuses = IndexMap::new();
    let mut records = nul_terminated(answer);
    while let Some(status) = records.next() {
        let name = records.next().ok_or_else(|| unreadable("diff", status))?;
        if let Ok(path) = std::str::from_utf8(name) {
            statuses.insert(path.into(), status == b"D");
        }
    }
    Ok(statuses)
}

/// The one object id `answer` is.
fn object_id(answer: &[u8]) -> Option<String> {
    let id = std::str::from_utf8(answer).ok()?.trim_end();
    let is_id = id.len() >= 40 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
    is_id.then(|| id.to_owned())
}

/// The contents of files of the index, read through one `git cat-file --batch`.
#[derive(Debug)]
pub(crate) struct Contents {
    files: HashMap<Utf8PathBuf, IndexFile>,
    child: Child,
    requests: ChildStdin,
    answers: BufReader<ChildStdout>,
    /// What git says on stderr.
    words: File,
}

impl Contents {
    /// Whether `path` is one of the files.
    pub(crate) fn holds(&self, path: &Utf8Path) -> bool {
        self.files.contains_key(path)
    }

    /// The paths of the files, in no order.
    pub(crate) fn paths(&self) -> impl Iterator<Item = &Utf8Path> {
        self.files.keys().map(|path| &**path)
    }

    /// Whether `path` is one of the files, and a symbolic link.
    pub(crate) fn is_link(&self, path: &Utf8Path) -> bool {
        self.files.get(path).is_some_and(|file| file.is_link)
    }

    /// The content of the file at `path`, unfiltered, as the commit will hold
    /// it; `None` when it is not one of the files.
    ///
    /// # Errors
    ///
    /// [`GitError::Failed`], after which nothing more can be read.
    pub(crate) fn read(&mut self, path: &Utf8Path) -> Result<Option<Vec<u8>>, GitError> {
        let Some(file) = self.files.get(path) else {
            return Ok(None);
        };
        let request = format!("{}\n", file.id);
        // A process that has ended gives no answer either, and has said why.
        let _ = without_sigpipe(|| self.requests.write_all(request.as_bytes()));
        let answer = self.answer().map_err(|reason| {
            let words = match self.last_words() {
                said if said.is_empty() => reason,
                said => said,
            };
            GitError::Failed {
                command: "cat-file".to_owned(),
                words: format!("'{path}': {words}"),
            }
        });
        answer.map(Some)
    }

    /// The content git answers with, or why there is none.
    fn answer(&mut self) -> Result<Vec<u8>, String> {
        let broken = |err: std::io::Error| err.to_string();
        let mut header = String::new();
        self.answers.read_line(&mut header).map_err(broken)?;
        let size = blob_size(&header).ok_or_else(|| match header.trim_end() {
            "" => "it ended without an answer".to_owned(),
            answer => format!("it answered '{answer}'"),
        })?;
        // The content and the line break after it.
        let mut content = vec![0; size + 1];
        self.answers.read_exact(&mut content).map_err(broken)?;
        content.pop();
        Ok(content)
    }

    /// What git has said on stderr.
    fn last_words(&mut self) -> String {
        let mut said = Vec::new();
        let rewound = self.words.rewind();
        if let Err(err) = rewound.and_then(|()| self.words.read_to_end(&mut said)) {
            tracing::debug!("git cat-file: {err}");
        }
        String::from_utf8_lossy(&said).trim().to_owned()
    }
}

impl Drop for Contents {
    fn drop(&mut self) {
        // It may be in the middle of an answer nobody reads, and would not end.
        if let Err(err) = self.child.kill().and_then(|()| self.child.wait()) {
            tracing::debug!("git cat-file: {err}");
        }
    }
}

/// Run `write` with a write to a closed pipe as an error. Otherwise the signal
/// ends dq there, as is right when nobody reads its output any more.
#[cfg(unix)]
fn without_sigpipe<T>(write: impl FnOnce() -> T) -> T {
    // SAFETY: `signal(2)` with a constant, and then with what it returned.
    let before = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let written = write();
    // SAFETY: as above.
    unsafe { libc::signal(libc::SIGPIPE, before) };
    written
}

#[cfg(not(unix))]
fn without_sigpipe<T>(write: impl FnOnce() -> T) -> T {
    write()
}

/// The size in `ID blob SIZE`, the line before a content.
fn blob_size(header: &str) -> Option<usize> {
    let mut fields = header.trim_end().split(' ').skip(1);
    match (fields.next()?, fields.next()?, fields.next()) {
        ("blob", size, None) => size.parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "a8926a52d8dcba5c4386945476ab6a2ad008afd4";

    #[test]
    fn the_index_lists_files_and_links_under_their_own_names() {
        let answer = format!(
            "100644 {ID} 0\ta.yaml\0100755 {ID} 0\tb\tc\nd.sh\0\
             120000 {ID} 0\tlink.yaml\0160000 {ID} 0\tmodule\0"
        );
        let mut answer = answer.into_bytes();
        answer.extend(format!("100644 {ID} 0\todd").as_bytes());
        answer.extend(b"\xff.yaml\0");

        let (files, passed_over) = index_files(&answer).expect("an index");

        let listed = files.iter().map(|file| (file.path.as_str(), file.is_link));
        assert_eq!(
            listed.collect::<Vec<_>>(),
            [
                ("a.yaml", false),
                ("b\tc\nd.sh", false),
                ("link.yaml", true)
            ]
        );
        assert!(files.iter().all(|file| file.id == ID));
        assert_eq!(passed_over, [b"odd\xff.yaml"]);
    }

    #[test]
    fn the_work_tree_lists_each_file_once_and_tells_the_sparse_ones() {
        let answer = format!(
            "? new\t1.yaml\0H 100644 {ID} 0\tb.yaml\0M 100644 {ID} 2\ta.yaml\0\
             M 100644 {ID} 3\ta.yaml\0S 100644 {ID} 0\toff.yaml\0S 160000 {ID} 0\tsub\0"
        );

        let (tree, passed_over) = work_files(answer.as_bytes()).expect("a list");

        let paths = ["a.yaml", "b.yaml", "new\t1.yaml", "off.yaml", "sub"];
        assert_eq!(tree.paths, paths);
        let sparse = tree.sparse.iter().map(|file| file.path.as_str());
        assert_eq!(sparse.collect::<Vec<_>>(), ["off.yaml"]);
        assert!(passed_over.is_empty());
        for answer in ["?\0", "H a.yaml\0", "x\0"] {
            let read = work_files(answer.as_bytes());
            let is_refused = matches!(read, Err(GitError::Unreadable { .. }));
            assert!(is_refused, "{answer:?}");
        }
    }

    #[test]
    fn a_name_status_is_a_pair() {
        let read = name_statuses(b"M\0a\tb\0D\0gone\0A\0D\0").expect("pairs");
        let read = read.iter().map(|(path, deleted)| (path.as_str(), *deleted));
        assert_eq!(
            read.collect::<Vec<_>>(),
            [("a\tb", false), ("gone", true), ("D", false)]
        );
        let odd = name_statuses(b"M\0a\0D\0");
        assert!(matches!(odd, Err(GitError::Unreadable { .. })));
    }

    #[test]
    fn an_index_in_conflict_is_an_error_that_names_the_file() {
        let answer = format!("100644 {ID} 0\ta\0100644 {ID} 1\tb.yaml\0100644 {ID} 2\tb.yaml\0");
        match index_files(answer.as_bytes()) {
            Err(GitError::Conflict { path }) => assert_eq!(path, "b.yaml"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_answer_of_another_shape_is_an_error() {
        for answer in ["a.yaml\0", "100644 0\ta\0", "100644 x 0 y\ta\0"] {
            let read = index_files(answer.as_bytes());
            assert!(
                matches!(read, Err(GitError::Unreadable { .. })),
                "{answer:?}"
            );
        }
    }

    #[test]
    fn an_object_id_is_nothing_but_one() {
        assert_eq!(object_id(format!("{ID}\n").as_bytes()).as_deref(), Some(ID));
        for answer in [format!("^{ID}\n"), format!("{ID}\n{ID}\n"), String::new()] {
            assert_eq!(object_id(answer.as_bytes()), None, "{answer:?}");
        }
    }

    #[test]
    fn a_header_of_anything_but_a_blob_has_no_size() {
        assert_eq!(blob_size(&format!("{ID} blob 12\n")), Some(12));
        for header in ["", "x missing\n", "x tree 12\n", "x blob 1 2\n"] {
            assert_eq!(blob_size(header), None, "{header:?}");
        }
    }

    #[test]
    fn the_root_is_spelled_as_the_working_directory_is() {
        for (up, root) in [("", "/w/a/b"), ("../", "/w/a"), ("../../", "/w")] {
            assert_eq!(root_above(Utf8Path::new("/w/a/b"), up), root);
        }
        assert_eq!(root_above(Utf8Path::new("/w/a"), "/other"), "/other");
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_is_told_in_the_words_of_git() {
        use std::os::unix::process::ExitStatusExt;
        let out = |code: i32, stderr: &str| Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: b"x".to_vec(),
            stderr: stderr.into(),
        };
        let failed = |stderr| match checked("diff", out(128, stderr)) {
            Err(err) => err.to_string(),
            Ok(answer) => panic!("{answer:?}"),
        };
        assert_eq!(failed("fatal: no\n"), "git diff failed: fatal: no");
        assert!(failed("").contains("128"));
        assert_eq!(
            checked("diff", out(0, "warning: w")).expect("success"),
            b"x"
        );
    }
}
