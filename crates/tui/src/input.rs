//! The composer's text: editing by grapheme, and wrapping to a width with
//! where the cursor lands.

use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

#[derive(Debug, Default, Clone)]
pub struct Input {
    text: String,
    /// A byte offset in `text`, on a grapheme boundary.
    cursor: usize,
}

impl Input {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text before the cursor.
    pub fn before_cursor(&self) -> &str {
        &self.text[..self.cursor]
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Empties it, handing back what it held.
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    /// Replaces the text, the cursor at its end.
    pub fn set(&mut self, text: &str) {
        self.text = text.to_owned();
        self.cursor = self.text.len();
    }

    pub fn insert(&mut self, text: &str) {
        // Pasted line endings are the terminal's: keep plain newlines.
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
    }

    /// Puts `text` in place of `range`, the cursor after it.
    pub fn replace(&mut self, range: std::ops::Range<usize>, text: &str) {
        self.text.replace_range(range.clone(), text);
        self.cursor = range.start + text.len();
    }

    fn prev_boundary(&self, from: usize) -> usize {
        self.text[..from].grapheme_indices(true).next_back().map_or(0, |(ix, _)| ix)
    }

    fn next_boundary(&self, from: usize) -> usize {
        self.text[from..].graphemes(true).next().map_or(from, |g| from + g.len())
    }

    /// The start of the word before `from` (skipping whitespace first).
    fn word_start(&self, from: usize) -> usize {
        let before = &self.text[..from];
        let trimmed = before.trim_end();
        trimmed.rfind(char::is_whitespace).map_or(0, |ix| ix + trimmed[ix..].chars().next().map_or(1, char::len_utf8))
    }

    /// The end of the word after `from` (skipping whitespace first).
    fn word_end(&self, from: usize) -> usize {
        let after = &self.text[from..];
        let skipped = after.len() - after.trim_start().len();
        let rest = &after[skipped..];
        from + skipped + rest.find(char::is_whitespace).unwrap_or(rest.len())
    }

    pub fn backspace(&mut self) {
        let start = self.prev_boundary(self.cursor);
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    pub fn delete(&mut self) {
        let end = self.next_boundary(self.cursor);
        self.text.replace_range(self.cursor..end, "");
    }

    pub fn delete_word_back(&mut self) {
        let start = self.word_start(self.cursor);
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    /// Deletes to the start of the line (Ctrl-U).
    pub fn delete_to_start(&mut self) {
        let start = self.line_start();
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    /// Deletes to the end of the line (Ctrl-K).
    pub fn delete_to_end(&mut self) {
        let end = self.line_end();
        self.text.replace_range(self.cursor..end, "");
    }

    pub fn left(&mut self) {
        self.cursor = self.prev_boundary(self.cursor);
    }

    pub fn right(&mut self) {
        self.cursor = self.next_boundary(self.cursor);
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_start(self.cursor);
    }

    pub fn word_right(&mut self) {
        self.cursor = self.word_end(self.cursor);
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |ix| ix + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..].find('\n').map_or(self.text.len(), |ix| self.cursor + ix)
    }

    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }

    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }

    /// The text wrapped to `width` columns, and the cursor's row and column
    /// in it.
    pub fn layout(&self, width: u16) -> (Vec<String>, (u16, u16)) {
        let width = usize::from(width.max(2));
        let mut rows = vec![String::new()];
        let mut row_width = 0;
        let mut cursor = (0, 0);
        let mut at = 0;
        for grapheme in self.text.graphemes(true) {
            if at == self.cursor {
                cursor = (rows.len() - 1, row_width);
            }
            at += grapheme.len();
            if grapheme == "\n" {
                rows.push(String::new());
                row_width = 0;
                continue;
            }
            let w = grapheme.width();
            if row_width + w > width {
                rows.push(String::new());
                row_width = 0;
            }
            rows.last_mut().expect("never empty").push_str(grapheme);
            row_width += w;
        }
        if at == self.cursor {
            // At the end: past a full row, on the next.
            if row_width >= width {
                rows.push(String::new());
                row_width = 0;
            }
            cursor = (rows.len() - 1, row_width);
        }
        (rows, (cursor.0 as u16, cursor.1 as u16))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_by_grapheme() {
        let mut input = Input::default();
        input.insert("héllo 👍🏽");
        input.backspace();
        assert_eq!(input.text(), "héllo ", "the whole emoji with its skin tone");
        input.left();
        input.left();
        input.insert("x");
        assert_eq!(input.text(), "héllxo ");
        input.home();
        input.delete();
        assert_eq!(input.text(), "éllxo ");
        input.end();
        input.insert("world");
        input.delete_word_back();
        assert_eq!(input.text(), "éllxo ");
        input.delete_word_back();
        assert_eq!(input.text(), "");
    }

    #[test]
    fn words_and_lines() {
        let mut input = Input::default();
        input.insert("one two\nthree four");
        input.word_left();
        input.delete_to_start();
        assert_eq!(input.text(), "one two\nfour", "only to the line's start");
        input.delete_to_end();
        assert_eq!(input.text(), "one two\n");
        input.backspace();
        input.home();
        input.word_right();
        input.insert("!");
        assert_eq!(input.text(), "one! two");
        assert_eq!(input.take(), "one! two");
        assert!(input.is_empty());
        input.insert("a\r\nb");
        assert_eq!(input.text(), "a\nb");
    }

    #[test]
    fn wraps_with_the_cursor() {
        let mut input = Input::default();
        input.insert("abcdef");
        assert_eq!(input.layout(4), (vec!["abcd".into(), "ef".into()], (1, 2)));
        input.insert("gh");
        assert_eq!(input.layout(4), (vec!["abcd".into(), "efgh".into(), "".into()], (2, 0)));
        input.set("ab\ncd");
        input.home();
        assert_eq!(input.layout(10), (vec!["ab".into(), "cd".into()], (1, 0)));
        // Wide characters don't split.
        input.set("日本語");
        assert_eq!(input.layout(5).0, vec!["日本".to_owned(), "語".to_owned()]);
    }
}
