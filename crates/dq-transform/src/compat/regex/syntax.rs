//! The patterns of jq, read into a tree.
//!
//! jq gives its patterns to Oniguruma with the syntax `PERL_NG`. This reads
//! the same syntax and refuses what Oniguruma refuses, in its words. What the
//! engine underneath has nothing for is refused too, never taken for
//! something else.

use std::borrow::Cow;

/// Why a pattern is refused.
pub(super) type Refusal = Cow<'static, str>;
type Result<T> = std::result::Result<T, Refusal>;

/// What `\w` stands for in a class.
const WORD: &str = r"\p{Alphabetic}\p{M}\p{Nd}\p{Pc}";
/// What `\w` stands for elsewhere, and the letters of `\b`: Oniguruma takes
/// some more signs of Latin-1 there.
pub(super) const LETTER: &str = r"\p{Alphabetic}\p{M}\p{Nd}\p{Pc}\x{B2}\x{B3}\x{B9}\x{BC}-\x{BE}";
const HEX: &str = "0-9A-Fa-f";
const ALNUM: &str = r"\p{Alphabetic}\p{Nd}";
const BLANK: &str = r"\p{Zs}\t";
const NOT_GRAPH: &str = r"\p{White_Space}\p{Cc}\p{Cn}";
const NOT_PRINT: &str = r"\p{Cc}\p{Cn}\p{Zl}\p{Zp}";

