//! `dq convert FILE` — re-emit the document in the format selected by `-F`.
//!
//! Two modes:
//!
//! - **Read-only (default, M2 baseline)**: the rendered output is written to
//!   the supplied `out` writer (typically stdout). Same byte-identical
//!   contract as the M2 implementation.
//! - **In-place (M3 §8, `-i`)**: per design D9, the rendered bytes are
//!   atomically written to a sibling file with the target extension and the
//!   source file is removed (unless `--keep-source` is set). Combined with
//!   glob expansion, `dq convert 'manifests/*.yaml' -i -F json` rewrites
//!   every match to its `.json` counterpart.
//!
//! Routing rules (shared by both modes):
//! - For `yaml` / `toml` / `jsonl` / `json` output, we call
//!   [`dq_core::Format::write`] directly on the parsed [`Document`]. Going
//!   through the reporter pipeline would force a `Document` →
//!   `serde_json::Value` round-trip, losing big-int / big-float precision and
//!   reordering keys for JSONL.
//! - For `console` and `toon` output, we render via the supplied reporter
//!   (those formats don't have a corresponding `dq-core` writer). Console /
//!   Toon are rejected up-front in `-i` mode because they have no canonical
//!   file extension.
//!
//! ## Why convert has its own write loop instead of `bulk::run_per_file`
//!
//! The shared bulk driver assumes the per-file `output_bytes` are written
//! back to the same path the op was invoked with (the M2 in-place contract
//! for `set`/`del`). `convert -i` writes to a DIFFERENT path — the source's
//! sibling with a swapped extension — and additionally removes the source
//! file on success. Generalising the bulk driver to accept a
//! `target_path_for(source) -> Utf8PathBuf` hook is reserved for a future
//! refactor (M4+); for the M3 baseline we run a simple sequential loop here
//! that reuses [`crate::bulk::expand_glob`] for file expansion and
//! [`dq_core::atomic_write::write_like`] for atomicity. `--parallel` for
//! `convert` is a future enhancement.
//!
//! ## Existing targets, modes and links in `-i`
//!
//! The target path is made up from the source's name, so a file there is one
//! the user never named. It is refused unless `--overwrite` or `--backup`
//! says that it may go: up front for the whole run, and by the rename itself
//! when it appears after that. A symbolic link there is refused whatever the
//! flags say, neither written through nor replaced.
//!
//! A new file takes the access (owner, group, permission bits, ACL) of its
//! source; one that is replaced keeps its own, as for every write. A source
//! that is a link is read through it; the converted file goes next to the
//! link, and the link, not the file it points to, is the source removed.
//!
//! ## Lossy-conversion warnings
//!
//! A conversion re-emits the value tree, which holds no YAML comments, anchor
//! names or quote styles. From YAML to another format that is said in a
//! `tracing::warn!` line (`maybe_warn_lossy`).

use std::io::Write;

use camino::{Utf8Path, Utf8PathBuf};
use dq_core::atomic_write::{self, IfExists, Original};
use dq_core::{Document, FormatTag, FrontmatterKind, WriteOptions};

use super::convert_targets::{Conflict, find_conflict};
use super::io_helpers::{checked_index, load_document_for_rewrite, load_document_with_path};
use crate::bulk;
use crate::cli::{Cli, ConvertArgs, DocSelector};
use crate::error::InvalidInput;
use crate::output::{ConsoleReporter, OutputFormat, Reporter, ToonReporter};

/// Run the `convert` command.
///
/// # Errors
///
/// - [`InvalidInput`] (exit 6) when:
///   - any non-`-i` write-mode flag is set in read mode (`--diff`,
///     `--backup`, `--check`, ...);
///   - `-i` is combined with `--diff` / `--check` / `--continue-on-error`
///     / `--parallel` (none of which `convert -i` supports);
///   - `--backup` is set without `-i`;
///   - `-i` is set with `OutputFormat::Console` (no canonical extension);
///   - the swapped target extension equals the source extension (no-op),
///     or the target is the source under another spelling;
///   - two files of an `-i` run would be written to one target;
///   - a file is at the target of an `-i` run already, without `--overwrite`
///     or `--backup`. These are checked over the whole run before anything
///     is written.
/// - A usage error (exit 2) when `--overwrite` is set without `-i`.
/// - [`dq_core::Error::WriteIo`] (exit 7) when a link is at a target or, on
///   macOS, a source may not be deleted, before anything is written; and for
///   a target that appears during the run.
/// - `--check` for `convert -i` is rejected up front (exit 6) — the
///   "would the target be created or differ?" semantics are deferred to
///   M4+.
/// - `--continue-on-error` and `--parallel` are rejected up front for
///   `convert -i` — bulk parallelism for cross-target writes is not part
///   of M3 §8.
/// - The usual `dq_core::Error` family on I/O, parse, and write failures.
///
/// `console` renders the console output, and nothing else.
pub fn run(
    cli: &Cli,
    args: &ConvertArgs,
    input_format: Option<&str>,
    output_format: OutputFormat,
    console: ConsoleReporter,
    opts: &WriteOptions,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    if cli.in_place {
        if cli.doc.is_some() {
            return Err(cli.doc_usage_error(
                "convert -i",
                "writing one document and removing the source would delete the others; \
                 convert to stdout instead",
            ));
        }
        run_in_place(cli, args, input_format, output_format, console, opts, out)
    } else {
        if args.overwrite {
            return Err(crate::cli::usage_error(
                clap::error::ErrorKind::MissingRequiredArgument,
                "--overwrite requires -i/--in-place",
            ));
        }
        // Read-only mode: existing M2 contract. We do NOT call the generic
        // `Cli::ensure_no_write_flags` because `--keep-source` is not a
        // global flag and `-i` is the only write flag we *would* accept;
        // `ensure_no_write_flags` rejects every flag the read mode forbids
        // (everything except `-i`, which we already filtered above).
        cli.ensure_no_write_flags()?;
        run_to_stdout(cli, args, input_format, output_format, console, opts, out)
    }
}

