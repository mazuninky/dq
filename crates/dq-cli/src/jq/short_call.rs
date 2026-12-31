//! `dq EXPR [FILE…]`: a call of jq without the word `jq`.
//!
//! [`is_short_call`] tells it from the command lines of dq. The options of dq
//! come from its clap definition and those of jq from [`args`]. That a
//! word of letters, digits and `-` alone may be a command, and any other
//! cannot, holds for every name in the definition; a test checks it.

use std::cell::LazyCell;
use std::ffi::{OsStr, OsString};
use std::path::Path;

use clap::builder::StyledStr;
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Arg, ArgAction, Command, CommandFactory as _};
use dq_transform::compat::{Library, Program, on_deep_stack};

use super::args;
use crate::cli::Cli;

/// Whether the `words` behind `dq` are for jq, when the first is not `jq`.
///
/// They are read from the left. An option only jq has, or `--`, makes them
/// jq's, an option only dq has dq's, and one of both is passed over. The first
/// word that is no option is a command, or a mistaken one, when it has letters,
/// digits and `-` alone, and a program otherwise.
///
/// ```
/// let is_short = |line: &str| {
///     dq::jq::is_short_call(&line.split(' ').map(Into::into).collect::<Vec<_>>())
/// };
/// assert!(is_short(".a f.json"));
/// assert!(is_short("-r keys f.json"));
/// assert!(!is_short("keys f.json /a"));
/// assert!(!is_short("-F yaml .a f.json"));
/// ```
#[must_use]
pub fn is_short_call(words: &[OsString]) -> bool {
    // Built for a line that begins with an option only: it takes time.
    let dq = LazyCell::new(definition);
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let word = args::text(word);
        if !args::is_option(&word) {
            return !may_be_a_command(&word);
        }
        let head = head(&word);
        match option(&dq, head) {
            None => return args::is_known(head),
            Some((arg, _)) if !is_shared(arg, head) => return false,
            Some(_) => {
                if option(&dq, &word).is_some_and(|(_, takes_next)| takes_next) {
                    words.next();
                }
            }
        }
    }
    false
}

/// Adds to clap's `error` about `words` what to type instead, when a word
/// stands for a command that is none.
#[must_use]
pub fn with_tip(mut error: clap::Error, words: &[OsString]) -> clap::Error {
    if error.kind() != ErrorKind::InvalidSubcommand {
        return error;
    }
    let Some(ContextValue::String(wrong)) = error.get(ContextKind::InvalidSubcommand) else {
        return error;
    };
    let dq = definition();
    // A command has commands of its own that may be mistaken.
    let mut before = words.iter().take_while(|word| *word != wrong.as_str());
    let is_command = |word: &OsStr| dq.find_subcommand(word).is_some();
    if is_command(wrong.as_ref()) || before.any(|word| is_command(word)) {
        return error;
    }
    // A plain word is rather a command with a mistake, unless it compiles.
    let is_program = !may_be_a_command(wrong) || compiles(wrong);
    let tip = options_tip(&dq, words)
        .filter(|_| is_program)
        .map(str::to_owned)
        .or_else(|| file_tip(wrong.as_ref()))
        .or_else(|| is_program.then(|| format!("to run a jq program: dq jq {wrong} FILE")));
    if let Some(tip) = tip {
        let mut tips = match error.remove(ContextKind::Suggested) {
            Some(ContextValue::StyledStrs(tips)) => tips,
            _ => Vec::new(),
        };
        tips.push(StyledStr::from(tip));
        error.insert(ContextKind::Suggested, ContextValue::StyledStrs(tips));
    }
    error
}

/// What to type instead of the short call `words`, in which jq refuses
/// `option`; `None` when that is no option of dq alone.
pub(super) fn refused_tip(words: &[OsString], option: &str) -> Option<&'static str> {
    let dq = definition();
    own_options(&dq, option).first()?;
    options_tip(&dq, words)
}

/// The tip for `words` with an option of dq alone.
fn options_tip(dq: &Command, words: &[OsString]) -> Option<&'static str> {
    let words = words.iter().take_while(|word| *word != "--");
    let own: Vec<_> = words
        .flat_map(|word| own_options(dq, &args::text(word)))
        .collect();
    if own.iter().any(|arg| arg.get_id() == "in_place") {
        return Some("to change a file with a jq program: dq set FILE --jq EXPR -i");
    }
    let tip = "to run a jq program with options of dq: dq query EXPR FILE -F FORMAT";
    (!own.is_empty()).then_some(tip)
}