/// The largest count in `{n,m}`, and of all that are nested together.
const REPEATS: usize = 100_000;
/// How deep groups may be nested. The engine stops earlier; this keeps the
/// reading itself within the stack.
const DEPTH: usize = 200;
const NO_TARGET: &str = "target of repeat operator is not specified";
const BAD_TARGET: &str = "target of repeat operator is invalid";
const BAD_GROUP: &str = "undefined group option";
const BAD_REFERENCE: &str = "invalid backref number/name";
const TOO_OFTEN: &str = "too big number for repeat range";
const CALL: &str = "calls of groups are not supported";
const IN_GROUP: &str = "end pattern in group";

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Anchor {
    /// `\A`.
    Start,
    /// `\z`.
    End,
    /// `\Z`: the end, or before a line break that ends the text.
    LastLine,
    /// `^` with `(?m)`: the start, or behind a line break that does not end
    /// the text.
    LineStart,
    /// `$` with `(?m)`.
    LineEnd,
    /// `\b`, and `\B` when `false`.
    Word(bool),
    /// `\G`.
    Search,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Look {
    Ahead,
    NotAhead,
    Behind,
    NotBehind,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Greed {
    Greedy,
    Lazy,
    Possessive,
}

/// One character out of a set.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Set {
    /// What stands between the brackets, for the engine.
    pub(super) items: String,
    pub(super) negated: bool,
    pub(super) any_case: bool,
    /// The characters that are named one by one or by their ends.
    pub(super) ranges: Vec<(char, char)>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Node {
    Char {
        c: char,
        any_case: bool,
    },
    Set(Set),
    /// `\R`.
    LineBreak,
    /// `\K`.
    Keep,
    Anchor(Anchor),
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Capture(Box<Node>),
    /// `(?i:…)`: unlike `(?:…)` it may be repeated whatever is in it.
    Group(Box<Node>),
    Atomic(Box<Node>),
    Look(Look, Box<Node>),
    Repeat {
        node: Box<Node>,
        min: usize,
        max: Option<usize>,
        greed: Greed,
    },
    /// What one of the groups took, the last one that took part.
    Backref {
        groups: Vec<usize>,
        any_case: bool,
    },
}

/// A pattern that was read.
#[derive(Debug, PartialEq)]
pub(super) struct Syntax {
    pub(super) tree: Node,
    /// The names of the groups, `None` for those without.
    pub(super) names: Vec<Option<String>>,
    /// Whether there is a `\K` in it.
    pub(super) keeps: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Modes {
    pub(super) any_case: bool,
    pub(super) extended: bool,
    /// Whether a dot takes line breaks too.
    pub(super) dot_all: bool,
    /// Whether `^` and `$` are at every line, not only at the text.
    pub(super) lines: bool,
}

pub(super) fn parse(pattern: &str, modes: Modes) -> Result<Syntax> {
    let mut parser = Parser {
        rest: pattern,
        modes,
        names: Vec::new(),
        depth: 0,
        highest: 0,
        keeps: false,
    };
    let tree = parser.alternatives(false)?;
    let groups = parser.names.len();
    if parser.highest > groups {
        return Err(BAD_REFERENCE.into());
    }
    Ok(Syntax {
        tree,
        names: parser.names,
        keeps: parser.keeps,
    })
}

struct Parser<'p> {
    rest: &'p str,
    modes: Modes,
    names: Vec<Option<String>>,
    depth: usize,
    /// The highest group a reference names by its number.
    highest: usize,
    keeps: bool,
}

impl<'p> Parser<'p> {
    fn peek(&self) -> Option<char> {
        self.rest.chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.rest = &self.rest[c.len_utf8()..];
        Some(c)
    }

    fn eat(&mut self, text: &str) -> bool {
        let rest = self.rest.strip_prefix(text);
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }

    /// Takes the characters `fits` is true for, at most `most`.
    fn take(&mut self, most: usize, fits: impl Fn(char) -> bool) -> &'p str {
        let end = self.rest.char_indices().enumerate();
        let end = end
            .map(|(count, (at, c))| (at, count < most && fits(c)))
            .find_map(|(at, fits)| (!fits).then_some(at))
            .unwrap_or(self.rest.len());
        let (taken, rest) = self.rest.split_at(end);
        self.rest = rest;
        taken
    }

    /// Goes over comments, and with `x` over blanks.
    fn skip(&mut self) -> Result<()> {
        loop {
            if self.eat("(?#") {
                loop {
                    match self.next().ok_or(IN_GROUP)? {
                        '\\' => _ = self.next(),
                        ')' => break,
                        _ => {}
                    }
                }
            } else if self.modes.extended && self.eat("#") {
                self.take(usize::MAX, |c| c != '\n');
            } else if self.modes.extended && self.rest.starts_with([' ', '\t', '\n', '\r', '\x0c'])
            {
                self.next();
            } else {
                return Ok(());
            }
        }
    }

    /// The branches up to the end of the pattern, or of the group.
    fn alternatives(&mut self, group: bool) -> Result<Node> {
        let mut branches = Vec::new();
        let mut items = Vec::new();
        // Whether something that takes no text, `(?i)`, stands before.
        let mut bare = false;
        loop {
            self.skip()?;
            match self.peek() {
                None if group => return Err("end pattern with unmatched parenthesis".into()),
                None => break,
                Some(')') if group => {
                    self.next();
                    break;
                }
                Some(')') => return Err("unmatched close parenthesis".into()),
                Some('|') => {
                    self.next();
                    branches.push(sequence(std::mem::take(&mut items)));
                }
                Some(_) => {
                    if let Some((min, max)) = self.repeat()? {
                        let node = items.pop().filter(|_| !bare).ok_or(NO_TARGET)?;
                        items.push(self.repeated(node, min, max)?);
                    } else {
                        let count = items.len();
                        self.atom(&mut items)?;
                        bare = items.len() == count;
                    }
                }
            }
        }
        let last = sequence(items);
        if branches.is_empty() {
            return Ok(last);
        }
        branches.push(last);
        Ok(Node::Alt(branches))
    }

    /// The counts of `*`, `+`, `?` or an interval. A `{` that begins none
    /// stands for itself.
    fn repeat(&mut self) -> Result<Option<(usize, Option<usize>)>> {
        let counts = match self.peek() {
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('?') => (0, Some(1)),
            Some('{') => return self.interval(),
            _ => return Ok(None),
        };
        self.next();
        Ok(Some(counts))
    }

    fn interval(&mut self) -> Result<Option<(usize, Option<usize>)>> {
        let start = self.rest;
        self.next();
        if let Some(min) = self.count()? {
            let max = match self.eat(",") {
                true => self.count()?,
                false => Some(min),
            };
            if self.eat("}") {
                if max.is_some_and(|max| max < min) {
                    return Err("upper is smaller than lower in repeat range".into());
                }
                return Ok(Some((min, max)));
            }
        }
        self.rest = start;
        Ok(None)
    }

    fn count(&mut self) -> Result<Option<usize>> {
        let digits = self.take(usize::MAX, |c| c.is_ascii_digit());
        match digits.parse() {
            Ok(n) if n <= REPEATS => Ok(Some(n)),
            _ if digits.is_empty() => Ok(None),
            _ => Err(TOO_OFTEN.into()),
        }
    }

    fn repeated(&mut self, node: Node, min: usize, max: Option<usize>) -> Result<Node> {
        if !repeatable(&node) {
            return Err(BAD_TARGET.into());
        }
        let shape = shape(&node);
        let times = max.unwrap_or(min);
        if shape.times.saturating_mul(times) > REPEATS {
            return Err(TOO_OFTEN.into());
        }
        if shape.goes_on && !shape.idle && (max.is_none() || times > 1) {
            return Err(
                "a repeated group with a branch that can be empty before others \
                        is not supported"
                    .into(),
            );
        }
        let greed = if self.eat("?") {
            Greed::Lazy
        } else if self.eat("+") {
            Greed::Possessive
        } else {
            Greed::Greedy
        };
        Ok(Node::Repeat {
            node: Box::new(node),
            min,
            max,
            greed,
        })
    }

    fn char(&self, c: char) -> Node {
        let any_case = self.modes.any_case;
        Node::Char { c, any_case }
    }

    /// The next piece of the pattern; not a repetition, a bar or a closing
    /// parenthesis.
    fn atom(&mut self, items: &mut Vec<Node>) -> Result<()> {
        let modes = self.modes;
        let node = match self.next().unwrap_or_default() {
            '(' => match self.group()? {
                Some(node) => node,
                None => return Ok(()),
            },
            '\\' => return self.escape(items),
            '[' => Node::Set(self.class()?),
            '.' if modes.dot_all => anything(),
            '.' => set(r"\n", true),
            '^' if modes.lines => Node::Anchor(Anchor::LineStart),
            '^' => Node::Anchor(Anchor::Start),
            '$' if modes.lines => Node::Anchor(Anchor::LineEnd),
            '$' => Node::Anchor(Anchor::LastLine),
            c => self.char(c),
        };
        items.push(node);
        Ok(())
    }

    /// Behind an opening parenthesis. Modes alone, `(?i)`, are no piece of
    /// the pattern; they last to the end of the group they are in.
    fn group(&mut self) -> Result<Option<Node>> {
        let outer = self.modes;
        self.depth += 1;
        if self.depth > DEPTH {
            return Err("parse depth limit over".into());
        }
        let node = self.group_body();
        self.depth -= 1;
        if !matches!(node, Ok(None)) {
            self.modes = outer;
        }
        node
    }

    fn group_body(&mut self) -> Result<Option<Node>> {
        if self.rest.starts_with('*') {
            return Err("callouts are not supported".into());
        }
        if !self.eat("?") {
            self.names.push(None);
            return Ok(Some(Node::Capture(Box::new(self.alternatives(true)?))));
        }
        for (start, look) in [
            ("=", Look::Ahead),
            ("!", Look::NotAhead),
            ("<=", Look::Behind),
            ("<!", Look::NotBehind),
        ] {
            if self.eat(start) {
                let body = self.alternatives(true)?;
                if matches!(look, Look::Behind | Look::NotBehind) && !fits_behind(&body) {
                    return Err("invalid pattern in look-behind".into());
                }
                return Ok(Some(Node::Look(look, Box::new(body))));
            }
        }
        let node = match self.next().ok_or(IN_GROUP)? {
            ':' => self.alternatives(true)?,
            '>' => Node::Atomic(Box::new(self.alternatives(true)?)),
            c @ ('<' | '\'') => {
                let name = self.name(c)?;
                if Self::is_number(name) {
                    return Err(format!("invalid group name <{name}>").into());
                }
                self.names.push(Some(name.to_owned()));
                Node::Capture(Box::new(self.alternatives(true)?))
            }
            '~' => return Err("absent functions (?~...) are not supported".into()),
            '(' => return Err("conditions (?(...)...) are not supported".into()),
            '{' => return Err("callouts are not supported".into()),
            c if matches!(c, '&' | 'R')
                || c.is_ascii_digit()
                || matches!(c, '+' | '-') && self.peek().is_some_and(|c| c.is_ascii_digit()) =>
            {
                return Err(CALL.into());
            }
            c => return self.set_modes(c),
        };
        Ok(Some(node))
    }

    /// `(?i-x)` and `(?i-x:…)`, from the first letter on.
    fn set_modes(&mut self, first: char) -> Result<Option<Node>> {
        let mut c = first;
        let mut on = true;
        if c == ')' || c == ':' {
            return Err(BAD_GROUP.into());
        }
        loop {
            match c {
                '-' => on = false,
                'i' => self.modes.any_case = on,
                'x' => self.modes.extended = on,
                's' => self.modes.dot_all = on,
                'm' => self.modes.lines = on,
                ')' => return Ok(None),
                ':' => {
                    let body = self.alternatives(true)?;
                    return Ok(Some(Node::Group(Box::new(body))));
                }
                _ => return Err(BAD_GROUP.into()),
            }
            c = self.next().ok_or(IN_GROUP)?;
        }
    }

    /// A name up to the sign that closes what `open` opened.
    fn name(&mut self, open: char) -> Result<&'p str> {
        let close = if open == '<' { '>' } else { open };
        let name = self.take(usize::MAX, |c| c != close && c != ')');
        if self.next() != Some(close) {
            return Err(format!("invalid group name <{name}>").into());
        }
        let letters = name.strip_prefix(['-', '+']).unwrap_or(name);
        if name.is_empty() {
            Err("group name is empty".into())
        } else if letters.is_empty() {
            Err(format!("invalid group name <{name}>").into())
        } else if letters.contains(|c: char| !c.is_alphanumeric() && c != '_') {
            Err(format!("invalid char in group name <{name}>").into())
        } else {
            Ok(name)
        }
    }

    fn is_number(name: &str) -> bool {
        name.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+')
    }

    /// The groups a back-reference names; with a sign the number counts from
    /// here.
    fn reference(&mut self, name: &str) -> Result<Vec<usize>> {
        if !Self::is_number(name) {
            let groups = (1..).zip(&self.names);
            let groups = groups.filter(|(_, other)| other.as_deref() == Some(name));
            let groups: Vec<_> = groups.map(|(group, _)| group).collect();
            return match groups.is_empty() {
                true => Err(format!("undefined name <{name}> reference").into()),
                false => Ok(groups),
            };
        }
        let invalid = |_| Refusal::from(format!("invalid group name <{name}>"));
        let n: isize = name.parse().map_err(invalid)?;
        let here = self.names.len().cast_signed();
        let group = match name.as_bytes()[0] {
            b'-' => here + 1 + n,
            b'+' => here.saturating_add(n),
            _ => n,
        };
        if n == 0 || group < 1 {
            return Err(BAD_REFERENCE.into());
        }
        self.highest = self.highest.max(group.unsigned_abs());
        Ok(vec![group.unsigned_abs()])
    }

    fn backref(&self, groups: Vec<usize>) -> Node {
        Node::Backref {
            groups,
            any_case: self.modes.any_case,
        }
    }

    /// Behind a backslash, outside of a class.
    fn escape(&mut self, items: &mut Vec<Node>) -> Result<()> {
        let before = self.rest;
        let c = self.next().ok_or("end pattern at escape")?;
        let node = match c {
            'w' | 'W' => set(LETTER, c == 'W'),
            'd' | 'D' => set(r"\p{Nd}", c == 'D'),
            's' | 'S' => set(r"\s", c == 'S'),
            'b' | 'B' => Node::Anchor(Anchor::Word(c == 'b')),
            'A' => Node::Anchor(Anchor::Start),
            'z' => Node::Anchor(Anchor::End),
            'Z' => Node::Anchor(Anchor::LastLine),
            'G' => Node::Anchor(Anchor::Search),
            'K' => {
                self.keeps = true;
                Node::Keep
            }
            'R' => Node::LineBreak,
            'N' => set(r"\n", true),
            'O' => anything(),
            'X' | 'y' | 'Y' => {
                return Err(format!(r"\{c}, a grapheme cluster, is not supported").into());
            }
            'p' | 'P' if self.rest.starts_with('{') => {
                let (items, negated) = self.property(c == 'P')?;
                set(if items == WORD { LETTER } else { &items }, negated)
            }
            'Q' => {
                let end = self.rest.find(r"\E");
                let quoted = &self.rest[..end.unwrap_or(self.rest.len())];
                self.rest = end.map_or("", |end| &self.rest[end + 2..]);
                items.extend(quoted.chars().map(|c| self.char(c)));
                return Ok(());
            }
            'k' if self.rest.starts_with(['<', '\'']) => {
                let open = self.next().unwrap_or_default();
                let name = self.name(open)?;
                let groups = self.reference(name)?;
                self.backref(groups)
            }
            'g' if self.rest.starts_with(['<', '\'']) => return Err(CALL.into()),
            '1'..='9' => {
                self.rest = before;
                let digits = self.take(usize::MAX, |c| c.is_ascii_digit());
                match digits.parse() {
                    Ok(group) if group <= 9 || group <= self.names.len() => {
                        self.highest = self.highest.max(group);
                        self.backref(vec![group])
                    }
                    _ => {
                        self.rest = before;
                        self.escaped()?
                    }
                }
            }
            _ => {
                self.rest = before;
                self.escaped()?
            }
        };
        items.push(node);
        Ok(())
    }

    fn escaped(&mut self) -> Result<Node> {
        let c = self.code()?;
        Ok(self.char(c))
    }

    /// Behind the backslash of an escape for a character: `\n`, `\x41`,
    /// `\x{41}`, `\011`; any other character is meant as it is.
    fn code(&mut self) -> Result<char> {
        let octal = self.take(3, |c| ('0'..='7').contains(&c));
        if !octal.is_empty() {
            return byte(octal, 8);
        }
        let hex = |c: char| c.is_ascii_hexdigit();
        let braces = self.rest.get(1..).and_then(|rest| rest.strip_prefix('{'));
        Ok(match self.next().ok_or("end pattern at escape")? {
            'x' if braces.is_some_and(|code| code.starts_with(hex)) => {
                self.next();
                let digits = self.take(usize::MAX, hex);
                if self.rest.starts_with([' ', '\n']) {
                    return Err(r"several characters in \x{...} are not supported".into());
                }
                let code = u32::from_str_radix(digits, 16).ok();
                let c = code.and_then(char::from_u32).filter(|_| self.eat("}"));
                c.ok_or("invalid code point value")?
            }
            // Without digits it is the letter at the end of the pattern and before
            // a brace, and the character 0 elsewhere.
            'x' if self.rest.is_empty() || self.rest.starts_with('{') => 'x',
            'x' if !self.rest.starts_with(hex) => '\0',
            'x' => byte(self.take(2, hex), 16)?,
            'o' if braces.is_some_and(|code| code.starts_with(|c| ('0'..='7').contains(&c))) => {
                return Err(r"\o{...} is not supported".into());
            }
            'c' => return Err(r"\c is not supported".into()),
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            'f' => '\x0c',
            'a' => '\x07',
            'e' => '\x1b',
            c => c,
        })
    }

    /// `{Name}` or `{^Name}` behind `\p`: the items of a class, and whether
    /// all others are meant.
    fn property(&mut self, negated: bool) -> Result<(String, bool)> {
        self.next();
        let negated = negated != self.eat("^");
        let name = self.take(usize::MAX, |c| c != '}');
        let invalid = || Refusal::from(format!("invalid character property name {{{name}}}"));
        if !self.eat("}") || name.contains(|c: char| !c.is_alphanumeric() && !" -_".contains(c)) {
            return Err(invalid());
        }
        let plain = |c: &char| !matches!(c, ' ' | '-' | '_');
        let lower: String = name.chars().filter(plain).collect();
        let items = match lower.to_lowercase().as_str() {
            "alnum" => ALNUM,
            "blank" => BLANK,
            "graph" => return Ok((NOT_GRAPH.to_owned(), !negated)),
            "print" => return Ok((NOT_PRINT.to_owned(), !negated)),
            "newline" => r"\n",
            "posixpunct" => r"\p{P}\p{S}",
            "word" => WORD,
            "xdigit" => HEX,
            // Blocks: the engine has only scripts.
            block if block.starts_with("in") && block != "inherited" => return Err(invalid()),
            _ => {
                let items = format!(r"\p{{{name}}}");
                fancy_regex::Regex::new(&items).map_err(|_| invalid())?;
                return Ok((items, negated));
            }
        };
        Ok((items.to_owned(), negated))
    }

    /// Behind an opening bracket.
    fn class(&mut self) -> Result<Set> {
        let mut out = Set {
            items: String::new(),
            negated: self.eat("^"),
            any_case: false,
            ranges: Vec::new(),
        };
        let mut before = Before::Start;
        if self.rest.starts_with(']') {
            // It stands for itself when another one closes the class.
            if !closes(&self.rest[1..]) {
                return Err("empty char-class".into());
            }
            self.next();
            before = Before::Char(']');
        }
        loop {
            let item = match self.next().ok_or("premature end of char-class")? {
                ']' => break,
                '-' => match before {
                    Before::Char(from) if !self.rest.starts_with(']') => {
                        before = Before::Range(from);
                        continue;
                    }
                    _ => Item::Char('-'),
                },
                c => self.class_item(c)?,
            };
            before = match (item, before) {
                (Item::Set(_), Before::Range(_)) => {
                    return Err("char-class value at end of range".into());
                }
                (Item::Char(to), Before::Range(from)) if from > to => {
                    return Err("empty range in char class".into());
                }
                (Item::Char(to), Before::Range(from)) => {
                    out.ranges.push((from, to));
                    Before::Set
                }
                (item, before) => {
                    if let Before::Char(c) = before {
                        out.ranges.push((c, c));
                    }
                    match item {
                        Item::Char(c) => Before::Char(c),
                        Item::Set(items) => {
                            out.items.push_str(&items);
                            Before::Set
                        }
                    }
                }
            };
        }
        if let Before::Char(c) = before {
            out.ranges.push((c, c));
        }
        out.any_case = self.modes.any_case;
        Ok(out)
    }

    /// One piece of a class that begins with `c`.
    fn class_item(&mut self, c: char) -> Result<Item> {
        // Where the case does not matter, all but the letters of one case are
        // these letters too. The engine takes them away with both cases.
        let any_case = self.modes.any_case;
        let items = |items: &str, negated| {
            Item::Set(match negated {
                true if any_case && is_cased(items) => {
                    format!(r"[^{items}]\p{{Changes_When_Casemapped}}")
                }
                true => format!("[^{items}]"),
                false => items.to_owned(),
            })
        };
        if c == '[' && self.rest.starts_with(':') {
            let end = self.rest[1..].find(|c: char| c != '^' && !c.is_alphabetic());
            let name = &self.rest[1..=end.unwrap_or_default()];
            if name.is_empty() || !self.rest[1 + name.len()..].starts_with(":]") {
                return Ok(Item::Char(c));
            }
            self.rest = &self.rest[name.len() + 3..];
            let (negated, name) = match name.strip_prefix('^') {
                Some(name) => (true, name),
                None => (false, name),
            };
            let set = match name {
                "alnum" => ALNUM,
                "alpha" => r"\p{Alphabetic}",
                "blank" => BLANK,
                "cntrl" => r"\p{Cc}",
                "digit" => r"\p{Nd}",
                "graph" => return Ok(items(NOT_GRAPH, !negated)),
                "lower" => r"\p{Lowercase}",
                "print" => return Ok(items(NOT_PRINT, !negated)),
                "punct" => r"\p{P}\p{S}",
                "space" => r"\s",
                "upper" => r"\p{Uppercase}",
                "xdigit" => HEX,
                "ascii" => r"\x00-\x7F",
                "word" => WORD,
                _ => return Err("invalid POSIX bracket type".into()),
            };
            return Ok(items(set, negated));
        }
        if c != '\\' {
            return Ok(Item::Char(c));
        }
        let set = match self.peek().ok_or("end pattern at escape")? {
            c @ ('w' | 'W') => items(WORD, c == 'W'),
            c @ ('d' | 'D') => items(r"\p{Nd}", c == 'D'),
            c @ ('s' | 'S') => items(r"\s", c == 'S'),
            c @ ('p' | 'P') if self.rest[1..].starts_with('{') => {
                self.next();
                let (set, negated) = self.property(c == 'P')?;
                return Ok(items(&set, negated));
            }
            'b' => {
                self.next();
                return Ok(Item::Char('\x08'));
            }
            _ => {
                return Ok(Item::Char(self.code()?));
            }
        };
        self.next();
        Ok(set)
    }
}

