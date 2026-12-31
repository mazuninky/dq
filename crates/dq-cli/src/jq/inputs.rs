//! The inputs of a program: what is in the files, one value after another.
//!
//! JSON is read as it comes, a piece at a time. A file of another format, by
//! its name, is read whole by the parser dq has for it, and each of its
//! documents is an input.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use camino::Utf8Path;
use dq_core::Format;
use dq_core::template_guard::{TemplateMode, guarded_parse};
use dq_transform::compat::{Mode, Reader, Source, Val, events, parse_all, string, value};

use super::args::Options;
use super::output::{Console, reason};
use crate::commands::io_helpers::name_source;
use crate::output::console::escape_control;

/// An input that is none.
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum InputError {
    /// Text that is not JSON.
    #[error("{0}")]
    Json(String),
    /// A file its own format does not take.
    #[error("{0}")]
    Other(String),
}

/// A file that cannot be read.
#[derive(Debug, PartialEq, thiserror::Error)]
#[error("Could not open {}: {reason}", .path.to_string_lossy())]
pub struct Unreadable {
    path: OsString,
    reason: String,
}

/// All of a file.
///
/// # Errors
///
/// When it cannot be opened or read.
pub fn read_file(path: &OsStr) -> Result<Vec<u8>, Unreadable> {
    let failed = |reason| Unreadable {
        path: path.to_owned(),
        reason,
    };
    if Path::new(path).is_dir() {
        return Err(failed("It's a directory".to_owned()));
    }
    std::fs::read(path).map_err(|e| failed(reason(&e)))
}

/// The values in a file, as an array.
///
/// # Errors
///
/// When it cannot be read, or something else is in it.
pub fn read_values(path: &OsStr) -> Result<Val, String> {
    let text = read_file(path).map_err(|e| e.to_string())?;
    match other_format(path) {
        Some(format) => {
            let documents = parse_other(path, format, &text).map_err(|e| e.to_string())?;
            Ok(documents.into_iter().collect())
        }
        None => parse_all(&text),
    }
}

/// The format of a file whose name says that it is not JSON.
fn other_format(path: &OsStr) -> Option<&'static dyn Format> {
    let format = dq_core::detect(Utf8Path::new(path.to_str()?))?;
    (!matches!(format.name(), "json" | "jsonl")).then_some(format)
}

/// The documents in `text`.
fn parse_other(
    path: &OsStr,
    format: &'static dyn Format,
    text: &[u8],
) -> Result<Vec<Val>, InputError> {
    let parsed = guarded_parse(text, TemplateMode::Guard, |text| format.parse(text));
    let document = parsed.map_err(|e| {
        // The hint names options that are none of jq's.
        if let dq_core::Error::TemplatedFile { line, snippet, .. } = &e {
            return refusal(&format!(
                "{} contains template syntax (line {line}): {snippet}",
                path.to_string_lossy()
            ));
        }
        let e = name_source(e, Utf8Path::new(path.to_str().unwrap_or_default()));
        let place = match &e {
            dq_core::Error::Parse { line, col, .. } if *line > 0 => {
                format!(" at line {line}, column {col}")
            }
            _ => String::new(),
        };
        refusal(&format!("{e}{place}"))
    })?;
    Ok(match document.values() {
        // YAML without any document is an empty one.
        Some([]) => vec![Val::Null],
        Some(documents) => documents.iter().map(value).collect(),
        None => vec![value(document.value())],
    })
}

/// A message of dq's own. It quotes the file, which must not steer a
/// terminal.
fn refusal(message: &str) -> InputError {
    InputError::Other(escape_control(message).into_owned())
}

/// The text that is read at the moment.
enum Text {
    Stdin,
    File(File),
    /// One that could not be opened or was read to its end.
    Nothing,
}

/// The files, one after another.
struct Files<'a> {
    names: std::vec::IntoIter<OsString>,
    stdin: &'a mut (dyn Read + Send),
    console: &'a Console<'a>,
    /// Whether the text of every file is wanted, and not its values.
    raw: bool,
    current: Text,
    /// The name of the current file, as a message has it.
    name: Option<String>,
    failures: usize,
    /// The next file, when it is not JSON.
    other: Option<(OsString, &'static dyn Format)>,
}

impl Files<'_> {
    fn open(&mut self, path: OsString) {
        let name = path.to_string_lossy().into_owned();
        if name == "-" {
            self.current = Text::Stdin;
            self.name = Some("<stdin>".to_owned());
            return;
        }
        match File::open(&path) {
            Ok(file) => self.current = Text::File(file),
            Err(e) => {
                self.current = Text::Nothing;
                self.fail(&format!("Could not open file {name}: {}", reason(&e)));
            }
        }
        self.name = Some(name);
    }

    fn fail(&mut self, message: &str) {
        self.failures += 1;
        self.console
            .say(format!("jq: error: {message}\n").as_bytes());
    }
}

