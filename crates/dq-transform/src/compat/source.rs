//! The text of a program: what jq's grammar has and jaq's has not is
//! rewritten first, and places in it are found for messages.
//!
//! The rewriting takes nothing away and adds nothing but spelling, line for
//! line: `.5`, `5.`, `$a::b`, pairs of `\uD83D\uDE00`, and `{$x: PATTERN}`.

use jaq_core::load::lex::Tok;
use jaq_core::load::parse::{self as syntax, Def, Parser, Term};
use jaq_core::load::{Lexer, lex};
use jaq_json::Val;

use super::lower::constant;

/// What `::` becomes in the name of a variable, where jaq has none.
const DATA: &str = "__of_module__";

/// The variable `$module::name` after [`prepare`].
pub(super) fn data_name(module: &str, name: &str) -> String {
    format!("${module}{DATA}{name}")
}

/// `text`, a part of a prepared program, as it was written.
pub(super) fn as_written(text: &str) -> String {
    text.replace(DATA, "::")
}

/// Something wrong with a program, and where.
#[derive(Debug, PartialEq)]
pub(super) struct Fault {
    pub(super) message: String,
    /// The bytes it is about; past the end for an end that came too early.
    pub(super) at: Option<(usize, usize)>,
}

impl Fault {
    /// The message as jq has it: the file, the line, the column, and the
    /// line itself with a mark below.
    pub(super) fn render(&self, text: &str, file: &str) -> String {
        let Some((at, len)) = self.at else {
            return self.message.clone();
        };
        let at = at.min(text.len());
        let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
        let line = text[at..]
            .find('\n')
            .map_or(&text[start..], |end| &text[start..at + end]);
        let line = as_written(line);
        let column = as_written(&text[start..at]).chars().count();
        let marked = as_written(text.get(at..at + len).unwrap_or_default());
        let marked = marked.lines().next().unwrap_or_default().chars().count();
        format!(
            "{} at {file}, line {}, column {}:\n    {line}\n    {}{}",
            self.message,
            line_of(text, at),
            column + 1,
            " ".repeat(column),
            "^".repeat(marked.max(1)),
        )
    }
}

/// The number of the line the byte `at` is in.
pub(super) fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

/// Where `part`, a slice of `text`, is in it.
pub(super) fn place(text: &str, part: &str) -> (usize, usize) {
    let span = jaq_core::load::span(text, part);
    (span.start, span.len())
}

/// What stands before the body of a program or module.
#[derive(Debug, Default)]
pub(super) struct Header<'s> {
    /// What is given with `module`.
    pub(super) meta: Option<Val>,
    pub(super) imports: Vec<Import<'s>>,
}

/// `import PATH as NAME META;` or `include PATH META;`.
#[derive(Debug)]
pub(super) struct Import<'s> {
    pub(super) path: String,
    /// With its `$` for data, `None` for an `include`.
    pub(super) name: Option<&'s str>,
    pub(super) meta: Option<Val>,
}

/// A parsed program: definitions, and what a main program does with them.
#[derive(Debug)]
pub(super) struct Parsed<'s> {
    pub(super) header: Header<'s>,
    pub(super) defs: Vec<Def<&'s str>>,
    pub(super) main: Term<&'s str>,
}

/// Parses a prepared text. A `module` ends after its definitions.
pub(super) fn parse(text: &str, module: bool) -> Result<Parsed<'_>, Fault> {
    let tokens = Lexer::new(text).lex().map_err(|errors| {
        // The outermost one says what all others come from.
        lexical(text, errors.last())
    })?;
    let (header, body) = read_header(text, &tokens)?;
    let refuse = |errors: Vec<syntax::TError<'_, &str>>| syntactical(text, errors.first());
    if module {
        let defs = Parser::new(body).parse(|p| p.defs()).map_err(refuse)?;
        return Ok(Parsed {
            header,
            defs,
            main: Term::Id,
        });
    }
    if body.is_empty() {
        return Err(no_program());
    }
    let (defs, main) = match Parser::new(body).parse(|p| p.term()) {
        Ok(Term::Def(defs, main)) => (defs, *main),
        Ok(main) => (Vec::new(), main),
        Err(errors) => {
            return Err(match Parser::new(body).parse(|p| p.defs()) {
                Ok(_) => no_program(),
                Err(_) => refuse(errors),
            });
        }
    };
    Ok(Parsed { header, defs, main })
}

fn no_program() -> Fault {
    Fault {
        message: "Top-level program not given (try \".\")".to_owned(),
        at: None,
    }
}

type Token<'s> = lex::Token<&'s str>;

