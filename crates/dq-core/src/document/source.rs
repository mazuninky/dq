//! The bytes of a file, and where its lines start in them.

use std::ops::{Deref, DerefMut, Range};
use std::sync::{Arc, OnceLock};

/// The bytes a document was read from, with the index of their lines.
///
/// Reads and edits go through to the `Vec<u8>`. A clone shares the bytes,
/// until either is borrowed mutably: that one then has a copy of its own.
/// The borrow drops the index, so it is always that of the bytes as they are.
#[derive(Debug, Clone, Default)]
pub(crate) struct SourceBytes(Arc<Text>);

#[derive(Debug, Default)]
struct Text {
    bytes: Vec<u8>,
    lines: LineIndex,
}

impl SourceBytes {
    /// The index of the lines of these bytes.
    pub(crate) fn lines(&self) -> &LineIndex {
        &self.0.lines
    }
}

impl From<Vec<u8>> for SourceBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self(Arc::new(Text {
            bytes,
            lines: LineIndex::default(),
        }))
    }
}

impl Deref for SourceBytes {
    type Target = Vec<u8>;

    fn deref(&self) -> &Vec<u8> {
        &self.0.bytes
    }
}

impl DerefMut for SourceBytes {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        if Arc::get_mut(&mut self.0).is_none() {
            *self = self.0.bytes.clone().into();
        }
        let text = Arc::get_mut(&mut self.0).expect("no other has these bytes");
        text.lines = LineIndex::default();
        &mut text.bytes
    }
}

/// Whether the index is built says nothing about the bytes.
impl PartialEq for SourceBytes {
    fn eq(&self, other: &Self) -> bool {
        self.0.bytes == other.0.bytes
    }
}

/// Where each line of a text starts, looked up at the first position asked
/// for: a command that asks for none does not scan the text.
#[derive(Debug, Clone, Default)]
pub(crate) struct LineIndex(OnceLock<Vec<usize>>);

impl LineIndex {
    /// The first byte of every line of `bytes`, the text this index is of.
    fn starts(&self, bytes: &[u8]) -> &[usize] {
        self.0.get_or_init(|| {
            let after_breaks = bytes.iter().enumerate().filter(|&(_, &b)| b == b'\n');
            std::iter::once(0)
                .chain(after_breaks.map(|(i, _)| i + 1))
                .collect()
        })
    }

    /// The 1-indexed `(line, col)` of the byte offset `at` in `bytes`, the
    /// text this index is of. A line ends at its `\n`, a column counts
    /// bytes, and an offset past the end is the end.
    pub(crate) fn line_col(&self, bytes: &[u8], at: usize) -> (u32, u32) {
        let starts = self.starts(bytes);
        let at = at.min(bytes.len());
        // The first line starts at 0, so at least one start is counted.
        let line = starts.partition_point(|&start| start <= at);
        let start = line.checked_sub(1).and_then(|i| starts.get(i));
        let col = at - start.copied().unwrap_or(0) + 1;
        let number = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        (number(line), number(col))
    }

    /// How many bytes of its line are in front of the byte `at` of `bytes`,
    /// the text this index is of: by the index when there is one, else by
    /// going back to the start of the line. Who asks for many bytes that can
    /// all be on one line makes the index first ([`Self::make`]).
    pub(crate) fn column(&self, bytes: &[u8], at: usize) -> u32 {
        if self.0.get().is_some() {
            return self.line_col(bytes, at).1 - 1;
        }
        let before = &bytes[..at.min(bytes.len())];
        let column = before.iter().rev().take_while(|&&b| b != b'\n').count();
        u32::try_from(column).unwrap_or(u32::MAX)
    }

    /// Makes the index of `bytes`, the text it is of.
    pub(crate) fn make(&self, bytes: &[u8]) {
        self.starts(bytes);
    }

    /// The lines of `bytes`, the text this index is of, that `range` is on,
    /// with the line break of the last.
    pub(crate) fn lines_of(&self, bytes: &[u8], range: &Range<usize>) -> Range<usize> {
        let starts = self.starts(bytes);
        let after = starts.partition_point(|&start| start <= range.start);
        let start = after.checked_sub(1).and_then(|i| starts.get(i));
        let end = starts.get(starts.partition_point(|&start| start <= range.end));
        start.copied().unwrap_or(0)..end.copied().unwrap_or(bytes.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The position counted from the start of the text, byte by byte.
    fn counted(bytes: &[u8], at: usize) -> (u32, u32) {
        let (mut line, mut col) = (1, 1);
        for &b in &bytes[..at.min(bytes.len())] {
            if b == b'\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
        }
        (line, col)
    }

    #[test]
    fn the_index_gives_the_position_counting_gives_at_every_offset() {
        for text in [
            "",
            "\n",
            "a",
            "a: 1\nb: 2",
            "a: 1\nb: 2\n",
            "a: 1\r\n\r\nb: 2\r\n",
            "a: 1\rb: 2\r",
            "\n\n\na\n\n\nb\n\n",
            "\u{feff}ключ: é\n日本: 語\n  🦀: x",
        ] {
            let source = SourceBytes::from(text.as_bytes().to_vec());
            for at in 0..=text.len() + 2 {
                assert_eq!(
                    source.lines().line_col(&source, at),
                    counted(text.as_bytes(), at),
                    "{text:?} at {at}"
                );
                // With the index and without one.
                let column = counted(text.as_bytes(), at).1 - 1;
                assert_eq!(source.lines().column(&source, at), column);
                let none_yet = SourceBytes::from(text.as_bytes().to_vec());
                assert_eq!(none_yet.lines().column(text.as_bytes(), at), column);
            }
        }
    }

    #[test]
    fn a_range_is_on_whole_lines() {
        let source = SourceBytes::from(b"ab\ncd\n\nef".to_vec());
        for (range, lines) in [
            (0..1, 0..3),
            (1..2, 0..3),
            (1..4, 0..6),
            (3..5, 3..6),
            (6..6, 6..7),
            (8..9, 7..9),
            (9..9, 7..9),
        ] {
            assert_eq!(source.lines().lines_of(&source, &range), lines, "{range:?}");
        }
    }

    #[test]
    fn an_edit_of_the_bytes_drops_their_index() {
        let mut source = SourceBytes::from(b"a\nb\n".to_vec());
        assert_eq!(source.lines().line_col(&source, 2), (2, 1));
        source.splice(0..0, *b"x\ny\n");
        assert_eq!(source.lines().line_col(&source, 6), (4, 1));
    }

    #[test]
    fn an_edit_of_the_bytes_leaves_those_of_a_clone() {
        let read = SourceBytes::from(b"a\nb\n".to_vec());
        let mut edited = read.clone();
        assert_eq!(edited.as_ptr(), read.as_ptr(), "a clone copies nothing");
        edited.splice(0..2, *b"x ");
        assert_eq!((&read[..], &edited[..]), (&b"a\nb\n"[..], &b"x b\n"[..]));
        assert_eq!(read.lines().line_col(&read, 2), (2, 1));
        assert_eq!(edited.lines().line_col(&edited, 2), (1, 3));
    }
}
