//! The command line, read as jq reads it.
//!
//! jq takes options before, between and after the program and the files, joins
//! short ones (`-rc`), and lets `--args` change what the words behind it are.
//! clap has other rules, so it is not asked.

use std::ffi::{OsStr, OsString};

use dq_transform::compat::{Indent, Val, parse};

/// What a command line asks for.
#[derive(Debug)]
pub enum Call {
    /// Run a program.
    Run(Box<Options>),
    /// Print the help.
    Help,
    /// Print the version.
    Version,
    /// Print how the binary was built.
    BuildConfiguration,
}

/// Everything a run is told.
#[derive(Debug, Default)]
pub struct Options {
    /// The program, or with `from_file` the file it is in.
    pub program: Option<OsString>,
    /// `-f`.
    pub from_file: bool,
    /// The input files.
    pub files: Vec<OsString>,
    /// `$ARGS.positional`.
    pub positional: Vec<Val>,
    /// `$ARGS.named`, in order; every name once.
    pub named: Vec<(String, Val)>,
    /// `-L`; `None` when it was not given.
    pub library: Option<Vec<OsString>>,
    /// `-n`.
    pub null_input: bool,
    /// `-R`.
    pub raw_input: bool,
    /// `-s`.
    pub slurp: bool,
    /// `--stream`.
    pub stream: bool,
    /// `--stream-errors`.
    pub stream_errors: bool,
    /// `--seq`.
    pub seq: bool,
    /// `-r`: strings are printed as they are.
    pub raw: bool,
    /// What follows each output.
    pub end: End,
    /// `-a`.
    pub ascii: bool,
    /// `-S`.
    pub sort_keys: bool,
    /// `-C`.
    pub color: bool,
    /// `-M`, which wins over `-C`.
    pub monochrome: bool,
    /// The last one of `-c`, `--tab` and `--indent`.
    pub indent: Option<Indent>,
    /// `--unbuffered`.
    pub unbuffered: bool,
    /// `-e`.
    pub exit_status: bool,
}

/// What follows an output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum End {
    /// A line break.
    #[default]
    Line,
    /// Nothing (`-j`).
    Nothing,
    /// A NUL (`--raw-output0`).
    Nul,
}

/// Where the files come from that `--rawfile` and `--slurpfile` name. They are
/// read with the word that names them: of two mistakes the first one is told.
pub trait Files {
    /// The text of a file.
    ///
    /// # Errors
    ///
    /// When it cannot be read, in the words for it.
    fn text(&self, path: &OsStr) -> Result<Val, String>;

    /// An array of the values in a file.
    ///
    /// # Errors
    ///
    /// The same, and when something else is in it.
    fn values(&self, path: &OsStr) -> Result<Val, String>;
}

/// A command line jq does not take.
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum UsageError {
    /// An option nobody knows, with its dashes.
    #[error("jq: Unknown option {0}")]
    UnknownOption(String),
    /// `--indent` at the end.
    #[error("jq: --indent takes one parameter")]
    IndentMissing,
    /// `--indent` with something else than a number it takes.
    #[error("jq: --indent takes a number between -1 and 7")]
    IndentRange,
    /// `-L` at the end.
    #[error("-L takes a parameter: (e.g. -L /search/path or -L/search/path)")]
    LibraryMissing,
    /// `--arg` and the like with less than a name and a value.
    #[error("jq: --{option} takes two parameters (e.g. --{option} varname {what})")]
    NamedMissing {
        /// The option.
        option: &'static str,
        /// What its second parameter is.
        what: &'static str,
    },
    /// `--argjson` or `--jsonargs` with something that is not one value.
    #[error("jq: invalid JSON text passed to --{0}")]
    InvalidJson(&'static str),
    /// `--slurpfile` or `--rawfile` with a file that gives no value.
    #[error("jq: Bad JSON in --{option} {name} {path}: {reason}")]
    BadFile {
        /// The option.
        option: &'static str,
        /// The variable.
        name: String,
        /// The file.
        path: String,
        /// What is wrong with it.
        reason: String,
    },
}

/// What the words that are no options are, once there is a program.
#[derive(Clone, Copy)]
enum Words {
    Files,
    Strings,
    Json,
}

/// The long name of a short option.
fn long_name(short: char) -> Option<&'static str> {
    Some(match short {
        's' => "slurp",
        'r' => "raw-output",
        'j' => "join-output",
        'c' => "compact-output",
        'C' => "color-output",
        'M' => "monochrome-output",
        'a' => "ascii-output",
        'S' => "sort-keys",
        'R' => "raw-input",
        'n' => "null-input",
        'f' => "from-file",
        'L' => "library-path",
        'b' => "binary",
        'e' => "exit-status",
        'h' => "help",
        'V' => "version",
        _ => return None,
    })
}

