//! The files of one `lint` or `check` run: which there are, which of them the
//! run checks, and how to read one.
//!
//! [`RunFiles`] is made in one of two ways:
//!
//! - from the names the user gave ([`RunFiles::named`]): each is checked;
//! - from what git knows of the repository ([`RunFiles::of_repository`]): the
//!   list holds every file, and the run checks all of them or those a change
//!   touches, narrowed by the arguments. The others are for the rules over
//!   several files, which see all or nothing.
//!
//! The list holds files of any format, a known one or not: whether a file is
//! read is for the rules to say.

use std::collections::HashMap;

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use dq_core::Format;
use globset::{GlobBuilder, GlobMatcher};
use indexmap::IndexSet;

use crate::commands::io_helpers::{pick_format, read_bytes};
use crate::commands::lint_config::ConfigError;
use crate::commands::lint_core::expand_lint_inputs;
use crate::error::InvalidInput;
use crate::git::{Contents, Git};
use crate::glob::has_meta;

/// Which files of a repository a run checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Selection<'a> {
    /// All, as they are on the disk.
    All,
    /// Those the next commit changes, as they are in the index.
    Staged,
    /// Those that differ from the merge base with this commit, as they are on
    /// the disk.
    Changed(&'a str),
}

/// What a run was asked to look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    /// The files the user named: each is read, whether a rule is for it or not.
    Named,
    /// A repository, or the part of it below some paths.
    Repository,
    /// What a change that leaves the rules alone touches, which may well be
    /// nothing.
    Change,
}

/// One file.
pub(crate) struct LintFile {
    /// The path rules and reports know it by.
    pub(crate) path: Utf8PathBuf,
    /// `None` when dq has no format for it.
    pub(crate) format: Option<&'static dyn Format>,
    /// The run checks it. If not, only a rule over several files may read it.
    pub(crate) checked: bool,
    /// A symbolic link of a repository: a line of text, its target, and a
    /// document of no format, whatever it leads to.
    pub(crate) is_link: bool,
}

impl LintFile {
    /// A file of a repository, not yet to be checked.
    fn listed(path: Utf8PathBuf) -> Self {
        Self {
            format: dq_core::detect(&path),
            path,
            checked: false,
            is_link: false,
        }
    }

    /// The name of its format, as `match.format` has it; empty, which no
    /// `match.format` names, when there is none.
    pub(crate) fn format_name(&self) -> &'static str {
        self.format.map_or("", |format| format.name())
    }
}

/// A directory of the disk: the root of a repository, or an empty path for
/// files named from the working directory. Any thread may read from it.
#[derive(Debug, Clone)]
pub(crate) struct Disk(Utf8PathBuf);

impl Disk {
    /// What there is to check of `file`: its content, or the target of a link
    /// as git stores it.
    ///
    /// # Errors
    ///
    /// [`dq_core::Error::Io`] (exit 5).
    pub(crate) fn read_listed(&self, file: &LintFile) -> anyhow::Result<Vec<u8>> {
        if !file.is_link {
            return self.read(&file.path);
        }
        let target = self.0.join(&file.path).read_link();
        let target = target.map_err(|source| unread(&file.path, source))?;
        let mut target = target.into_os_string().into_encoded_bytes();
        if cfg!(windows) {
            for byte in target.iter_mut().filter(|byte| **byte == b'\\') {
                *byte = b'/';
            }
        }
        Ok(target)
    }

    fn read(&self, path: &Utf8Path) -> anyhow::Result<Vec<u8>> {
        if self.0.as_str().is_empty() {
            read_bytes(path)
        } else {
            std::fs::read(self.0.join(path)).map_err(|source| unread(path, source))
        }
    }

    /// How many bytes `file` has; 0 when that is not known, as of stdin.
    pub(crate) fn size(&self, file: &LintFile) -> u64 {
        let there = self.0.join(&file.path).metadata();
        there.map_or(0, |there| there.len())
    }