/// A piece of a class.
enum Item {
    Char(char),
    /// The items of a set.
    Set(String),
}

/// What stands before a place in a class.
#[derive(Clone, Copy)]
enum Before {
    Start,
    Char(char),
    /// A character and a hyphen.
    Range(char),
    /// A set or a whole range: a hyphen behind it stands for itself.
    Set,
}

/// Whether there is a bracket in `rest` that closes a class.
fn closes(rest: &str) -> bool {
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            ']' => return true,
            '\\' => _ = chars.next(),
            _ => {}
        }
    }
    false
}

/// Whether the items of a class are the letters of one case.
fn is_cased(items: &str) -> bool {
    let name = items.strip_prefix(r"\p{").unwrap_or_default();
    let name = name.to_lowercase();
    ["lu}", "ll}", "lt}"].contains(&name.as_str())
        || ["lower", "upper", "title", "casefolded"]
            .iter()
            .any(|part| name.contains(part))
}

/// The character of a byte. Oniguruma puts longer ones together of several.
fn byte(digits: &str, radix: u32) -> Result<char> {
    match u8::from_str_radix(digits, radix) {
        Ok(byte) if byte.is_ascii() => Ok(char::from(byte)),
        Ok(_) => Err("bytes beyond ASCII are not supported".into()),
        Err(_) => Err("too big number".into()),
    }
}

