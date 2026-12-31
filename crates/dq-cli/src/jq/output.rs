//! Both ends of the output: values to stdout, messages to stderr, in the
//! order they came.

use std::cell::{Cell, RefCell};
use std::io::{self, Write};

use dq_transform::compat::{Colors, Indent, Printer, Val};

use super::args::{End, Options};

/// How much is kept before it is written.
const PAGE: usize = 1 << 16;

/// Where everything is printed.
pub struct Console<'a> {
    state: RefCell<State<'a>>,
    /// For values on stdout.
    printer: Printer,
    /// For `debug`: the same on one line.
    one_line: Printer,
    raw: bool,
    end: End,
    seq: bool,
    /// Write each value at once.
    eager: bool,
    failure: Cell<Option<io::Error>>,
}

struct State<'a> {
    page: Vec<u8>,
    stdout: &'a mut (dyn Write + Send),
    stderr: &'a mut (dyn Write + Send),
}

/// A string that cannot be told from two outputs.
#[derive(Debug, PartialEq, thiserror::Error)]
#[error("Cannot dump a string containing NUL with --raw-output0 option")]
pub struct NulInString;

impl<'a> Console<'a> {
    /// A console that prints as `options` say, with `colors` if any.
    pub fn new(
        stdout: &'a mut (dyn Write + Send),
        stderr: &'a mut (dyn Write + Send),
        options: &Options,
        colors: Option<Colors>,
        eager: bool,
    ) -> Self {
        let printer = Printer {
            indent: options.indent.unwrap_or(Indent::Spaces(2)),
            sort_keys: options.sort_keys,
            ascii: options.ascii,
            colors,
        };
        Self {
            state: RefCell::new(State {
                page: Vec::with_capacity(PAGE),
                stdout,
                stderr,
            }),
            one_line: Printer {
                indent: Indent::Compact,
                ..printer.clone()
            },
            printer,
            raw: options.raw,
            end: options.end,
            seq: options.seq,
            eager,
            failure: Cell::new(None),
        }
    }

    /// Prints an output of the program.
    ///
    /// # Errors
    ///
    /// For a string with a NUL when a NUL ends each output.
    pub fn output(&self, v: &Val) -> Result<(), NulInString> {
        let mut state = self.state.borrow_mut();
        let State { page, stdout, .. } = &mut *state;
        let mut spill = |page: &mut Vec<u8>| self.write(page, *stdout);
        match v {
            Val::TStr(text) if self.raw => {
                if self.printer.ascii {
                    self.printer.string(page, text);
                } else if self.end == End::Nul && text.contains(&0) {
                    return Err(NulInString);
                } else {
                    page.extend_from_slice(text);
                }
            }
            v => {
                if self.seq {
                    page.push(0x1e);
                }
                self.printer.write(page, v, &mut spill);
            }
        }
        match self.end {
            End::Line => page.push(b'\n'),
            End::Nothing => {}
            End::Nul => page.push(0),
        }
        if page.len() >= PAGE || self.eager {
            spill(page);
            if self.eager {
                self.keep(stdout.flush());
            }
        }
        Ok(())
    }

    /// Writes the page and empties it. After a failure nothing is written.
    fn write(&self, page: &mut Vec<u8>, stdout: &mut (dyn Write + Send)) {
        if !self.has_failed() {
            self.keep(stdout.write_all(page));
        }
        page.clear();
    }

    fn keep(&self, result: io::Result<()>) {
        if let Err(e) = result {
            let first = self.failure.take();
            self.failure.set(Some(first.unwrap_or(e)));
        }
    }

    /// Whether stdout took something no more.
    pub fn has_failed(&self) -> bool {
        let failure = self.failure.take();
        let failed = failure.is_some();
        self.failure.set(failure);
        failed
    }

    /// Writes what is kept.
    ///
    /// # Errors
    ///
    /// The first failure of stdout, once.
    pub fn flush(&self) -> io::Result<()> {
        let mut state = self.state.borrow_mut();
        let State { page, stdout, .. } = &mut *state;
        self.write(page, *stdout);
        self.keep(stdout.flush());
        self.failure.take().map_or(Ok(()), Err)
    }

