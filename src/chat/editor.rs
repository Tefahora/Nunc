//! The message that the user writes.

use super::screen::wide;

#[derive(Default)]
pub struct Editor {
    text: String,
    /// The cursor, in bytes.
    at: usize,
    sent: Vec<String>,
    /// The one of `sent` that is shown, and what was being written.
    place: Option<usize>,
    draft: String,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Editor {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn whole(&self) -> &str {
        &self.text
    }

    pub fn before_cursor(&self) -> &str {
        &self.text[..self.at]
    }

    /// What is between a place and the cursor becomes this.
    pub fn replace(&mut self, from: usize, text: &str) {
        self.erase(from, self.at);
        self.insert(text);
    }

    pub fn insert(&mut self, text: &str) {
        self.text.insert_str(self.at, text);
        self.at += text.len();
    }

    /// Gives what was written, and keeps it for the arrow up.
    pub fn take(&mut self) -> String {
        let text = std::mem::take(&mut self.text);
        if !text.trim().is_empty() && self.sent.last() != Some(&text) {
            self.sent.push(text.clone());
        }
        self.clear();
        text
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.at = 0;
        self.place = None;
    }

    fn before(&self) -> usize {
        self.text[..self.at].chars().next_back().map_or(self.at, |c| self.at - c.len_utf8())
    }

    fn after(&self) -> usize {
        self.text[self.at..].chars().next().map_or(self.at, |c| self.at + c.len_utf8())
    }

    fn word_before(&self) -> usize {
        let text = self.text[..self.at].trim_end_matches(|c| !is_word(c));
        text.trim_end_matches(is_word).len()
    }

    fn word_after(&self) -> usize {
        let text = self.text[self.at..].trim_start_matches(|c| !is_word(c));
        self.text.len() - text.trim_start_matches(is_word).len()
    }

    fn line_start(&self) -> usize {
        self.text[..self.at].rfind('\n').map_or(0, |at| at + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.at..].find('\n').map_or(self.text.len(), |at| self.at + at)
    }

    fn erase(&mut self, from: usize, to: usize) {
        self.text.replace_range(from..to, "");
        self.at = from;
    }

    pub fn left(&mut self, word: bool) {
        self.at = if word { self.word_before() } else { self.before() };
    }

    pub fn right(&mut self, word: bool) {
        self.at = if word { self.word_after() } else { self.after() };
    }

    pub fn home(&mut self) {
        self.at = self.line_start();
    }

    pub fn end(&mut self) {
        self.at = self.line_end();
    }

    pub fn backspace(&mut self, word: bool) {
        self.erase(if word { self.word_before() } else { self.before() }, self.at);
    }

    pub fn delete(&mut self, word: bool) {
        self.erase(self.at, if word { self.word_after() } else { self.after() });
    }

    pub fn erase_to_start(&mut self) {
        self.erase(self.line_start(), self.at);
    }

    pub fn erase_to_end(&mut self) {
        self.erase(self.at, self.line_end());
    }

    /// The rows, as places in the text.
    fn rows(&self, width: usize) -> Vec<(usize, usize)> {
        let mut rows = Vec::new();
        let (mut start, mut used) = (0, 0);
        for (at, c) in self.text.char_indices() {
            let size = wide(c.encode_utf8(&mut [0; 4]));
            if c == '\n' {
                rows.push((start, at));
                (start, used) = (at + 1, 0);
            } else {
                if used + size > width {
                    rows.push((start, at));
                    (start, used) = (at, 0);
                }
                used += size;
            }
        }
        rows.push((start, self.text.len()));
        rows
    }

    /// The rows to show, and the row and the column of the cursor.
    pub fn view(&self, width: usize) -> (Vec<&str>, (usize, usize)) {
        let rows = self.rows(width);
        let row = rows.iter().rposition(|(start, _)| *start <= self.at).unwrap_or(0);
        let column = wide(&self.text[rows[row].0..self.at]);
        (rows.iter().map(|(start, end)| &self.text[*start..*end]).collect(), (row, column))
    }

    /// To the row above or below, else to another message.
    pub fn climb(&mut self, up: bool, width: usize) {
        let rows = self.rows(width);
        let (row, column) = self.view(width).1;
        let next =
            if up { row.checked_sub(1) } else { Some(row + 1).filter(|it| *it < rows.len()) };
        if let Some(next) = next {
            let (start, end) = rows[next];
            let mut used = 0;
            let inside = self.text[start..end].char_indices().find(|(_, c)| {
                used += wide(c.encode_utf8(&mut [0; 4]));
                used > column
            });
            self.at = inside.map_or(end, |(at, _)| start + at);
            return;
        }
        let last = self.sent.len();
        let place = self.place.unwrap_or(last);
        let place =
            if up { place.checked_sub(1) } else { Some(place + 1).filter(|it| *it <= last) };
        let Some(place) = place else {
            return;
        };
        if self.place.is_none() {
            self.draft = std::mem::take(&mut self.text);
        }
        self.text = self.sent.get(place).unwrap_or(&self.draft).clone();
        self.place = Some(place).filter(|it| *it < last);
        self.at = self.text.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_edited() {
        let mut editor = Editor::default();
        editor.insert("let été = 1");
        editor.left(true);
        editor.left(true);
        editor.backspace(true);
        assert_eq!(editor.view(80), (vec!["été = 1"], (0, 0)));
        editor.right(false);
        editor.delete(false);
        editor.insert("\nx");
        assert_eq!(editor.view(80), (vec!["é", "xé = 1"], (1, 1)));
        editor.erase_to_end();
        editor.home();
        editor.backspace(false);
        assert_eq!(editor.take(), "éx");
        assert!(editor.is_empty());
    }

    #[test]
    fn the_arrows_go_through_the_rows_then_the_messages() {
        let mut editor = Editor::default();
        editor.insert("first");
        editor.take();
        editor.insert("abcdefgh");
        assert_eq!(editor.view(5), (vec!["abcde", "fgh"], (1, 3)));
        editor.climb(true, 5);
        assert_eq!(editor.view(5).1, (0, 3));
        editor.climb(true, 5);
        assert_eq!(editor.view(80).0, ["first"]);
        editor.climb(true, 80);
        assert_eq!(editor.view(80).0, ["first"]);
        editor.climb(false, 80);
        assert_eq!(editor.view(80).0, ["abcdefgh"]);
        editor.climb(false, 80);
        assert_eq!(editor.view(80).0, ["abcdefgh"]);
    }
}
