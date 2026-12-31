//! `dq self check` and `dq self update` — operations on the running binary.
//!
//! Mirrors `rustup self check` / `rustup self update`. The check path makes
//! a single GitHub API call via [`ureq`] and compares the released
//! `tag_name` with `env!("CARGO_PKG_VERSION")`; the update path delegates
//! the download → extract → atomic replace dance to the `self_update`
//! crate's GitHub backend, with one gate of dq's own between download and
//! extraction: the archive's SHA-256 must match its entry in the release's
//! `dq-checksums.txt` ([`checksum`]). `self_update`'s `checksums` feature
//! stays off (see the workspace `Cargo.toml`).
//!
//! Module file is named `self_cmd` because `self` is a Rust keyword. The
//! subcommand still surfaces as `dq self` — see `cli/args/self_cmd.rs`.
//!
//! # Exit codes
//!
//! - `dq self check` exits 0 in all three "what version are we on" cases
//!   (up-to-date, newer available, pre-release). Network failures map to
//!   exit 5 (`IO_ERROR`) via a [`dq_core::Error::Io`] wrapper. GitHub API
//!   rate-limit hits (`403` with `X-RateLimit-Remaining: 0`) emit a hint
//!   pointing to the `GITHUB_TOKEN` workaround before bubbling the error.
//! - `dq self update` exits 0 on success, 4 when the checksum gate refuses
//!   the archive ([`ChecksumError`], also a `dq-checksums.txt` over its
//!   size cap), 5 on network errors (incl. the
//!   `dq-checksums.txt` download), 6 when the target binary path is
//!   read-only by the current user (with a `sudo dq self update` hint), 7 on
//!   atomic-replace failure. `--dry-run` does all of it but the
//!   replacement.

mod checksum;

use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use camino::Utf8PathBuf;
use tracing::{info, warn};
use ureq::ResponseExt;

pub(crate) use self::checksum::sha256_hex;
pub use self::checksum::{CHECKSUMS_ASSET, ChecksumError, verify_archive_checksum};
use crate::cli::SelfUpdateArgs;
use crate::error::InvalidInput;
use crate::output::terminal_text;
use crate::skill::{Edition, Environment, installed_note, installed_version};

const GITHUB_REPO_OWNER: &str = "mazuninky";
const GITHUB_REPO_NAME: &str = "dq";
/// Where `dq self check` asks for the latest release.
pub(crate) const GITHUB_RELEASES_LATEST_URL: &str =
    "https://api.github.com/repos/mazuninky/dq/releases/latest";
const USER_AGENT: &str = "dq-self-check";
/// User-Agent `dq self update` sends on every request (the API listing and
/// the asset download) — the value `self_update` 0.44 hard-coded for GitHub.
const SELF_UPDATE_USER_AGENT: &str = "rust/self-update";
/// Where the binary is in a release archive: `.github/workflows/release.yml`
/// packs one directory, named as the archive is. `self_update` fills in the
/// version without the `v` of the tag, and the name with the `.exe` of
/// Windows.
const BIN_PATH_IN_ARCHIVE: &str = "dq-{{ version }}-{{ target }}/{{ bin }}";
/// Connect timeout of `dq self check` — ureq 2's default, kept explicit
/// because ureq 3 has no connect timeout by default.
const SELF_CHECK_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Redirect budget of `dq self check` — ureq 2's default (ureq 3: 10).
const SELF_CHECK_MAX_REDIRECTS: u32 = 5;

/// Outcome of a version comparison between the running binary and the
/// latest published GitHub release.
#[derive(Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    /// Local version equals the latest published release.
    UpToDate { version: String },
    /// A newer release is available than the running binary.
    NewerAvailable { local: String, latest: String },
    /// The running binary is newer than the latest published release.
    PreRelease { local: String, latest: String },
}

/// Run `dq self check` — ask `releases_url` for the latest release
/// ([`GITHUB_RELEASES_LATEST_URL`], but in a test) and render the outcome to
/// `out`, with a line about the skill installed in `env` when it was changed
/// or is older than this dq.
///
/// # Errors
///
/// - Network errors and HTTP 4xx/5xx responses are wrapped in
///   [`dq_core::Error::Io`] so the exit-code mapper picks 5 (`IO_ERROR`).
/// - HTTP 403 + `X-RateLimit-Remaining: 0` produces a [`dq_core::Error::Io`]
///   carrying a `GITHUB_TOKEN` hint — same exit code, more helpful message.
pub fn run_check(releases_url: &str, env: &Environment, out: &mut dyn Write) -> anyhow::Result<()> {
    check_release(releases_url, out)?;
    if let Some(note) = installed_note(env, &Edition::embedded()) {
        writeln!(out, "{}", terminal_text(&note))?;
    }
    Ok(())
}

/// The part of [`run_check`] that is about the release.
///
/// # Errors
///
/// Same as [`run_check`].
fn check_release(releases_url: &str, out: &mut dyn Write) -> anyhow::Result<()> {
    let io_error = |source: std::io::Error| {
        anyhow::Error::new(dq_core::Error::Io {
            path: Utf8PathBuf::from(":self-check"),
            source,
        })
    };

    let mut response = self_check_agent()
        .get(releases_url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| {
            io_error(std::io::Error::other(format!(
                "self-check request failed: {releases_url}: {err}"
            )))
        })?;

    let code = response.status().as_u16();
    if code == 403 {
        let rate_limited = response
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|remaining| remaining.as_bytes() == b"0");
        if rate_limited {
            warn!("GitHub API rate limit hit; set the GITHUB_TOKEN env var to raise the limit",);
        }
        return Err(io_error(std::io::Error::other(format!(
            "GitHub API returned HTTP {code}{}",
            if rate_limited {
                " (rate limit exhausted; set GITHUB_TOKEN)"
            } else {
                ""
            },
        ))));
    }
    if code >= 400 {
        // Same text ureq 2's `Error::Status` rendered:
        // `<final url>: status code <n>[ (redirected from <original url>)]`.
        let redirected_from = response
            .get_redirect_history()
            .filter(|history| history.len() > 1)
            .and_then(<[_]>::first)
            .map(|original| format!(" (redirected from {original})"))
            .unwrap_or_default();
        return Err(io_error(std::io::Error::other(format!(
            "self-check request failed: {}: status code {code}{redirected_from}",
            response.get_uri(),
        ))));
    }

    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|err| io_error(err.into_io()))?;

    let parsed: serde_json::Value = serde_json::from_str(&body).map_err(|source| {
        anyhow::Error::new(dq_core::Error::Io {
            path: Utf8PathBuf::from(":self-check"),
            source: std::io::Error::other(format!(
                "GitHub API response was not valid JSON: {source}"
            )),
        })
    })?;
    let remote_tag = parsed
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            anyhow::Error::new(dq_core::Error::Io {
                path: Utf8PathBuf::from(":self-check"),
                source: std::io::Error::other(
                    "GitHub API response did not contain a `tag_name` field",
                ),
            })
        })?;

    let outcome = compare_versions(env!("CARGO_PKG_VERSION"), remote_tag);
    render_check_outcome(&outcome, out)?;
    Ok(())
}

/// The `ureq` agent `dq self check` talks to GitHub with.
///
/// Pins the settings the ureq 2 client applied by default, so the ureq 3
/// bump keeps the observable behaviour: a 30 s connect timeout and no other
/// timeout, at most 5 redirects, no proxy picked up from `HTTP(S)_PROXY`
/// (ureq 3 reads it by default; ureq 2 had that behind an off-by-default
/// feature). HTTP 4xx/5xx come back as a response rather than an error so
/// the 403 branch can read `X-RateLimit-Remaining`; the redirect history
/// feeds the `(redirected from …)` suffix of status errors.
fn self_check_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(SELF_CHECK_CONNECT_TIMEOUT))
        .max_redirects(SELF_CHECK_MAX_REDIRECTS)
        .save_redirect_history(true)
        .proxy(None)
        .build();
    ureq::Agent::new_with_config(config)
}

/// Compare a local SemVer string with a remote tag (which conventionally
/// starts with a `v`).
///
/// Pulled out of [`run_check`] so unit tests can cover the three branches
/// without an HTTP fixture.
#[must_use]
pub fn compare_versions(local: &str, remote_tag: &str) -> CheckOutcome {
    let stripped = remote_tag.strip_prefix('v').unwrap_or(remote_tag);
    if local == stripped {
        CheckOutcome::UpToDate {
            version: stripped.to_owned(),
        }
    } else if version_is_newer(stripped, local) {
        CheckOutcome::NewerAvailable {
            local: local.to_owned(),
            latest: stripped.to_owned(),
        }
    } else {
        CheckOutcome::PreRelease {
            local: local.to_owned(),
            latest: stripped.to_owned(),
        }
    }
}

/// Render a [`CheckOutcome`] to `out`.
///
/// Lives next to [`compare_versions`] for symmetry; the `out` parameter
/// keeps the rendering testable without going through the binary.
///
/// # Errors
///
/// Any I/O error from `out`.
pub fn render_check_outcome(outcome: &CheckOutcome, out: &mut dyn Write) -> std::io::Result<()> {
    match outcome {
        CheckOutcome::UpToDate { version } => {
            writeln!(out, "dq v{version} is up to date")
        }
        CheckOutcome::NewerAvailable { local, latest } => writeln!(
            out,
            "newer version available: v{latest} (current: v{local}) — run `dq self update` to install",
        ),
        CheckOutcome::PreRelease { local, latest } => writeln!(
            out,
            "running pre-release version (local: v{local}, latest published: v{latest})",
        ),
    }
}