    fn is_link(&self, path: &Utf8Path) -> bool {
        self.0.join(path).is_symlink()
    }
}

/// Reads the files of a run from where they are.
pub(crate) enum Reader {
    Disk(Disk),
    /// From the index of the repository with this root.
    Index(Disk, Contents),
    /// From the disk below the root, and out of the index those files a sparse
    /// checkout leaves off it.
    Sparse(Disk, Contents),
}

impl Reader {
    /// The directory the files are named from.
    pub(crate) fn disk(&self) -> &Disk {
        match self {
            Self::Disk(root) | Self::Index(root, _) | Self::Sparse(root, _) => root,
        }
    }

    /// Whether `file` is read from [`Self::disk`], and not through git, which
    /// answers one question after the other.
    pub(crate) fn is_on_disk(&self, file: &LintFile) -> bool {
        match self {
            Self::Disk(_) => true,
            Self::Index(..) => false,
            Self::Sparse(_, contents) => file.is_link || !contents.holds(&file.path),
        }
    }

    /// The content of the file at `path`.
    ///
    /// # Errors
    ///
    /// [`dq_core::Error::Io`] (exit 5) and [`crate::git::GitError`] (exit 6).
    pub(crate) fn read(&mut self, path: &Utf8Path) -> anyhow::Result<Vec<u8>> {
        match self {
            Self::Disk(root) => root.read(path),
            Self::Index(_, contents) => {
                let content = contents.read(path)?;
                content.ok_or_else(|| unread(path, std::io::ErrorKind::NotFound.into()))
            }
            Self::Sparse(root, contents) => match contents.read(path)? {
                Some(content) => Ok(content),
                None => root.read(path),
            },
        }
    }

    /// Whether there is a symbolic link at `path`.
    fn is_link(&self, path: &Utf8Path) -> bool {
        match self {
            Self::Disk(root) => root.is_link(path),
            Self::Index(_, contents) => contents.is_link(path),
            Self::Sparse(root, contents) => root.is_link(path) || contents.is_link(path),
        }
    }
}

/// The error names the file as the report does.
fn unread(path: &Utf8Path, source: std::io::Error) -> anyhow::Error {
    anyhow::Error::new(dq_core::Error::Io {
        path: path.to_owned(),
        source,
    })
}

/// The files of one run.
pub(crate) struct RunFiles {
    /// Every file there is to read, in the order of the run.
    pub(crate) files: Vec<LintFile>,
    /// The files the run is about and cannot check: the change deleted them or
    /// made something else than a regular file of them, or a sparse checkout
    /// leaves them off the disk. A rule over several files counts them in.
    pub(crate) gone: Vec<LintFile>,
    pub(crate) reader: Reader,
    pub(crate) scope: Scope,
}

impl RunFiles {
    /// The files `paths` name, globs expanded. One of a format dq does not know
    /// is among them, for the rules to say whether they take it.
    ///
    /// # Errors
    ///
    /// [`InvalidInput`] (exit 6) for a glob without a match, and what
    /// [`pick_format`] says of a file with `input_format`.
    pub(crate) fn named(paths: &[Utf8PathBuf], input_format: Option<&str>) -> anyhow::Result<Self> {
        let mut files = Vec::new();
        for path in expand_lint_inputs(paths)? {
            files.push(LintFile {
                format: if input_format.is_none() && path != "-" {
                    dq_core::detect(&path)
                } else {
                    Some(pick_format(&path, input_format)?)
                },
                path,
                checked: true,
                is_link: false,
            });
        }
        Ok(Self {
            files,
            gone: Vec::new(),
            reader: Reader::Disk(Disk(Utf8PathBuf::new())),
            scope: Scope::Named,
        })
    }

