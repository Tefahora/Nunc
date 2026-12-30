//! The words of a model, line by line as they come.

use super::screen::{ACCENT, BOLD, Ink, Line, PLAIN, QUIET, Style, length, line, wrap};

#[derive(Clone, Default)]
pub struct Markdown {
    /// The fence that will close the block of code.
    code: Option<String>,
    /// The rows of a table: its columns are known at its end.
    table: Vec<String>,
}

impl Markdown {
    /// The rows of a whole line, after those of a table that it ends.
    pub fn read(&mut self, text: &str, width: usize) -> Vec<Line> {
        let bare = text.trim();
        if self.code.is_none() && bare.starts_with('|') && bare.len() > 1 {
            self.table.push(bare.into());
            return Vec::new();
        }
        let mut rows = self.end(width);
        let fence: String = bare.chars().take_while(|c| matches!(c, '`' | '~')).collect();
        if let Some(open) = &self.code {
            if fence.len() >= open.len() && fence == bare {
                self.code = None;
            } else {
                let mut code = line(PLAIN, "  ");
                code.push((ACCENT, text.into()));
                rows.extend(wrap(&code, width, 2, false));
            }
            return rows;
        }
        if fence.len() >= 3 {
            self.code = Some(fence);
            return rows;
        }
        rows.extend(block(text, width));
        rows
    }

    /// The table that waits.
    pub fn end(&mut self, width: usize) -> Vec<Line> {
        table(&std::mem::take(&mut self.table), width)
    }
}

fn block(text: &str, width: usize) -> Vec<Line> {
    let body = text.trim_start();
    let depth = (text.len() - body.len()).min(12);
    let body = body.trim_end();
    if body.is_empty() {
        return vec![Vec::new()];
    }
    if body.len() >= 3 && ["-", "*", "_"].iter().any(|it| body.replace(it, "").trim().is_empty()) {
        return vec![line(QUIET, "─".repeat(width.min(40)))];
    }
    let marks = body.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&marks) && body[marks..].starts_with(' ') {
        return wrap(&inline(body[marks..].trim(), Style { bold: true, ..ACCENT }), width, 0, true);
    }
    if let Some(rest) = body.strip_prefix('>') {
        let rows = wrap(&inline(rest.trim(), QUIET), width.saturating_sub(2), 0, true);
        return rows.into_iter().map(|row| [line(QUIET, "│ "), row].concat()).collect();
    }
    let number = body.chars().take_while(char::is_ascii_digit).count();
    let (mark, rest) =
        if let Some(rest) = ["- ", "* ", "+ "].iter().find_map(|mark| body.strip_prefix(mark)) {
            let (done, rest) = match rest.get(..4) {
                Some("[ ] ") => ("☐ ", &rest[4..]),
                Some("[x] " | "[X] ") => ("☑ ", &rest[4..]),
                _ => ("• ", rest),
            };
            (done.to_string(), rest)
        } else if number > 0 && [". ", ") "].iter().any(|it| body[number..].starts_with(it)) {
            (body[..number + 2].to_string(), &body[number + 2..])
        } else {
            return wrap(&inline(body, PLAIN), width, 0, true);
        };
    let mut row = line(ACCENT, format!("{}{mark}", " ".repeat(depth)));
    let hang = length(&row);
    row.extend(inline(rest, PLAIN));
    wrap(&row, width, hang, true)
}

