//! The automatic update, by the real binary. Only a release build does it, so
//! in a debug build these tests are ignored. Run them with either of
//!
//! ```sh
//! cargo test --release -p dq-cli --test cli_skill
//! # 20 s to build instead of two minutes, in a directory of its own
//! CARGO_PROFILE_DEV_DEBUG_ASSERTIONS=false CARGO_TARGET_DIR=target/no-debug \
//!     cargo test -p dq-cli --test cli_skill
//! ```

use std::ffi::OsString;
use std::process::Stdio;

use pretty_assertions::assert_eq;

use super::*;

/// A home directory with an older skill, and data to work on.
fn home() -> Home {
    let home = Home::new();
    home.install_edition(&OLD);
    fs::write(home.root.join("a.json"), "{\"a\": 1}\n").expect("write");
    fs::write(home.root.join("bad.json"), "{").expect("write");
    home
}

/// Every file of the skill, and the manifest.
fn skill(home: &Home) -> Vec<(String, String)> {
    tree(&home.skill())
}

/// The version that is installed, with every file as that version wrote it.
fn version(home: &Home) -> String {
    let status = home.status(&[]);
    assert_eq!(status["edited"], json!([]), "{status:#}");
    assert_eq!(status["missing"], json!([]), "{status:#}");
    assert_eq!(status["unlisted"], json!([]), "{status:#}");
    status["version"].as_str().expect("version").to_owned()
}

/// Ordinary commands of every kind of outcome.
const COMMANDS: [&[&str]; 9] = [
    &["get", "a.json", "/a"],
    &["get", "-F", "json", "a.json", ""],
    &["get", "-q", "a.json", "/a"],
    &["get", "a.json", "/b"],
    &["get", "bad.json", ""],
    &["get", "none.json", ""],
    &["get", "-i", "a.json", ""],
    &["validate", "bad.json"],
    &["completions", "bash"],
];

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn an_ordinary_command_updates_an_older_skill_and_is_not_changed_by_it() {
    for command in COMMANDS {
        let run = |home: &Home| home.finish(home.dq().args(command));
        let without = home();
        without.ok(&["remove"]);
        let expected = run(&without);
        assert!(!without.skill().exists(), "{command:?} made a skill");

        let home = home();
        assert_eq!(run(&home), expected, "{command:?}");
        assert_eq!(version(&home), VERSION, "{command:?}");
        assert!(!home.skill().join("references/gone.md").exists());
        assert!(!home.link().exists(), "only `install` makes the link");
        // And the second run, which finds nothing to do.
        let before = skill(&home);
        assert_eq!(run(&home), expected, "{command:?}");
        assert_eq!(skill(&home), before);
    }
}

/// clap ends the process itself; the next run does it.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn help_and_version_update_nothing() {
    for args in [
        &["--help"][..],
        &["--version"],
        &["get"],
        &["--no-such-flag"],
    ] {
        let home = home();
        home.finish(home.dq().args(args));
        assert_eq!(version(&home), OLD.version, "{args:?}");
    }
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn the_environment_turns_it_off() {
    for (name, value, expected) in [
        ("CI", "true", OLD.version),
        ("CI", "", OLD.version),
        ("CI", "false", OLD.version),
        ("DQ_NO_SKILL_UPDATE", "1", OLD.version),
        ("DQ_NO_SKILL_UPDATE", "", OLD.version),
        ("DQ_NO_SKILL_UPDATE", "0", VERSION),
        ("HOME", "", OLD.version),
        ("HOME", "rel", OLD.version),
        ("HOME", "/no/such/home", OLD.version),
    ] {
        let home = home();
        let said = home.finish(home.dq().env(name, value).args(["get", "a.json", "/a"]));
        assert_eq!(said, (0, "1\n".to_owned(), String::new()), "{name}={value}");
        assert_eq!(version(&home), expected, "{name}={value}");
    }
    let home = home();
    home.dq()
        .env_remove("HOME")
        .args(["get", "a.json", "/a"])
        .assert()
        .success()
        .stdout("1\n")
        .stderr("");
    assert_eq!(version(&home), OLD.version);
}