    /// The files of the repository `git`, those of `selection` to be checked.
    ///
    /// # Errors
    ///
    /// [`crate::git::GitError`] (exit 6).
    pub(crate) fn of_repository(git: &Git, selection: Selection<'_>) -> anyhow::Result<Self> {
        let (paths, reader, changed) = match selection {
            Selection::Staged => {
                let staged = git.staged()?;
                let files = staged.files.iter();
                let paths: Vec<_> = files
                    .map(|file| (file.path.clone(), file.is_link))
                    .collect();
                let contents = git.contents(staged.files)?;
                let reader = Reader::Index(Disk(git.root().to_owned()), contents);
                (paths, reader, Some(staged.changed))
            }
            Selection::All => {
                let (paths, reader) = on_disk(git)?;
                (paths, reader, None)
            }
            Selection::Changed(base) => {
                let changed = git.changed_since(base)?;
                let (paths, reader) = on_disk(git)?;
                (paths, reader, Some(changed))
            }
        };
        let mut files: Vec<LintFile> = paths
            .into_iter()
            .map(|(path, is_link)| match LintFile::listed(path) {
                file if is_link => LintFile {
                    format: None,
                    is_link,
                    ..file
                },
                file => file,
            })
            .collect();
        let mut gone = changed.clone().unwrap_or_default();
        for file in &mut files {
            file.checked = match &changed {
                Some(changed) => changed.contains(&file.path),
                None => true,
            };
            // To a rule over several files, a link is no file.
            if !file.is_link {
                gone.swap_remove(&file.path);
            }
        }
        Ok(Self {
            files,
            gone: gone.into_iter().map(LintFile::listed).collect(),
            reader,
            scope: match changed {
                Some(_) => Scope::Change,
                None => Scope::Repository,
            },
        })
    }

    /// Check every file when the change touches one at or below `places`, those
    /// of the rules: it may concern each of them. The run is one over the
    /// repository then, and to check nothing is no success.
    pub(crate) fn check_all_if_touched(&mut self, places: &[Utf8PathBuf]) {
        let touched = self.files.iter().filter(|file| file.checked);
        let is_rule = |file: &LintFile| places.iter().any(|place| file.path.starts_with(place));
        if touched.chain(&self.gone).any(is_rule) {
            self.scope = Scope::Repository;
            for file in &mut self.files {
                file.checked = true;
            }
        }
    }

    /// Check only what is at or below one of `arguments`, named from `cwd`; one
    /// that is no such name is a glob, and stands for the files it matches. None
    /// leaves everything.
    ///
    /// # Errors
    ///
    /// [`InvalidInput`] (exit 6) for an argument that names no file of the
    /// repository.
    pub(crate) fn narrow(
        &mut self,
        root: &Utf8Path,
        cwd: &Utf8Path,
        arguments: &[Utf8PathBuf],
    ) -> anyhow::Result<()> {
        if arguments.is_empty() {
            return Ok(());
        }
        // The root is there, whether it holds a file or not.
        let is_there = |place: &Place| {
            let mut all = self.files.iter().chain(&self.gone);
            place.is_root() || all.any(|file| place.holds(&file.path))
        };
        let mut wanted = Vec::new();
        for argument in arguments {
            let mut place = Place::named(argument, root, cwd);
            if has_meta(argument) && !place.as_ref().is_ok_and(is_there) {
                place = Place::matching(argument, root, cwd);
            }
            let place = place?;
            if !is_there(&place) {
                return Err(anyhow::Error::new(InvalidInput::new(format!(
                    "'{argument}' names no file of the repository: git ignores it, or does not \
                     know it; to lint a file all the same, name files alone",
                ))));
            }
            wanted.push(place);
        }
        let is_wanted = |file: &LintFile| wanted.iter().any(|place| place.holds(&file.path));
        for file in &mut self.files {
            file.checked &= is_wanted(file);
        }
        self.gone.retain(is_wanted);
        Ok(())
    }