/// Whether jq takes a word for options.
pub fn is_option(word: &str) -> bool {
    let mut chars = word.chars();
    chars.next() == Some('-')
        && chars
            .next()
            .is_some_and(|c| c == '-' || c.is_ascii_alphabetic())
}

/// The text of a word, whatever is not UTF-8 in it replaced as in an input.
pub fn text(word: &OsStr) -> String {
    dq_transform::compat::text(word.as_encoded_bytes())
}

/// Whether jq has the option `word`, given with its dashes, or `--`.
pub fn is_known(word: &str) -> bool {
    // An option without its words names no file, so none is read.
    let call = read([word.into()], &super::Disk);
    !matches!(call, Err(UsageError::UnknownOption(_)))
}

/// Reads the words behind `jq`.
///
/// # Errors
///
/// For what jq refuses, at the first word it refuses. A request for the help
/// or the version before that one is answered.
pub fn read(
    words: impl IntoIterator<Item = OsString>,
    files: &dyn Files,
) -> Result<Call, UsageError> {
    let mut parser = ArgParser {
        words: words.into_iter().collect::<Vec<_>>().into_iter(),
        options: Options::default(),
        kind: Words::Files,
        files,
    };
    let mut only_words = false;
    while let Some(word) = parser.words.next() {
        let lossy = text(&word);
        if only_words || !is_option(&lossy) {
            parser.word(word)?;
        } else if lossy == "--" {
            only_words = true;
        } else if let Some(name) = lossy.strip_prefix("--") {
            if let Some(call) = parser.option(name, None)? {
                return Ok(call);
            }
        } else {
            let mut rest = &lossy[1..];
            while let Some(c) = rest.chars().next() {
                rest = &rest[c.len_utf8()..];
                let Some(name) = long_name(c) else {
                    return Err(UsageError::UnknownOption(format!("-{c}")));
                };
                // What is joined to `-L` is its directory.
                let joined = (c == 'L' && !rest.is_empty()).then(|| std::mem::take(&mut rest));
                if let Some(call) = parser.option(name, joined)? {
                    return Ok(call);
                }
            }
        }
    }
    Ok(Call::Run(Box::new(parser.options)))
}

struct ArgParser<'f> {
    words: std::vec::IntoIter<OsString>,
    options: Options,
    kind: Words,
    files: &'f dyn Files,
}