/// The pieces of a branch. The ones of a group without a number or modes are
/// a part of it: `(?:s)s` is `ss`.
fn sequence(items: Vec<Node>) -> Node {
    let mut nodes = Vec::with_capacity(items.len());
    for node in items {
        match node {
            // Nothing keeps two characters apart.
            Node::Seq(inner) if !inner.is_empty() => nodes.extend(inner),
            node => nodes.push(node),
        }
    }
    Node::Seq(nodes)
}

fn set(items: &str, negated: bool) -> Node {
    Node::Set(Set {
        items: items.to_owned(),
        negated,
        any_case: false,
        ranges: Vec::new(),
    })
}

fn anything() -> Node {
    set(r"\x00-\x{10FFFF}", false)
}

fn repeatable(node: &Node) -> bool {
    match node {
        Node::Anchor(_) | Node::Look(..) | Node::Keep => false,
        // A group of one piece is that piece.
        Node::Seq(nodes) if nodes.len() == 1 => repeatable(&nodes[0]),
        Node::Alt(nodes) => nodes.iter().all(repeatable),
        _ => true,
    }
}

/// How a node takes part in a repetition.
#[derive(Clone, Copy)]
pub(super) struct Shape {
    /// It never takes a character.
    pub(super) idle: bool,
    /// It can take none.
    empty: bool,
    /// It can take none and has something else to try after that. A round of
    /// a loop that takes nothing is the last one, and the engine goes on.
    goes_on: bool,
    /// The largest product of nested counts.
    times: usize,
    /// How many characters it takes, when that is always the same.
    length: Option<usize>,
}