fn read_header<'s, 't>(
    text: &str,
    mut tokens: &'t [Token<'s>],
) -> Result<(Header<'s>, &'t [Token<'s>]), Fault> {
    let mut header = Header::default();
    loop {
        let keyword = match tokens.first() {
            Some(lex::Token(word @ ("module" | "import" | "include"), Tok::Word)) => *word,
            _ => return Ok((header, tokens)),
        };
        if keyword == "module" && header.meta.is_some() {
            return Ok((header, tokens));
        }
        let end = tokens.iter().position(|token| token.0 == ";");
        let Some(end) = end else {
            return Err(unexpected(text, None));
        };
        let semicolon = tokens[end].0;
        let mut parts = tokens[1..end].iter();
        tokens = &tokens[end + 1..];
        if keyword == "module" {
            let meta = metadata(text, parts.as_slice())?;
            header.meta = Some(meta.ok_or_else(|| unexpected(text, Some(semicolon)))?);
            continue;
        }
        let path = match parts.next() {
            Some(lex::Token(_, Tok::Str(parts))) => {
                let part = |part: &lex::StrPart<&str, Token<'_>>| match part {
                    lex::StrPart::Str(s) => Some((*s).to_owned()),
                    lex::StrPart::Char(c) => Some(c.to_string()),
                    lex::StrPart::Term(_) => None,
                };
                parts.iter().map(part).collect::<Option<String>>()
            }
            token => return Err(unexpected(text, Some(token.map_or(semicolon, |t| t.0)))),
        };
        let path = path.ok_or_else(|| Fault {
            message: "Import path must be constant".to_owned(),
            at: None,
        })?;
        let name = match keyword {
            "import" => match (parts.next(), parts.next()) {
                (Some(lex::Token("as", _)), Some(lex::Token(name, Tok::Word | Tok::Var))) => {
                    Some(*name)
                }
                (token, _) => return Err(unexpected(text, Some(token.map_or(semicolon, |t| t.0)))),
            },
            _ => None,
        };
        let meta = metadata(text, parts.as_slice())?;
        header.imports.push(Import { path, name, meta });
    }
}