impl ArgParser<'_> {
    /// A word that is no option.
    fn word(&mut self, word: OsString) -> Result<(), UsageError> {
        if self.options.program.is_none() {
            self.options.program = Some(word);
            return Ok(());
        }
        match self.kind {
            Words::Files => self.options.files.push(word),
            Words::Strings => self.options.positional.push(Val::from(text(&word))),
            Words::Json => {
                let v = parse(text(&word).as_bytes());
                let v = v.map_err(|_| UsageError::InvalidJson("jsonargs"))?;
                self.options.positional.push(v);
            }
        }
        Ok(())
    }

    /// The option `name`; a call when it ends the command line.
    fn option(&mut self, name: &str, joined: Option<&str>) -> Result<Option<Call>, UsageError> {
        let options = &mut self.options;
        match name {
            "slurp" => options.slurp = true,
            "raw-output" => options.raw = true,
            "raw-output0" => (options.raw, options.end) = (true, End::Nul),
            "join-output" => {
                options.raw = true;
                if options.end == End::Line {
                    options.end = End::Nothing;
                }
            }
            "compact-output" => options.indent = Some(Indent::Compact),
            "color-output" => options.color = true,
            "monochrome-output" => options.monochrome = true,
            "ascii-output" => options.ascii = true,
            "unbuffered" => options.unbuffered = true,
            "sort-keys" => options.sort_keys = true,
            "raw-input" => options.raw_input = true,
            "null-input" => options.null_input = true,
            "from-file" => options.from_file = true,
            "library-path" => {
                let dir = joined.map(OsString::from).or_else(|| self.words.next());
                let dir = dir.ok_or(UsageError::LibraryMissing)?;
                options.library.get_or_insert_default().push(dir);
            }
            // Text and bytes are the same everywhere here.
            "binary" => {}
            "tab" => options.indent = Some(Indent::Tab),
            "indent" => {
                let n = self.words.next().ok_or(UsageError::IndentMissing)?;
                options.indent = Some(match text(&n).parse() {
                    Ok(n @ 0..=7) => Indent::Spaces(n as usize),
                    Ok(-1) => Indent::Tab,
                    Ok::<i64, _>(_) | Err(_) => return Err(UsageError::IndentRange),
                });
            }
            "seq" => options.seq = true,
            "stream" => options.stream = true,
            "stream-errors" => (options.stream, options.stream_errors) = (true, true),
            "exit-status" => options.exit_status = true,
            "args" => self.kind = Words::Strings,
            "jsonargs" => self.kind = Words::Json,
            "arg" => self.named("arg", "value", |_, v| Ok(Val::from(text(&v))))?,
            "argjson" => self.named("argjson", "text", |_, v| {
                let v = parse(text(&v).as_bytes());
                v.map_err(|_| UsageError::InvalidJson("argjson"))
            })?,
            "slurpfile" => {
                let files = self.files;
                self.named("slurpfile", "filename", |name, path| {
                    let bad = |reason| bad_file("slurpfile", name, &path, reason);
                    files.values(&path).map_err(bad)
                })?;
            }
            "rawfile" => {
                let files = self.files;
                self.named("rawfile", "filename", |name, path| {
                    let bad = |reason| bad_file("rawfile", name, &path, reason);
                    files.text(&path).map_err(bad)
                })?;
            }
            "help" => return Ok(Some(Call::Help)),
            "version" => return Ok(Some(Call::Version)),
            "build-configuration" => return Ok(Some(Call::BuildConfiguration)),
            _ => return Err(UsageError::UnknownOption(format!("--{name}"))),
        }
        Ok(None)
    }

    /// A name and what it stands for. The first of two with one name counts;
    /// the second one is not even looked at.
    fn named(
        &mut self,
        option: &'static str,
        what: &'static str,
        read: impl FnOnce(&str, OsString) -> Result<Val, UsageError>,
    ) -> Result<(), UsageError> {
        let (Some(name), Some(v)) = (self.words.next(), self.words.next()) else {
            return Err(UsageError::NamedMissing { option, what });
        };
        let name = text(&name);
        if !self.options.named.iter().any(|(known, _)| *known == name) {
            let v = read(&name, v)?;
            self.options.named.push((name, v));
        }
        Ok(())
    }
}