    /// Leave out the files `entries`, globs as `match.glob` of a rule, match.
    ///
    /// # Errors
    ///
    /// [`ConfigError`] (exit 3) for an entry that is no glob or matches no file
    /// there is, checked by this run or not, and when no file is left.
    pub(crate) fn ignore(&mut self, entries: &[String]) -> Result<(), ConfigError> {
        let mut unused = Vec::new();
        let mut matchers = Vec::new();
        for entry in entries {
            let glob = entry.strip_prefix("./").unwrap_or(entry);
            let glob = globset::Glob::new(glob).map_err(|source| ConfigError::Glob {
                entry: entry.clone(),
                source,
            })?;
            let matcher = glob.compile_matcher();
            if !self.files.iter().any(|file| matcher.is_match(&file.path)) {
                unused.push(entry.clone());
            }
            matchers.push(matcher);
        }
        if !unused.is_empty() {
            return Err(ConfigError::UnusedIgnore { entries: unused });
        }
        let is_seen = |file: &LintFile| !matchers.iter().any(|m| m.is_match(&file.path));
        self.files.retain(is_seen);
        self.gone.retain(is_seen);
        if !matchers.is_empty() && self.files.is_empty() {
            return Err(ConfigError::AllIgnored);
        }
        Ok(())
    }

    /// Do not check the files a sparse checkout leaves off the disk, and say how
    /// many there are.
    pub(crate) fn pass_over_sparse(&mut self) {
        let Reader::Sparse(_, contents) = &self.reader else {
            return;
        };
        let is_off = |file: &&mut LintFile| file.checked && contents.holds(&file.path);
        let mut number = 0;
        for file in self.files.iter_mut().filter(is_off) {
            file.checked = false;
            if !file.is_link {
                self.gone.push(LintFile::listed(file.path.clone()));
            }
            number += 1;
        }
        if number > 0 {
            tracing::warn!("not checked: {number} file(s) a sparse checkout leaves off the disk");
        }
    }

    /// A file at or below `places` that the index has and the disk lacks, where
    /// what is there is read from the disk; the first by name.
    pub(crate) fn missing_below(&self, places: &[Utf8PathBuf]) -> Option<&Utf8Path> {
        let (Reader::Index(root, contents) | Reader::Sparse(root, contents)) = &self.reader else {
            return None;
        };
        let paths = contents.paths().filter(|path| {
            let is_below = places.iter().any(|place| path.starts_with(place));
            is_below && is_off_disk(&root.0.join(path))
        });
        paths.min()
    }

    /// The content of the file at `path` of the repository, whether git lists
    /// it or not; `None` when there is none.
    ///
    /// # Errors
    ///
    /// As [`Reader::read`].
    pub(crate) fn find(&mut self, path: &Utf8Path) -> anyhow::Result<Option<Vec<u8>>> {
        let err = match self.reader.read(path) {
            Ok(content) => return Ok(Some(content)),
            Err(err) => err,
        };
        match err.downcast_ref::<dq_core::Error>() {
            Some(dq_core::Error::Io { source, .. }) if is_absent(source) => {}
            _ => return Err(err),
        }
        if let Reader::Index(root, _) = &self.reader
            && root.0.join(path).is_file()
        {
            tracing::warn!("'{path}' is not a file of the index, so it does not count");
        }
        Ok(None)
    }

    /// Whether the repository has a symbolic link at `path`.
    pub(crate) fn is_link(&self, path: &Utf8Path) -> bool {
        self.reader.is_link(path)
    }
}