/// The tip for a `program` that is none, but the name of a file dq reads.
/// `None` for a name that a shell or jq may take for something else.
pub(super) fn file_tip(program: &OsStr) -> Option<String> {
    let file = program.to_str()?;
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "._/-".contains(c);
    let is_file = !file.starts_with('-')
        && file.chars().all(is_plain)
        && dq_core::detect(file.into()).is_some()
        && Path::new(file).is_file();
    is_file.then(|| format!("{file} is a file, to print it: dq . {file}"))
}

/// Whether `word` is a program; an empty one is not meant as such.
fn compiles(word: &str) -> bool {
    let compiles = || Program::compile(word, Vec::new(), Library::default()).is_ok();
    !word.is_empty() && on_deep_stack(compiles).unwrap_or(false)
}

/// The command line of dq, with the help and the version clap adds.
fn definition() -> Command {
    let mut dq = Cli::command();
    dq.build();
    dq
}

fn may_be_a_command(word: &str) -> bool {
    word.chars().all(|c| c.is_alphanumeric() || c == '-')
}

/// The first option in a word, without a value or the options joined to it.
fn head(word: &str) -> &str {
    if word.starts_with("--") {
        word.split_once('=').map_or(word, |(name, _)| name)
    } else {
        word.char_indices().nth(2).map_or(word, |(i, _)| &word[..i])
    }
}

/// The first option of dq in a word that has no other options, and whether
/// the next word is a value for it or for one joined to it.
fn option<'a>(dq: &'a Command, word: &str) -> Option<(&'a Arg, bool)> {
    if let Some(long) = word.strip_prefix("--") {
        let (name, has_value) = long
            .split_once('=')
            .map_or((long, false), |(n, _)| (n, true));
        let arg = dq.get_arguments().find(|arg| {
            arg.get_long() == Some(name)
                || arg.get_all_aliases().is_some_and(|all| all.contains(&name))
        })?;
        return Some((arg, arg.get_action().takes_values() && !has_value));
    }
    let mut first = None;
    let mut letters = word.strip_prefix('-')?.chars();
    while let Some(c) = letters.next() {
        let arg = dq.get_arguments().find(|arg| {
            arg.get_short() == Some(c)
                || arg
                    .get_all_short_aliases()
                    .is_some_and(|all| all.contains(&c))
        })?;
        let first = *first.get_or_insert(arg);
        if arg.get_action().takes_values() {
            return Some((first, letters.as_str().is_empty()));
        }
    }
    first.map(|arg| (arg, false))
}

/// Whether jq has the option `head` of dq too. The help and the version are
/// always dq's.
fn is_shared(arg: &Arg, head: &str) -> bool {
    !is_answer(arg) && args::is_known(head)
}

/// Whether an option prints the help or the version.
fn is_answer(arg: &Arg) -> bool {
    use ArgAction::{Help, HelpLong, HelpShort, Version};

    matches!(arg.get_action(), Help | HelpLong | HelpShort | Version)
}