/// Existing M2 read-only path: parse, render, write to `out`. Bit-identical
/// to the pre-M3 implementation when `opts == &WriteOptions::default()` —
/// must keep all golden tests passing. When `--sort-keys` / `--indent` are
/// set, the rendering path picks them up via `Format::write_with_options`.
fn run_to_stdout(
    cli: &Cli,
    args: &ConvertArgs,
    input_format: Option<&str>,
    output_format: OutputFormat,
    console: ConsoleReporter,
    opts: &WriteOptions,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let file = single_stdout_input(&args.file)?;
    let (input_fmt, doc) = load_document_with_path(&file, input_format, cli.template_mode())?;
    let doc = select_for_convert(doc, cli.doc, &file)?;
    maybe_warn_lossy(input_fmt.name(), output_format);
    let bytes = render_to_format(&doc, output_format, console, opts)?;
    out.write_all(&bytes)?;
    Ok(())
}

/// Resolve the one file `convert` writes to stdout.
///
/// A glob is expanded like any other (zero matches is exit 5) and must
/// match exactly one file: the documents of several files written back to
/// back are no longer one document of the output format, so more matches
/// are refused instead of framed. `-i` converts every match.
///
/// # Errors
///
/// - [`InvalidInput`] (exit 6) when the glob matches more than one file.
/// - The [`bulk::expand_glob`] errors (exit 5 on zero matches or a missing
///   walk root).
fn single_stdout_input(arg: &Utf8Path) -> anyhow::Result<Utf8PathBuf> {
    let mut files = bulk::expand_glob(arg)?;
    if files.len() > 1 {
        return Err(anyhow::Error::new(InvalidInput::new(format!(
            "convert to stdout takes one file, but '{arg}' matched {}; \
             convert them one at a time, or with -i to write each match next to its source",
            files.len(),
        ))));
    }
    Ok(files.remove(0))
}

/// Apply `--doc` to the document `convert` writes.
///
/// `--doc N` keeps only document `N` of a multi-document stream, which is
/// then written as a single document; in a file that is not a stream only
/// `N == 0` exists, and it is the file itself. No `--doc` and `--doc all`
/// both write every document: a stream stays a stream (YAML) or an array
/// of the documents (JSON), as it always has.
fn select_for_convert(
    doc: Document,
    doc_arg: Option<DocSelector>,
    file: &Utf8Path,
) -> anyhow::Result<Document> {
    let Some(DocSelector::Index(index)) = doc_arg else {
        return Ok(doc);
    };
    let index = checked_index(&doc, index, file)?;
    Ok(match doc.values() {
        Some(values) => Document::value_only(values[index].clone(), doc.format()),
        None => doc,
    })
}