/// The regular files and the symbolic links of the work tree of `git`, sorted,
/// each with whether it is a link, and what reads them. Those a sparse checkout
/// leaves off the disk are among them.
fn on_disk(git: &Git) -> anyhow::Result<(Vec<(Utf8PathBuf, bool)>, Reader)> {
    let mut tree = git.work_tree()?;
    let root = git.root().to_owned();
    tree.sparse
        .retain(|file| is_off_disk(&root.join(&file.path)));
    let sparse = tree.sparse.iter();
    let off_disk: HashMap<&Utf8Path, bool> =
        sparse.map(|file| (&*file.path, file.is_link)).collect();
    let listed = tree.paths.into_iter().filter_map(|path| {
        let is_link = match root.join(&path).symlink_metadata() {
            Ok(metadata) if metadata.is_file() => false,
            Ok(metadata) if metadata.is_symlink() => true,
            Ok(_) => return None,
            Err(err) if is_absent(&err) => *off_disk.get(&*path)?,
            // What cannot be looked at stays: to read it will say why.
            Err(_) => false,
        };
        Some((path, is_link))
    });
    let paths = listed.collect();
    let reader = if tree.sparse.is_empty() {
        Reader::Disk(Disk(root))
    } else {
        Reader::Sparse(Disk(root), git.contents(tree.sparse)?)
    };
    Ok((paths, reader))
}

/// Whether nothing is at `path`; a link that leads nowhere is something.
fn is_off_disk(path: &Utf8Path) -> bool {
    path.symlink_metadata().is_err_and(|err| is_absent(&err))
}

/// Whether `err` says that there is no such file.
fn is_absent(err: &std::io::Error) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    matches!(err.kind(), NotFound | NotADirectory)
}

/// What an argument stands for, from the root of the repository.
#[derive(Debug)]
enum Place {
    /// The file, or everything below the directory; empty for the root.
    Below(Utf8PathBuf),
    /// The files the glob matches.
    Matching(GlobMatcher),
}

impl Place {
    /// The file or directory `argument`, named from `cwd`.
    fn named(argument: &Utf8Path, root: &Utf8Path, cwd: &Utf8Path) -> Result<Self, InvalidInput> {
        let path = place_of(&cwd.join(argument), root);
        path.map(Self::Below)
            .ok_or_else(|| Self::outside(argument, root))
    }

    /// The files that match the glob `argument`, from `cwd`.
    fn matching(
        argument: &Utf8Path,
        root: &Utf8Path,
        cwd: &Utf8Path,
    ) -> Result<Self, InvalidInput> {
        // The directories are no part of the pattern the user wrote.
        let escaped = |path: &Utf8Path| Utf8PathBuf::from(globset::escape(path.as_str()));
        let pattern = below(&escaped(cwd).join(argument), &escaped(root))
            .ok_or_else(|| Self::outside(argument, root))?;
        let glob = GlobBuilder::new(pattern.as_str())
            .literal_separator(true)
            .build()
            .map_err(|err| {
                InvalidInput::new(format!("invalid glob pattern '{argument}': {err}"))
            })?;
        Ok(Self::Matching(glob.compile_matcher()))
    }

    fn outside(argument: &Utf8Path, root: &Utf8Path) -> InvalidInput {
        InvalidInput::new(format!(
            "'{argument}' is outside the repository at {root}; run dq in the one it is in"
        ))
    }

    fn holds(&self, path: &Utf8Path) -> bool {
        match self {
            Self::Below(place) => path.starts_with(place),
            Self::Matching(glob) => glob.is_match(path),
        }
    }

    fn is_root(&self) -> bool {
        matches!(self, Self::Below(place) if place.as_str().is_empty())
    }
}

/// `path` from `root`, both absolute; `None` when it is not below.
pub(crate) fn place_of(path: &Utf8Path, root: &Utf8Path) -> Option<Utf8PathBuf> {
    below(path, root).or_else(|| below_resolved(path, root))
}

/// `path` from `root`, both absolute, with `.` and `..` resolved by their
/// letters; `None` when it is not below.
pub(crate) fn below(path: &Utf8Path, root: &Utf8Path) -> Option<Utf8PathBuf> {
    let mut clean = Utf8PathBuf::new();
    for component in path.components() {
        match component {
            Utf8Component::CurDir => {}
            Utf8Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other),
        }
    }
    clean.strip_prefix(root).ok().map(Utf8Path::to_owned)
}

