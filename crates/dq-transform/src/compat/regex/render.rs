//! A pattern that was read, written down for the engine.
//!
//! Everything is spelled out: no modes are left, every literal is escaped and
//! every set stands in brackets. The groups keep their numbers.

use std::fmt::Write as _;
use std::sync::LazyLock;

use super::syntax::{Anchor, Greed, LETTER, Look, Node, Set, shape};

/// What is known of the text. It allows simpler patterns, which the engine
/// runs without backtracking.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Traits {
    /// It has no characters behind this one, which is `\x7f`, `\u{7ff}` or the
    /// very last one. Sets that are cut there make much smaller patterns.
    pub(super) last: char,
    /// It ends with a line break.
    pub(super) broken: bool,
    /// There are some of [`ODD`] in it.
    pub(super) odd: bool,
}

/// The characters that belong to words either for the engine or for
/// Oniguruma, not for both.
pub(super) const ODD: [char; 8] = [
    '\u{b2}', '\u{b3}', '\u{b9}', '\u{bc}', '\u{bd}', '\u{be}', '\u{200c}', '\u{200d}',
];

/// What `node` matches in a text with `traits`, as the engine reads it.
/// With `greedy` no repetition is lazy: the longest match is the same with
/// both.
pub(super) fn render(node: &Node, traits: Traits, greedy: bool) -> String {
    let mut out = Renderer {
        text: String::new(),
        traits,
        greedy,
        behind: false,
    };
    out.node(node);
    out.text
}

struct Renderer {
    text: String,
    traits: Traits,
    greedy: bool,
    /// Whether this is inside of a look-behind.
    behind: bool,
}

impl Renderer {
    fn within(&mut self, open: &str, node: &Node) {
        self.text.push_str(open);
        self.node(node);
        self.text.push(')');
    }

    fn node(&mut self, node: &Node) {
        match node {
            Node::Char { .. } => self.chars(std::slice::from_ref(node)),
            Node::Set(set) => self.set(set),
            Node::LineBreak => self
                .text
                .push_str(r"(?>\r\n|[\n-\r\x{85}\x{2028}\x{2029}])"),
            Node::Keep => self.text.push_str(r"\K"),
            Node::Anchor(anchor) => self.anchor(*anchor),
            Node::Seq(nodes) => {
                let mut rest = nodes.as_slice();
                while let Some(first) = rest.first() {
                    let is_char = |node: &&Node| matches!(node, Node::Char { .. });
                    let chars = rest.iter().take_while(is_char).count();
                    if chars > 0 {
                        self.chars(&rest[..chars]);
                    } else if matches!(first, Node::Alt(_)) {
                        self.within("(?:", first);
                    } else {
                        self.node(first);
                    }
                    rest = &rest[chars.max(1)..];
                }
            }
            Node::Alt(nodes) => {
                for (i, node) in nodes.iter().enumerate() {
                    if i > 0 {
                        self.text.push('|');
                    }
                    self.node(node);
                }
            }
            Node::Capture(node) => self.within("(", node),
            Node::Group(node) => self.within("(?:", node),
            Node::Atomic(node) => self.atomic(|out| out.node(node)),
            Node::Look(look, node) => {
                let open = match look {
                    Look::Ahead => "(?=",
                    Look::NotAhead => "(?!",
                    Look::Behind => "(?<=",
                    Look::NotBehind => "(?<!",
                };
                let outer = self.behind;
                self.behind |= matches!(look, Look::Behind | Look::NotBehind);
                self.within(open, node);
                self.behind = outer;
            }
            Node::Repeat {
                node,
                min,
                max,
                greed,
            } => self.repeat(node, *min, *max, *greed),
            Node::Backref { groups, any_case } => {
                self.text.push_str(match any_case {
                    true => "(?i:(?>",
                    false => "(?>",
                });
                for (i, group) in groups.iter().rev().enumerate() {
                    let bar = if i > 0 { "|" } else { "" };
                    self.push(format_args!(r"{bar}(?:\{group})"));
                }
                self.text.push_str(if *any_case { "))" } else { ")" });
            }
        }
    }

    fn push(&mut self, text: std::fmt::Arguments) {
        // Writing to a string does not fail.
        let _ = self.text.write_fmt(text);
    }

    /// What `body` writes, once it has matched, gives nothing back. A lazy
    /// repetition in it is not the same as a greedy one.
    fn atomic(&mut self, body: impl FnOnce(&mut Self)) {
        let greedy = std::mem::replace(&mut self.greedy, false);
        self.text.push_str("(?>");
        body(self);
        self.text.push(')');
        self.greedy = greedy;
    }