/// M3 §8 in-place mode: read source, render to target format, atomic-write
/// to a sibling file with the swapped extension, remove source on success.
///
/// Validates the `-i`-specific flag combination directly: `convert -i`
/// writes a sibling in the `-F` format rather than the file itself, so it
/// is the one write command whose `-F` need not match the file's format
/// (the other write commands refuse a differing one). We hand-check the subset of write-flag rules that DO apply: `-i` ⊥ `--diff`,
/// `-i` ⊥ `--check` (TODO M4+: `--check` for convert means "would this
/// target be created/changed?"), and `--backup` requires `-i`.
fn run_in_place(
    cli: &Cli,
    args: &ConvertArgs,
    input_format: Option<&str>,
    output_format: OutputFormat,
    console: ConsoleReporter,
    opts: &WriteOptions,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    // -- 1. Validate the convert-specific write-flag subset --------------
    //
    // Not `cli.ensure_write_flags_consistent()`: `convert -i` supports a
    // narrower set of write modes, checked one by one below, with
    // messages that name `convert`.
    if cli.diff {
        return Err(anyhow::Error::new(InvalidInput::new(
            "-i/--in-place and --diff are mutually exclusive (convert -i has no diff mode)",
        )));
    }
    if cli.check {
        // M3 §8 baseline: `--check` for convert is rejected. The cleanest
        // semantics ("would the target be created or differ from existing
        // bytes?") would require comparing against a target file that may
        // not exist; we punt that to M4+. Reject explicitly so users notice.
        return Err(anyhow::Error::new(InvalidInput::new(
            "-i/--in-place and --check are mutually exclusive for `convert`",
        )));
    }
    if cli.continue_on_error {
        return Err(anyhow::Error::new(InvalidInput::new(
            "--continue-on-error is not supported for `convert -i` in this build",
        )));
    }
    if cli.parallel.is_some() {
        return Err(anyhow::Error::new(InvalidInput::new(
            "--parallel is not supported for `convert -i` in this build",
        )));
    }
    // `--backup` is about the target: one that exists already is copied to
    // `<target>.bak` before it is replaced, and a copy is as good as
    // `--overwrite`. Without such a target it does nothing.
    let there = match (cli.backup, args.overwrite) {
        (true, _) => IfExists::BackUp,
        (false, true) => IfExists::Replace,
        (false, false) => IfExists::Refuse,
    };

    // -- 2. Console / Toon are not valid in-place targets ----------------
    //
    // Both render through reporters (no canonical extension). `-i` requires
    // a target file path; every other variant of `OutputFormat` has a
    // canonical extension via [`canonical_extension`].
    if matches!(output_format, OutputFormat::Console | OutputFormat::Toon) {
        return Err(anyhow::Error::new(InvalidInput::new(
            "-i/--in-place requires a format with a canonical file extension; console/toon have none",
        )));
    }

    // -- 3. Glob-expand the input pattern (single file fast path is built
    //       into `expand_glob`).
    let files = bulk::expand_glob(&args.file)?;
    if files.iter().any(|f| f == "-") {
        return Err(crate::cli::usage_error(
            clap::error::ErrorKind::ArgumentConflict,
            "-i/--in-place needs a file on disk; `dq convert -` reads stdin, which has none",
        ));
    }

    // -- 4. Refuse targets that would lose data --------------------------
    //
    // Over the whole run, before the first file is written: a file that is
    // its own target, two that share one, one a backup would replace; a
    // target where there is a link, or a file that is not to be replaced; and
    // a source that could not be removed.
    let planned = files
        .into_iter()
        .map(|source| {
            let target = compute_target_path(&source, output_format)?;
            Ok((source, target))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let refuse = |conflict: Conflict| {
        let message = conflict.message(output_format_label(output_format));
        anyhow::Error::new(InvalidInput::new(message))
    };
    if let Some(conflict) = find_conflict(&planned, cli.backup) {
        return Err(refuse(conflict));
    }
    let mut existing = Vec::new();
    for (source, target) in &planned {
        // A source that is not there is reported when it is read: it may
        // have been converted to that target before.
        if source.as_std_path().metadata().is_err() {
            continue;
        }
        if atomic_write::check_new(target, there).map_err(anyhow::Error::new)? {
            existing.push(target.clone());
        }
        if !args.keep_source {
            atomic_write::check_remove(source).map_err(anyhow::Error::new)?;
        }
    }
    if there == IfExists::Refuse && !existing.is_empty() {
        return Err(refuse(Conflict::Existing { targets: existing }));
    }

    // -- 5. Loop ---------------------------------------------------------
    //
    // Per-file: read → parse → render → atomic-write to target → remove
    // source. We do not call `bulk::run_per_file` because that helper
    // assumes target == source; convert -i breaks that invariant. See the
    // module doc for the rationale.
    let mut modified: usize = 0;
    let total = planned.len();
    let is_bulk = total > 1;

    for (source_path, target_path) in &planned {
        // Parse + render.
        let (input_fmt, doc, original) =
            load_document_for_rewrite(source_path, input_format, cli.template_mode())?;
        maybe_warn_lossy(input_fmt.name(), output_format);
        // The target is an `.ini` file, whatever the source was, and is read as
        // INI from then on.
        let doc = if doc.format() == FormatTag::Properties {
            Document::value_only(doc.value().clone(), FormatTag::Ini)
        } else {
            doc
        };
        let output_bytes = render_to_format(&doc, output_format, console, opts)?;
        let original = original.ok_or_else(|| {
            InvalidInput::new(format!(
                "-i/--in-place needs a file on disk: '{source_path}'"
            ))
        })?;
        let failed = |modified, err| anyhow::Error::new(after_converting(modified, total, err));
        atomic_write::write_like(target_path, &output_bytes, there, source_path, &original)
            .map_err(|err| failed(modified, err))?;
        // Converted, whatever becomes of the source.
        modified += 1;
        if !args.keep_source {
            remove_source(source_path, &original, target_path)
                .map_err(|err| failed(modified, err))?;
        }
    }

    // Bulk runs print a one-line summary so users can confirm the count.
    // Single-file runs stay silent so scripts can pipe convert -i without
    // surprise output. (If a user hits zero matches, `expand_glob` already
    // returned an error.)
    if is_bulk {
        writeln!(out, "Modified: {modified}, Skipped: 0, Failed: 0")?;
    }

    Ok(())
}

/// `err`, a failure to write or remove a file of a run over `total`, with how
/// many of them are converted, if any: they stay so. Of a run over one file
/// there is nothing to count.
fn after_converting(converted: usize, total: usize, err: dq_core::Error) -> dq_core::Error {
    if converted == 0 || total == 1 {
        return err;
    }
    reword(err, |cause| {
        format!("{cause}; already converted: {converted} of {total}")
    })
}

/// Remove `source`, which has been converted to `target`.
///
/// It must be the file that was read, `original`: when its path leads to
/// another by now, nothing is removed.
///
/// # Errors
///
/// [`dq_core::Error::WriteIo`], as `atomic_write::remove` has it, saying that
/// only the removal failed: the next run finds the target there.
fn remove_source(source: &Utf8Path, original: &Original, target: &Utf8Path) -> dq_core::Result<()> {
    atomic_write::remove(source, original).map_err(|err| {
        reword(err, |cause| {
            format!("it was converted to '{target}', but could not be removed: {cause}")
        })
    })
}

/// `err` with another cause when it is a write error.
fn reword(err: dq_core::Error, cause: impl FnOnce(&std::io::Error) -> String) -> dq_core::Error {
    match err {
        dq_core::Error::WriteIo { path, source } => dq_core::Error::WriteIo {
            path,
            source: std::io::Error::new(source.kind(), cause(&source)),
        },
        err => err,
    }
}

/// Compute the target path for `convert -i` by swapping the file's
/// extension to the canonical extension of `output_format`. Console and Toon
/// have no canonical extension and are rejected up-front by the caller.
fn compute_target_path(
    source: &Utf8Path,
    output_format: OutputFormat,
) -> anyhow::Result<Utf8PathBuf> {
    let target_ext = canonical_extension(output_format).ok_or_else(|| {
        anyhow::Error::new(InvalidInput::new(
            "convert -i requires a format with a canonical file extension; console/toon have none",
        ))
    })?;
    Ok(source.with_extension(target_ext))
}

/// Canonical extension for an output format, or `None` for formats without
/// a single canonical extension (Console / Toon / Sarif).
fn canonical_extension(output_format: OutputFormat) -> Option<&'static str> {
    match output_format {
        OutputFormat::Json => Some("json"),
        OutputFormat::Yaml => Some("yaml"),
        OutputFormat::Toml => Some("toml"),
        OutputFormat::Jsonl => Some("jsonl"),
        OutputFormat::Hcl => Some("hcl"),
        OutputFormat::Ini => Some("ini"),
        OutputFormat::DotEnv => Some("env"),
        OutputFormat::Csv => Some("csv"),
        OutputFormat::Tsv => Some("tsv"),
        OutputFormat::Frontmatter => Some("md"),
        OutputFormat::Markdown => Some("md"),
        OutputFormat::Xml => Some("xml"),
        OutputFormat::Toon => None,
        OutputFormat::Console => None,
        // M6 / M8: SARIF / JUnit / TAP are diagnostic-only output formats and
        // are not valid `convert` targets. The convert handler rejects them
        // before calling this function — the `None` here is a safety net.
        OutputFormat::Sarif | OutputFormat::Junit | OutputFormat::Tap => None,
    }
}

/// Human-friendly label for an output format, used in error messages.
fn output_format_label(output_format: OutputFormat) -> &'static str {
    match output_format {
        OutputFormat::Json => "json",
        OutputFormat::Yaml => "yaml",
        OutputFormat::Toml => "toml",
        OutputFormat::Jsonl => "jsonl",
        OutputFormat::Hcl => "hcl",
        OutputFormat::Ini => "ini",
        OutputFormat::DotEnv => "dotenv",
        OutputFormat::Csv => "csv",
        OutputFormat::Tsv => "tsv",
        OutputFormat::Frontmatter => "frontmatter",
        OutputFormat::Markdown => "markdown",
        OutputFormat::Xml => "xml",
        OutputFormat::Toon => "toon",
        OutputFormat::Console => "console",
        OutputFormat::Sarif => "sarif",
        OutputFormat::Junit => "junit",
        OutputFormat::Tap => "tap",
    }
}