/// `dq skill` and `dq self` see to the skill themselves, `dq jq` leaves it
/// alone.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn the_commands_about_the_skill_and_dq_itself_and_jq_update_nothing() {
    for args in [
        &["skill", "status"][..],
        &["skill", "status", "--project"],
        &["skill", "install", "--check"],
        // Refused before they would reach the network.
        &["self", "check", "--check"],
        &["self", "update", "--check"],
    ] {
        let home = home();
        home.finish(home.dq().args(args));
        assert_eq!(version(&home), OLD.version, "{args:?}");
    }
    // It is jq, which has none. What it says shows that it ran.
    const PARSE_ERROR: &str = "jq: parse error: Unfinished JSON term at EOF at line 1, column 1\n";
    for (args, code, stdout, stderr) in [
        (&["jq", ".a", "a.json"][..], 0, "1\n", ""),
        (&["jq", ".", "bad.json"], 5, "", PARSE_ERROR),
        // The same without the word `jq`.
        (&[".a", "a.json"], 0, "1\n", ""),
    ] {
        let home = home();
        let said = home.finish(home.dq_without_flags().args(args));
        assert_eq!(
            said,
            (code, stdout.to_owned(), stderr.to_owned()),
            "{args:?}"
        );
        assert_eq!(version(&home), OLD.version, "{args:?}");
    }
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn a_skill_that_is_not_dqs_to_update_is_left_alone() {
    let changes: [fn(&Home); 8] = [
        |home| fs::write(home.skill().join("SKILL.md"), "mine").expect("write"),
        |home| fs::remove_file(home.skill().join("SKILL.md")).expect("rm"),
        |home| fs::write(home.skill().join("references/linting.md"), "mine").expect("write"),
        |home| home.change_manifest(|value| value["dq_version"] = json!("9999.1.0")),
        |home| home.change_manifest(|value| value["dq_version"] = json!(VERSION)),
        |home| home.write_manifest("{}"),
        |home| fs::remove_file(home.skill().join(MANIFEST)).expect("rm"),
        |home| {
            let aside = home.root.join("aside");
            fs::rename(home.skill(), &aside).expect("mv");
            symlink(aside, home.skill()).expect("symlink");
        },
    ];
    for (n, change) in changes.into_iter().enumerate() {
        let home = home();
        change(&home);
        let before = tree(&home.root);
        let said = home.finish(home.dq().args(["get", "a.json", "/a"]));
        assert_eq!(said, (0, "1\n".to_owned(), String::new()), "case {n}");
        assert_eq!(tree(&home.root), before, "case {n}");
    }
    // A file of the user's is in no one's way, and stays.
    let home = home();
    fs::write(home.skill().join("notes.md"), "mine").expect("write");
    home.dq().args(["get", "a.json", "/a"]).assert().success();
    assert_eq!(home.status(&[])["state"], json!("up_to_date"));
    assert_eq!(home.status(&[])["unlisted"], json!(["notes.md"]));
}

/// The project's skill is under version control: the project's decision.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn the_skill_of_a_project_is_left_alone() {
    let home = home();
    let project = home.root.join("project");
    let env = Environment {
        current_dir: camino::Utf8PathBuf::from_path_buf(project.clone()).ok(),
        ..Environment::default()
    };
    fs::create_dir(&project).expect("mkdir");
    dq::skill::install(&env.project().expect("target"), &OLD, false).expect("install");
    fs::write(project.join("a.json"), "{\"a\": 1}\n").expect("write");
    let before = tree(&project);
    home.dq()
        .current_dir(&project)
        .args(["get", "a.json", "/a"])
        .assert()
        .success();
    assert_eq!(tree(&project), before);
    assert_eq!(version(&home), VERSION);
}

/// A failure is a debug log line; the next run that can, does.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn a_skill_that_cannot_be_written_changes_nothing_of_the_command() {
    if !modes_bind() {
        return;
    }
    let home = home();
    let before = skill(&home);
    let get = |log: &str| {
        chmod(&home.skill(), 0o500);
        let said = home.finish(home.dq().env("RUST_LOG", log).args(["get", "a.json", "/a"]));
        chmod(&home.skill(), 0o700);
        said
    };
    assert_eq!(get("info"), (0, "1\n".to_owned(), String::new()));
    let (code, stdout, stderr) = get("debug");
    assert_eq!((code, stdout.as_str()), (0, "1\n"));
    assert!(
        stderr.contains("DEBUG") && stderr.contains("the dq skill was not updated: "),
        "{stderr}"
    );
    assert_eq!(skill(&home), before);
    home.dq().args(["get", "a.json", "/a"]).assert().success();
    assert_eq!(version(&home), VERSION);
}

