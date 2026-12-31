//! The dq that `PATH` leads to.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Whether `path` leads to the binary at `exe`: the first `dq` on it that can
/// be run is that file, with the links of both resolved.
pub(super) fn leads_to(path: &OsStr, exe: &Path) -> bool {
    first_dq(path)
        .and_then(|first| first.canonicalize().ok())
        .is_some_and(|first| exe.canonicalize().is_ok_and(|exe| exe == first))
}

/// The first `dq` on `path` that can be run, as `path` spells it. An entry
/// that is empty is the current directory, as it is to a shell; a `path` that
/// is empty as a whole is none.
pub(super) fn first_dq(path: &OsStr) -> Option<PathBuf> {
    if path.is_empty() {
        return None;
    }
    let name = format!("dq{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(path)
        .map(|dir| dir.join(&name))
        .find(|file| can_be_run(file))
}

/// Whether `file` is a file, or a link to one, that someone may execute. A
/// `dq` that others may execute and this user may not counts too: a shell
/// would go on to the next one, here the skill is left alone.
#[cfg(unix)]
fn can_be_run(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(file)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Whether `file` is a file, or a link to one: the `.exe` of its name is what
/// makes it a program.
#[cfg(not(unix))]
fn can_be_run(file: &Path) -> bool {
    file.is_file()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn what_cannot_be_run_is_passed_over() {
        let root = tempfile::tempdir().expect("tempdir");
        let dir = |name: &str| {
            let dir = root.path().join(name);
            fs::create_dir(&dir).expect("mkdir");
            dir
        };
        let file = |dir: &Path, mode| {
            fs::write(dir.join("dq"), "").expect("write");
            fs::set_permissions(dir.join("dq"), fs::Permissions::from_mode(mode)).expect("chmod");
        };
        let plain = dir("plain");
        file(&plain, 0o644);
        let directory = dir("directory");
        fs::create_dir(directory.join("dq")).expect("mkdir");
        let dangling = dir("dangling");
        symlink("gone", dangling.join("dq")).expect("symlink");
        let good = dir("good");
        file(&good, 0o755);
        let absent = root.path().join("absent");

        let first = |dirs: &[&Path]| first_dq(&std::env::join_paths(dirs).expect("PATH"));
        let bad: [&Path; 4] = [&absent, &plain, &directory, &dangling];
        assert_eq!(first(&bad), None);
        let all: Vec<&Path> = bad.into_iter().chain([good.as_path()]).collect();
        assert_eq!(first(&all), Some(good.join("dq")));
        assert_eq!(first_dq(OsStr::new("")), None);
    }
}