impl Source for Files<'_> {
    fn read(&mut self, buf: &mut [u8]) -> usize {
        loop {
            let result = match &mut self.current {
                Text::Stdin => self.stdin.read(buf),
                Text::File(file) => file.read(buf),
                Text::Nothing => return 0,
            };
            match result {
                Ok(n) => return n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.current = Text::Nothing;
                    self.fail(&reason(&e));
                    return 0;
                }
            }
        }
    }

    fn advance(&mut self) -> bool {
        if self.other.is_some() {
            return false;
        }
        let Some(path) = self.names.next() else {
            return false;
        };
        if !self.raw
            && let Some(format) = other_format(&path)
        {
            self.other = Some((path, format));
            return false;
        }
        self.open(path);
        true
    }

    fn pauses(&self) -> bool {
        self.other.is_some()
    }
}

/// The inputs, as `input` and the main loop take them.
pub struct Inputs<'a> {
    reader: Reader<Files<'a>>,
    raw: bool,
    stream: bool,
    /// With `-s`: what was read so far, until it is given out.
    slurped: Option<Slurped>,
    /// Documents of the last file of another format, and its lines.
    documents: VecDeque<Val>,
    lines: Option<u64>,
}

enum Slurped {
    Text,
    Values(Vec<Val>),
}

impl<'a> Inputs<'a> {
    /// The inputs `options` name, stdin if they name none.
    pub fn new(
        options: &Options,
        stdin: &'a mut (dyn Read + Send),
        console: &'a Console<'a>,
    ) -> Self {
        let mut names = options.files.clone();
        if names.is_empty() {
            names.push("-".into());
        }
        let files = Files {
            names: names.into_iter(),
            stdin,
            console,
            raw: options.raw_input,
            current: Text::Nothing,
            name: None,
            failures: 0,
            other: None,
        };
        let mode = Mode {
            stream: options.stream,
            stream_errors: options.stream_errors,
            seq: options.seq,
        };
        let slurped = match options.raw_input {
            true => Slurped::Text,
            false => Slurped::Values(Vec::new()),
        };
        Self {
            reader: Reader::new(files, mode),
            raw: options.raw_input,
            stream: options.stream,
            slurped: options.slurp.then_some(slurped),
            documents: VecDeque::new(),
            lines: None,
        }
    }

    /// The next input, `None` after the last one.
    pub fn next(&mut self) -> Option<Result<Val, InputError>> {
        match self.slurped {
            None => self.next_one(),
            Some(Slurped::Text) => {
                self.slurped = None;
                Some(Ok(self.reader.rest()))
            }
            Some(Slurped::Values(_)) => loop {
                match (self.next_one(), &mut self.slurped) {
                    (Some(Ok(v)), Some(Slurped::Values(values))) => values.push(v),
                    (None, slurped) => {
                        let Some(Slurped::Values(values)) = slurped.take() else {
                            return None;
                        };
                        return Some(Ok(values.into_iter().collect()));
                    }
                    (other, _) => return other,
                }
            },
        }
    }

    fn next_one(&mut self) -> Option<Result<Val, InputError>> {
        if self.raw {
            return self.reader.next_line().map(Ok);
        }
        loop {
            if let Some(v) = self.documents.pop_front() {
                return Some(Ok(v));
            }
            if let Some(v) = self.reader.next_value() {
                self.lines = None;
                return Some(v.map_err(InputError::Json));
            }
            // The end, or a file that is not for this reader.
            let (path, format) = self.reader.source_mut().other.take()?;
            if let Err(e) = self.read_other(path, format) {
                self.reader.resume();
                return Some(Err(e));
            }
            self.reader.resume();
        }
    }

    fn read_other(
        &mut self,
        path: OsString,
        format: &'static dyn Format,
    ) -> Result<(), InputError> {
        let files = self.reader.source_mut();
        files.open(path.clone());
        let mut text = Vec::new();
        let read = match std::mem::replace(&mut files.current, Text::Nothing) {
            Text::File(mut file) => file.read_to_end(&mut text),
            Text::Stdin | Text::Nothing => Ok(0),
        };
        if let Err(e) = read {
            files.fail(&reason(&e));
            text.clear();
        }
        self.lines = Some(text.iter().filter(|&&c| c == b'\n').count() as u64);
        if files.failures > 0 && text.is_empty() {
            return Ok(());
        }
        let documents = parse_other(&path, format, &text)?;
        self.documents = if self.stream {
            documents.into_iter().flat_map(events).collect()
        } else {
            documents.into()
        };
        Ok(())
    }

    /// How many files could not be read.
    pub fn failures(&self) -> usize {
        self.reader.source().failures
    }

    /// The name of the file the last input came from.
    pub fn file_name(&self) -> Option<String> {
        self.reader.source().name.clone()
    }

    /// How many lines of it were read.
    pub fn line_number(&mut self) -> u64 {
        match self.lines {
            Some(lines) => lines,
            None => self.reader.line_number(),
        }
    }

    /// Where the last input was, as an error says it.
    pub fn position(&mut self) -> String {
        match self.file_name() {
            Some(name) => format!("{name}:{}", self.line_number()),
            None => "<unknown>".to_owned(),
        }
    }
}

/// The text of a file, as a string.
///
/// # Errors
///
/// When it cannot be read.
pub fn read_text(path: &OsStr) -> Result<Val, Unreadable> {
    read_file(path).map(|text| string(&text))
}