/// What a write cannot keep of a file's access is said by `dq skill update`,
/// and not by an ordinary command. On macOS, where a file of a group the user
/// is not in is made without being root.
#[test]
#[cfg(target_os = "macos")]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn an_ordinary_command_says_nothing_of_access_that_is_lost() {
    use std::os::unix::fs::MetadataExt;
    let home_of_wheel = || {
        let home = home();
        let at = home.skill().join("SKILL.md");
        let made = tempfile::NamedTempFile::new_in("/private/tmp").expect("temp file");
        fs::write(made.path(), "old skill\n").expect("write");
        made.persist(&at).expect("mv");
        let group = fs::metadata(&at).expect("stat").gid();
        (home, at, group)
    };
    let (home, at, group) = home_of_wheel();
    let (code, _, stderr) = home.run(&["update"]);
    assert_eq!(code, 0, "{stderr}");
    if fs::metadata(&at).expect("stat").gid() == group {
        return; // kept: the user is in that group
    }
    assert!(stderr.contains("WARN"), "{stderr}");
    let (home, _, _) = home_of_wheel();
    let said = home.finish(home.dq().args(["get", "a.json", "/a"]));
    assert_eq!(said, (0, "1\n".to_owned(), String::new()));
    assert_eq!(version(&home), VERSION);
}

/// A first install that failed midway: the next ordinary command that can
/// finishes it.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn an_ordinary_command_finishes_an_install_that_failed_midway() {
    if !modes_bind() {
        return;
    }
    let home = home();
    home.ok(&["remove"]);
    let references = home.skill().join("references");
    fs::create_dir_all(&references).expect("mkdir");
    chmod(&references, 0o500);
    assert_eq!(home.run(&["install"]).0, 7);
    let get = || home.finish(home.dq().args(["get", "a.json", "/a"]));
    assert_eq!(get(), (0, "1\n".to_owned(), String::new()));
    assert_eq!(home.status(&[])["state"], json!("differs"));
    chmod(&references, 0o700);
    assert_eq!(get(), (0, "1\n".to_owned(), String::new()));
    assert_eq!(version(&home), VERSION);
    assert_eq!(home.status(&[])["state"], json!("up_to_date"));
}

/// A reader that is gone: the process may die of SIGPIPE before it comes to
/// the skill, or after; the skill is of one version.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn a_reader_that_is_gone_leaves_a_whole_skill() {
    let dq = assert_cmd::cargo::cargo_bin("dq");
    for size in [1, 100_000] {
        let home = home();
        let list = vec!["some text"; size];
        fs::write(home.root.join("l.json"), json!(list).to_string()).expect("write");
        let mut sh = Command::new("/bin/sh");
        sh.env_clear()
            .env("HOME", &home.root)
            .env(
                "PATH",
                path_of(&[
                    dq.parent().expect("parent"),
                    Path::new("/usr/bin"),
                    Path::new("/bin"),
                ]),
            )
            .env("DQ", &dq)
            .current_dir(&home.root)
            .args([
                "-c",
                "{ \"$DQ\" get -F json l.json ''; echo $? >code; } | :",
            ]);
        let (code, stdout, stderr) = home.finish(&mut sh);
        assert_eq!((code, stdout.as_str(), stderr.as_str()), (0, "", ""));
        let code = fs::read_to_string(home.root.join("code")).expect("read");
        assert!(["0\n", "141\n"].contains(&code.as_str()), "{code}");
        assert!([OLD.version, VERSION].contains(&version(&home).as_str()));
        home.dq().args(["get", "a.json", "/a"]).assert().success();
        assert_eq!(version(&home), VERSION);
    }
}