fn metadata(text: &str, tokens: &[Token<'_>]) -> Result<Option<Val>, Fault> {
    let Some(first) = tokens.first() else {
        return Ok(None);
    };
    let at = Some(place(text, first.0));
    let refusal = |message: &str| Fault {
        message: message.to_owned(),
        at,
    };
    let term = Parser::new(tokens)
        .parse(|p| p.term())
        .map_err(|errors| syntactical(text, errors.first()))?;
    match constant(&term) {
        Some(meta @ Val::Obj(_)) => Ok(Some(meta)),
        Some(_) => Err(refusal("Module metadata must be an object")),
        None => Err(refusal("Module metadata must be constant")),
    }
}

/// `token`, a slice of `text`, is not what may come there; `None` is its end.
fn unexpected(text: &str, token: Option<&str>) -> Fault {
    let (what, at) = match token {
        Some(token) if token.starts_with('"') => ("QQSTRING_START".to_owned(), token),
        Some(token) => {
            let head = token.chars().next().filter(|c| "([{".contains(*c));
            (
                head.map_or_else(|| format!("'{token}'"), |c| format!("'{c}'")),
                token,
            )
        }
        None => ("end of file".to_owned(), &text[text.len()..]),
    };
    Fault {
        message: format!("syntax error, unexpected {what}"),
        at: Some(place(text, at)),
    }
}

fn lexical(text: &str, error: Option<&lex::Error<&str>>) -> Fault {
    match error {
        Some((lex::Expect::Escape, rest)) => Fault {
            message: "syntax error, invalid escape in a string".to_owned(),
            at: Some((place(text, rest).0, 1)),
        },
        Some((lex::Expect::Unicode, rest)) => Fault {
            message: "syntax error, invalid \\uXXXX escape in a string".to_owned(),
            at: Some((place(text, rest).0, 1)),
        },
        Some((_, rest)) if !rest.is_empty() => {
            let c = rest.chars().next().map_or(0, char::len_utf8);
            unexpected(text, Some(&rest[..c]))
        }
        _ => unexpected(text, None),
    }
}

fn syntactical(text: &str, error: Option<&syntax::TError<'_, &str>>) -> Fault {
    let token = error.and_then(|(_, token)| token.map(|token| token.0));
    unexpected(text, token)
}

/// What the scan is inside of.
#[derive(Clone, Copy, PartialEq)]
enum Inside {
    /// Brackets, and whether they are part of a pattern.
    Brackets { pattern: bool, braces: bool },
    /// The brackets of `\(…)` in a string.
    Interpolation,
}

/// A `reduce` or `foreach` whose `as` is still to come.
struct Fold {
    /// Where its source begins in the output.
    start: usize,
    /// How many brackets it is in.
    depth: usize,
    /// Whether an operator is in the source.
    operator: bool,
}

/// Rewrites what jaq does not read.
pub(super) fn prepare(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut inside = Vec::new();
    // Whether a pattern begins here, and whether an entry of braces does.
    let mut pattern = false;
    let mut entry = false;
    let mut folds: Vec<Fold> = Vec::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some(fold) = folds.last_mut()
            && fold.depth == inside.len()
        {
            fold.operator |= "+-*/%=<>".contains(c);
        }
        let (was_pattern, was_entry) = (pattern, entry);
        if !c.is_whitespace() {
            (pattern, entry) = (false, false);
        }
        let taken = match c {
            '"' => string(&mut out, rest, &mut inside),
            ')' if inside.last() == Some(&Inside::Interpolation) => {
                inside.pop();
                out.push(')');
                1 + string_rest(&mut out, &rest[1..], &mut inside)
            }
            '(' | '[' | '{' => {
                let of_pattern = inside
                    .last()
                    .is_some_and(|inside| matches!(inside, Inside::Brackets { pattern: true, .. }));
                let braces = c == '{';
                inside.push(Inside::Brackets {
                    pattern: c != '(' && (was_pattern || of_pattern),
                    braces,
                });
                entry = braces;
                out.push(c);
                1
            }
            ')' | ']' | '}' => {
                inside.pop();
                out.push(c);
                1
            }
            ',' => {
                entry = matches!(inside.last(), Some(Inside::Brackets { braces: true, .. }));
                out.push(c);
                1
            }
            '#' => comment(&mut out, rest),
            '0'..='9' => number(&mut out, rest),
            '.' if rest[1..].starts_with(|c: char| c.is_ascii_digit()) => number(&mut out, rest),
            '$' => {
                let name = word(&rest[1..]);
                let variable = &rest[..1 + name];
                let data = rest[1..=name].split_once("::");
                let in_pattern = matches!(
                    inside.last(),
                    Some(Inside::Brackets {
                        pattern: true,
                        braces: true
                    })
                );
                match data {
                    Some((module, name)) => out.push_str(&data_name(module, name)),
                    None => out.push_str(variable),
                }
                if in_pattern && was_entry && rest[1 + name..].trim_start().starts_with(':') {
                    out.push_str(", ");
                    out.push_str(&variable[1..]);
                }
                variable.len()
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let word = &rest[..word(rest)];
                let is_field =
                    out.ends_with(['.', '$', ':']) || rest[word.len()..].starts_with(':');
                pattern = word == "as" && !is_field;
                if matches!(word, "reduce" | "foreach") && !is_field {
                    out.push_str(word);
                    folds.push(Fold {
                        start: out.len(),
                        depth: inside.len(),
                        operator: false,
                    });
                    rest = &rest[word.len()..];
                    continue;
                }
                if matches!(word, "and" | "or")
                    && let Some(fold) = folds.last_mut()
                {
                    fold.operator |= fold.depth == inside.len();
                }
                // The source of a fold is one term for jaq.
                if pattern
                    && let Some(fold) = folds.pop_if(|fold| fold.depth == inside.len())
                    && fold.operator
                {
                    out.insert_str(fold.start, " (");
                    out.push(')');
                }
                out.push_str(word);
                word.len()
            }
            c => {
                out.push(c);
                c.len_utf8()
            }
        };
        rest = &rest[taken..];
    }
    out
}

/// The length of the name, `module::name` too, that `text` begins with.
fn word(text: &str) -> usize {
    let name = |text: &str| {
        text.find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(text.len())
    };
    let first = name(text);
    let Some(rest) = text[first..].strip_prefix("::") else {
        return first;
    };
    match name(rest) {
        0 => first,
        second => first + 2 + second,
    }
}

/// Copies a comment; a line that ends in an odd number of backslashes goes
/// on in the next one.
fn comment(out: &mut String, text: &str) -> usize {
    let mut len = 0;
    for line in text.split_inclusive('\n') {
        len += line.len();
        let line = line.trim_end_matches(['\n', '\r']);
        if (line.len() - line.trim_end_matches('\\').len()) % 2 == 0 {
            break;
        }
    }
    out.push_str(&text[..len]);
    len
}

/// Copies a number with a digit on either side of its point.
fn number(out: &mut String, text: &str) -> usize {
    let digits = |text: &str| {
        text.find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len())
    };
    let int = digits(text);
    out.push_str(if int == 0 { "0" } else { &text[..int] });
    let mut len = int;
    if text[len..].starts_with('.') {
        let fraction = digits(&text[len + 1..]);
        if fraction > 0 {
            out.push_str(&text[len..=len + fraction]);
        }
        len += 1 + fraction;
    }
    if let Some(rest) = text[len..].strip_prefix(['e', 'E']) {
        let sign = usize::from(rest.starts_with(['+', '-']));
        let exponent = digits(&rest[sign..]);
        if exponent > 0 {
            out.push_str(&text[len..=len + sign + exponent]);
            len += 1 + sign + exponent;
        }
    }
    len
}