    /// Prints `text` to stderr, after all that was printed before it.
    pub fn say(&self, text: &[u8]) {
        let mut state = self.state.borrow_mut();
        let State {
            page,
            stdout,
            stderr,
        } = &mut *state;
        self.write(page, *stdout);
        self.keep(stdout.flush());
        // Nobody is left to be told when this fails.
        let _ = stderr.write_all(text).and_then(|()| stderr.flush());
    }

    /// Prints `["DEBUG:",v]`.
    pub fn debug(&self, v: &Val) {
        let message: Val = [Val::from("DEBUG:".to_owned()), v.clone()]
            .into_iter()
            .collect();
        let mut line = Vec::new();
        self.one_line.write(&mut line, &message, &mut |_| {});
        line.push(b'\n');
        self.say(&line);
    }
}

/// Why something failed, without the number of the error. The usual reasons
/// have the words of the C library, whatever the system calls them.
pub fn reason(error: &io::Error) -> String {
    if !cfg!(unix)
        && error.raw_os_error().is_some()
        && let Some(words) = words_for(error.kind())
    {
        return words.to_owned();
    }
    let text = error.to_string();
    match text.rfind(" (os error ") {
        Some(at) => text[..at].to_owned(),
        None => text,
    }
}

fn words_for(kind: io::ErrorKind) -> Option<&'static str> {
    Some(match kind {
        io::ErrorKind::NotFound => "No such file or directory",
        io::ErrorKind::PermissionDenied => "Permission denied",
        io::ErrorKind::AlreadyExists => "File exists",
        io::ErrorKind::NotADirectory => "Not a directory",
        io::ErrorKind::IsADirectory => "Is a directory",
        io::ErrorKind::InvalidInput => "Invalid argument",
        io::ErrorKind::BrokenPipe => "Broken pipe",
        io::ErrorKind::StorageFull => "No space left on device",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use dq_transform::compat::parse;

    use super::*;

    /// Prints `values` and says what both ends got.
    fn printed(options: &Options, values: &[&str]) -> (String, Vec<bool>) {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let console = Console::new(&mut stdout, &mut stderr, options, None, false);
        let refused = values
            .iter()
            .map(|v| console.output(&parse(v.as_bytes()).unwrap()).is_err())
            .collect();
        console.flush().unwrap();
        drop(console);
        (String::from_utf8(stdout).unwrap(), refused)
    }

    #[test]
    fn strings_and_ends() {
        let mut options = Options::default();
        let values = ["\"a\\u0000é\"", "[1]"];
        let compact = Some(Indent::Compact);
        options.indent = compact;
        assert_eq!(printed(&options, &values).0, "\"a\\u0000é\"\n[1]\n");
        options.raw = true;
        assert_eq!(printed(&options, &values).0, "a\0é\n[1]\n");
        options.end = End::Nothing;
        assert_eq!(printed(&options, &values).0, "a\0é[1]");
        options.end = End::Nul;
        assert_eq!(
            printed(&options, &values),
            ("[1]\0".to_owned(), vec![true, false])
        );
        options.end = End::Line;
        options.ascii = true;
        options.seq = true;
        assert_eq!(
            printed(&options, &values).0,
            "\"a\\u0000\\u00e9\"\n\u{1e}[1]\n"
        );
    }

    /// Fails when it is written to.
    struct Full;

    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("full"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failure_is_kept() {
        let (mut full, mut stderr) = (Full, Vec::new());
        let console = Console::new(&mut full, &mut stderr, &Options::default(), None, true);
        console.output(&Val::Null).unwrap();
        assert!(console.has_failed());
        console.say(b"x");
        assert_eq!(console.flush().unwrap_err().to_string(), "full");
        drop(console);
        assert_eq!(stderr, b"x");
    }

    #[test]
    fn reasons_have_no_numbers() {
        let error = std::fs::File::open("/no/such/file").unwrap_err();
        assert!(!reason(&error).contains("os error"), "{error}");
        assert_eq!(reason(&io::Error::other("x")), "x");
        assert_eq!(reason(&error), "No such file or directory");
        assert_eq!(words_for(io::ErrorKind::NotFound), Some(&*reason(&error)));
    }
}