    fn repeat(&mut self, node: &Node, min: usize, max: Option<usize>, greed: Greed) {
        if greed == Greed::Possessive {
            return self.atomic(|out| out.repeat(node, min, max, Greed::Greedy));
        }
        let lazy = greed == Greed::Lazy && !self.greedy;
        if shape(node).idle {
            // It is there or not, however often it is looked for; the engine
            // has no repetitions of it.
            let (before, behind) = match min {
                _ if max == Some(0) => ("(?:|(?!)", ")"),
                0 if lazy => ("(?:|(?:", "))"),
                0 => ("(?:(?:", ")|)"),
                _ => ("(?:", ")"),
            };
            self.text.push_str(before);
            self.node(node);
            self.text.push_str(behind);
            return;
        }
        self.within("(?:", node);
        match (min, max) {
            (0, None) => self.text.push('*'),
            (1, None) => self.text.push('+'),
            (0, Some(1)) => self.text.push('?'),
            (min, None) => self.push(format_args!("{{{min},}}")),
            (min, Some(max)) => self.push(format_args!("{{{min},{max}}}")),
        }
        if lazy {
            self.text.push('?');
        }
    }

    fn anchor(&mut self, anchor: Anchor) {
        let broken = self.traits.broken;
        let text = match anchor {
            Anchor::Start => r"\A",
            Anchor::End => r"\z",
            Anchor::LastLine if broken => r"(?:\z|(?=\n\z))",
            Anchor::LastLine => r"\z",
            Anchor::LineStart if broken => r"(?:\A|(?<=\n)(?!\z))",
            Anchor::LineStart => "(?m:^)",
            Anchor::LineEnd => "(?m:$)",
            Anchor::Search => r"\G",
            Anchor::Word(true) if !self.traits.odd => r"\b",
            Anchor::Word(false) if !self.traits.odd => r"\B",
            Anchor::Word(edge) => {
                let (inner, outer) = if edge { ("!", "=") } else { ("=", "!") };
                return self.push(format_args!(
                    "(?:(?<=[{LETTER}])(?{inner}[{LETTER}])|(?<![{LETTER}])(?{outer}[{LETTER}]))"
                ));
            }
        };
        self.text.push_str(text);
    }

    fn set(&mut self, set: &Set) {
        // A letter that stands for several, as the sharp s for ss, does so
        // in a class too.
        let mut others = Vec::new();
        if set.any_case && !set.negated && !self.behind {
            let named = |c: char| {
                set.ranges
                    .iter()
                    .any(|(from, to)| (*from..=*to).contains(&c))
            };
            others.extend(UNFOLDED.iter().filter(|(c, _)| named(*c)));
            self.text
                .push_str(if others.is_empty() { "" } else { "(?:" });
        }
        if set.any_case {
            self.text.push_str("(?i:");
        }
        // A set within brackets of its own could be taken for a POSIX one: the
        // engine drops the escape of a colon.
        let is_cut = self.traits.last < char::MAX;
        if is_cut {
            self.push(format_args!(
                r"[\x00-\x{{{:x}}}&&",
                u32::from(self.traits.last)
            ));
        }
        self.text.push_str(match (is_cut, set.negated) {
            (_, true) => "[^",
            (true, false) => "",
            (false, false) => "[",
        });
        self.text.push_str(&set.items);
        for (from, to) in &set.ranges {
            self.push(format_args!(r"\x{{{:x}}}", u32::from(*from)));
            if from != to {
                self.push(format_args!(r"-\x{{{:x}}}", u32::from(*to)));
            }
        }
        self.text.push(']');
        if is_cut && set.negated {
            self.text.push(']');
        }
        if set.any_case {
            self.text.push(')');
        }
        for (_, letters) in &others {
            self.text.push('|');
            letters.chars().for_each(|c| self.char(c, true));
        }
        if !others.is_empty() {
            self.text.push(')');
        }
    }

    /// Characters one after another, with the letters that stand for several
    /// of them where the case does not matter.
    fn chars(&mut self, nodes: &[Node]) {
        let chars: Vec<(char, bool)> = nodes
            .iter()
            .filter_map(|node| match node {
                Node::Char { c, any_case } => Some((*c, *any_case)),
                _ => None,
            })
            .collect();
        let mut at = 0;
        while let Some(&(c, any_case)) = chars.get(at) {
            if !any_case || self.behind {
                self.char(c, any_case);
                at += 1;
                continue;
            }
            let same = |rest: &[(char, bool)], letters: &str| {
                let mut rest = rest.iter();
                letters.chars().all(|c| {
                    rest.next()
                        .is_some_and(|(other, i)| *i && fold(*other) == c)
                })
            };
            let whole = UNFOLDED.iter().find(|(other, _)| *other == c);
            // Three letters go before two.
            let longest = UNFOLDED
                .iter()
                .filter(|(_, letters)| same(&chars[at..], letters))
                .max_by_key(|(_, letters)| letters.chars().count());
            let Some((_, letters)) = longest.or(whole) else {
                self.char(c, true);
                at += 1;
                continue;
            };
            self.text.push_str("(?:");
            letters.chars().for_each(|c| self.char(c, true));
            let last = self.traits.last;
            let single = UNFOLDED.iter().filter(|(_, same)| same == letters);
            for (other, _) in single.filter(|(other, _)| *other <= last) {
                self.text.push('|');
                self.char(*other, false);
            }
            self.text.push(')');
            at += match longest {
                Some(_) => letters.chars().count(),
                None => 1,
            };
        }
    }