/// What is read by another program is out before the skill is looked at,
/// and all of it.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn the_output_is_whole_in_a_pipe_and_in_a_file() {
    let home = home();
    let text = json!(vec!["some text"; 50_000]).to_string();
    fs::write(home.root.join("l.json"), &text).expect("write");
    let out = fs::File::create(home.root.join("out.json")).expect("create");
    let binary = assert_cmd::cargo::cargo_bin("dq");
    let mut dq = std::process::Command::new(&binary);
    dq.env_clear()
        .env("HOME", &home.root)
        .env("PATH", binary.parent().expect("parent"))
        .current_dir(&home.root)
        .args(["get", "-F", "jsonl", "l.json", ""])
        .stdin(Stdio::null());
    let status = dq.stdout(out).status().expect("run dq");
    assert!(status.success());
    assert_eq!(version(&home), VERSION);
    let in_file = fs::read_to_string(home.root.join("out.json")).expect("read");
    let in_pipe = home
        .dq()
        .args(["get", "-F", "jsonl", "l.json", ""])
        .output()
        .expect("run dq")
        .stdout;
    assert_eq!(in_file.len(), in_pipe.len());
    assert!(in_file.as_bytes() == in_pipe.as_slice());
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn many_ordinary_commands_at_once() {
    let home = home();
    let children: Vec<_> = (0..16)
        .map(|_| {
            let dq = assert_cmd::cargo::cargo_bin("dq");
            std::process::Command::new(&dq)
                .env_clear()
                .env("HOME", &home.root)
                .env("PATH", dq.parent().expect("parent"))
                .current_dir(&home.root)
                .args(["get", "a.json", "/a"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn dq")
        })
        .collect();
    for child in children {
        let output = child.wait_with_output().expect("wait");
        assert!(output.status.success());
        assert_eq!(
            (output.stdout.as_slice(), output.stderr.len()),
            (&b"1\n"[..], 0)
        );
    }
    home.dq().args(["get", "a.json", "/a"]).assert().success();
    assert_eq!(version(&home), VERSION);
    assert!(!skill(&home).iter().any(|(path, _)| path.contains(".tmp")));
}

/// Directories outside the home directory: one with a copy of this dq, one
/// with another dq, which does nothing, and an empty one.
struct Elsewhere {
    /// Held for its `Drop`.
    _tmp: TempDir,
    root: PathBuf,
}

impl Elsewhere {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonical tempdir");
        for dir in ["copy", "other", "empty"] {
            fs::create_dir(root.join(dir)).expect("mkdir");
        }
        // By `cp`: a file this process wrote may still be open for writing
        // in a child of another test, and Linux does not run such a file.
        let status = std::process::Command::new("/bin/cp")
            .arg(installed())
            .arg(root.join("copy/dq"))
            .status()
            .expect("cp");
        assert!(status.success());
        fs::write(root.join("other/dq"), "#!/bin/sh\nexit 0\n").expect("write");
        chmod(&root.join("other/dq"), 0o755);
        Self { _tmp: tmp, root }
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

/// The dq under test, where the build put it.
pub(super) fn installed() -> PathBuf {
    let home = Home::new();
    PathBuf::from(home.dq().get_program())
}

/// The directory of [`installed`].
pub(super) fn installed_dir() -> PathBuf {
    installed().parent().expect("parent").to_owned()
}

/// A `PATH` of these directories.
fn path_of(dirs: &[&Path]) -> OsString {
    std::env::join_paths(dirs).expect("no colon in a directory of the tests")
}

/// The dq at `program` with `path` for its `PATH`, or with none.
fn dq_at(home: &Home, program: &Path, path: Option<&OsString>) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear().current_dir(&home.root).arg("--no-color");
    cmd.env("HOME", &home.root);
    if let Some(path) = path {
        cmd.env("PATH", path);
    }
    cmd
}

/// Run ordinary commands as the dq at `program` with `path`: each does what
/// it does where no skill is installed, and the skill stays as it was.
fn assert_left_alone(program: &Path, path: Option<&OsString>, case: &str) {
    for args in [
        &["get", "a.json", "/a"][..],
        &["get", "a.json", "/b"],
        &["validate", "bad.json"],
    ] {
        let without = home();
        without.ok(&["remove"]);
        let expected = without.finish(without.dq().args(args));

        let home = home();
        let before = tree(&home.root);
        let said = home.finish(dq_at(&home, program, path).args(args));
        assert_eq!(said, expected, "{case}: {args:?}");
        assert_eq!(tree(&home.root), before, "{case}: {args:?}");
    }
}

/// Run an ordinary command as the dq at `program` with `path`: the skill is
/// brought to this version, and the command says what it says.
fn assert_updates(program: &Path, path: &OsString, case: &str) {
    let home = home();
    let said = home.finish(dq_at(&home, program, Some(path)).args(["get", "a.json", "/a"]));
    assert_eq!(said, (0, "1\n".to_owned(), String::new()), "{case}");
    assert_eq!(version(&home), VERSION, "{case}");
}

/// A dq run from a build or download directory is not the installed one.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn a_copy_that_path_does_not_lead_to_leaves_the_skill_alone() {
    let at = Elsewhere::new();
    let copy = at.dir("copy/dq");
    for (case, path) in [
        ("another dq", Some(path_of(&[&at.dir("other")]))),
        ("the installed dq", Some(path_of(&[&installed_dir()]))),
        ("no dq", Some(path_of(&[&at.dir("empty")]))),
        ("an empty PATH", Some(OsString::new())),
        ("no PATH", None),
    ] {
        assert_left_alone(&copy, path.as_ref(), case);
    }
    // The same copy, once it is the dq that PATH leads to.
    let first = path_of(&[&at.dir("copy"), &installed_dir()]);
    assert_updates(&copy, &first, "the copy first on PATH");
    assert_left_alone(&installed(), Some(&first), "behind the copy");
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn a_second_installation_behind_the_first_leaves_the_skill_alone() {
    let at = Elsewhere::new();
    let path = path_of(&[&at.dir("other"), &installed_dir()]);
    assert_left_alone(&installed(), Some(&path), "behind another dq");
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn a_file_named_dq_that_cannot_be_run_is_not_the_first_dq() {
    let at = Elsewhere::new();
    let [plain, directory, dangling] = ["plain", "directory", "dangling"].map(|name| at.dir(name));
    for dir in [&plain, &directory, &dangling] {
        fs::create_dir(dir).expect("mkdir");
    }
    fs::write(plain.join("dq"), "#!/bin/sh\nexit 0\n").expect("write");
    chmod(&plain.join("dq"), 0o644);
    fs::create_dir(directory.join("dq")).expect("mkdir");
    symlink(at.dir("gone"), dangling.join("dq")).expect("symlink");
    for (case, before) in [
        ("a file that is not executable", plain),
        ("a directory", directory),
        ("a link to nothing", dangling),
        ("a directory that is not there", at.dir("gone")),
    ] {
        let path = path_of(&[&before, &installed_dir()]);
        assert_updates(&installed(), &path, case);
    }
}

/// As brew makes it: a relative link in `bin` to the file of one version.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn a_dq_that_path_leads_to_through_a_link_updates_the_skill() {
    let at = Elsewhere::new();
    let bin = at.dir("bin");
    fs::create_dir(&bin).expect("mkdir");
    symlink("../copy/dq", bin.join("dq")).expect("symlink");
    let path = path_of(&[&bin]);
    for (case, program) in [
        ("started by the link", bin.join("dq")),
        ("started by the file it leads to", at.dir("copy/dq")),
    ] {
        assert_updates(&program, &path, case);
    }
    // Started by name, as a shell does it.
    let home = home();
    let mut sh = Command::new("/bin/sh");
    sh.env_clear()
        .env("HOME", &home.root)
        .env("PATH", &path)
        .current_dir(&home.root)
        .args(["-c", "exec dq get a.json /a"]);
    let said = home.finish(&mut sh);
    assert_eq!(said, (0, "1\n".to_owned(), String::new()));
    assert_eq!(version(&home), VERSION);
    // Another dq through the same link is not this one.
    assert_left_alone(&installed(), Some(&path), "the link leads elsewhere");
}

/// Asked for by name, the skill is written by whatever dq is asked.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "cargo test --release -p dq-cli --test cli_skill"
)]
fn skill_update_and_install_of_a_copy_still_write_the_skill() {
    let at = Elsewhere::new();
    let path = path_of(&[&at.dir("other")]);
    for command in ["update", "install"] {
        let home = home();
        let (code, _, stderr) =
            home.finish(dq_at(&home, &at.dir("copy/dq"), Some(&path)).args(["skill", command]));
        assert_eq!((code, stderr.as_str()), (0, ""), "{command}");
        assert_eq!(version(&home), VERSION, "{command}");
    }
}