/// The marks inside a line. One that is not closed is a plain letter.
fn inline(text: &str, base: Style) -> Line {
    let mut found: Line = Vec::new();
    let mut rest = text;
    let mut words = String::new();
    while let Some(c) = rest.chars().next() {
        if c == '\\' && rest[1..].starts_with(|c: char| c.is_ascii_punctuation()) {
            words.push_str(&rest[1..2]);
            rest = &rest[2..];
        } else if let Some((piece, after)) = mark(rest, base) {
            if !words.is_empty() {
                found.push((base, std::mem::take(&mut words)));
            }
            found.extend(piece);
            rest = after;
        } else {
            words.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    if !words.is_empty() {
        found.push((base, words));
    }
    found
}

/// The marked piece that begins the text, and what follows it.
fn mark(text: &str, base: Style) -> Option<(Line, &str)> {
    let between = |mark: &str| {
        let inner = text.strip_prefix(mark)?;
        let end = inner.find(mark).filter(|end| *end > 0)?;
        Some((&inner[..end], &inner[end + mark.len()..]))
    };
    if let Some((code, after)) = between("``").or_else(|| between("`")) {
        return Some((line(base.ink(Ink::Accent), code), after));
    }
    if let Some(inner) = text.strip_prefix('[') {
        let (name, after) = inner.split_once("](")?;
        let (address, after) = after.split_once(')')?;
        if name.is_empty() || name.contains(['[', ']']) {
            return None;
        }
        let mut piece = line(base.ink(Ink::Accent), name);
        // The words of a link do not say where it goes.
        if address != name {
            piece.push((QUIET, format!(" ({address})")));
        }
        return Some((piece, after));
    }
    let tight = |(inner, _): &(&str, &str)| !inner.starts_with(' ') && !inner.ends_with(' ');
    if let Some((inner, after)) = between("**").filter(tight) {
        return Some((inline(inner, Style { bold: true, ..base }), after));
    }
    let (inner, after) = between("*").filter(tight)?;
    Some((inline(inner, Style { italic: true, ..base }), after))
}

fn table(rows: &[String], width: usize) -> Vec<Line> {
    let cells = |row: &String| {
        let row = row.trim_start_matches('|').replace("\\|", "\u{1}");
        let row = row.strip_suffix('|').unwrap_or(&row);
        row.split('|').map(|cell| cell.trim().replace('\u{1}', "|")).collect::<Vec<_>>()
    };
    let is_rule = |row: &[String]| {
        row.iter().all(|cell| cell.contains('-') && cell.trim_matches([':', '-', ' ']).is_empty())
    };
    let rows: Vec<_> = rows.iter().map(cells).collect();
    let titled = rows.get(1).is_some_and(|row| is_rule(row));
    let rows = rows.iter().filter(|row| !is_rule(row)).enumerate().map(|(place, row)| {
        let style = if titled && place == 0 { BOLD } else { PLAIN };
        row.iter().map(|cell| inline(cell, style)).collect::<Vec<_>>()
    });
    let rows: Vec<_> = rows.collect();
    let count = rows.iter().map(Vec::len).max().unwrap_or(0);
    if count == 0 {
        return Vec::new();
    }
    let widest = |column: usize| rows.iter().filter_map(|row| row.get(column)).map(length).max();
    let mut sizes: Vec<_> = (0..count).map(|column| widest(column).unwrap_or(0)).collect();
    // The widest columns give room first.
    let room = width.saturating_sub(3 * (count - 1)).max(count * 4);
    while sizes.iter().sum::<usize>() > room {
        *sizes.iter_mut().max().unwrap() -= 1;
    }
    let mut lines = Vec::new();
    for (place, row) in rows.iter().enumerate() {
        let cells: Vec<_> = sizes
            .iter()
            .enumerate()
            .map(|(column, size)| match row.get(column) {
                Some(cell) => narrow(cell, *size),
                None => Vec::new(),
            })
            .collect();
        for level in 0..cells.iter().map(Vec::len).max().unwrap_or(0) {
            let mut one = Line::new();
            for (column, size) in sizes.iter().enumerate() {
                if column > 0 {
                    one.push((QUIET, " │ ".into()));
                }
                let cell = cells[column].get(level).cloned().unwrap_or_default();
                let left = size.saturating_sub(length(&cell));
                one.extend(cell);
                one.push((PLAIN, " ".repeat(left)));
            }
            lines.push(one);
        }
        if titled && place == 0 {
            let rule: Vec<_> = sizes.iter().map(|size| "─".repeat(*size)).collect();
            lines.push(line(QUIET, rule.join("─┼─")));
        }
    }
    lines
}

/// As `wrap`, for the narrow columns too.
fn narrow(cell: &Line, size: usize) -> Vec<Line> {
    if length(cell) <= size {
        return vec![cell.clone()];
    }
    if size >= 8 {
        let mut rows = wrap(cell, size, 0, true);
        for row in &mut rows {
            if let Some((_, text)) = row.last_mut() {
                text.truncate(text.trim_end().len());
            }
        }
        return rows;
    }
    let mut rows = vec![(Line::new(), 0)];
    for (style, c) in cell.iter().flat_map(|(style, text)| text.chars().map(|c| (*style, c))) {
        let wide = super::screen::wide(c.encode_utf8(&mut [0; 4]));
        if rows.last().is_some_and(|(_, used)| used + wide > size) {
            rows.push((Line::new(), 0));
        }
        let (row, used) = rows.last_mut().unwrap();
        row.push((style, c.into()));
        *used += wide;
    }
    rows.into_iter().map(|(row, _)| row).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(text: &str, width: usize) -> Vec<String> {
        let mut markdown = Markdown::default();
        let mut rows: Vec<_> = text.lines().flat_map(|line| markdown.read(line, width)).collect();
        rows.extend(markdown.end(width));
        rows.iter().map(|row| row.iter().map(|(_, text)| &**text).collect()).collect()
    }

    #[test]
    fn the_marks_become_styles() {
        let row = inline("a **b `c`** *d* 2 * 3 * 4 snake_case_x [e](http://f) `g", PLAIN);
        let text: String = row.iter().map(|(_, text)| &**text).collect();
        assert_eq!(text, "a b c d 2 * 3 * 4 snake_case_x e (http://f) `g");
        assert_eq!(row[1], (BOLD, "b ".into()));
        assert_eq!(row[2], (Style { bold: true, ..ACCENT }, "c".into()));
        assert!(row[4].0.italic);
        assert_eq!(inline(r"\*no\* é*", PLAIN), line(PLAIN, "*no* é*"));
    }

    #[test]
    fn blocks_are_shown() {
        let text =
            "# Title\n- one two three\n  1. x\n- [x] y\n> q\n```rust\nlet a = **b**;\n```\nend";
        let rows = show(text, 11);
        let wanted = [
            "Title",
            "• one two ",
            "  three",
            "  1. x",
            "☑ y",
            "│ q",
            "  let a = *",
            "  *b**;",
            "end",
        ];
        assert_eq!(rows, wanted);
    }

    #[test]
    fn a_table_fits_in_the_terminal() {
        let text = "| Name | What |\n|:--|--:|\n| a | one two three |\n| b |\nafter";
        let rows = show(text, 40);
        assert_eq!(rows[0], "Name │ What         ");
        assert_eq!(rows[1], "─────┼──────────────");
        assert_eq!(rows[4], "after");
        for width in [12, 18, 24] {
            for row in &show(text, width)[..4] {
                assert!(super::super::screen::wide(row) <= width, "{row}");
            }
        }
    }
}