/// Copies a string up to its end or to the first `\(` in it.
fn string(out: &mut String, text: &str, inside: &mut Vec<Inside>) -> usize {
    out.push('"');
    1 + string_rest(out, &text[1..], inside)
}

fn string_rest(out: &mut String, text: &str, inside: &mut Vec<Inside>) -> usize {
    let mut len = 0;
    while let Some(i) = text[len..].find(['"', '\\']) {
        out.push_str(&text[len..len + i]);
        len += i;
        let rest = &text[len..];
        if rest.starts_with('"') {
            out.push('"');
            return len + 1;
        }
        if rest.starts_with("\\(") {
            out.push_str("\\(");
            inside.push(Inside::Interpolation);
            return len + 2;
        }
        if let Some(c) = surrogates(rest) {
            out.push(c);
            len += 12;
            continue;
        }
        let escaped = rest[1..].chars().next().map_or(0, char::len_utf8);
        out.push_str(&rest[..1 + escaped]);
        len += 1 + escaped;
    }
    out.push_str(&text[len..]);
    text.len()
}

/// The character a pair of escapes stands for.
fn surrogates(text: &str) -> Option<char> {
    let unit = |at: usize| {
        let hex = text.get(at..at + 6)?.strip_prefix("\\u")?;
        u16::from_str_radix(hex, 16).ok()
    };
    char::decode_utf16([unit(0)?, unit(6)?])
        .next()?
        .ok()
        .filter(|c| u32::from(*c) > 0xffff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_jaq_reads_stays() {
        for text in [
            r#".a.b[1:2] | "x\(1 + (2)) \"y" # 5. "z"#,
            "1 as {a: $x, $y} | {$x: 1}",
            "[1.5e3, 1e-2, .a1, a1.b]",
            "# a comment \\\n 5. goes on\n.",
        ] {
            assert_eq!(prepare(text), text);
        }
    }

    #[test]
    fn what_jaq_does_not_read() {
        for (text, expected) in [
            ("[.5, 5., 5.e1, -.5]", "[0.5, 5, 5e1, -0.5]"),
            ("$d::e", "$d__of_module__e"),
            (r#""\ud83d\ude00\(.5)""#, r#""😀\(0.5)""#),
            (". as {$b: [$c]} | $c", ". as {$b, b: [$c]} | $c"),
            (
                ". as [{$b : {$c: $d}}] | $c",
                ". as [{$b, b : {$c, c: $d}}] | $c",
            ),
            (
                "reduce .[] / .[] as $i (0; 1) | foreach .a as $i (0; 1 / 2)",
                "reduce ( .[] / .[] )as $i (0; 1) | foreach .a as $i (0; 1 / 2)",
            ),
            (
                "reduce [reduce 1 as $i (0; -1)] or . as $x (0; 1)",
                "reduce ( [reduce 1 as $i (0; -1)] or . )as $x (0; 1)",
            ),
            ("{reduce: 1 + 1} as $x | 1", "{reduce: 1 + 1} as $x | 1"),
        ] {
            assert_eq!(prepare(text), expected);
        }
    }

    #[test]
    fn a_fault_shows_its_line() {
        let text = "1 |\n  é foo |\n2";
        let fault = Fault {
            message: "foo/0 is not defined".to_owned(),
            at: Some(place(text, &text[9..12])),
        };
        assert_eq!(
            fault.render(text, "<top-level>"),
            "foo/0 is not defined at <top-level>, line 2, column 5:\n      é foo |\n        ^^^"
        );
    }

    #[test]
    fn headers() {
        let text = r#"module {v:1}; import "a/b" as c {search:"./"}; include "d"; def f: 1; f"#;
        let parsed = parse(text, false).unwrap();
        assert!(parsed.header.meta.is_some());
        let imports = parsed.header.imports.iter();
        let imports: Vec<_> = imports.map(|i| (&*i.path, i.name)).collect();
        assert_eq!(imports, [("a/b", Some("c")), ("d", None)]);
        assert_eq!(parsed.defs.len(), 1);
    }

    #[test]
    fn faults() {
        for (text, message) in [
            ("", "Top-level program not given (try \".\")"),
            ("1 +", "syntax error, unexpected end of file"),
            ("1 ) 2", "syntax error, unexpected ')'"),
            ("import \"a\" as a", "syntax error, unexpected end of file"),
            ("import 1 as a; 2", "syntax error, unexpected '1'"),
            ("module []; 1", "Module metadata must be an object"),
            ("module (.a); 1", "Module metadata must be constant"),
            ("include \"\\(1)\"; 1", "Import path must be constant"),
        ] {
            assert_eq!(parse(text, false).unwrap_err().message, message);
        }
    }
}
