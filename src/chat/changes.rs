//! What Git says of the project, as it is shown.

use super::screen::{ACCENT, BOLD, Ground, Ink, Line, PLAIN, QUIET, clip, fill, line, plain, wrap};
use crate::commands::Changes;

/// More is better read elsewhere.
const MOST: usize = 400;
const MOST_NEW: usize = 30;

pub fn rows(changes: &Changes, width: usize) -> Vec<Line> {
    let mut rows = Vec::new();
    // The names of a file come before its changes, and may begin as them.
    let mut is_head = true;
    for text in plain(&changes.known).lines() {
        if let Some(names) = text.strip_prefix("diff --git ") {
            is_head = true;
            let name = names.rsplit_once(" b/").map_or(names, |(_, name)| name);
            rows.push(Line::new());
            rows.push(clip(line(BOLD, name.trim_end_matches('"')), width));
        } else if text.starts_with("@@") {
            is_head = false;
            rows.push(clip(line(ACCENT, format!("  {text}")), width));
        } else if is_head {
            let known = ["index ", "--- ", "+++ "].iter().any(|it| text.starts_with(it));
            if !known && !text.is_empty() {
                rows.push(clip(line(QUIET, format!(" {text}")), width));
            }
        } else {
            let (ink, ground) = match text.chars().next() {
                Some('+') => (Ink::Good, Ground::Added),
                Some('-') => (Ink::Bad, Ground::Removed),
                _ => (Ink::Quiet, Ground::None),
            };
            let (sign, rest) = text.split_at(text.len().min(1));
            let ink_of_text = if ground == Ground::None { Ink::Quiet } else { Ink::Plain };
            let row = vec![
                (PLAIN.ink(ink).on(ground), format!("  {sign} ")),
                (PLAIN.ink(ink_of_text).on(ground), rest.to_string()),
            ];
            rows.extend(wrap(&row, width, 4, false).into_iter().map(|row| match ground {
                Ground::None => row,
                ground => fill(row, width, ground),
            }));
        }
    }
    if rows.len() > MOST {
        let more = rows.len() - MOST;
        rows.truncate(MOST);
        rows.push(line(QUIET, format!("  … {more} lines more: `git diff HEAD` shows them all")));
    }
    if changes.hidden > 0 {
        let text = match changes.hidden {
            1 => "1 changed file that may hold keys is not shown".to_string(),
            count => format!("{count} changed files that may hold keys are not shown"),
        };
        rows.push(Line::new());
        rows.push(clip(vec![(PLAIN.ink(Ink::Warn), "! ".into()), (PLAIN, text)], width));
    }
    if !changes.new.is_empty() {
        rows.push(Line::new());
        rows.push(line(BOLD, "New files"));
        let names = changes.new.iter().take(MOST_NEW);
        rows.extend(names.map(|name| {
            clip(vec![(PLAIN.ink(Ink::Good), "  + ".into()), (PLAIN, plain(name))], width)
        }));
        if let Some(more) = changes.new.len().checked_sub(MOST_NEW).filter(|more| *more > 0) {
            rows.push(line(QUIET, format!("  … {more} more")));
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_names_of_a_file_are_not_taken_for_its_lines() {
        let known = " a.txt | 2 +-\n\ndiff --git a/a.txt b/a.txt\nindex 1..2 100644\n--- a/a.txt\n\
            +++ b/a.txt\n@@ -1 +1 @@\n--- old\n+new\n";
        let changes = Changes { known: known.into(), new: vec!["b.txt".into()], hidden: 0 };
        let rows = rows(&changes, 30);
        let rows: Vec<String> =
            rows.iter().map(|row| row.iter().map(|(_, text)| &**text).collect()).collect();
        let rows: Vec<_> = rows.iter().map(|row| row.trim()).collect();
        let wanted = ["a.txt | 2 +-", "", "a.txt", "@@ -1 +1 @@", "- -- old", "+ new", ""];
        assert_eq!(rows, [&wanted[..], &["New files", "+ b.txt"]].concat());
    }
}
