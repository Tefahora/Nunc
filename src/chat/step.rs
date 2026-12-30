//! What the agent did, as it is shown.

use std::time::Instant;

use similar::{ChangeTag, TextDiff};

use super::screen::{self, BOLD, Ground, Ink, Line, PLAIN, QUIET, clip, fill, line, wrap};

/// A change shows this many rows, a command at work or that failed these.
const MOST_CHANGES: usize = 40;
const MOST_LIVE: usize = 3;
const MOST_FAILED: usize = 8;

/// One use of a tool.
pub struct Step {
    pub id: String,
    pub title: String,
    pub is_command: bool,
    /// A question already showed it whole.
    pub asked: bool,
    pub refused: bool,
    pub status: String,
    pub text: String,
    pub diff: Option<Diff>,
    pub start: Instant,
}

pub struct Diff {
    pub old: String,
    pub new: String,
    /// Where the old text begins in the file.
    pub line: usize,
}

impl Step {
    fn title(&self, mark: Ink, more: &str, width: usize) -> Line {
        let mut row = vec![(PLAIN.ink(mark), "● ".into())];
        let mut lines = self.title.lines();
        let first = lines.next().unwrap_or_default();
        let cut = if lines.next().is_some() { " …" } else { "" };
        let (verb, rest) = match self.is_command {
            true => ("Run", first),
            false => first.split_once(' ').unwrap_or((first, "")),
        };
        row.push((BOLD, verb.into()));
        let room = width.saturating_sub(screen::length(&row) + screen::wide(more) + 1);
        row.extend(clip(line(PLAIN, format!(" {rest}{cut}")), room));
        row.push((QUIET, more.into()));
        row
    }

    pub fn live(&self, width: usize) -> Vec<Line> {
        let mut rows = vec![self.title(Ink::Accent, "", width)];
        let lines: Vec<_> = self.text.lines().filter(|line| !line.trim().is_empty()).collect();
        for text in &lines[lines.len().saturating_sub(MOST_LIVE)..] {
            rows.push(clip(line(QUIET, format!("  {text}")), width));
        }
        rows
    }

    /// Once it is over.
    pub fn rows(&self, width: usize, is_told: bool) -> Vec<Line> {
        let failed = self.status == "failed" || self.is_command && has_failed(&self.text);
        let ink = match &*self.status {
            _ if failed => Ink::Bad,
            "completed" => Ink::Good,
            _ => Ink::Quiet,
        };
        let took = self.start.elapsed().as_secs_f64();
        let mut more = String::new();
        if self.is_command && took >= 1.0 {
            more = format!(" · {took:.1} s");
        }
        let mut rows = Vec::new();
        match &self.diff {
            Some(diff) if !failed => {
                let (added, removed, lines) = diff.rows(width, MOST_CHANGES);
                let mut title = self.title(ink, "", width.saturating_sub(16));
                title.push((PLAIN.ink(Ink::Good), format!(" +{added}")));
                title.push((PLAIN.ink(Ink::Bad), format!(" −{removed}")));
                rows.push(title);
                if !self.asked {
                    rows.extend(lines);
                }
            }
            _ => rows.push(self.title(ink, &more, width)),
        }
        if is_told {
            let (mark, word) = match () {
                () if self.refused => ("✗", "Rejected"),
                () if failed => ("✗", "Failed"),
                () if ink == Ink::Good => ("✓", "Done"),
                () => ("■", "Stopped"),
            };
            rows = vec![vec![(PLAIN.ink(ink), format!("  {mark} {word}")), (QUIET, more)]];
        }
        if failed && !self.refused {
            let lines: Vec<_> = self.text.lines().filter(|line| !line.trim().is_empty()).collect();
            let skip = lines.len().saturating_sub(MOST_FAILED);
            if skip > 0 {
                rows.push(line(QUIET, format!("  … {skip} lines more: Ctrl+O")));
            }
            for text in &lines[skip..] {
                rows.push(clip(line(QUIET, format!("  {text}")), width));
            }
        }
        rows
    }
}

/// The last line of the result of a command says its code.
fn has_failed(text: &str) -> bool {
    let last = text.lines().next_back().unwrap_or_default();
    last.split_once("| exit code ").is_some_and(|(_, code)| !code.starts_with("0 "))
}

impl Diff {
    /// The lines added, those removed, and the rows to show.
    pub fn rows(&self, width: usize, most: usize) -> (usize, usize, Vec<Line>) {
        let diff = TextDiff::from_lines(&*self.old, &*self.new);
        let (mut added, mut removed) = (0, 0);
        let mut rows = Vec::new();
        for (place, group) in diff.grouped_ops(2).iter().enumerate() {
            if place > 0 {
                rows.push(line(QUIET, "      ⋮"));
            }
            for change in group.iter().flat_map(|op| diff.iter_changes(op)) {
                let (sign, ink, ground, at) = match change.tag() {
                    ChangeTag::Delete => {
                        removed += 1;
                        ('−', Ink::Bad, Ground::Removed, change.old_index())
                    }
                    ChangeTag::Insert => {
                        added += 1;
                        ('+', Ink::Good, Ground::Added, change.new_index())
                    }
                    ChangeTag::Equal => (' ', Ink::Quiet, Ground::None, change.new_index()),
                };
                let number = at.unwrap_or(0) + self.line;
                let text = change.value().trim_end_matches('\n').to_string();
                let ink_of_text = if ground == Ground::None { Ink::Quiet } else { Ink::Plain };
                let row = vec![
                    (PLAIN.ink(ink).on(ground), format!("{number:>5} {sign} ")),
                    (PLAIN.ink(ink_of_text).on(ground), text),
                ];
                for row in wrap(&row, width, 8, false) {
                    rows.push(match ground {
                        Ground::None => row,
                        ground => fill(row, width, ground),
                    });
                }
            }
        }
        if rows.len() > most {
            let more = rows.len() - most;
            rows.truncate(most);
            rows.push(line(QUIET, format!("      … {more} lines more")));
        }
        (added, removed, rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_shows_its_lines_and_their_numbers() {
        let old = "a\nb\nc\nd\n".to_string();
        let diff = Diff { old, new: "a\nb\nC\nd\n".into(), line: 10 };
        let (added, removed, rows) = diff.rows(20, 40);
        assert_eq!((added, removed), (1, 1));
        let rows: Vec<String> =
            rows.iter().map(|row| row.iter().map(|(_, text)| &**text).collect()).collect();
        assert_eq!(rows[0], "   10   a");
        assert_eq!(rows[2], "   12 − c           ");
        assert_eq!(rows[3], "   12 + C           ");
        assert_eq!(diff.rows(20, 2).2.len(), 3);
    }

    #[test]
    fn the_code_of_a_command_is_read() {
        assert!(has_failed("no\n[end | exit code 1 | 0.1 s]"));
        assert!(has_failed("[end | exit code -1073741510 | 0.1 s]"));
        assert!(!has_failed("[end | exit code 0 | 0.1 s]"));
        assert!(!has_failed("fine"));
    }
}