/// Project `doc` for cross-format rendering when the source carries
/// non-empty `original_bytes` but the target format would interpret those
/// bytes verbatim.
///
/// M9 surfaced this: the `Markdown` parser stores the markdown source in
/// `original_bytes` so its own writer can do the verbatim round-trip
/// described in the M9 spec. When `dq convert post.md -F json` calls the
/// JSON writer on that document, the JSON writer's "non-empty original
/// bytes ⇒ emit verbatim" shortcut fires and the user gets markdown text
/// in a `.json` output. Stripping `original_bytes` for the cross-format
/// case forces every writer onto its value-tree path, which is what the
/// caller actually wants from a `convert -F <other>` invocation.
///
/// Same-format renders (`Markdown::write` for a markdown-source doc) keep
/// the original bytes — that's the verbatim contract.
fn project_for_cross_format_render(doc: &Document, output_format: OutputFormat) -> Document {
    let target_tag = match output_format {
        OutputFormat::Json => Some(FormatTag::Json),
        OutputFormat::Yaml => Some(FormatTag::Yaml),
        OutputFormat::Toml => Some(FormatTag::Toml),
        OutputFormat::Jsonl => Some(FormatTag::Jsonl),
        OutputFormat::Hcl => Some(FormatTag::Hcl),
        OutputFormat::Ini => Some(FormatTag::Ini),
        OutputFormat::DotEnv => Some(FormatTag::DotEnv),
        OutputFormat::Csv => Some(FormatTag::Csv),
        OutputFormat::Tsv => Some(FormatTag::Tsv),
        OutputFormat::Xml => Some(FormatTag::Xml),
        // Console / Toon / Sarif / Junit / Tap / Markdown / Frontmatter
        // either render via reporters (no doc baseline) or have their own
        // explicit cross-format guard upstream.
        _ => None,
    };
    let Some(target) = target_tag else {
        return doc.clone();
    };
    if doc.format() == target {
        return doc.clone();
    }
    if doc.original_bytes().is_empty() {
        return doc.clone();
    }
    if let Some(values) = doc.values() {
        Document::multi_value_only(values.to_vec(), target)
    } else {
        Document::value_only(doc.value().clone(), target)
    }
}

/// Make JSON `buf` end with exactly one line break: whitespace after the
/// value is dropped and one line end put back — `\r\n` when the last one
/// dropped was, `\n` otherwise.
fn end_with_one_line_break(buf: &mut Vec<u8>) {
    let kept = buf.trim_ascii_end().len();
    let crlf = buf[kept..].ends_with(b"\r\n");
    buf.truncate(kept);
    buf.extend_from_slice(if crlf { b"\r\n" } else { b"\n" });
}