/// Best-effort SemVer-ish "is `a` newer than `b`?" comparison.
///
/// Splits each version on `.`, compares numeric components, and falls back
/// to a string compare if a component isn't numeric. Pre-release suffixes
/// (`1.2.3-rc1`) are stripped to the leading numeric core — good enough for
/// the M6 use case where both versions come from the same release pipeline.
pub(crate) fn version_is_newer(a: &str, b: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        v.split('.')
            .map(|c| {
                c.split(|ch: char| !ch.is_ascii_digit())
                    .next()
                    .unwrap_or("")
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect()
    };
    let a_parts = parse(a);
    let b_parts = parse(b);
    let len = a_parts.len().max(b_parts.len());
    for i in 0..len {
        let av = a_parts.get(i).copied().unwrap_or(0);
        let bv = b_parts.get(i).copied().unwrap_or(0);
        match av.cmp(&bv) {
            std::cmp::Ordering::Greater => return true,
            std::cmp::Ordering::Less => return false,
            std::cmp::Ordering::Equal => {}
        }
    }
    false
}

/// Run `dq self update` — download the configured release artifact, verify
/// its SHA-256 against the release's `dq-checksums.txt` and atomically
/// replace the running binary. With `--dry-run`, stop once
/// the binary was found in the archive and report what would be installed to
/// `out`.
///
/// Once the binary is replaced, the new one updates the installed skill
/// ([`skill_step`]); whatever comes of that is no error of this command.
///
/// # Errors
///
/// - [`InvalidInput`] (exit 6) when the running binary's parent directory
///   is not writable for the current user — surfaced before any download
///   attempt with a `sudo dq self update` hint. Not probed under
///   `--dry-run`, which writes nothing next to the binary.
/// - [`ChecksumError`] (exit 4) when the archive fails the checksum gate;
///   nothing is extracted or replaced.
/// - [`dq_core::Error::Io`] (exit 5) for network errors.
/// - [`dq_core::Error::WriteIo`] (exit 7) when the binary is not in the archive or
///   cannot be replaced.
pub fn run_update(
    args: &SelfUpdateArgs,
    env: &Environment,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let current_exe = std::env::current_exe().map_err(|source| {
        anyhow::Error::new(dq_core::Error::Io {
            path: Utf8PathBuf::from(":self-update"),
            source,
        })
    })?;
    if !args.dry_run {
        ensure_writable_install_dir(&current_exe)?;
    }

    info!(
        "starting self-update; current binary: {}",
        current_exe.display()
    );

    let mut builder = update_builder(args.to.as_deref());
    if args.dry_run {
        // The prompt announces that the binary will be replaced; a dry run
        // replaces nothing, so it neither asks nor prints that block.
        builder.no_confirm(true);
    }
    let outcome = run_gated_update(&mut builder, args.dry_run, &current_exe, out)?;
    skill_step(&outcome, args.no_skill, env, &current_exe, out)
}

/// What the update came to.
#[derive(Debug, PartialEq, Eq)]
enum UpdateOutcome {
    /// The binary was replaced.
    Replaced,
    /// A dry run verified an archive it would have installed.
    WouldReplace,
    /// There was nothing to install.
    UpToDate,
}

/// After an update: have the binary at `exe` — the new one — update the
/// skill dq installed in the home directory, if it did; in a dry run, say
/// that it would. Nothing of it with `--no-skill` (`no_skill`) or under
/// `DQ_NO_SKILL_UPDATE`.
///
/// The new binary does it because the new skill is in it. An older one,
/// installed with `--to`, may not know `dq skill`: like any other failure,
/// that is a warning. As root in another user's home directory (`sudo dq
/// self update`) nothing is done: the files would be root's. That user's
/// first run of the new dq updates the skill, if `PATH` leads to it.
///
/// # Errors
///
/// Any error of `out`.
fn skill_step(
    outcome: &UpdateOutcome,
    no_skill: bool,
    env: &Environment,
    exe: &std::path::Path,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    if no_skill
        || env.opted_out()
        || *outcome == UpdateOutcome::UpToDate
        || env.is_root_in_foreign_home()
    {
        return Ok(());
    }
    let Some((dir, version)) = installed_version(env) else {
        return Ok(());
    };
    if *outcome == UpdateOutcome::WouldReplace {
        writeln!(
            out,
            "would update the dq skill v{version} in {}",
            terminal_text(dir.as_str())
        )?;
    } else if let Err(why) = update_skill_with(exe) {
        warn!("the dq skill in {dir} was not updated: {why}");
    }
    Ok(())
}

/// Run `exe skill update`. What went wrong, if it did.
fn update_skill_with(exe: &std::path::Path) -> Result<(), String> {
    let output = std::process::Command::new(exe)
        .args(["skill", "update", "--quiet"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|err| format!("{} did not run: {err}", exe.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let said = stderr.lines().find(|line| !line.trim().is_empty());
    Err(format!(
        "`dq skill update` failed ({}){}",
        output.status,
        said.map(|line| format!(": {}", line.trim()))
            .unwrap_or_default()
    ))
}

/// Install the checksum gate on `builder`, run the update and turn the
/// gate's verdict into the command's result.
///
/// Split out of [`run_update`] so tests can point `builder` at a local
/// server and a throwaway install path.
fn run_gated_update(
    builder: &mut self_update::backends::github::UpdateBuilder,
    dry_run: bool,
    install_path: &std::path::Path,
    out: &mut dyn Write,
) -> anyhow::Result<UpdateOutcome> {
    let gate = Arc::new(Mutex::new(GateState::default()));
    install_checksum_gate(builder, &gate, dry_run);
    let updater = builder.build().map_err(map_self_update_error)?;
    let result = updater.update();
    let verdict = lock(&gate).verdict.take();
    match (result, verdict) {
        (Ok(status), _) => {
            if status.is_updated() {
                info!("dq updated to v{}", status.version());
                return Ok(UpdateOutcome::Replaced);
            }
            if dry_run {
                writeln!(
                    out,
                    "dq v{} is up to date; nothing to install",
                    status.version()
                )?;
            } else {
                info!("dq is already up to date (v{})", status.version());
            }
            Ok(UpdateOutcome::UpToDate)
        }
        // A dry run is stopped by rejecting the binary that was found in the
        // verified archive; that rejection is the success path.
        (Err(_), Some(Verdict::Verified { archive, sha256 })) if lock(&gate).dry_run_done => {
            writeln!(
                out,
                "would install {archive} over {}",
                install_path.display()
            )?;
            writeln!(
                out,
                "sha256 {sha256} matches {CHECKSUMS_ASSET}; nothing replaced (--dry-run)"
            )?;
            Ok(UpdateOutcome::WouldReplace)
        }
        (Err(_), Some(Verdict::Refused(refusal))) => Err(anyhow::Error::new(refusal)),
        (Err(_), Some(Verdict::Failed(err))) => Err(err),
        (Err(err), _) => Err(map_self_update_error(err)),
    }
}

/// What the asset matcher and the archive gate share across one update.
#[derive(Debug, Default)]
struct GateState {
    /// Download URL of the release's `dq-checksums.txt`, recorded by the
    /// asset matcher; `None` when the release has none.
    checksums_url: Option<String>,
    /// The gate's decision; `None` until the archive was downloaded.
    verdict: Option<Verdict>,
    /// A dry run came as far as it goes: the binary was in the archive.
    dry_run_done: bool,
}

/// The checksum gate's decision on a downloaded archive.
#[derive(Debug)]
enum Verdict {
    /// The archive matches its `dq-checksums.txt` entry.
    Verified { archive: String, sha256: String },
    /// The archive was refused; nothing gets extracted.
    Refused(ChecksumError),
    /// The gate could not run: reading the downloaded archive or
    /// downloading `dq-checksums.txt` failed. Already mapped to its exit
    /// code's error shape.
    Failed(anyhow::Error),
}

/// Reason handed to `self_update` to stop a dry run once the binary is
/// extracted. Never shown: [`run_gated_update`] turns it
/// into the dry-run report.
const DRY_RUN_STOP: &str = "dry run: found, not installing";

/// Cap on the size of `dq-checksums.txt` (one short line per target).
const CHECKSUMS_MAX_BYTES: u64 = 64 * 1024;

fn lock(gate: &Mutex<GateState>) -> MutexGuard<'_, GateState> {
    gate.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hook the checksum gate into `builder`.
///
/// The asset matcher picks the archive for this target (the built-in
/// matching, restricted to `.tar.gz` / `.zip` names so a `.sha256` or `.sig`
/// sidecar is never taken for the archive) and records where the release's
/// `dq-checksums.txt` lives. The `verify_archive` hook runs after the
/// download and before extraction: it fetches `dq-checksums.txt`, checks the
/// archive against it and records the verdict in `gate`. A refusal aborts the
/// update with nothing extracted. Under `dry_run` the `verify_binary` hook,
/// which runs when the binary was found in the archive and extracted next to
/// it, aborts it before anything is replaced.
fn install_checksum_gate(
    builder: &mut self_update::backends::github::UpdateBuilder,
    gate: &Arc<Mutex<GateState>>,
    dry_run: bool,
) {
    let target = self_update::get_target();
    let matcher_gate = Arc::clone(gate);
    builder.asset_matcher(move |assets| {
        lock(&matcher_gate).checksums_url = assets
            .iter()
            .find(|asset| asset.name() == CHECKSUMS_ASSET)
            .map(|asset| asset.download_url().to_owned());
        select_archive(assets, target)
    });
    let hook_gate = Arc::clone(gate);
    builder.verify_archive(move |archive_path| {
        let checksums_url = lock(&hook_gate).checksums_url.clone();
        let verdict = archive_verdict(archive_path, checksums_url.as_deref());
        let result = match &verdict {
            Verdict::Verified { .. } => Ok(()),
            Verdict::Refused(refusal) => Err(
                self_update::errors::Error::archive_verification_rejected(refusal.to_string()),
            ),
            Verdict::Failed(err) => Err(self_update::errors::Error::archive_verification_rejected(
                format!("{err:#}"),
            )),
        };
        lock(&hook_gate).verdict = Some(verdict);
        result
    });
    if dry_run {
        let stop_gate = Arc::clone(gate);
        builder.verify_binary(move |_| {
            lock(&stop_gate).dry_run_done = true;
            Err(self_update::errors::Error::verification_rejected(
                DRY_RUN_STOP,
            ))
        });
    }
}

/// The release archive for `target`: `self_update`'s own matching
/// ([`self_update::Release::asset_for`]) over the `.tar.gz` / `.zip` assets
/// only.
fn select_archive(
    assets: &[self_update::ReleaseAsset],
    target: &str,
) -> Option<self_update::ReleaseAsset> {
    let archives = assets.iter().filter(|asset| {
        let name = asset.name();
        name.ends_with(".tar.gz") || name.ends_with(".zip")
    });
    // `asset_for` lives on `Release`; the version is a placeholder the
    // matching never reads.
    self_update::Release::builder()
        .version("0.0.0")
        .assets(archives.cloned())
        .build()
        .ok()?
        .asset_for(target, None)
}

/// Run the checksum gate on the archive `self_update` downloaded to
/// `archive_path` (a temp file named after the release asset).
fn archive_verdict(archive_path: &std::path::Path, checksums_url: Option<&str>) -> Verdict {
    let io_failure = |source: std::io::Error| {
        Verdict::Failed(anyhow::Error::new(dq_core::Error::Io {
            path: Utf8PathBuf::from(":self-update"),
            source,
        }))
    };
    let Some(archive_name) = archive_path.file_name().and_then(|name| name.to_str()) else {
        return io_failure(std::io::Error::other(format!(
            "downloaded archive has no UTF-8 file name: {}",
            archive_path.display()
        )));
    };
    let archive = match std::fs::read(archive_path) {
        Ok(bytes) => bytes,
        Err(source) => return io_failure(source),
    };
    let checksums = match checksums_url.map(fetch_checksums).transpose() {
        Ok(checksums) => checksums,
        Err(ChecksumsFetchError::TooLarge) => {
            return Verdict::Refused(ChecksumError::Malformed {
                detail: format!("larger than the {CHECKSUMS_MAX_BYTES}-byte limit"),
            });
        }
        Err(ChecksumsFetchError::Download(err)) => {
            return Verdict::Failed(map_self_update_error(err));
        }
    };
    match verify_archive_checksum(archive_name, &archive, checksums.as_deref()) {
        Ok(sha256) => Verdict::Verified {
            archive: archive_name.to_owned(),
            sha256,
        },
        Err(refusal) => Verdict::Refused(refusal),
    }
}

/// Why `dq-checksums.txt` could not be fetched.
#[derive(Debug)]
enum ChecksumsFetchError {
    /// The body outgrew [`CHECKSUMS_MAX_BYTES`]: the release serves a file
    /// that is no checksums list, which `self_update` reports as an
    /// `Error::Io` no different from a failed write.
    TooLarge,
    /// The download itself failed.
    Download(self_update::errors::Error),
}

/// A buffer that takes at most [`CHECKSUMS_MAX_BYTES`] and remembers that
/// it was offered more.
#[derive(Default)]
struct CappedBody {
    bytes: Vec<u8>,
    exceeded: bool,
}

impl Write for CappedBody {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let held = u64::try_from(self.bytes.len()).unwrap_or(u64::MAX);
        let offered = u64::try_from(data.len()).unwrap_or(u64::MAX);
        if held.saturating_add(offered) > CHECKSUMS_MAX_BYTES {
            self.exceeded = true;
            return Err(std::io::Error::other(format!(
                "`{CHECKSUMS_ASSET}` is larger than {CHECKSUMS_MAX_BYTES} bytes"
            )));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Download `dq-checksums.txt` with the headers the archive download sends.
fn fetch_checksums(url: &str) -> Result<Vec<u8>, ChecksumsFetchError> {
    let mut body = CappedBody::default();
    let downloaded = self_update::Download::from_url(url)
        .request_header(
            self_update::http::header::USER_AGENT,
            SELF_UPDATE_USER_AGENT,
        )
        .request_header(
            self_update::http::header::ACCEPT,
            "application/octet-stream",
        )
        .show_download_progress(false)
        .download_to(&mut body);
    match downloaded {
        Ok(()) => Ok(body.bytes),
        Err(_) if body.exceeded => Err(ChecksumsFetchError::TooLarge),
        Err(err) => Err(ChecksumsFetchError::Download(err)),
    }
}

/// The GitHub-backend builder `dq self update` runs, pinned to `tag` when
/// `--to` was given, with or without the `v` that every release tag starts
/// with. Split out of [`run_update`] so the request shape can be
/// checked against a local server without replacing the running binary.
fn update_builder(tag: Option<&str>) -> self_update::backends::github::UpdateBuilder {
    let mut builder = self_update::backends::github::Update::configure();
    builder
        .repo_owner(GITHUB_REPO_OWNER)
        .repo_name(GITHUB_REPO_NAME)
        .bin_name("dq")
        .bin_path_in_archive(BIN_PATH_IN_ARCHIVE)
        .current_version(env!("CARGO_PKG_VERSION"))
        .target(self_update::get_target())
        .show_download_progress(false)
        .show_output(false)
        // 1.x defaults to `self-update/<version>`; keep the User-Agent the
        // 0.44 GitHub backend sent on both the API and the asset download.
        .request_header(
            self_update::http::header::USER_AGENT,
            SELF_UPDATE_USER_AGENT,
        );
    if let Some(tag) = tag {
        let v = if tag.starts_with('v') { "" } else { "v" };
        builder.release_tag(format!("{v}{tag}"));
    }
    builder
}

/// Reject early if the directory containing `current_exe` is not writable
/// by the current user — saves the user from a half-finished download
/// followed by an opaque permissions error from `self_update`.
fn ensure_writable_install_dir(current_exe: &std::path::Path) -> anyhow::Result<()> {
    let parent = current_exe.parent().ok_or_else(|| {
        anyhow::Error::new(InvalidInput::new(format!(
            "cannot determine parent directory of running binary: {}",
            current_exe.display()
        )))
    })?;
    // Probe writability by attempting to create a temp file in `parent`.
    // Cheaper than re-implementing per-OS permission decoding (Unix mode
    // bits + Windows ACLs), and a temp-file probe is exactly what the
    // installer is about to do anyway.
    match tempfile::Builder::new()
        .prefix(".dq-self-update-probe-")
        .tempfile_in(parent)
    {
        Ok(_) => Ok(()),
        Err(_) => Err(anyhow::Error::new(InvalidInput::new(format!(
            "binary lives at {} which is not writable by the current user; \
             try `sudo dq self update`",
            current_exe.display()
        )))),
    }
}

fn map_self_update_error(err: self_update::errors::Error) -> anyhow::Error {
    use self_update::errors::Error as SuError;
    // Failed HTTP traffic — a completed request with a non-2xx status
    // (`NotFound` / `Unauthorized` / `RateLimited` / `HttpStatus`, all of
    // which report `http_status()`) or a request that could not complete
    // (`Transport`) — collapses onto the same `Io`-shape so
    // `exit_code_for_error` produces 5 (`IO_ERROR`) and the user sees the
    // GITHUB_TOKEN hint. The message keeps the text 0.44 produced over its
    // ureq 3 client: `http status: <n>` for a status, the transport error's
    // own text otherwise.
    let network_msg = match &err {
        SuError::Transport(source) => Some(source.to_string()),
        other => other
            .http_status()
            .map(|status| format!("http status: {status}")),
    };
    if let Some(msg) = network_msg {
        return anyhow::Error::new(dq_core::Error::Io {
            path: Utf8PathBuf::from(":self-update"),
            source: std::io::Error::other(format!(
                "self-update network failure: {msg} \
                 (set GITHUB_TOKEN to raise the GitHub API rate limit)"
            )),
        });
    }
    match err {
        SuError::Io(io_err) => anyhow::Error::new(dq_core::Error::WriteIo {
            path: Utf8PathBuf::from(":self-update"),
            source: io_err,
        }),
        other => anyhow::Error::new(dq_core::Error::WriteIo {
            path: Utf8PathBuf::from(":self-update"),
            source: std::io::Error::other(format!(
                "self-update failed: {}",
                legacy_failure_text(&other)
            )),
        }),
    }
}

/// The text `self_update` 0.44 rendered for the failures a user can reach
/// on a well-formed GitHub release — no asset for this platform, or `n` at
/// the confirmation prompt; every other error keeps its own `Display`.
fn legacy_failure_text(err: &self_update::errors::Error) -> String {
    use self_update::errors::Error as SuError;
    match err {
        SuError::NoReleaseFound {
            target: Some(target),
            ..
        } => format!("ReleaseError: No asset found for target: `{target}`"),
        SuError::Aborted => "UpdateError: Update aborted".to_owned(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// Render `outcome` to a fresh `Vec<u8>` and return the produced string.
    fn render(outcome: &CheckOutcome) -> String {
        let mut buf: Vec<u8> = Vec::new();
        render_check_outcome(outcome, &mut buf).expect("render must not fail to a Vec<u8>");
        String::from_utf8(buf).expect("output must be valid UTF-8")
    }

    #[test]
    fn compare_versions_up_to_date() {
        let outcome = compare_versions("0.1.0", "v0.1.0");
        assert_eq!(
            outcome,
            CheckOutcome::UpToDate {
                version: "0.1.0".to_owned(),
            }
        );
    }

    #[test]
    fn compare_versions_newer_available() {
        let outcome = compare_versions("0.1.0", "v0.2.0");
        assert_eq!(
            outcome,
            CheckOutcome::NewerAvailable {
                local: "0.1.0".to_owned(),
                latest: "0.2.0".to_owned(),
            }
        );
    }

    #[test]
    fn compare_versions_pre_release_when_local_newer() {
        let outcome = compare_versions("0.3.0", "v0.2.0");
        assert_eq!(
            outcome,
            CheckOutcome::PreRelease {
                local: "0.3.0".to_owned(),
                latest: "0.2.0".to_owned(),
            }
        );
    }

    #[test]
    fn compare_versions_strips_v_prefix_when_local_matches() {
        // The remote tag conventionally carries a `v` prefix — the prefix
        // strip must succeed so a release named `v0.1.0` against a local
        // `0.1.0` is recognised as up-to-date, not as a "different version".
        let outcome = compare_versions("0.1.0", "v0.1.0");
        assert_eq!(
            outcome,
            CheckOutcome::UpToDate {
                version: "0.1.0".to_owned(),
            }
        );
    }

    #[test]
    fn compare_versions_handles_remote_without_v_prefix() {
        // Defensive: GitHub release tags conventionally start with `v`, but
        // the comparator should also work if a project ships unprefixed
        // tags (`0.2.0`). Newer-available branch must trigger.
        let outcome = compare_versions("0.1.0", "0.2.0");
        assert_eq!(
            outcome,
            CheckOutcome::NewerAvailable {
                local: "0.1.0".to_owned(),
                latest: "0.2.0".to_owned(),
            }
        );
    }

    #[test]
    fn compare_versions_local_newer_is_pre_release() {
        // When the local version is ahead of the latest published release
        // (developer build / RC), the user must see the pre-release line so
        // they know the running binary is not a stable release.
        let outcome = compare_versions("0.2.0", "v0.1.0");
        assert_eq!(
            outcome,
            CheckOutcome::PreRelease {
                local: "0.2.0".to_owned(),
                latest: "0.1.0".to_owned(),
            }
        );
    }

    #[test]
    fn compare_versions_does_not_panic_on_malformed_remote_tag() {
        // The remote tag came from a third party (GitHub's API). The
        // comparator's `version_is_newer` parser returns 0 for non-numeric
        // segments — so a `"bogus"` tag should NOT panic, regardless of
        // which branch the implementation lands on. Guards against future
        // refactors that introduce a `.unwrap()` on the parsed components.
        let outcome = compare_versions("0.1.0", "bogus");
        // The implementation chose: 0.1.0 vs "bogus" → both parse to [0, …]
        // → equal numeric rank → falls through to PreRelease (local seen as
        // not-older). What matters is "no panic" + "some outcome returned".
        match outcome {
            CheckOutcome::UpToDate { .. }
            | CheckOutcome::NewerAvailable { .. }
            | CheckOutcome::PreRelease { .. } => {}
        }
    }

    #[test]
    fn render_check_outcome_writes_each_variant() {
        // Sanity: each variant produces a single non-empty line ending in
        // '\n'. Full wording assertions live in the per-variant tests below.
        for outcome in [
            CheckOutcome::UpToDate {
                version: "0.1.0".to_owned(),
            },
            CheckOutcome::NewerAvailable {
                local: "0.1.0".to_owned(),
                latest: "0.2.0".to_owned(),
            },
            CheckOutcome::PreRelease {
                local: "0.3.0".to_owned(),
                latest: "0.2.0".to_owned(),
            },
        ] {
            let line = render(&outcome);
            assert!(line.ends_with('\n'), "missing trailing newline: {line:?}");
            assert!(!line.trim().is_empty(), "empty output for {outcome:?}");
        }
    }

    #[test]
    fn render_check_outcome_newer_available_mentions_self_update_command() {
        // The "newer available" line is the user's call to action. It MUST
        // tell them how to install the new release — the literal string
        // `dq self update` so a user can copy-paste the suggestion.
        let line = render(&CheckOutcome::NewerAvailable {
            local: "0.1.0".to_owned(),
            latest: "0.2.0".to_owned(),
        });
        assert!(
            line.contains("dq self update"),
            "newer-available line must suggest `dq self update`; got: {line:?}",
        );
        // And both versions must appear so the user knows what they're
        // upgrading from / to.
        assert!(
            line.contains("0.1.0") && line.contains("0.2.0"),
            "newer-available line must name both versions; got: {line:?}",
        );
    }

    #[test]
    fn render_check_outcome_up_to_date_names_version() {
        let line = render(&CheckOutcome::UpToDate {
            version: "1.2.3".to_owned(),
        });
        assert!(
            line.contains("1.2.3"),
            "up-to-date line must name the current version; got: {line:?}",
        );
        assert!(
            line.contains("up to date"),
            "up-to-date line must say `up to date`; got: {line:?}",
        );
    }

    #[test]
    fn render_check_outcome_pre_release_names_both_versions() {
        let line = render(&CheckOutcome::PreRelease {
            local: "0.3.0".to_owned(),
            latest: "0.2.0".to_owned(),
        });
        assert!(
            line.contains("0.3.0") && line.contains("0.2.0"),
            "pre-release line must name both local and latest versions; got: {line:?}",
        );
        assert!(
            line.contains("pre-release"),
            "pre-release line must say `pre-release`; got: {line:?}",
        );
    }

    // ---------------------------------------------------------------------
    // The real update and the live-API smoke test for `run_check` are gated
    // behind `#[ignore]` because they hit the network (api.github.com and
    // the release artifact host). They are NOT part of the default test
    // run — opt in with `cargo test --package dq-cli -- --ignored self_cmd`.
    //
    // `run_check` itself now has a hermetic test (`run_check_returns_io_error_on_404`
    // above): the URL is injected via [`check_release`] so the test
    // can point it at a local `TcpListener`-backed mock returning a
    // specific status code. The live-API test is retained as a pre-release
    // smoke check that confirms the GitHub API contract hasn't drifted.
    //
    // `run_update` builds its updater through [`update_builder`], so the
    // request shape is observable: the `update_builder_*` tests below point
    // `api_base_url` at the local mock and check the User-Agent on both the
    // release listing and the asset download, failing with 404 before
    // anything is extracted or the binary is replaced. The
    // `ensure_writable_install_dir` helper is covered indirectly by the
    // integration test below. The checksum gate is driven end to end through
    // [`run_gated_update`] (the `gated_release` tests): every refusal stops
    // before extraction, and the dry run stops after it, so no
    // binary is replaced; a successful replacement is of a stand-in binary.
    // Still untested: `run_update` itself (`current_exe`). The real releases
    // are tried by `a_copy_of_this_binary_is_updated_from_real_github_releases`.
    // ---------------------------------------------------------------------

    /// Minimal one-shot HTTP server backed by a `TcpListener`. Reads the
    /// inbound request bytes through the end of the request headers
    /// (`\r\n\r\n`) and writes a single fixed response back.
    ///
    /// Hand-rolled instead of pulling in `httpmock` / `mockito` / `wiremock`
    /// (each of which drags in a full async runtime plus an HTTP server
    /// stack) because all the regression test actually needs is a server
    /// that returns one specific status code so the error-mapping branch
    /// of `check_release` is reachable from a unit test.
    fn spawn_one_shot_http(response_bytes: &'static [u8]) -> String {
        spawn_one_shot_http_at("/releases/latest", response_bytes.to_vec()).0
    }

    /// [`spawn_one_shot_http`] with a caller-chosen URL path and a handle
    /// that yields the raw request bytes (request line + headers) once the
    /// response has been written — lets a test assert what the client sent.
    fn spawn_one_shot_http_at(
        path: &str,
        response_bytes: Vec<u8>,
    ) -> (String, std::thread::JoinHandle<Vec<u8>>) {
        use std::io::Read;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener
            .local_addr()
            .expect("local_addr after successful bind");
        let handle = std::thread::spawn(move || {
            // Accept exactly one connection — the unit test sends exactly
            // one request. Errors are swallowed: if the test client never
            // connects (e.g. it panicked first), there is nothing useful
            // the helper thread can do.
            let Ok((mut socket, _)) = listener.accept() else {
                return Vec::new();
            };
            // Drain the request headers so the client doesn't see a
            // connection reset before it can read the response. A 1 KiB
            // scratch buffer is plenty for the one-line GET produced by
            // `ureq::get(url).call()` plus the User-Agent / Accept headers
            // set in `check_release`.
            let mut buf = [0u8; 1024];
            let mut total = Vec::new();
            loop {
                match socket.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        total.extend_from_slice(&buf[..n]);
                        if total.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = socket.write_all(&response_bytes);
            total
        });
        (format!("http://{addr}{path}"), handle)
    }

    /// Build a complete `Connection: close` HTTP/1.1 response with a
    /// correct `Content-Length`.
    fn http_response(status_line: &str, extra_headers: &[&str], body: impl AsRef<[u8]>) -> Vec<u8> {
        let body = body.as_ref();
        let mut out = format!("HTTP/1.1 {status_line}\r\n");
        for header in extra_headers {
            out.push_str(header);
            out.push_str("\r\n");
        }
        out.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        ));
        let mut out = out.into_bytes();
        out.extend_from_slice(body);
        out
    }

    /// The message of the `std::io::Error` inside a `dq_core::Error::Io`
    /// (the shape `exit_code_for_error` maps to exit 5). Panics on any
    /// other error shape so a test fails loudly when the mapping drifts.
    fn io_source_message(err: &anyhow::Error) -> String {
        match err.downcast_ref::<dq_core::Error>() {
            Some(dq_core::Error::Io { path, source }) => {
                assert_eq!(path.as_str(), ":self-check", "unexpected Io path");
                source.to_string()
            }
            other => panic!("expected dq_core::Error::Io, got: {other:?} ({err:#})"),
        }
    }

    #[test]
    fn run_check_404_message_names_url_and_status() {
        // Pins the user-visible text of a non-403 HTTP failure. The format
        // `<url>: status code <code>` is what `dq self check` printed since
        // the ureq 2 days; the ureq 3 client reproduces it by hand.
        let (url, _req) =
            spawn_one_shot_http_at("/releases/latest", http_response("404 Not Found", &[], ""));
        let mut buf: Vec<u8> = Vec::new();
        let err = check_release(&url, &mut buf).expect_err("404 must fail");
        assert_eq!(
            io_source_message(&err),
            format!("self-check request failed: {url}: status code 404"),
        );
        assert_eq!(
            crate::exit_code::exit_code_for_error(&err),
            crate::exit_code::IO_ERROR
        );
    }

    #[test]
    fn run_check_500_maps_to_io_error_with_status() {
        let (url, _req) = spawn_one_shot_http_at(
            "/releases/latest",
            http_response("500 Internal Server Error", &[], "boom"),
        );
        let mut buf: Vec<u8> = Vec::new();
        let err = check_release(&url, &mut buf).expect_err("500 must fail");
        assert_eq!(
            io_source_message(&err),
            format!("self-check request failed: {url}: status code 500"),
        );
        assert!(buf.is_empty(), "no output on 500; got: {buf:?}");
    }

    #[test]
    fn run_check_403_with_exhausted_rate_limit_carries_token_hint() {
        let (url, _req) = spawn_one_shot_http_at(
            "/releases/latest",
            http_response(
                "403 Forbidden",
                &["X-RateLimit-Remaining: 0"],
                r#"{"message":"API rate limit exceeded"}"#,
            ),
        );
        let mut buf: Vec<u8> = Vec::new();
        let err = check_release(&url, &mut buf).expect_err("403 must fail");
        assert_eq!(
            io_source_message(&err),
            "GitHub API returned HTTP 403 (rate limit exhausted; set GITHUB_TOKEN)",
        );
        assert_eq!(
            crate::exit_code::exit_code_for_error(&err),
            crate::exit_code::IO_ERROR
        );
    }

    #[test]
    fn run_check_403_without_rate_limit_header_has_no_token_hint() {
        let (url, _req) = spawn_one_shot_http_at(
            "/releases/latest",
            http_response("403 Forbidden", &["X-RateLimit-Remaining: 12"], ""),
        );
        let mut buf: Vec<u8> = Vec::new();
        let err = check_release(&url, &mut buf).expect_err("403 must fail");
        assert_eq!(io_source_message(&err), "GitHub API returned HTTP 403");
    }

    #[test]
    fn run_check_status_error_after_redirect_names_original_url() {
        // ureq 2 rendered a status error reached through a redirect as
        // `<final>: status code <n> (redirected from <original>)`.
        let (final_url, _final_req) =
            spawn_one_shot_http_at("/final", http_response("404 Not Found", &[], ""));
        let location = format!("Location: {final_url}");
        let (start_url, _start_req) = spawn_one_shot_http_at(
            "/releases/latest",
            http_response("302 Found", &[location.as_str()], ""),
        );
        let mut buf: Vec<u8> = Vec::new();
        let err = check_release(&start_url, &mut buf).expect_err("404 must fail");
        assert_eq!(
            io_source_message(&err),
            format!(
                "self-check request failed: {final_url}: status code 404 (redirected from {start_url})"
            ),
        );
    }

    #[test]
    fn run_check_sends_user_agent_and_accept_headers() {
        let (url, req) = spawn_one_shot_http_at(
            "/releases/latest",
            http_response("200 OK", &[], r#"{"tag_name":"v0.0.0"}"#),
        );
        let mut buf: Vec<u8> = Vec::new();
        check_release(&url, &mut buf).expect("200 with a tag must succeed");
        let raw = String::from_utf8(req.join().expect("server thread")).expect("ascii request");
        let lower = raw.to_ascii_lowercase();
        assert!(
            lower.starts_with("get /releases/latest http/1.1\r\n"),
            "unexpected request line: {raw:?}",
        );
        let header_values = |name: &str| -> Vec<String> {
            lower
                .lines()
                .filter_map(|line| line.strip_prefix(name))
                .map(|v| v.trim().to_owned())
                .collect()
        };
        assert_eq!(header_values("user-agent:"), vec!["dq-self-check"]);
        assert_eq!(
            header_values("accept:"),
            vec!["application/vnd.github+json"]
        );
    }

    #[test]
    fn update_builder_sends_the_0_44_user_agent() {
        // The listing request is the first one `update()` makes; a 404 ends
        // the run before any download or binary replacement.
        let (url, req) = spawn_one_shot_http_at(
            "/repos/mazuninky/dq/releases/latest",
            http_response("404 Not Found", &[], "{}"),
        );
        let base = url
            .strip_suffix("/repos/mazuninky/dq/releases/latest")
            .expect("helper URL ends with the requested path");
        let mut builder = update_builder(None);
        builder.api_base_url(base);
        let err = builder
            .build()
            .expect("builder is valid")
            .update()
            .expect_err("404 listing must fail");
        let (code, _, _) = mapped(err);
        assert_eq!(
            code, 5,
            "HTTP status failures stay network failures (exit 5)"
        );
        let raw = String::from_utf8(req.join().expect("server thread")).expect("ascii request");
        let lower = raw.to_ascii_lowercase();
        let agents: Vec<&str> = lower
            .lines()
            .filter_map(|line| line.strip_prefix("user-agent:"))
            .map(str::trim)
            .collect();
        assert_eq!(agents, vec!["rust/self-update"], "request was: {raw:?}");
    }

    #[test]
    fn update_builder_sends_the_same_user_agent_on_the_asset_download() {
        // The listing advertises a newer release whose asset `url` points at
        // a second local server; that server answers the download with 404,
        // so the run fails before anything is extracted or replaced.
        let (asset_url, asset_req) =
            spawn_one_shot_http_at("/asset/1", http_response("404 Not Found", &[], ""));
        let listing = serde_json::json!([{
            "tag_name": "v99999.0.0",
            "created_at": "2026-01-01T00:00:00Z",
            "assets": [{
                "name": format!("dq-v99999.0.0-{}.tar.gz", self_update::get_target()),
                "url": asset_url,
            }],
        }])
        .to_string();
        let (list_url, list_req) = spawn_one_shot_http_at(
            "/repos/mazuninky/dq/releases",
            http_response(
                "200 OK",
                &["Content-Type: application/json"],
                listing.as_str(),
            ),
        );
        let base = list_url
            .strip_suffix("/repos/mazuninky/dq/releases")
            .expect("helper URL ends with the requested path");
        let mut builder = update_builder(None);
        // `dq self update` prompts before downloading; a test has no
        // terminal to answer it.
        builder.api_base_url(base).no_confirm(true);
        let err = builder
            .build()
            .expect("builder is valid")
            .update()
            .expect_err("404 asset download must fail");
        let (code, _, msg) = mapped(err);
        assert_eq!(code, 5, "a failed download is a network failure: {msg}");

        let header_values = |raw: &str, name: &str| -> Vec<String> {
            raw.to_ascii_lowercase()
                .lines()
                .filter_map(|line| line.strip_prefix(name).map(|v| v.trim().to_owned()))
                .collect()
        };
        let list_raw =
            String::from_utf8(list_req.join().expect("listing thread")).expect("ascii request");
        let asset_raw =
            String::from_utf8(asset_req.join().expect("asset thread")).expect("ascii request");
        assert!(
            asset_raw.to_ascii_lowercase().starts_with("get /asset/1 "),
            "the asset server must receive the download, got: {asset_raw:?}"
        );
        assert_eq!(
            header_values(&asset_raw, "user-agent:"),
            vec!["rust/self-update"],
            "download request was: {asset_raw:?}"
        );
        assert_eq!(
            header_values(&list_raw, "user-agent:"),
            header_values(&asset_raw, "user-agent:"),
            "listing request was: {list_raw:?}"
        );
        assert_eq!(
            header_values(&asset_raw, "accept:"),
            vec!["application/octet-stream"],
            "download request was: {asset_raw:?}"
        );
    }

    /// Where the served release keeps its `dq-checksums.txt`.
    enum Sums<'a> {
        /// Served with this text.
        Served(&'a str),
        /// Listed at this URL (nothing serves it).
        At(String),
        /// Not in the release.
        Absent,
    }

    /// Serve one release, `v99999.0.0`, whose archive for this target holds
    /// `archive_body`, with `sums` as its `dq-checksums.txt`. Returns the
    /// builder `dq self update` would run against it (no prompt) and the
    /// archive's name.
    fn gated_release(
        archive_body: impl AsRef<[u8]>,
        sums: Sums<'_>,
    ) -> (self_update::backends::github::UpdateBuilder, String) {
        let archive_name = format!("dq-99999.0.0-{}.tar.gz", self_update::get_target());
        let (archive_url, _archive_req) =
            spawn_one_shot_http_at("/asset/1", http_response("200 OK", &[], archive_body));
        let mut assets = vec![
            // A sidecar listed first must not be taken for the archive.
            serde_json::json!({
                "name": format!("{archive_name}.sha256"),
                "url": "http://127.0.0.1:9/never-fetched",
            }),
            serde_json::json!({ "name": archive_name, "url": archive_url }),
        ];
        let sums_url = match sums {
            Sums::Served(text) => {
                Some(spawn_one_shot_http_at("/asset/2", http_response("200 OK", &[], text)).0)
            }
            Sums::At(url) => Some(url),
            Sums::Absent => None,
        };
        if let Some(url) = sums_url {
            assets.push(serde_json::json!({ "name": CHECKSUMS_ASSET, "url": url }));
        }
        let listing = serde_json::json!([{
            "tag_name": "v99999.0.0",
            "created_at": "2026-01-01T00:00:00Z",
            "assets": assets,
        }])
        .to_string();
        let (list_url, _list_req) = spawn_one_shot_http_at(
            "/repos/mazuninky/dq/releases",
            http_response("200 OK", &["Content-Type: application/json"], &listing),
        );
        let base = list_url
            .strip_suffix("/repos/mazuninky/dq/releases")
            .expect("helper URL ends with the requested path");
        let mut builder = update_builder(None);
        builder.api_base_url(base).no_confirm(true);
        (builder, archive_name)
    }

    /// A stand-in installed binary in a temp dir; the update must leave its
    /// bytes alone whenever the gate refuses.
    fn installed_binary() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dq");
        std::fs::write(&path, b"installed").expect("write stand-in binary");
        (dir, path)
    }

    /// `entry` of `dir` as a release archive, and its `dq-checksums.txt`.
    fn pack(dir: &std::path::Path, entry: &str) -> (Vec<u8>, String) {
        let tar = std::process::Command::new("tar")
            .args(["-czf", "archive.tar.gz", entry])
            // No `._dq` beside it on macOS.
            .env("COPYFILE_DISABLE", "1")
            .current_dir(dir)
            .status()
            .expect("run tar");
        assert!(tar.success());
        let archive = std::fs::read(dir.join("archive.tar.gz")).expect("archive");
        let target = self_update::get_target();
        let sums = format!("{}  dq-99999.0.0-{target}.tar.gz\n", sha256_hex(&archive));
        (archive, sums)
    }

    /// The directory `release.yml` packs everything in.
    fn release_dir() -> String {
        format!("dq-99999.0.0-{}", self_update::get_target())
    }

    /// [`pack`], of a dq that is no program, in the directory `dir`.
    fn pack_dq_in(dir: &str) -> (Vec<u8>, String) {
        let built = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(built.path().join(dir)).expect("mkdir");
        let name = format!("dq{}", std::env::consts::EXE_SUFFIX);
        std::fs::write(built.path().join(dir).join(name), "the new dq").expect("write");
        pack(built.path(), dir)
    }

    /// An archive that holds the binary elsewhere: the update fails, and a
    /// dry run says so before it does.
    #[test]
    fn an_archive_of_another_layout_is_a_failure_that_names_the_path() {
        for dry_run in [false, true] {
            let (archive, sums) = pack_dq_in("elsewhere");
            let (mut builder, _) = gated_release(&archive, Sums::Served(&sums));
            let (_dir, installed) = installed_binary();
            builder.bin_install_path(&installed);
            let mut out: Vec<u8> = Vec::new();
            let err = run_gated_update(&mut builder, dry_run, &installed, &mut out)
                .expect_err("no dq where it should be");
            assert_eq!(
                crate::exit_code::exit_code_for_error(&err),
                crate::exit_code::WRITE_FAILED,
                "{err:#}"
            );
            let path = format!("{}/dq{}", release_dir(), std::env::consts::EXE_SUFFIX);
            let text = format!("{err:#}");
            assert!(text.contains(&path), "names {path}: {text}");
            assert!(out.is_empty(), "nothing on stdout: {out:?}");
            assert_eq!(std::fs::read(&installed).expect("read"), b"installed");
        }
    }

    /// `--to` takes a version with and without the `v` of the tag.
    #[test]
    fn a_version_without_v_asks_for_the_same_tag() {
        for version in ["v2026.53.1", "2026.53.1"] {
            let path = "/repos/mazuninky/dq/releases/tags/v2026.53.1";
            let (url, request) =
                spawn_one_shot_http_at(path, http_response("404 Not Found", &[], "{}"));
            let mut builder = update_builder(Some(version));
            builder
                .api_base_url(url.strip_suffix(path).expect("the path"))
                .no_confirm(true);
            builder
                .build()
                .expect("builder is valid")
                .update()
                .expect_err("404");
            let raw = String::from_utf8(request.join().expect("thread")).expect("ASCII");
            assert!(
                raw.starts_with(&format!("GET {path} ")),
                "{version}: {raw:?}"
            );
        }
    }

    #[test]
    fn dry_run_verifies_and_reports_without_replacing() {
        let (archive, _) = pack_dq_in(&release_dir());
        let sha = checksum::sha256_hex(&archive);
        let target = self_update::get_target();
        let sums = format!(
            "{zero}  dq-99999.0.0-other-target.tar.gz\n{sha}  dq-99999.0.0-{target}.tar.gz\n",
            zero = "0".repeat(64),
        );
        let (mut builder, archive_name) = gated_release(&archive, Sums::Served(&sums));
        let (_dir, installed) = installed_binary();
        builder.bin_install_path(&installed);
        let mut out: Vec<u8> = Vec::new();
        run_gated_update(&mut builder, true, &installed, &mut out).expect("dry run succeeds");
        assert_eq!(
            String::from_utf8(out).expect("utf-8"),
            format!(
                "would install {archive_name} over {}\n\
                 sha256 {sha} matches dq-checksums.txt; nothing replaced (--dry-run)\n",
                installed.display()
            )
        );
        assert_eq!(std::fs::read(&installed).expect("read"), b"installed");
    }

    #[test]
    fn checksum_mismatch_refuses_with_exit_4_and_keeps_the_binary() {
        let target = self_update::get_target();
        let sums = format!("{}  dq-99999.0.0-{target}.tar.gz\n", "0".repeat(64));
        let (mut builder, archive_name) = gated_release("tampered bytes", Sums::Served(&sums));
        let (_dir, installed) = installed_binary();
        builder.bin_install_path(&installed);
        let mut out: Vec<u8> = Vec::new();
        let err = run_gated_update(&mut builder, false, &installed, &mut out)
            .expect_err("a mismatching archive must be refused");
        assert_eq!(
            err.downcast_ref::<ChecksumError>(),
            Some(&ChecksumError::Mismatch {
                archive: archive_name,
                expected: "0".repeat(64),
                actual: checksum::sha256_hex(b"tampered bytes"),
            })
        );
        assert_eq!(
            crate::exit_code::exit_code_for_error(&err),
            crate::exit_code::VALIDATE_FAIL
        );
        assert!(out.is_empty(), "nothing on stdout: {out:?}");
        assert_eq!(std::fs::read(&installed).expect("read"), b"installed");
    }

    #[test]
    fn release_without_checksums_asset_is_refused() {
        let (mut builder, _archive_name) = gated_release("archive bytes", Sums::Absent);
        let (_dir, installed) = installed_binary();
        builder.bin_install_path(&installed);
        let mut out: Vec<u8> = Vec::new();
        let err = run_gated_update(&mut builder, false, &installed, &mut out)
            .expect_err("an unverifiable archive must be refused");
        assert_eq!(
            err.downcast_ref::<ChecksumError>(),
            Some(&ChecksumError::MissingAsset)
        );
        assert_eq!(
            crate::exit_code::exit_code_for_error(&err),
            crate::exit_code::VALIDATE_FAIL
        );
        assert_eq!(std::fs::read(&installed).expect("read"), b"installed");
    }

    #[test]
    fn checksums_download_failure_is_a_network_failure() {
        // The listed checksums asset sits on a port nothing listens on.
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind")
            .local_addr()
            .expect("addr");
        let (mut builder, _archive_name) =
            gated_release("archive bytes", Sums::At(format!("http://{closed}/sums")));
        let (_dir, installed) = installed_binary();
        builder.bin_install_path(&installed);
        let mut out: Vec<u8> = Vec::new();
        let err = run_gated_update(&mut builder, true, &installed, &mut out)
            .expect_err("no checksums, no install");
        assert_eq!(
            crate::exit_code::exit_code_for_error(&err),
            crate::exit_code::IO_ERROR,
            "{err:#}"
        );
        assert!(out.is_empty(), "no dry-run report: {out:?}");
    }

    #[test]
    fn oversized_checksums_asset_is_refused_with_exit_4_and_keeps_the_binary() {
        // One byte over the cap: self_update stops reading at the cap, which
        // is no write failure and no network failure but an unusable file.
        let huge = "0".repeat(usize::try_from(CHECKSUMS_MAX_BYTES).expect("fits") + 1);
        let (mut builder, _archive_name) = gated_release("archive bytes", Sums::Served(&huge));
        let (_dir, installed) = installed_binary();
        builder.bin_install_path(&installed);
        let mut out: Vec<u8> = Vec::new();
        let err = run_gated_update(&mut builder, false, &installed, &mut out)
            .expect_err("an oversized checksums file must be refused");
        assert_eq!(
            crate::exit_code::exit_code_for_error(&err),
            crate::exit_code::VALIDATE_FAIL,
            "{err:#}"
        );
        let text = format!("{err:#}");
        assert!(text.contains(CHECKSUMS_ASSET), "names the asset: {text}");
        assert!(text.contains("65536"), "names the cap: {text}");
        assert!(out.is_empty(), "nothing on stdout: {out:?}");
        assert_eq!(std::fs::read(&installed).expect("read"), b"installed");
    }

    /// A home directory in which dq installed the skill.
    fn home_with_skill() -> (tempfile::TempDir, Environment, camino::Utf8PathBuf) {
        let home = tempfile::tempdir().expect("tempdir");
        let env = Environment {
            home: Some(home.path().into()),
            ..Environment::default()
        };
        let target = env.global().expect("target");
        crate::skill::install(&target, &Edition::embedded(), false).expect("install");
        (home, env, target.dir)
    }

    #[test]
    fn a_dry_run_says_that_the_skill_would_be_updated() {
        let (_home, env, dir) = home_with_skill();
        let step = |outcome: UpdateOutcome, env: &Environment| {
            let mut out: Vec<u8> = Vec::new();
            // Nothing runs a binary that is not there.
            let exe = std::path::Path::new("/no/dq");
            skill_step(&outcome, false, env, exe, &mut out).expect("step");
            String::from_utf8(out).expect("UTF-8")
        };
        assert_eq!(
            step(UpdateOutcome::WouldReplace, &env),
            format!(
                "would update the dq skill v{} in {dir}\n",
                env!("CARGO_PKG_VERSION")
            )
        );
        assert_eq!(step(UpdateOutcome::UpToDate, &env), "");
        assert_eq!(step(UpdateOutcome::Replaced, &env), "", "a warning at most");
        let nothing = tempfile::tempdir().expect("tempdir");
        let env = Environment {
            home: Some(nothing.path().into()),
            ..Environment::default()
        };
        assert_eq!(step(UpdateOutcome::WouldReplace, &env), "");
    }

    /// The new binary is run as `dq skill update --quiet`; what it says when
    /// it fails — an older dq has no `skill` — is what the warning says.
    #[test]
    #[cfg(unix)]
    fn the_new_binary_updates_the_skill() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            script(&path, body);
            path
        };
        let new = script("new", r#"[ "$*" = "skill update --quiet" ]"#);
        assert_eq!(update_skill_with(&new), Ok(()));
        let old = script(
            "old",
            "echo \"error: unrecognized subcommand 'skill'\" >&2; exit 2",
        );
        assert_eq!(
            update_skill_with(&old),
            Err("`dq skill update` failed (exit status: 2): \
                 error: unrecognized subcommand 'skill'"
                .to_owned())
        );
        let gone = update_skill_with(&dir.path().join("gone")).expect_err("no such binary");
        assert!(gone.contains(" did not run: "), "{gone}");
    }

    /// A stand-in for a new dq: a script that appends what it is run with to
    /// `ran`, next to it, then does `body`. A shell writes it: a file this
    /// process has open for writing is open in whatever child another test
    /// forks at that moment, and cannot be run until that is gone (ETXTBSY).
    #[cfg(unix)]
    fn script(path: &std::path::Path, body: &str) {
        let text = format!("#!/bin/sh\necho \"$*\" >> \"$(dirname \"$0\")/ran\"\n{body}\n");
        let written = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "rm -f \"$2\" && printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"",
                "sh",
            ])
            .arg(text)
            .arg(path)
            .status()
            .expect("run sh");
        assert!(written.success());
    }

    /// What the scripts in `dir` were run with, a line for each.
    #[cfg(unix)]
    fn ran(dir: &std::path::Path) -> String {
        std::fs::read_to_string(dir.join("ran")).unwrap_or_default()
    }

    /// The step after an update, with what it prints and what it logs; once
    /// more while the binary, which `self_update` has just written, is still
    /// open in a child another test forked (ETXTBSY).
    #[cfg(unix)]
    fn skill_step_says(
        outcome: &UpdateOutcome,
        env: &Environment,
        exe: &std::path::Path,
    ) -> (String, String) {
        let busy = std::io::Error::from_raw_os_error(libc::ETXTBSY).to_string();
        let start = std::time::Instant::now();
        loop {
            let said = skill_step_once(outcome, false, env, exe);
            if !said.1.contains(&busy) || start.elapsed().as_secs() > 30 {
                return said;
            }
            std::thread::yield_now();
        }
    }

    #[cfg(unix)]
    fn skill_step_once(
        outcome: &UpdateOutcome,
        no_skill: bool,
        env: &Environment,
        exe: &std::path::Path,
    ) -> (String, String) {
        #[derive(Clone, Default)]
        struct Log(Arc<Mutex<Vec<u8>>>);
        impl Write for Log {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("lock").write(data)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        // With one subscriber in the process, `tracing` takes what another
        // thread's test says of a log line, whose thread has none, for all.
        static OTHERS: std::sync::OnceLock<[tracing::Dispatch; 2]> = std::sync::OnceLock::new();
        OTHERS.get_or_init(|| {
            [(), ()].map(|()| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()))
        });
        let log = Log::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer({
                let log = log.clone();
                move || log.clone()
            })
            .with_ansi(false)
            .without_time()
            .with_target(false)
            .finish();
        let mut out: Vec<u8> = Vec::new();
        tracing::subscriber::with_default(subscriber, || {
            skill_step(outcome, no_skill, env, exe, &mut out).expect("no error of the update");
        });
        let logged = log.0.lock().expect("lock").clone();
        (
            String::from_utf8(out).expect("UTF-8"),
            String::from_utf8(logged).expect("UTF-8"),
        )
    }

    /// A whole update against a local release: the archive is verified and
    /// extracted, the binary replaced, and the new one updates the skill.
    #[test]
    #[cfg(unix)]
    fn after_a_replacement_the_new_binary_updates_the_skill() {
        let (_home, env, _dir) = home_with_skill();
        let built = tempfile::tempdir().expect("tempdir");
        let name = release_dir();
        std::fs::create_dir(built.path().join(&name)).expect("mkdir");
        script(&built.path().join(&name).join("dq"), "echo noise; exit 0");
        let (archive, sums) = pack(built.path(), &name);
        let (mut builder, _) = gated_release(&archive, Sums::Served(&sums));
        let (dir, installed) = installed_binary();
        builder.bin_install_path(&installed);
        let mut out: Vec<u8> = Vec::new();
        let outcome = run_gated_update(&mut builder, false, &installed, &mut out).expect("update");
        assert_eq!((&outcome, out.len()), (&UpdateOutcome::Replaced, 0));
        assert_eq!(ran(dir.path()), "", "the update itself runs nothing");
        assert_eq!(
            skill_step_says(&outcome, &env, &installed),
            (String::new(), String::new())
        );
        assert_eq!(ran(dir.path()), "skill update --quiet\n");
    }

    /// The archive is the one the packing step of `release.yml` makes, run
    /// here on stand-ins: when its layout and [`BIN_PATH_IN_ARCHIVE`] part,
    /// no released dq could update itself.
    #[test]
    #[cfg(unix)]
    fn the_binary_is_found_where_the_release_workflow_packs_it() {
        let workflow = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.github/workflows/release.yml");
        let text = std::fs::read(&workflow).expect("read release.yml");
        let document = dq_core::by_name("yaml")
            .expect("registered")
            .parse(&text)
            .expect("release.yml is YAML");
        let mut json: Vec<u8> = Vec::new();
        dq_core::by_name("json")
            .expect("registered")
            .write(&document, &mut json)
            .expect("as JSON");
        let workflow: serde_json::Value = serde_json::from_slice(&json).expect("JSON");
        let build = &workflow["jobs"]["build"];
        let targets = build["strategy"]["matrix"]["include"]
            .as_array()
            .expect("a matrix");
        assert!(!targets.is_empty());
        for target in targets {
            // What the step below is run for.
            assert_eq!(target["archive"], "tar.gz", "{target}");
            assert_eq!(target["bin"], "dq", "{target}");
        }
        let pack = build["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .find(|step| step["name"] == "Package (tar.gz)")
            .and_then(|step| step["run"].as_str())
            .expect("the step that packs the archive");

        let target = self_update::get_target();
        let checkout = tempfile::tempdir().expect("tempdir");
        for (path, content) in [
            (format!("target/{target}/release/dq"), "the new dq"),
            ("LICENSE".to_owned(), "license"),
            ("README.md".to_owned(), "readme"),
            ("dist/_docs/man/dq.1".to_owned(), "man"),
            ("dist/_docs/completions/dq.bash".to_owned(), "completions"),
        ] {
            let path = checkout.path().join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, content).expect("write");
        }
        let packed = std::process::Command::new("bash")
            .args(["-c", pack])
            .env("VERSION", "99999.0.0")
            .env("TARGET", target)
            .env("BIN", "dq")
            .env("COPYFILE_DISABLE", "1")
            .current_dir(checkout.path())
            .output()
            .expect("run bash");
        let name = format!("dq-99999.0.0-{target}.tar.gz");
        let archive = std::fs::read(checkout.path().join("dist").join(&name))
            .unwrap_or_else(|err| panic!("no {name}: {err}; the step said {packed:?}"));

        let sums = format!("{}  {name}\n", sha256_hex(&archive));
        let (mut builder, _) = gated_release(&archive, Sums::Served(&sums));
        let (_dir, installed) = installed_binary();
        builder.bin_install_path(&installed);
        let outcome = run_gated_update(&mut builder, false, &installed, &mut Vec::new())
            .expect("the binary is where the code looks for it");
        assert_eq!(outcome, UpdateOutcome::Replaced);
        assert_eq!(std::fs::read(&installed).expect("read"), b"the new dq");
    }

    /// Whatever the new binary comes to, the update went well: its first
    /// line is what the warning says.
    #[test]
    #[cfg(unix)]
    fn a_failure_of_the_new_binary_is_a_warning() {
        let (_home, env, skill) = home_with_skill();
        let (dir, exe) = installed_binary();
        for (body, why) in [
            (
                "echo >&2; echo '  refused: edited  ' >&2; echo more >&2; exit 6",
                "`dq skill update` failed (exit status: 6): refused: edited",
            ),
            ("exit 1", "`dq skill update` failed (exit status: 1)"),
            (
                "kill -9 $$",
                "`dq skill update` failed (signal: 9 (SIGKILL))",
            ),
        ] {
            script(&exe, body);
            assert_eq!(
                skill_step_says(&UpdateOutcome::Replaced, &env, &exe),
                (
                    String::new(),
                    format!(" WARN the dq skill in {skill} was not updated: {why}\n")
                )
            );
        }
        assert_eq!(ran(dir.path()).lines().count(), 3);
        std::fs::remove_file(&exe).expect("rm");
        let (out, log) = skill_step_says(&UpdateOutcome::Replaced, &env, &exe);
        assert_eq!(out, "");
        assert!(
            log.starts_with(" WARN ") && log.contains(" did not run: "),
            "{log}"
        );
    }

    /// The new binary is run only when the old one was replaced, and only
    /// for a skill dq installed in a home directory that is the user's.
    #[test]
    #[cfg(unix)]
    fn the_new_binary_is_not_run_for_nothing() {
        let (home, env, skill) = home_with_skill();
        let (dir, exe) = installed_binary();
        script(&exe, "exit 1");
        let step = |outcome: UpdateOutcome, env: &Environment| {
            let (out, log) = skill_step_says(&outcome, env, &exe);
            assert_eq!(log, "", "{outcome:?}");
            out
        };
        assert_eq!(step(UpdateOutcome::UpToDate, &env), "");
        assert!(step(UpdateOutcome::WouldReplace, &env).starts_with("would update the dq skill"));

        crate::skill::testing::not_roots(home.path());
        let root = Environment {
            euid: Some(0),
            ..env.clone()
        };
        let nothing = tempfile::tempdir().expect("tempdir");
        let elsewhere = Environment {
            home: Some(nothing.path().into()),
            ..Environment::default()
        };
        for env in [&root, &elsewhere, &Environment::default()] {
            assert_eq!(step(UpdateOutcome::Replaced, env), "");
            assert_eq!(step(UpdateOutcome::WouldReplace, env), "");
        }
        let manifest = skill.join(".dq-skill.json");
        let kept = std::fs::read(&manifest).expect("read");
        for text in ["{}", r#"{"schema": 2}"#] {
            std::fs::write(&manifest, text).expect("write");
            assert_eq!(step(UpdateOutcome::Replaced, &env), "");
            assert_eq!(step(UpdateOutcome::WouldReplace, &env), "");
        }
        std::fs::write(&manifest, kept).expect("write");
        let aside = home.path().join("aside");
        std::fs::rename(&skill, &aside).expect("mv");
        std::os::unix::fs::symlink(&aside, &skill).expect("symlink");
        assert_eq!(step(UpdateOutcome::Replaced, &env), "");
        assert_eq!(ran(dir.path()), "");
    }

    /// `--no-skill` and `DQ_NO_SKILL_UPDATE` leave the skill alone: no binary
    /// is run, and a dry run does not say that one would be.
    #[test]
    #[cfg(unix)]
    fn the_skill_is_left_alone_when_asked_to() {
        let (_home, env, _skill) = home_with_skill();
        let (dir, exe) = installed_binary();
        script(&exe, "exit 1");
        let with = |value: &str| Environment {
            no_skill_update: Some(value.into()),
            ..env.clone()
        };
        for (no_skill, env) in [(true, &env), (false, &with("1")), (false, &with(""))] {
            for outcome in [UpdateOutcome::Replaced, UpdateOutcome::WouldReplace] {
                assert_eq!(
                    skill_step_once(&outcome, no_skill, env, &exe),
                    (String::new(), String::new()),
                    "{outcome:?}, {no_skill}, {env:?}"
                );
            }
        }
        assert_eq!(ran(dir.path()), "");
        // `0` is no such request.
        let (out, _) = skill_step_once(&UpdateOutcome::WouldReplace, false, &with("0"), &exe);
        assert!(out.starts_with("would update the dq skill"), "{out}");
    }

    /// `dq self check` against a release of version 0: what it prints.
    fn check_says(env: &Environment) -> String {
        let (url, _req) = spawn_one_shot_http_at(
            "/releases/latest",
            http_response("200 OK", &[], r#"{"tag_name":"v0.0.0"}"#),
        );
        let mut buf: Vec<u8> = Vec::new();
        run_check(&url, env, &mut buf).expect("200 with a tag must succeed");
        String::from_utf8(buf).expect("utf-8")
    }

    /// The line about the skill comes after the one about the release, with
    /// what a path may hold escaped for the terminal.
    #[test]
    #[cfg(unix)]
    fn run_check_says_that_the_skill_was_changed() {
        let version = env!("CARGO_PKG_VERSION");
        let release =
            format!("running pre-release version (local: v{version}, latest published: v0.0.0)\n");
        assert_eq!(check_says(&Environment::default()), release, "no home");

        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("a\nb\u{1b}[31m\u{202e}");
        std::fs::create_dir(&home).expect("mkdir");
        let env = Environment {
            home: Some(home.into()),
            ..Environment::default()
        };
        assert_eq!(check_says(&env), release, "no skill");
        let target = env.global().expect("target");
        crate::skill::install(&target, &Edition::embedded(), false).expect("install");
        assert_eq!(check_says(&env), release, "nothing to say of it");
        std::fs::write(target.dir.join("SKILL.md"), "mine").expect("write");
        let tmp = tmp.path().to_str().expect("UTF-8");
        assert_eq!(
            check_says(&env),
            format!(
                "{release}dq skill in {tmp}/a\\x0ab\\x1b[31m\\u202e/.agents/skills/dq was changed \
                 (SKILL.md): dq leaves it alone; `dq skill update --force` writes dq's files in \
                 their place\n"
            )
        );
        // A check that failed says nothing of it.
        let url = spawn_one_shot_http(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let mut buf: Vec<u8> = Vec::new();
        run_check(&url, &env, &mut buf).expect_err("404 must fail");
        assert!(buf.is_empty(), "{buf:?}");
    }

    #[test]
    fn select_archive_skips_sidecars() {
        let target = self_update::get_target();
        let archive = format!("dq-1.0.0-{target}.tar.gz");
        let assets = [
            self_update::ReleaseAsset::new(format!("{archive}.sha256"), "u1"),
            self_update::ReleaseAsset::new(format!("{archive}.sig"), "u2"),
            self_update::ReleaseAsset::new(CHECKSUMS_ASSET, "u3"),
            self_update::ReleaseAsset::new(archive.clone(), "u4"),
        ];
        let selected = select_archive(&assets, target).expect("archive found");
        assert_eq!(selected.name(), archive);
        assert!(select_archive(&assets[..3], target).is_none());
    }

    #[test]
    fn run_check_renders_outcome_from_tag_name() {
        let (url, _req) = spawn_one_shot_http_at(
            "/releases/latest",
            http_response("200 OK", &[], r#"{"tag_name":"v0.0.0","name":"x"}"#),
        );
        let mut buf: Vec<u8> = Vec::new();
        check_release(&url, &mut buf).expect("200 with a tag must succeed");
        assert_eq!(
            String::from_utf8(buf).expect("utf-8"),
            format!(
                "running pre-release version (local: v{}, latest published: v0.0.0)\n",
                env!("CARGO_PKG_VERSION")
            ),
        );
    }

    #[test]
    fn run_check_rejects_non_json_body() {
        let (url, _req) = spawn_one_shot_http_at(
            "/releases/latest",
            http_response("200 OK", &[], "<html>not json</html>"),
        );
        let mut buf: Vec<u8> = Vec::new();
        let err = check_release(&url, &mut buf).expect_err("non-JSON must fail");
        let msg = io_source_message(&err);
        assert!(
            msg.starts_with("GitHub API response was not valid JSON: "),
            "unexpected message: {msg:?}",
        );
    }

    #[test]
    fn run_check_rejects_json_without_tag_name() {
        let (url, _req) = spawn_one_shot_http_at(
            "/releases/latest",
            http_response("200 OK", &[], r#"{"name":"no tag here"}"#),
        );
        let mut buf: Vec<u8> = Vec::new();
        let err = check_release(&url, &mut buf).expect_err("missing tag must fail");
        assert_eq!(
            io_source_message(&err),
            "GitHub API response did not contain a `tag_name` field",
        );
    }

    #[test]
    fn run_check_connection_refused_maps_to_io_error_naming_url() {
        // "No network" stand-in: bind an ephemeral port, then drop the
        // listener so the connect is refused.
        let addr = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind ephemeral port")
            .local_addr()
            .expect("local_addr");
        let url = format!("http://{addr}/releases/latest");
        let mut buf: Vec<u8> = Vec::new();
        let err = check_release(&url, &mut buf).expect_err("refused connect must fail");
        let msg = io_source_message(&err);
        assert!(
            msg.starts_with(&format!("self-check request failed: {url}: ")),
            "unexpected message: {msg:?}",
        );
        assert_eq!(
            crate::exit_code::exit_code_for_error(&err),
            crate::exit_code::IO_ERROR
        );
    }

    /// `(exit code, dq_core error kind, source message)` of a mapped
    /// `self_update` error.
    fn mapped(err: self_update::errors::Error) -> (i32, &'static str, String) {
        let mapped = map_self_update_error(err);
        let code = crate::exit_code::exit_code_for_error(&mapped);
        let domain = mapped
            .downcast_ref::<dq_core::Error>()
            .expect("mapped error must downcast to dq_core::Error");
        match domain {
            dq_core::Error::Io { path, source } | dq_core::Error::WriteIo { path, source } => {
                assert_eq!(path.as_str(), ":self-update", "unexpected path");
                (code, domain.kind_name(), source.to_string())
            }
            other => panic!("expected Io / WriteIo, got: {other:?}"),
        }
    }

    const TOKEN_HINT: &str = "(set GITHUB_TOKEN to raise the GitHub API rate limit)";

    #[test]
    fn map_self_update_error_http_status_is_network_failure() {
        for (status, url) in [
            (404, "https://api.github.com/repos/o/r/releases/latest"),
            (401, "https://api.github.com/x"),
            (403, "https://api.github.com/x"),
            (429, "https://api.github.com/x"),
            (502, "https://api.github.com/x"),
        ] {
            let (code, kind, msg) =
                mapped(self_update::errors::Error::http_status_error(status, url));
            assert_eq!(code, crate::exit_code::IO_ERROR, "status {status}");
            assert_eq!(kind, "io", "status {status}");
            assert_eq!(
                msg,
                format!("self-update network failure: http status: {status} {TOKEN_HINT}"),
            );
        }
    }

    #[test]
    fn map_self_update_error_transport_is_network_failure() {
        let (code, kind, msg) = mapped(self_update::errors::Error::transport(
            std::io::Error::other("connection refused"),
        ));
        assert_eq!(code, crate::exit_code::IO_ERROR);
        assert_eq!(kind, "io");
        assert_eq!(
            msg,
            format!("self-update network failure: connection refused {TOKEN_HINT}"),
        );
    }

    #[test]
    fn map_self_update_error_io_is_write_failure() {
        let (code, kind, msg) = mapped(self_update::errors::Error::Io(std::io::Error::other(
            "rename failed",
        )));
        assert_eq!(code, crate::exit_code::WRITE_FAILED);
        assert_eq!(kind, "write_io");
        assert_eq!(msg, "rename failed");
    }

    #[test]
    fn map_self_update_error_keeps_0_44_text_for_missing_target_asset() {
        let (code, kind, msg) = mapped(self_update::errors::Error::no_release_found_for_target(
            "x86_64-unknown-linux-gnu",
        ));
        assert_eq!((code, kind), (7, "write_io"));
        assert_eq!(
            msg,
            "self-update failed: ReleaseError: No asset found for target: `x86_64-unknown-linux-gnu`"
        );
    }

    #[test]
    fn map_self_update_error_keeps_0_44_text_for_declined_prompt() {
        let (code, kind, msg) = mapped(self_update::errors::Error::Aborted);
        assert_eq!((code, kind), (7, "write_io"));
        assert_eq!(msg, "self-update failed: UpdateError: Update aborted");
    }

    #[test]
    fn map_self_update_error_other_is_write_failure() {
        // An error with no 0.44 text to keep is rendered with its own
        // `Display`.
        let (code, kind, msg) = mapped(self_update::errors::Error::missing_asset_field(
            "browser_download_url",
        ));
        assert_eq!(code, crate::exit_code::WRITE_FAILED);
        assert_eq!(kind, "write_io");
        assert_eq!(
            msg,
            "self-update failed: ReleaseError: release/asset payload missing `browser_download_url`"
        );
    }

    #[test]
    fn map_self_update_error_no_release_without_target_keeps_its_own_text() {
        // Only `NoReleaseFound` *with* a target gets the 0.44 text; an empty
        // release listing falls through to self_update's own `Display`
        // (0.44's GitHub backend said "ReleaseError: No releases found").
        let (code, kind, msg) = mapped(self_update::errors::Error::no_release_found());
        assert_eq!(code, crate::exit_code::WRITE_FAILED);
        assert_eq!(kind, "write_io");
        assert_eq!(
            msg,
            "self-update failed: ReleaseError: no release was found"
        );
    }

    #[test]
    fn run_check_returns_io_error_on_404() {
        // Regression for the "exit 0 on HTTP 4xx/5xx" bug: stand up a local
        // mock server that returns HTTP 404 (the symptom a fresh repo
        // without a published GitHub release exhibits) and confirm
        // `check_release` surfaces the failure as `dq_core::Error::Io`.
        //
        // The downstream contract this guards: `exit_code_for_error` maps
        // `Error::Io` to exit 5 (`IO_ERROR`), so as long as the error is
        // returned in the `Io` shape, the CLI binary exits 5 — which is
        // the behaviour documented in README.md and required by the bug
        // report. A regression that swallows the error (returns `Ok(())`)
        // would silently let the binary exit 0; this test fails fast in
        // that case.
        let url = spawn_one_shot_http(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let mut buf: Vec<u8> = Vec::new();
        let result = check_release(&url, &mut buf);
        let err = result.expect_err("HTTP 404 must produce an error, not a silent Ok");
        let domain = err
            .downcast_ref::<dq_core::Error>()
            .expect("error must downcast to dq_core::Error for exit-code mapping");
        assert_eq!(
            domain.kind_name(),
            "io",
            "404 must map to Error::Io (exit 5), got: {domain:?}",
        );
        // The mock server returns 0 bytes of body, so nothing should reach
        // the writer — but assert it explicitly so future refactors that
        // accidentally print partial output before erroring out get caught.
        assert!(
            buf.is_empty(),
            "no output should be written on 404; got: {buf:?}",
        );
    }

    /// The real releases, to be run by hand before a new one: a copy of this
    /// test binary is replaced by the latest dq, and that one by the dq of a
    /// tag. Nothing outside a temporary directory is written.
    #[test]
    #[cfg(unix)]
    #[ignore = "downloads two releases from github.com — opt-in via `cargo test -- --ignored`"]
    fn a_copy_of_this_binary_is_updated_from_real_github_releases() {
        let dir = tempfile::tempdir().expect("tempdir");
        let installed = dir.path().join("dq");
        std::fs::copy(std::env::current_exe().expect("own path"), &installed).expect("copy");
        for tag in [None, Some("v2026.53.1")] {
            let mut builder = update_builder(tag);
            builder
                // Older than any release, so that the latest is always newer.
                .current_version("0.0.0")
                .bin_install_path(&installed)
                .no_confirm(true);
            let outcome = run_gated_update(&mut builder, false, &installed, &mut Vec::new())
                .unwrap_or_else(|err| panic!("{tag:?}: {err:#}"));
            assert_eq!(outcome, UpdateOutcome::Replaced, "{tag:?}");
            let output = std::process::Command::new(&installed)
                .arg("--version")
                .env("HOME", dir.path())
                .output()
                .expect("run the installed dq");
            let said = String::from_utf8(output.stdout).expect("UTF-8");
            let version = said.trim_end().strip_prefix("dq ").expect("a version");
            match tag {
                Some(tag) => assert_eq!(format!("v{version}"), tag),
                None => assert!(version_is_newer(version, "2026.53.1"), "{version}"),
            }
        }
    }

    #[test]
    #[ignore = "hits api.github.com — opt-in via `cargo test -- --ignored`"]
    fn run_check_against_real_github_api() {
        // Smoke test for the live network path. Asserts only "no error" —
        // we cannot pin the released version. Run manually before publishing
        // a new release to confirm the GitHub API contract still holds.
        let mut buf: Vec<u8> = Vec::new();
        run_check(
            GITHUB_RELEASES_LATEST_URL,
            &Environment::default(),
            &mut buf,
        )
        .expect("live GitHub API call must succeed");
        let out = String::from_utf8(buf).expect("output must be valid UTF-8");
        // One of three known status lines must appear.
        assert!(
            out.contains("up to date")
                || out.contains("newer version available")
                || out.contains("pre-release"),
            "unexpected check-outcome line: {out:?}",
        );
    }
}