/// [`below`] when `path` spells the way to `root` otherwise, through a symbolic
/// link say. The last name of `path` stays: a link is no file of the repository.
fn below_resolved(path: &Utf8Path, root: &Utf8Path) -> Option<Utf8PathBuf> {
    let root = root.canonicalize_utf8().ok()?;
    let Some((parent, name)) = path.parent().zip(path.file_name()) else {
        return below(&path.canonicalize_utf8().ok()?, &root);
    };
    let parent = parent.canonicalize_utf8().ok()?;
    below(&parent.join(name), &root)
}

/// The formats of `files`.
pub(crate) fn formats(files: &[LintFile]) -> IndexSet<String> {
    let known = files.iter().filter_map(|file| file.format);
    known.map(|format| format.name().to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A change of the repository at `/w` that touches `checked`, beside
    /// `others`, and deletes `gone`.
    fn change(checked: &[&str], others: &[&str], gone: &[&str]) -> RunFiles {
        let list = |paths: &[&str], checked: bool| -> Vec<LintFile> {
            let listed = paths.iter().map(|path| LintFile {
                checked,
                ..LintFile::listed((*path).into())
            });
            listed.collect()
        };
        let mut files = list(checked, true);
        files.extend(list(others, false));
        RunFiles {
            files,
            gone: list(gone, false),
            reader: Reader::Disk(Disk("/w".into())),
            scope: Scope::Change,
        }
    }

    fn paths<'a>(files: impl IntoIterator<Item = &'a LintFile>) -> Vec<&'a str> {
        files.into_iter().map(|file| file.path.as_str()).collect()
    }

    /// What is left to check and what is gone, as `arguments` from `cwd` narrow
    /// a change.
    fn narrowed(cwd: &str, arguments: &[&str]) -> Result<(Vec<String>, Vec<String>), String> {
        let mut files = change(
            &["a.yaml", "sub/a.yaml", "sub/deep/b.yaml", "subway/c.yaml"],
            &["sub/same.yaml"],
            &["sub/gone.yaml", "old/gone.yaml"],
        );
        let arguments: Vec<Utf8PathBuf> = arguments.iter().map(Into::into).collect();
        files
            .narrow("/w".into(), cwd.into(), &arguments)
            .map_err(|err| err.to_string())?;
        assert_eq!(files.files.len(), 5, "the whole list stays");
        let owned = |paths: Vec<&str>| paths.into_iter().map(str::to_owned).collect();
        let checked = paths(files.files.iter().filter(|file| file.checked));
        Ok((owned(checked), owned(paths(&files.gone))))
    }

    #[cfg(unix)]
    #[test]
    fn arguments_narrow_what_is_checked_and_not_what_there_is() {
        let below = (
            &["sub/a.yaml", "sub/deep/b.yaml"][..],
            &["sub/gone.yaml"][..],
        );
        for (cwd, arguments, (checked, gone)) in [
            ("/w", &["sub"][..], below),
            ("/w", &["./sub/", "sub/a.yaml"], below),
            ("/w", &["/w/sub"], below),
            ("/w/sub", &["."], below),
            ("/w/subway", &["../sub"], below),
            ("/w", &["old"], (&[], &["old/gone.yaml"])),
            ("/w", &["sub/same.yaml"], (&[], &[])),
            ("/w", &["*.yaml"], (&["a.yaml"], &[])),
            ("/w/sub", &["*/*.yaml"], (&["sub/deep/b.yaml"], &[])),
        ] {
            let left = narrowed(cwd, arguments).expect("narrowed");
            assert_eq!(left.0, checked, "{cwd} {arguments:?}");
            assert_eq!(left.1, gone, "{cwd} {arguments:?}");
        }
        let all = narrowed("/w/sub", &[".."]).expect("narrowed");
        assert_eq!((all.0.len(), all.1.len()), (4, 2));
        assert_eq!(narrowed("/w", &[]), Ok(all));
    }

    #[cfg(unix)]
    #[test]
    fn an_argument_that_names_nothing_of_the_repository_is_an_error() {
        for (argument, word) in [
            ("missing", "names no file"),
            ("su", "names no file"),
            ("sub/*.json", "names no file"),
            ("../elsewhere", "outside"),
            ("/tmp", "outside"),
        ] {
            let err = narrowed("/w", &["sub", argument]).expect_err(argument);
            assert!(err.contains(argument) && err.contains(word), "{err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_argument_is_a_name_on_the_list_before_it_is_a_glob() {
        for (gone, wanted) in [(&["[xy].yaml"][..], &["[xy].yaml"][..]), (&[], &[])] {
            let mut files = change(&["x.yaml"], &[], gone);
            let arguments = ["[xy].yaml".into()];
            files
                .narrow("/w".into(), "/w".into(), &arguments)
                .expect("either is there");
            assert_eq!(paths(&files.gone), wanted);
            assert_eq!(files.files[0].checked, gone.is_empty());
        }
    }

    #[test]
    fn a_change_of_the_rules_checks_every_file() {
        for (checked, gone, all) in [
            (&["ci/rules/a.yml"][..], &[][..], true),
            (&["a.yaml"], &["ci/rules/a.yml"], true),
            (&["ci/note.yaml", "ci/rules.yaml"], &[], false),
        ] {
            let mut files = change(checked, &["other.yaml"], gone);
            files.check_all_if_touched(&["ci/rules".into()]);
            let other = files.files.last().expect("a file");
            assert_eq!(other.checked, all, "{checked:?} {gone:?}");
            let is_whole = files.scope == Scope::Repository;
            assert_eq!(is_whole, all, "{checked:?} {gone:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_with_glob_characters_is_no_pattern() {
        let place =
            Place::matching("*.yaml".into(), "/w".into(), "/w/[ab]".into()).expect("a place");
        assert!(place.holds("[ab]/x.yaml".into()));
        assert!(!place.holds("a/x.yaml".into()));
    }

    #[test]
    fn an_ignored_file_is_not_of_the_run() {
        let mut files = change(
            &["a.yaml", "x/testdata/b.yaml"],
            &["c.yaml", "testdata/d.yaml"],
            &["testdata/gone.yaml", "gone.yaml"],
        );
        let entries = ["**/testdata/**".to_owned(), "./c.yaml".to_owned()];

        files.ignore(&entries).expect("each matches");

        assert_eq!(paths(&files.files), ["a.yaml"]);
        assert_eq!(paths(&files.gone), ["gone.yaml"]);
    }

    #[test]
    fn an_entry_that_ignores_nothing_is_an_error_that_names_it() {
        let mut files = change(&["a.yaml"], &[], &["gone.yaml"]);
        let entries = ["a.yaml", "gone.yaml", "b"].map(str::to_owned);
        let err = files.ignore(&entries).expect_err("two match nothing");
        let shown = err.to_string();
        assert!(shown.contains("'gone.yaml', 'b'"), "{shown}");

        let err = files.ignore(&["[".to_owned()]).expect_err("no glob");
        assert!(matches!(err, ConfigError::Glob { .. }), "{err}");

        let err = files.ignore(&["**".to_owned()]).expect_err("none left");
        assert!(matches!(err, ConfigError::AllIgnored), "{err}");
        files.ignore(&[]).expect("nothing is ignored");
    }

    #[test]
    fn a_file_dq_has_no_format_for_is_in_the_list() {
        let files = change(&["main.rs", "a.yaml"], &["b.toml", "LICENSE"], &[]);
        let names: Vec<&str> = files.files.iter().map(LintFile::format_name).collect();
        assert_eq!(names, ["", "yaml", "toml", ""]);
        assert_eq!(
            formats(&files.files).into_iter().collect::<Vec<_>>(),
            ["yaml", "toml"]
        );
    }
}