#[cfg(test)]
mod tests {
    use dq_transform::compat::to_json;
    use tempfile::TempDir;

    use super::*;

    /// Writes `files`, reads them in this order, `-` with `stdin`, and gives
    /// the inputs and what was said.
    fn inputs(options: &mut Options, files: &[(&str, &str)], mut stdin: &[u8]) -> (String, String) {
        let dir = TempDir::new().unwrap();
        for (name, text) in files {
            let path = dir.path().join(name);
            if *text != "missing" {
                std::fs::write(&path, text).unwrap();
            }
            options.files.push(path.into());
        }
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let mut out = Vec::new();
        {
            let console = Console::new(&mut stdout, &mut stderr, &Options::default(), None, false);
            let mut inputs = Inputs::new(options, &mut stdin, &console);
            while let Some(input) = inputs.next() {
                out.push(match input {
                    Ok(v) => String::from_utf8(to_json(&v)).unwrap(),
                    Err(InputError::Json(e)) => format!("json: {e}"),
                    Err(InputError::Other(e)) => format!("other: {e}"),
                });
            }
            out.push(format!("{} failed", inputs.failures()));
        }
        let root = format!("{}{}", dir.path().display(), std::path::MAIN_SEPARATOR);
        let clean = |text: &str| text.replace(&root, "");
        let out = clean(&out.join(" "));
        (out, clean(&String::from_utf8(stderr).unwrap()))
    }

    #[test]
    fn files_of_all_formats_follow_one_another() {
        let files = [
            ("a.json", "1 [2]"),
            ("b.yaml", "x: 1.0\n---\n- 2\n"),
            ("c", "3"),
            ("d.toml", "y = 4\n"),
        ];
        let mut options = Options::default();
        let (out, _) = inputs(&mut options, &files, b"");
        assert_eq!(out, r#"1 [2] {"x":1.0} [2] 3 {"y":4} 0 failed"#);

        let mut options = Options {
            slurp: true,
            ..Options::default()
        };
        let (out, _) = inputs(&mut options, &files, b"");
        assert_eq!(out, r#"[1,[2],{"x":1.0},[2],3,{"y":4}] 0 failed"#);

        let mut options = Options {
            raw_input: true,
            ..Options::default()
        };
        let (out, _) = inputs(&mut options, &files[1..2], b"");
        assert_eq!(out, r#""x: 1.0" "---" "- 2" 0 failed"#);
    }

    #[test]
    fn events_of_all_formats() {
        let mut options = Options {
            stream: true,
            ..Options::default()
        };
        let files = [("a.json", "[1]"), ("b.yaml", "x: 2\n")];
        let (out, _) = inputs(&mut options, &files, b"");
        assert_eq!(out, r#"[[0],1] [[0]] [["x"],2] [["x"]] 0 failed"#);
    }

    #[test]
    fn stdin_is_read_when_no_file_is_named() {
        let (out, _) = inputs(&mut Options::default(), &[], b"1 2");
        assert_eq!(out, "1 2 0 failed");
        let mut options = Options {
            raw_input: true,
            slurp: true,
            ..Options::default()
        };
        assert_eq!(inputs(&mut options, &[], b"1\n2").0, "\"1\\n2\" 0 failed");
    }

    #[test]
    fn what_cannot_be_read() {
        let files = [
            ("a.json", "1"),
            ("b.json", "missing"),
            ("c.yaml", "missing"),
            ("d.json", "2"),
        ];
        let (out, said) = inputs(&mut Options::default(), &files, b"");
        assert_eq!(out, "1 2 2 failed");
        let lines: Vec<_> = said.lines().collect();
        assert_eq!(lines.len(), 2, "{said}");
        assert!(lines[0].starts_with("jq: error: Could not open file b.json: "));
        assert!(lines[1].starts_with("jq: error: Could not open file c.yaml: "));
    }

    #[test]
    fn what_does_not_parse() {
        let (out, _) = inputs(&mut Options::default(), &[], b"1 }");
        assert!(out.starts_with("1 json: Unmatched '}' at line 1, column 3"));
        let files = [("a.yaml", "a: [1\nb: 2\n"), ("b.json", "1")];
        let (out, _) = inputs(&mut Options::default(), &files, b"");
        assert!(out.starts_with("other: parse error in a.yaml: "), "{out}");
        assert!(out.ends_with(" 1 0 failed"), "{out}");
    }

    #[test]
    fn values_for_variables() {
        let dir = TempDir::new().unwrap();
        let write = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            path.into_os_string()
        };
        let json = |path: &OsStr| read_values(path).map(|v| to_json(&v));
        assert_eq!(json(&write("a", "1 2")), Ok(b"[1,2]".to_vec()));
        assert_eq!(
            json(&write("a.yaml", "x: 1\n")),
            Ok(b"[{\"x\":1}]".to_vec())
        );
        assert!(
            json(&write("b", "{"))
                .unwrap_err()
                .starts_with("Unfinished")
        );
        let error = read_text(dir.path().as_os_str()).unwrap_err();
        assert!(error.to_string().ends_with(": It's a directory"), "{error}");
    }
}