/// Render `doc` to a byte buffer in the requested output format.
///
/// Mirrors the `match output_format` block from the original M2 `run` so
/// both the read-only path and the in-place path share a single rendering
/// implementation.
///
/// # Errors
///
/// Bubbles up any `dq_core::Error` from the underlying writers (TOML
/// rejecting top-level scalars, JSONL needing an array root, ...). Reporter
/// errors are propagated through `anyhow`.
fn render_to_format(
    doc: &Document,
    output_format: OutputFormat,
    console: ConsoleReporter,
    opts: &WriteOptions,
) -> anyhow::Result<Vec<u8>> {
    let mut buf: Vec<u8> = Vec::new();
    // Project the source document onto the target format when the two
    // differ. This avoids cross-format writers re-emitting source bytes
    // verbatim through their `original_bytes` shortcut — most prominent for
    // the M9 markdown source path. See [`project_for_cross_format_render`]
    // for the full rationale.
    let source_format = doc.format();
    let projected_owned = project_for_cross_format_render(doc, output_format);
    let doc: &Document = &projected_owned;
    match output_format {
        OutputFormat::Json => {
            // Use the dq-core JSON writer directly — preserves big-numeric
            // precision and key order. M4: route through `write_with_options`
            // so `--sort-keys` / `--indent` are honoured by the JSON writer.
            let json = dq_core::by_name("json").expect("json format always registered");
            json.write_with_options(doc, &mut buf, opts)
                .map_err(anyhow::Error::new)?;
            // A re-emit ends with one line break; source bytes copied as
            // they are may end with none or with blank lines after the
            // value. JSON output ends with exactly one either way.
            end_with_one_line_break(&mut buf);
        }
        OutputFormat::Yaml => {
            let yaml = dq_core::by_name("yaml").expect("yaml format always registered");
            yaml.write_with_options(doc, &mut buf, opts)
                .map_err(anyhow::Error::new)?;
        }
        OutputFormat::Toml => {
            let toml = dq_core::by_name("toml").expect("toml format always registered");
            toml.write_with_options(doc, &mut buf, opts)
                .map_err(anyhow::Error::new)?;
        }
        OutputFormat::Jsonl => {
            let jsonl = dq_core::by_name("jsonl").expect("jsonl format always registered");
            jsonl
                .write_with_options(doc, &mut buf, opts)
                .map_err(anyhow::Error::new)?;
        }
        OutputFormat::Hcl => {
            let f = dq_core::by_name("hcl").expect("hcl format registered in M5");
            f.write_with_options(doc, &mut buf, opts)
                .map_err(anyhow::Error::new)?;
        }
        OutputFormat::Ini => {
            // A `.properties` source stays one: it goes by the name `ini` too,
            // but its lines and its `\` mean something else.
            let f = if source_format == FormatTag::Properties {
                &dq_core::parsers::Properties
            } else {
                dq_core::by_name("ini").expect("ini format registered in M5")
            };
            f.write_with_options(doc, &mut buf, opts)
                .map_err(anyhow::Error::new)?;
        }
        OutputFormat::DotEnv => {
            let f = dq_core::by_name("dotenv").expect("dotenv format registered in M5");
            f.write_with_options(doc, &mut buf, opts)
                .map_err(anyhow::Error::new)?;
        }
        OutputFormat::Csv => {
            let f = dq_core::by_name("csv").expect("csv format registered in M5");
            f.write_with_options(doc, &mut buf, opts)
                .map_err(anyhow::Error::new)?;
        }
        OutputFormat::Tsv => {
            let f = dq_core::by_name("tsv").expect("tsv format registered in M5");
            f.write_with_options(doc, &mut buf, opts)
                .map_err(anyhow::Error::new)?;
        }
        OutputFormat::Xml => {
            // M11: XML write target. The XML writer demands a top-level
            // map containing exactly one element-shaped key — when the
            // source is JSON / YAML / TOML carrying an arbitrary tree,
            // the value must already be in that shape (i.e. the caller
            // has prepared a `{"root": [{"#text": "..."}]}` envelope).
            // Documents that don't fit this contract surface a
            // structured `Error::Format` from the writer, which the
            // exit-code mapper routes to GENERIC (exit 1).
            let f = dq_core::by_name("xml").expect("xml format registered in M11");
            f.write_with_options(doc, &mut buf, opts)
                .map_err(anyhow::Error::new)?;
        }
        OutputFormat::Markdown => {
            // M9: markdown convert target is only meaningful when the source
            // is also markdown. The `Markdown` writer's `original_bytes`
            // round-trip path requires a `Document` whose format tag is
            // `Markdown` and whose source bytes were produced by the markdown
            // parser; cross-format conversion (e.g. `-F json -F markdown`)
            // would have no source-text baseline.
            if doc.format() != FormatTag::Markdown {
                return Err(anyhow::Error::new(InvalidInput::new(
                    "convert to markdown is only supported when input is also markdown — \
                     pass `-F markdown` on the input or convert from a markdown source file",
                )));
            }
            let f = dq_core::by_name("markdown").expect("markdown format registered in M9");
            f.write_with_options(doc, &mut buf, opts)
                .map_err(anyhow::Error::new)?;
        }
        OutputFormat::Frontmatter => {
            // Frontmatter writer requires `Document::frontmatter_payload()`
            // to be `Some(...)`. When the source is already a frontmatter
            // document we hand it through unchanged; otherwise we wrap it in
            // a synthetic Frontmatter doc with an empty body so generic
            // documents can still be exported as a markdown file with YAML
            // frontmatter and no content. This is design Option A from the
            // M5 Stage 3 spec — chosen over erroring out so
            // `dq convert config.yaml -F frontmatter` round-trips through
            // `dq get out.md /...`.
            let f = dq_core::by_name("frontmatter").expect("frontmatter format registered in M5");
            let owned;
            let target_doc: &Document = if doc.format() == FormatTag::Frontmatter {
                doc
            } else {
                owned = synthesize_frontmatter_doc(doc);
                &owned
            };
            f.write_with_options(target_doc, &mut buf, opts)
                .map_err(anyhow::Error::new)?;
        }
        OutputFormat::Toon => {
            // The reporter checks the numbers on dq's value, so a refusal
            // names a number as dq holds it, then writes through
            // serde_json::Value — toon-format only accepts `serde::Serialize`.
            let stream;
            let v = match doc.values() {
                Some(values) => {
                    stream = dq_core::Value::Array(values.to_vec());
                    &stream
                }
                None => doc.value(),
            };
            ToonReporter.report_value(v, &mut buf)?;
        }
        OutputFormat::Console => {
            // Console is the default; for `convert` it produces a "what
            // does this look like" view rather than a parseable output. We
            // still route through ConsoleReporter so the rendering matches
            // every other command's console mode.
            let stream;
            let v = match doc.values() {
                Some(values) => {
                    stream = dq_core::Value::Array(values.to_vec());
                    &stream
                }
                None => doc.value(),
            };
            console.report_value(v, &mut buf)?;
        }
        OutputFormat::Sarif => {
            // M6 §5: SARIF is a diagnostic-only reporter (used by `validate`
            // and the future M8 lint engine). `convert` produces source-shape
            // documents, not diagnostics, so `-F sarif` makes no sense as a
            // convert target. Reject explicitly with InvalidInput so the
            // exit-code mapper produces 6.
            return Err(anyhow::Error::new(InvalidInput::new(
                "-F sarif is a diagnostic-only output format; not a valid `convert` target \
                 (use `dq validate -F sarif <file>` instead)",
            )));
        }
        OutputFormat::Junit => {
            // M8 §5: JUnit XML is a diagnostic-only reporter consumed by
            // GitLab CI / Jenkins. Same rejection discipline as SARIF.
            return Err(anyhow::Error::new(InvalidInput::new(
                "-F junit is a diagnostic-only output format; not a valid `convert` target \
                 (use `dq lint -F junit <files>` instead)",
            )));
        }
        OutputFormat::Tap => {
            // M8 §5: TAP 13 is a diagnostic-only reporter consumed by
            // `prove` / GitLab CI. Same rejection discipline as SARIF.
            return Err(anyhow::Error::new(InvalidInput::new(
                "-F tap is a diagnostic-only output format; not a valid `convert` target \
                 (use `dq lint -F tap <files>` instead)",
            )));
        }
    }
    // A same-format render copies the source bytes, byte order mark
    // included; converted output never carries one. XML is the exception:
    // its tree carries the BOM as `#xml.bom`, and the writer begins with it
    // only when that asks.
    if !matches!(output_format, OutputFormat::Xml) && buf.starts_with(UTF8_BOM) {
        buf.drain(..UTF8_BOM.len());
    }
    Ok(buf)
}