fn bad_file(option: &'static str, name: &str, path: &OsStr, reason: String) -> UsageError {
    UsageError::BadFile {
        option,
        name: name.to_owned(),
        path: path.to_string_lossy().into_owned(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use dq_transform::compat::to_json;

    use super::*;

    /// Files with their name in them; `missing` is none.
    struct Named;

    impl Files for Named {
        fn text(&self, path: &OsStr) -> Result<Val, String> {
            match text(path) {
                name if name == "missing" => Err("not there".to_owned()),
                name => Ok(Val::from(name)),
            }
        }

        fn values(&self, path: &OsStr) -> Result<Val, String> {
            Ok([self.text(path)?].into_iter().collect())
        }
    }

    fn call(words: &[&str]) -> Result<Call, UsageError> {
        read(words.iter().map(OsString::from), &Named)
    }

    fn options(words: &[&str]) -> Options {
        match call(words) {
            Ok(Call::Run(options)) => *options,
            other => panic!("{words:?}: {other:?}"),
        }
    }

    fn json(v: &Val) -> String {
        String::from_utf8(to_json(v)).unwrap()
    }

    #[test]
    fn options_stand_anywhere_and_join() {
        for words in [
            &["-rc", ".a", "x", "y"][..],
            &[".a", "-r", "x", "-c", "y"],
            &["--compact-output", ".a", "x", "y", "--raw-output"],
        ] {
            let options = options(words);
            assert_eq!(options.program.as_deref(), Some(OsStr::new(".a")));
            assert_eq!(options.files, ["x", "y"]);
            assert!(options.raw);
            assert_eq!(options.indent, Some(Indent::Compact));
        }
        assert_eq!(options(&["-", "-1"]).program.unwrap(), "-");
        assert_eq!(options(&["--", "-r", "--foo"]).files, ["--foo"]);
    }

    #[test]
    fn the_last_layout_counts() {
        for (words, indent) in [
            (&["-c", "--tab"][..], Indent::Tab),
            (&["--tab", "-c"], Indent::Compact),
            (&["--tab", "--indent", "3"], Indent::Spaces(3)),
            (&["-c", "--indent", "0"], Indent::Spaces(0)),
            (&["--indent", "-1"], Indent::Tab),
        ] {
            assert_eq!(options(words).indent, Some(indent), "{words:?}");
        }
    }

    #[test]
    fn what_words_are_changes() {
        let given = options(&["--args", ".", "a", "--jsonargs", "1.0", "--args", "-n", "b"]);
        let positional: Vec<_> = given.positional.iter().map(json).collect();
        assert_eq!(positional, ["\"a\"", "1.0", "\"b\""]);
        assert!(given.null_input);
        assert!(given.files.is_empty());
    }

    #[test]
    fn the_first_of_one_name_counts() {
        let given = options(&[
            "--arg",
            "x",
            "--foo",
            "--argjson",
            "x",
            "{",
            "--rawfile",
            "y",
            "f",
        ]);
        let named = given.named.iter().map(|(name, v)| (&**name, json(v)));
        let named: Vec<_> = named.collect();
        let v = |json: &str| json.to_owned();
        assert_eq!(named, [("x", v("\"--foo\"")), ("y", v("\"f\""))]);
        let given = options(&["--slurpfile", "x", "f"]);
        assert_eq!(json(&given.named[0].1), "[\"f\"]");
    }

    #[test]
    fn bytes_that_are_no_text() {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;

            // A surrogate is one mistake, not three.
            assert_eq!(
                text(OsStr::from_bytes(b"a\xed\xa0\x80\xff")),
                "a\u{fffd}\u{fffd}"
            );
        }
        assert_eq!(text(OsStr::new("é")), "é");
    }

    #[test]
    fn the_directory_of_modules_may_be_joined() {
        for words in [&["-nL", "a", "-Lb"][..], &["-nLa", "--library-path", "b"]] {
            let given = options(words);
            assert!(given.null_input);
            assert_eq!(given.library.unwrap(), ["a", "b"]);
        }
    }

    #[test]
    fn what_ends_the_command_line() {
        assert!(matches!(call(&["-nh", "--foo"]), Ok(Call::Help)));
        assert!(matches!(call(&["-Vh"]), Ok(Call::Version)));
        assert!(matches!(
            call(&["--build-configuration"]),
            Ok(Call::BuildConfiguration)
        ));
    }

    #[test]
    fn what_is_refused() {
        for (words, message) in [
            (&["--foo=1"][..], "jq: Unknown option --foo=1"),
            (&["-rz"], "jq: Unknown option -z"),
            (&["--indent"], "jq: --indent takes one parameter"),
            (
                &["--indent", "8"],
                "jq: --indent takes a number between -1 and 7",
            ),
            (
                &["--indent", "2x"],
                "jq: --indent takes a number between -1 and 7",
            ),
            (
                &["-L"],
                "-L takes a parameter: (e.g. -L /search/path or -L/search/path)",
            ),
            (
                &["--arg", "x"],
                "jq: --arg takes two parameters (e.g. --arg varname value)",
            ),
            (
                &["--slurpfile", "x"],
                "jq: --slurpfile takes two parameters (e.g. --slurpfile varname filename)",
            ),
            (
                &["--argjson", "x", "1 2"],
                "jq: invalid JSON text passed to --argjson",
            ),
            (
                &["--rawfile", "x", "missing", "--foo"],
                "jq: Bad JSON in --rawfile x missing: not there",
            ),
            (
                &["--foo", "--slurpfile", "x", "missing"],
                "jq: Unknown option --foo",
            ),
            (
                &["--jsonargs", ".", "x"],
                "jq: invalid JSON text passed to --jsonargs",
            ),
        ] {
            assert_eq!(call(words).unwrap_err().to_string(), message, "{words:?}");
        }
    }
}