/// The options in a word that dq has and jq has not.
fn own_options<'a>(dq: &'a Command, word: &str) -> Vec<&'a Arg> {
    if !args::is_option(word) {
        return Vec::new();
    }
    let own = |head: &str| {
        let (arg, _) = option(dq, head)?;
        (!is_answer(arg) && !args::is_known(head)).then_some(arg)
    };
    if word.starts_with("--") {
        return own(head(word)).into_iter().collect();
    }
    let mut found = Vec::new();
    for c in word.chars().skip(1) {
        found.extend(own(&format!("-{c}")));
        // The rest is a value: of an option of dq, or the directory of `-L`.
        if c == 'L'
            || found
                .last()
                .is_some_and(|arg| arg.get_action().takes_values())
        {
            break;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;

    fn words(line: &[&str]) -> Vec<OsString> {
        line.iter().map(OsString::from).collect()
    }

    #[test]
    fn every_name_of_a_command_may_be_one() {
        let dq = definition();
        assert!(dq.find_subcommand("help").is_some());
        for command in dq.get_subcommands() {
            for name in [command.get_name()]
                .into_iter()
                .chain(command.get_all_aliases())
            {
                assert!(may_be_a_command(name), "{name}");
            }
        }
    }

    #[test]
    fn who_reads_a_line() {
        for (line, is_short) in [
            (&[".a", "f"][..], true),
            (&["to_entries"], true),
            (&["-1+2"], true),
            // The first option of a word counts.
            (&["-rF", "yaml", ".a"], true),
            (&["-rh"], true),
            (&["--arg=x", "."], true),
            (&["--indent=1", ".", "f"], true),
            (&["--indent", ".", ".a"], true),
            (&["--sort-keys", "--", "keys"], true),
            (&["--", "keys", "f"], true),
            (&[], false),
            (&[""], false),
            (&["-"], false),
            (&["length", "f"], false),
            (&["generate-docs"], false),
            (&["help", "jq"], false),
            (&["--indent=1", "fmt", "f"], false),
            // The value of an option is no program.
            (&["--indent", ".a", "fmt"], false),
            (&["--indent", ".a"], false),
            (&["--sort-keys"], false),
            (&["-iF", "yaml", ".a"], false),
            (&["-vr", ".a"], false),
            (&["-h"], false),
            (&["--version"], false),
            (&["--sort-keys", "--help"], false),
            (&["--no-pager", ".a"], false),
            // Nobody has it.
            (&["--foo", ".a"], false),
            (&["-z", ".a"], false),
        ] {
            assert_eq!(is_short_call(&words(line)), is_short, "{line:?}");
        }
    }

    #[test]
    fn an_option_of_dq_leads_to_a_command() {
        const SET: Option<&str> = Some("dq set FILE --jq EXPR -i");
        const QUERY: Option<&str> = Some("dq query EXPR FILE -F FORMAT");
        let dq = definition();
        for (line, expected) in [
            (&[".a", "f", "-F", "yaml"][..], QUERY),
            (&["-rF", "yaml", ".a", "f"], QUERY),
            (&[".a", "f", "--doc=1"], QUERY),
            (&[".a", "f", "--backup"], QUERY),
            // The value of an option is none.
            (&[".a", "f", "-Fini"], QUERY),
            (&["-Llib", ".a", "f", "-F", "ini"], QUERY),
            (&[".a", "f", "-F", "yaml", "--", "-i"], QUERY),
            (&[".a", "f", "-F", "json", "-i"], SET),
            (&["-ri", ".a", "f"], SET),
            (&[".a", "f", "--in-place"], SET),
            (&["-iF", "yaml", ".a"], SET),
            (&["--indent=1", ".", "f"], None),
            (&[".", "f", "-hV", "--help"], None),
            (&[".", "f", "--foo"], None),
        ] {
            let tip = options_tip(&dq, &words(line));
            let command = tip.and_then(|tip| tip.split_once(": "));
            assert_eq!(command.map(|(_, command)| command), expected, "{line:?}");
        }
        // What jq refuses is told about, not what stands behind it.
        assert_eq!(refused_tip(&words(&[".", "--foo", "-i"]), "--foo"), None);
        assert!(refused_tip(&words(&[".", "-i"]), "-i").is_some());
    }

    #[test]
    fn only_a_mistaken_command_of_dq_gets_a_tip() {
        let told = |line: &[&str]| {
            let error = Cli::try_parse_from(["dq"].iter().chain(line)).unwrap_err();
            with_tip(error, &words(line)).to_string()
        };
        for (line, command) in [
            (&["length", "f"][..], "dq jq length FILE"),
            (&["-F", "json", "length", "f"], "dq query EXPR FILE"),
            (&["length", "f", "-i"], "dq set FILE"),
            (&["-F", "yaml", ".a"], "dq query EXPR FILE"),
            (&["-F", "yaml", ".["], "dq query EXPR FILE"),
        ] {
            let told = told(line);
            assert!(told.contains(command), "{line:?}: {told}");
        }
        for line in [
            &["valdate", "f"][..],
            &["valdate", "f.json", "-F", "json"],
            &["lnt", "-F", "sarif", "x.yaml"],
            &["", "f"],
            &["-", "f"],
            &["help", "length"],
            &["skill", "length"],
            &["skill", "skill"],
            &["-z", ".a"],
        ] {
            assert!(!told(line).contains(" a jq program"), "{line:?}");
        }
    }
}