/// The UTF-8 byte order mark a source file may open with.
const UTF8_BOM: &[u8] = "\u{feff}".as_bytes();

/// Build a fresh Frontmatter [`Document`] that wraps `input_doc`'s value as
/// the YAML header with an empty body. Used when `convert -F frontmatter` is
/// asked to emit a non-frontmatter source document — without this wrapping,
/// the frontmatter writer would error out because `frontmatter_payload()` is
/// `None` for a JSON / YAML / TOML document.
///
/// Always synthesises a YAML header (`---\n…\n---\n`) regardless of the
/// source format. The body is empty (`Vec::new()`) so the output is exactly
/// `---\n<yaml>\n---\n` — round-trippable by `dq get` because the YAML
/// header carries the full value.
fn synthesize_frontmatter_doc(input_doc: &Document) -> Document {
    Document::frontmatter(input_doc.value().clone(), Vec::new(), FrontmatterKind::Yaml)
}

/// Emit a `tracing::warn!` line when the conversion drops what YAML has and
/// the value tree does not: comments, anchors, quote styles.
fn maybe_warn_lossy(input: &str, output: OutputFormat) {
    let target = match output {
        // Formats that can carry comments or are otherwise lossless w.r.t.
        // YAML's source-only metadata don't need a warning. SARIF / JUnit /
        // TAP are also listed here so the warning suppressor compiles — the
        // render path rejects those diagnostic-only formats for `convert`
        // before reaching this function.
        OutputFormat::Console
        | OutputFormat::Yaml
        | OutputFormat::Toon
        | OutputFormat::Jsonl
        | OutputFormat::Frontmatter
        | OutputFormat::Markdown
        | OutputFormat::Sarif
        | OutputFormat::Junit
        | OutputFormat::Tap => {
            return;
        }
        OutputFormat::Json => "JSON",
        OutputFormat::Toml => "TOML",
        OutputFormat::Hcl => "HCL",
        OutputFormat::Ini => "INI",
        OutputFormat::DotEnv => "dotenv",
        OutputFormat::Csv => "CSV",
        OutputFormat::Tsv => "TSV",
        OutputFormat::Xml => "XML",
    };
    if input == "yaml" {
        tracing::warn!(
            "conversion from {input} to {target} drops comments, anchors, and quote-style metadata",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::InvalidInput;
    use clap::Parser;
    use tempfile::NamedTempFile;

    // Returns a `TempPath` (not a `NamedTempFile`) so the underlying `File`
    // handle is released after writing. Required for Windows: production
    // atomic-write uses `MoveFileEx` which fails with `Access is denied` if
    // the target is still held open elsewhere in the same process.
    fn write_yaml(content: &str) -> tempfile::TempPath {
        let mut tmp = NamedTempFile::with_suffix(".yaml").unwrap();
        tmp.write_all(content.as_bytes()).unwrap();
        tmp.into_temp_path()
    }

    fn cli_no_flags(file: &str) -> Cli {
        Cli::try_parse_from(["dq", "convert", file]).expect("clap parse")
    }

    #[test]
    fn convert_yaml_to_json_emits_valid_json() {
        let tmp = write_yaml("server:\n  port: 8080\n  host: x\n");
        let path = camino::Utf8PathBuf::from_path_buf(tmp.to_path_buf()).unwrap();
        let cli = cli_no_flags(path.as_str());
        let args = ConvertArgs {
            file: path,
            keep_source: false,
            overwrite: false,
        };
        let opts = WriteOptions::default();
        let mut out: Vec<u8> = Vec::new();
        run(
            &cli,
            &args,
            None,
            OutputFormat::Json,
            ConsoleReporter::new(false),
            &opts,
            &mut out,
        )
        .unwrap();
        let s = String::from_utf8(out).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({"server":{"port":8080,"host":"x"}})
        );
    }

    #[test]
    fn convert_preserves_big_int_through_json() {
        let mut json_tmp = NamedTempFile::with_suffix(".json").unwrap();
        let big = "4722366482869645213696";
        let json_in = format!("{{\"id\":{big}}}");
        json_tmp.write_all(json_in.as_bytes()).unwrap();
        let path = camino::Utf8PathBuf::from_path_buf(json_tmp.path().to_path_buf()).unwrap();
        let cli = cli_no_flags(path.as_str());
        let args = ConvertArgs {
            file: path,
            keep_source: false,
            overwrite: false,
        };
        let opts = WriteOptions::default();
        let mut out: Vec<u8> = Vec::new();
        run(
            &cli,
            &args,
            None,
            OutputFormat::Json,
            ConsoleReporter::new(false),
            &opts,
            &mut out,
        )
        .unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(
            s.contains(big),
            "big int literal should survive convert: got {s:?}"
        );
    }

    #[test]
    fn convert_to_toon_renders_toon_output() {
        let tmp = write_yaml("name: alice\n");
        let path = camino::Utf8PathBuf::from_path_buf(tmp.to_path_buf()).unwrap();
        let cli = cli_no_flags(path.as_str());
        let args = ConvertArgs {
            file: path,
            keep_source: false,
            overwrite: false,
        };
        let opts = WriteOptions::default();
        let mut out: Vec<u8> = Vec::new();
        run(
            &cli,
            &args,
            None,
            OutputFormat::Toon,
            ConsoleReporter::new(false),
            &opts,
            &mut out,
        )
        .unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("name"), "toon output should mention key: {s:?}");
    }

    #[test]
    fn convert_to_console_writes_through_the_reporter_given() {
        // The colour, and how a document that is a string is written, are
        // the caller's to decide.
        let tmp = write_yaml("name: alice\n");
        let path = camino::Utf8PathBuf::from_path_buf(tmp.to_path_buf()).unwrap();
        let cli = cli_no_flags(path.as_str());
        let args = ConvertArgs {
            file: path,
            keep_source: false,
            overwrite: false,
        };
        let opts = WriteOptions::default();
        let mut out: Vec<u8> = Vec::new();
        run(
            &cli,
            &args,
            None,
            OutputFormat::Console,
            ConsoleReporter::new(false),
            &opts,
            &mut out,
        )
        .unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(!s.contains("\x1b["), "expected no ANSI escapes: {s:?}");

        let doc = dq_core::by_name("json").unwrap().parse(br#""a\nb\r""#);
        let doc = doc.unwrap();
        let terminal = ConsoleReporter::new(false);
        for (console, want) in [
            (terminal, "a\nb\\x0d\n"),
            (terminal.with_exact_strings(true), "a\nb\r\n"),
        ] {
            let bytes = render_to_format(&doc, OutputFormat::Console, console, &opts).unwrap();
            assert_eq!(String::from_utf8(bytes).unwrap(), want);
        }
    }

    #[test]
    fn convert_rejects_in_place_with_console_output() {
        // M3 §8: `convert -i` accepts `-i + -F`, but Console output has no
        // canonical extension to write to. The convert handler must reject
        // this combination before any I/O happens. (Pre-M3 this test
        // asserted that `-i` itself was rejected; that assertion has
        // moved — `-i` is now accepted with a non-Console format.)
        let cli = Cli::try_parse_from(["dq", "-i", "convert", "/nope.yaml"]).unwrap();
        let args = ConvertArgs {
            file: camino::Utf8PathBuf::from("/nope.yaml"),
            keep_source: false,
            overwrite: false,
        };
        let opts = WriteOptions::default();
        let mut out: Vec<u8> = Vec::new();
        let err = run(
            &cli,
            &args,
            None,
            OutputFormat::Console,
            ConsoleReporter::new(false),
            &opts,
            &mut out,
        )
        .unwrap_err();
        assert!(err.downcast_ref::<InvalidInput>().is_some());
    }

    #[test]
    fn compute_target_path_swaps_extension_for_known_format() {
        let target = compute_target_path(
            camino::Utf8Path::new("/tmp/deploy.yaml"),
            OutputFormat::Json,
        )
        .unwrap();
        assert_eq!(target, camino::Utf8PathBuf::from("/tmp/deploy.json"));
    }

    #[test]
    fn compute_target_path_rejects_console_output() {
        let err = compute_target_path(
            camino::Utf8Path::new("/tmp/deploy.yaml"),
            OutputFormat::Console,
        )
        .unwrap_err();
        assert!(err.downcast_ref::<InvalidInput>().is_some());
    }

    // ---- M5 Stage 3 sanity tests for the new write-target formats. -----
    //
    // These are minimal round-trips through `render_to_format`: they prove
    // the dispatcher arm is wired to `dq_core::by_name(...)` correctly. The
    // comprehensive byte-level tests for each format land in Stage 4.

    #[test]
    fn end_with_one_line_break_keeps_exactly_one() {
        for (input, want) in [
            (&b"{}"[..], &b"{}\n"[..]),
            (b"{}\n", b"{}\n"),
            (b"{}\n\n", b"{}\n"),
            (b"{} \t\n \n", b"{}\n"),
            (b"{}\r\n", b"{}\r\n"),
            (b"{}\r\n\r\n", b"{}\r\n"),
        ] {
            let mut buf = input.to_vec();
            end_with_one_line_break(&mut buf);
            assert_eq!(buf, want, "{:?}", String::from_utf8_lossy(input));
        }
    }

    /// `-F ini` keeps the escapes of a `.properties` source, as another key
    /// would stand there without them; any other source has none.
    #[test]
    fn render_to_format_writes_ini_in_the_dialect_of_a_properties_source() {
        for (source, want) in [
            (FormatTag::Properties, "k=a\\nb=c\n"),
            (FormatTag::Ini, "k=a\n    b=c\n"),
            (FormatTag::Json, "k=a\n    b=c\n"),
        ] {
            let value = serde_json::json!({"": {"k": "a\nb=c"}});
            let doc = Document::value_only(dq_core::Value::from_serde_json(&value), source);
            let console = ConsoleReporter::new(false);
            let bytes =
                render_to_format(&doc, OutputFormat::Ini, console, &WriteOptions::default())
                    .unwrap();
            assert_eq!(String::from_utf8_lossy(&bytes), want, "{source:?}");
        }
    }

    #[test]
    fn render_to_format_emits_hcl_for_a_simple_map() {
        // HCL is registered in the M5 parsers::registry(); a flat
        // string-keyed map is the simplest shape its writer accepts.
        let tmp = write_yaml("region: eu-west-1\nzone: a\n");
        let path = camino::Utf8PathBuf::from_path_buf(tmp.to_path_buf()).unwrap();
        let (_fmt, doc) =
            super::super::io_helpers::load_document_with_path(&path, None, Default::default())
                .unwrap();
        let opts = WriteOptions::default();
        let bytes =
            render_to_format(&doc, OutputFormat::Hcl, ConsoleReporter::new(false), &opts).unwrap();
        let s = String::from_utf8(bytes).expect("hcl output must be utf-8");
        assert!(
            s.contains("region"),
            "hcl render should mention the key: got {s:?}"
        );
    }

    #[test]
    fn render_to_format_emits_csv_for_an_array_of_maps() {
        // CSV's writer requires Array<Map<String, scalar>>. We build the
        // input through YAML to avoid hand-rolling a Document — the YAML
        // parser produces the right shape.
        let tmp = write_yaml("- name: alice\n  age: 30\n- name: bob\n  age: 25\n");
        let path = camino::Utf8PathBuf::from_path_buf(tmp.to_path_buf()).unwrap();
        let (_fmt, doc) =
            super::super::io_helpers::load_document_with_path(&path, None, Default::default())
                .unwrap();
        let opts = WriteOptions::default();
        let bytes =
            render_to_format(&doc, OutputFormat::Csv, ConsoleReporter::new(false), &opts).unwrap();
        let s = String::from_utf8(bytes).expect("csv output must be utf-8");
        assert!(
            s.contains("name"),
            "csv header row should include 'name': got {s:?}"
        );
        assert!(
            s.contains("alice"),
            "csv body should include 'alice': got {s:?}"
        );
    }

    #[test]
    fn render_to_format_emits_frontmatter_with_synthesised_body_for_yaml_source() {
        // Option A from the M5 Stage 3 spec: when the source is a plain YAML
        // (or other non-frontmatter) document, the frontmatter target wraps
        // it in a `---\n…\n---\n` block with an empty body. This proves
        // `synthesize_frontmatter_doc` is wired up — the writer would
        // otherwise return Error::Format("document is not a frontmatter
        // document").
        let tmp = write_yaml("title: hello\nauthor: alice\n");
        let path = camino::Utf8PathBuf::from_path_buf(tmp.to_path_buf()).unwrap();
        let (_fmt, doc) =
            super::super::io_helpers::load_document_with_path(&path, None, Default::default())
                .unwrap();
        let opts = WriteOptions::default();
        let bytes = render_to_format(
            &doc,
            OutputFormat::Frontmatter,
            ConsoleReporter::new(false),
            &opts,
        )
        .unwrap();
        let s = String::from_utf8(bytes).expect("frontmatter output must be utf-8");
        assert!(
            s.starts_with("---"),
            "frontmatter output should start with `---`: got {s:?}"
        );
        assert!(
            s.contains("title"),
            "frontmatter output should preserve the value: got {s:?}"
        );
    }

    #[test]
    fn a_write_error_says_what_was_converted_before() {
        let err = |converted, total| {
            let source = std::io::Error::new(std::io::ErrorKind::AlreadyExists, "cause");
            let path = Utf8PathBuf::from("b.json");
            let err = dq_core::Error::WriteIo { path, source };
            let err = after_converting(converted, total, err);
            assert_eq!(err.kind_name(), "write_io");
            err.to_string()
        };
        assert_eq!(err(0, 3), "I/O error writing 'b.json': cause");
        assert_eq!(err(1, 1), "I/O error writing 'b.json': cause");
        assert_eq!(
            err(1, 3),
            "I/O error writing 'b.json': cause; already converted: 1 of 3"
        );
    }

    /// Between the read of the source and the write of the target, or the
    /// removal of the source, the source becomes another file.
    #[cfg(unix)]
    #[test]
    fn a_conversion_is_bound_to_the_file_that_was_read() {
        use std::fs;
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let [source, target, victim] = ["a.yaml", "a.json", "victim"].map(|n| root.join(n));
        fs::write(&source, "a: 1\n").unwrap();
        fs::write(&victim, "victim\n").unwrap();
        const CHANGED: &str =
            "it changed while dq was running: it is not the file that was read any more";
        // Neither is the target written, nor the source removed.
        let assert_refused = |original: &Original| {
            let written =
                atomic_write::write_like(&target, b"new", IfExists::BackUp, &source, original);
            let removed = remove_source(&source, original, &target);
            for (result, cause) in [
                (written, CHANGED.to_owned()),
                (
                    removed,
                    format!("it was converted to '{target}', but could not be removed: {CHANGED}"),
                ),
            ] {
                assert_eq!(
                    result.expect_err("must fail").to_string(),
                    format!("I/O error writing '{source}': {cause}")
                );
            }
            assert!(!target.exists());
        };
        let (_, original) = atomic_write::read(&source).unwrap();
        fs::rename(&source, root.join("moved")).unwrap();
        for to in ["victim", "moved"] {
            symlink(to, &source).unwrap();

            assert_refused(&original);

            assert_eq!(fs::read_link(&source).unwrap(), Utf8Path::new(to));
            fs::remove_file(&source).unwrap();
        }
        assert_eq!(fs::read_to_string(&victim).unwrap(), "victim\n");

        // The file that was read, back in its place, but rewritten.
        fs::rename(root.join("moved"), &source).unwrap();
        for content in ["a: 2, now\n", "a: 1\n"] {
            fs::write(&source, content).unwrap();
            let modified = fs::File::options().write(true).open(&source).unwrap();
            modified
                .set_modified(std::time::SystemTime::UNIX_EPOCH)
                .unwrap();

            assert_refused(&original);

            assert_eq!(fs::read_to_string(&source).unwrap(), content);
        }
        let (_, original) = atomic_write::read(&source).unwrap();
        remove_source(&source, &original, &target).expect("the file that was read");
        assert!(!source.exists());
    }
}