/// Whether the branches of a look-behind have a length each, as Oniguruma
/// wants it. Only a repetition at the start may be of any.
fn fits_behind(body: &Node) -> bool {
    let branches = match body {
        Node::Alt(branches) => branches.as_slice(),
        body => std::slice::from_ref(body),
    };
    branches.iter().all(|branch| match branch {
        Node::Seq(nodes) => {
            let first = matches!(nodes.first(), Some(Node::Repeat { .. }));
            let rest = &nodes[usize::from(first)..];
            rest.iter().all(|node| shape(node).length.is_some())
        }
        branch => shape(branch).length.is_some(),
    })
}

pub(super) fn shape(node: &Node) -> Shape {
    let leaf = |length| Shape {
        idle: length == Some(0),
        empty: length != Some(1),
        goes_on: false,
        times: 1,
        length,
    };
    let join = |l: Shape, r: Shape| Shape {
        idle: l.idle && r.idle,
        times: l.times.max(r.times),
        ..l
    };
    match node {
        Node::Char { .. } | Node::Set(_) => leaf(Some(1)),
        Node::LineBreak => Shape {
            length: None,
            ..leaf(Some(1))
        },
        Node::Backref { .. } => leaf(None),
        Node::Keep | Node::Anchor(_) => leaf(Some(0)),
        Node::Look(_, node) => Shape {
            times: shape(node).times,
            ..leaf(Some(0))
        },
        Node::Seq(nodes) => nodes.iter().map(shape).fold(leaf(Some(0)), |l, r| {
            let empty = l.empty && r.empty;
            Shape {
                empty,
                goes_on: empty && (l.goes_on || r.goes_on),
                length: l.length.zip(r.length).map(|(l, r)| l.saturating_add(r)),
                ..join(l, r)
            }
        }),
        Node::Alt(nodes) => {
            let shapes = nodes.iter().map(shape);
            let joined = shapes.reduce(|l, r| Shape {
                empty: l.empty || r.empty,
                goes_on: l.empty || r.goes_on,
                length: l.length.filter(|_| l.length == r.length),
                ..join(l, r)
            });
            joined.unwrap_or(leaf(Some(0)))
        }
        Node::Capture(node) | Node::Group(node) => shape(node),
        Node::Atomic(node) => Shape {
            goes_on: false,
            ..shape(node)
        },
        Node::Repeat {
            node,
            min,
            max,
            greed,
        } => {
            let inner = shape(node);
            let empty = *min == 0 || inner.empty;
            Shape {
                idle: inner.idle || *max == Some(0),
                empty,
                goes_on: empty
                    && match greed {
                        Greed::Greedy => inner.goes_on,
                        Greed::Lazy => *max != Some(0),
                        Greed::Possessive => false,
                    },
                times: inner.times.saturating_mul(max.unwrap_or(*min).max(1)),
                length: (inner.length.filter(|_| *max == Some(*min)))
                    .map(|length| length.saturating_mul(*min)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOES_ON: &str =
        "a repeated group with a branch that can be empty before others is not supported";

    fn read(pattern: &str) -> Result<Syntax> {
        parse(pattern, Modes::default())
    }

    #[test]
    fn groups_and_names() {
        let names = read("(a)(?<x>b)(?:c)(?<y>d)").unwrap().names;
        assert_eq!(names, [None, Some("x".to_owned()), Some("y".to_owned())]);
    }

    #[test]
    fn spellings_of_the_same() {
        for (l, r) in [
            (r"\x41\101\x{41}", "AAA"),
            (r"\x{\x{g}\xg[\x]\x", r"x\{x\{g\}\x00g[\x00]x"),
            (r"\a\e\t", r"\x07\x1b\x09"),
            (r"\h\H\v", "hHv"),
            (r"\Qa.b\E", r"a\.b"),
            ("a(?#b)c", "ac"),
            ("(?:a)b", "ab"),
            ("a{b", r"a\{b"),
            ("a{,2}", r"a\{,2}"),
            (r"\p{^Lu}", r"\P{Lu}"),
            (r"(a)\k<-1>", r"(a)\1"),
        ] {
            assert_eq!(read(l).unwrap().tree, read(r).unwrap().tree, "{l} {r}");
        }
    }

    #[test]
    fn blanks_with_x() {
        let extended = Modes {
            extended: true,
            ..Modes::default()
        };
        let found = parse("a [ ] [#] # b\nc", extended).unwrap();
        assert_eq!(found.tree, read("a[ ][#]c").unwrap().tree);
    }

    #[test]
    fn refusals() {
        for (pattern, expected) in [
            ("(", "end pattern with unmatched parenthesis"),
            (")", "unmatched close parenthesis"),
            ("(?", "end pattern in group"),
            ("(?P<x>a)", "undefined group option"),
            ("*", "target of repeat operator is not specified"),
            ("a(?i)*", "target of repeat operator is not specified"),
            ("^*", "target of repeat operator is invalid"),
            ("a{3,2}", "upper is smaller than lower in repeat range"),
            ("(?<=ab*)c", "invalid pattern in look-behind"),
            ("(?<!a(?:b|cd))c", "invalid pattern in look-behind"),
            ("a{100001}", "too big number for repeat range"),
            ("((a{0}){1000}){1000}", "too big number for repeat range"),
            ("[]", "empty char-class"),
            ("[a", "premature end of char-class"),
            ("[b-a]", "empty range in char class"),
            (r"[a-\d]", "char-class value at end of range"),
            ("[[:foo:]]", "invalid POSIX bracket type"),
            (r"\", "end pattern at escape"),
            (r"\777", "too big number"),
            (r"\x{110000}", "invalid code point value"),
            (r"\x{1", "invalid code point value"),
            (r"\p{Foo}", "invalid character property name {Foo}"),
            (r"(a)\2", "invalid backref number/name"),
            (r"(a)\k<-2>", "invalid backref number/name"),
            (r"\k<x>", "undefined name <x> reference"),
            ("(?<>a)", "group name is empty"),
            ("(?<1>a)", "invalid group name <1>"),
            ("(?<a-b>a)", "invalid char in group name <a-b>"),
            // What jq has and this does not.
            (r"\X", r"\X, a grapheme cluster, is not supported"),
            (r"\xe9", "bytes beyond ASCII are not supported"),
            (
                r"\x{41 42}",
                r"several characters in \x{...} are not supported",
            ),
            (r"\o{101}", r"\o{...} is not supported"),
            (r"\cA", r"\c is not supported"),
            ("(*FAIL)", "callouts are not supported"),
            ("(?~a)", "absent functions (?~...) are not supported"),
            ("(a)(?(1)b)", "conditions (?(...)...) are not supported"),
            (r"(a)\g<1>", CALL),
            ("(?R)", CALL),
            ("(?<x>a)(?&x)", CALL),
            ("(a)(?-1)", CALL),
            (r"(?:a*|\.)+", GOES_ON),
            (r"(a*b*|\.){2}", GOES_ON),
            ("(?:a*?)*", GOES_ON),
        ] {
            let found = read(pattern).err();
            assert_eq!(found.as_deref(), Some(expected), "{pattern}");
        }
        let deep = "(".repeat(DEPTH + 1);
        assert_eq!(read(&deep).err().as_deref(), Some("parse depth limit over"));
    }

    #[test]
    fn repetitions_of_what_can_be_empty() {
        for pattern in [
            r"(?:\.|a*)+",
            "(?:a*|b)?",
            "(?:(?>a*|b)c?)*",
            "(?i:^|$)*",
            "(a|)+",
        ] {
            assert!(read(pattern).is_ok(), "{pattern}");
        }
    }
}