    fn char(&mut self, c: char, any_case: bool) {
        if any_case && self.traits.last.is_ascii() && c.is_ascii_alphabetic() {
            let (upper, lower) = (c.to_ascii_uppercase(), c.to_ascii_lowercase());
            self.push(format_args!("[{upper}{lower}]"));
        } else if any_case && (c.to_lowercase().ne([c]) || c.to_uppercase().ne([c])) {
            self.push(format_args!("(?i:{c})"));
        } else if c.is_ascii() && !c.is_ascii_alphanumeric() {
            self.push(format_args!(r"\x{{{:x}}}", u32::from(c)));
        } else {
            self.text.push(c);
        }
    }
}

/// The letter Unicode takes `c` for where the case does not matter.
fn fold(c: char) -> char {
    let mut upper = c.to_uppercase();
    match (c, upper.next(), upper.next()) {
        // The capital of the dotless i is another letter's too.
        ('ı', ..) => c,
        (_, Some(upper), None) => {
            let mut lower = upper.to_lowercase();
            let first = lower.next().unwrap_or(c);
            if lower.next().is_none() { first } else { c }
        }
        _ => c,
    }
}

/// The letters that stand for two or three others where the case does not
/// matter, and these others.
static UNFOLDED: LazyLock<Vec<(char, String)>> = LazyLock::new(|| {
    // All of them are here.
    let letters = ('\u{df}'..='\u{587}')
        .chain('\u{1e96}'..='\u{1ffc}')
        .chain('\u{fb00}'..='\u{fb17}');
    let unfold = |c: char| {
        let lower: String = c.to_lowercase().collect();
        let folded: String = lower
            .to_uppercase()
            .chars()
            .flat_map(char::to_lowercase)
            .collect();
        (c, folded)
    };
    letters
        .map(unfold)
        .filter(|(_, folded)| folded.chars().nth(1).is_some())
        .collect()
});

#[cfg(test)]
mod tests {
    use super::super::syntax::{Modes, parse};
    use super::*;

    const PLAIN: Traits = Traits {
        last: char::MAX,
        broken: false,
        odd: false,
    };
    const ASCII: Traits = Traits {
        last: '\x7f',
        ..PLAIN
    };

    fn rendered(pattern: &str, any_case: bool, traits: Traits) -> String {
        let modes = Modes {
            any_case,
            ..Modes::default()
        };
        render(&parse(pattern, modes).unwrap().tree, traits, false)
    }

    #[test]
    fn everything_is_spelled_out() {
        for (pattern, expected) in [
            (r"a{0,2}{", r"(?:a){0,2}\x{7b}"),
            (r"(a|b)++", "(?>(?:(a|b))+)"),
            (r"[^\da-c]", r"[^\p{Nd}\x{61}-\x{63}]"),
            (r"^\b$", r"\A\b\z"),
            (r"(?i:\b)*?", r"(?:|(?:(?:\b)))"),
            ("(?:)+{0,1}x", "(?:(?:(?:))|)x"),
        ] {
            assert_eq!(rendered(pattern, false, PLAIN), expected, "{pattern}");
        }
    }

    #[test]
    fn lazy_repetitions_for_the_longest_match() {
        let tree = parse("a*?(?>b*?)", Modes::default()).unwrap().tree;
        assert_eq!(render(&tree, PLAIN, true), "(?:a)*(?>(?:b)*?)");
    }

    #[test]
    fn the_text_decides() {
        let broken = Traits {
            broken: true,
            ..PLAIN
        };
        assert_eq!(rendered("a$", false, broken), r"a(?:\z|(?=\n\z))");
        let set = rendered("[:é]", false, ASCII);
        assert_eq!(set, r"[\x00-\x{7f}&&\x{3a}\x{e9}]");
        let set = rendered("[^a]", false, ASCII);
        assert_eq!(set, r"[\x00-\x{7f}&&[^\x{61}]]");
        assert_eq!(rendered("a1", true, ASCII), "[Aa]1");
        let odd = Traits { odd: true, ..PLAIN };
        assert!(rendered(r"\b", false, odd).starts_with("(?:(?<=["));
    }

    #[test]
    fn letters_that_stand_for_several() {
        let ss = rendered("ss", true, PLAIN);
        assert_eq!(rendered("ß", true, PLAIN), ss);
        assert_eq!(rendered("(?:s)s", true, PLAIN), ss);
        assert_ne!(rendered("s(?:)s", true, PLAIN), ss);
        assert_eq!(UNFOLDED.len(), 104);
        assert_eq!((fold('É'), fold('ı')), ('é', 'ı'));
    }
}
