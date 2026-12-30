//! What is written in the terminal: lines that stay, as those of any command, and below them a few
//! that are drawn again.

use std::io::Write;

use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Ink {
    #[default]
    Plain,
    Quiet,
    Accent,
    Good,
    Bad,
    Warn,
    /// One of those of the logo.
    Shade(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Ground {
    #[default]
    None,
    User,
    Added,
    Removed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Style {
    pub ink: Ink,
    pub ground: Ground,
    pub bold: bool,
    pub italic: bool,
}

pub const PLAIN: Style =
    Style { ink: Ink::Plain, ground: Ground::None, bold: false, italic: false };
pub const QUIET: Style = PLAIN.ink(Ink::Quiet);
pub const ACCENT: Style = PLAIN.ink(Ink::Accent);
pub const BOLD: Style = Style { bold: true, ..PLAIN };

impl Style {
    pub const fn ink(self, ink: Ink) -> Self {
        Self { ink, ..self }
    }

    pub const fn on(self, ground: Ground) -> Self {
        Self { ground, ..self }
    }
}

pub type Line = Vec<(Style, String)>;

pub fn line(style: Style, text: impl Into<String>) -> Line {
    vec![(style, text.into())]
}

pub fn wide(text: &str) -> usize {
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

pub fn length(line: &Line) -> usize {
    line.iter().map(|(_, text)| wide(text)).sum()
}

/// What another wrote must not drive the terminal, nor hide a part of a command.
pub fn plain(text: &str) -> String {
    bare(&text.replace('\t', "    "))
}

/// The same, with its tabs.
pub fn bare(text: &str) -> String {
    let hides = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.chars().filter(|c| matches!(c, '\n' | '\t') || !c.is_control() && !hides(*c)).collect()
}

/// Cuts a line in rows, between two words if `words`. The next rows begin with `hang` spaces.
pub fn wrap(line: &Line, width: usize, hang: usize, words: bool) -> Vec<Line> {
    let width = width.max(8);
    let hang = hang.min(width / 2);
    let mut rows = Vec::new();
    let mut row: Vec<(Style, char)> = Vec::new();
    let mut size = 0;
    // After the last space of the row.
    let mut cut = None;
    for (style, c) in line.iter().flat_map(|(style, text)| text.chars().map(|c| (*style, c))) {
        let wide = c.width().unwrap_or(0);
        if size + wide > width {
            if words && c == ' ' {
                rows.push(std::mem::take(&mut row));
                row = vec![(PLAIN, ' '); hang];
                (size, cut) = (hang, None);
                continue;
            }
            let rest = cut.filter(|_| words).map(|at| row.split_off(at)).unwrap_or_default();
            rows.push(std::mem::take(&mut row));
            row = vec![(PLAIN, ' '); hang];
            row.extend(rest);
            size = row.iter().map(|(_, c)| c.width().unwrap_or(0)).sum();
            cut = None;
        }
        row.push((style, c));
        size += wide;
        if c == ' ' && row.iter().any(|(_, c)| *c != ' ') {
            cut = Some(row.len());
        }
    }
    rows.push(row);
    rows.into_iter().map(join).collect()
}

fn join(row: Vec<(Style, char)>) -> Line {
    let mut line: Line = Vec::new();
    for (style, c) in row {
        match line.last_mut() {
            Some((last, text)) if *last == style => text.push(c),
            _ => line.push((style, c.into())),
        }
    }
    line
}

/// Cuts what is too long for one row.
pub fn clip(line: Line, width: usize) -> Line {
    if length(&line) <= width {
        return line;
    }
    let mut row = wrap(&line, width.saturating_sub(1), 0, false).swap_remove(0);
    row.push((QUIET, "…".into()));
    row
}

/// Its ground goes to the end of the row.
pub fn fill(mut line: Line, width: usize, ground: Ground) -> Line {
    let left = width.saturating_sub(length(&line));
    line.push((PLAIN.on(ground), " ".repeat(left)));
    line
}

pub struct Screen {
    /// The size of each row that is drawn again, and the place of the cursor in them.
    live: Vec<usize>,
    at: (usize, usize),
    /// The last drawing, not to do it again for nothing.
    last: (Vec<Line>, (usize, usize), (u16, u16)),
    light: bool,
    plain: bool,
}

impl Screen {
    pub fn new(light: bool) -> Self {
        let plain = std::env::var_os("NO_COLOR").is_some_and(|it| !it.is_empty());
        Self { live: Vec::new(), at: (0, 0), last: Default::default(), light, plain }
    }

    /// The columns to write in. The last one stays free: a full row would wrap.
    pub fn width() -> usize {
        size().0.saturating_sub(1).max(20).into()
    }

    pub fn height() -> usize {
        size().1.max(4).into()
    }

    /// Writes the lines that stay, then those that change, with the cursor at a row and a column of
    /// these.
    pub fn draw(&mut self, done: &[Line], live: Vec<Line>, at: (usize, usize)) {
        if let Some(out) = self.paint(done, live, at, size()) {
            send(&out);
        }
    }

    /// What to send, if anything changed. Written over what is there, and only where it changed:
    /// rows that are erased first would blink.
    fn paint(
        &mut self,
        done: &[Line],
        live: Vec<Line>,
        at: (usize, usize),
        size: (u16, u16),
    ) -> Option<String> {
        let skip = live.len().saturating_sub(usize::from(size.1.max(4)) - 1);
        let live = live[skip..].to_vec();
        let at = (at.0.saturating_sub(skip), at.1);
        let new = (live, at, size);
        if done.is_empty() && new == self.last {
            return None;
        }
        let width = usize::from(size.0).max(1);
        let is_same_size = self.last.2 == size;
        let mut out = String::from("\x1b[?2026h\x1b[?25l");
        out.push_str(&self.back(width));
        // The rows may be cut in another way.
        if !is_same_size {
            out.push_str("\x1b[J");
        }
        let still = is_same_size && done.is_empty();
        let mut is_long = false;
        for (place, line) in done.iter().chain(&new.0).enumerate() {
            if place > 0 {
                out.push_str("\r\n");
            }
            if still && self.last.0.get(place) == Some(line) {
                continue;
            }
            // One that takes several rows, or ends at the edge, where to erase would take a letter.
            is_long = length(line) >= width;
            if is_long {
                out.push_str("\x1b[J");
            }
            self.write(line, &mut out);
            if !is_long {
                out.push_str("\x1b[K");
            }
        }
        if done.len() + new.0.len() < self.last.0.len() && !is_long {
            // The last row may have been left as it was, with the cursor at its beginning.
            let end = new.0.last().map_or(0, length);
            if end > 0 {
                out.push_str(&format!("\r\x1b[{end}C"));
            }
            out.push_str("\x1b[J");
        }
        let below = new.0.len().saturating_sub(at.0 + 1);
        if below > 0 {
            out.push_str(&format!("\x1b[{below}A"));
        }
        out.push('\r');
        if at.1 > 0 {
            out.push_str(&format!("\x1b[{}C", at.1));
        }
        out.push_str("\x1b[?25h\x1b[?2026l");
        self.live = new.0.iter().map(length).collect();
        self.at = at;
        self.last = new;
        Some(out)
    }

    /// Goes back to the first row that changes. A terminal made narrower has cut the rows in
    /// several.
    fn back(&self, width: usize) -> String {
        let above = self.live.iter().take(self.at.0).map(|it| it.div_ceil(width).max(1));
        let up = above.sum::<usize>() + self.at.1 / width;
        let up = if up > 0 { format!("\x1b[{up}A") } else { String::new() };
        format!("\r{up}")
    }

    fn write(&self, line: &Line, out: &mut String) {
        for (style, text) in line {
            let code = if self.plain { String::new() } else { self.code(*style) };
            if code.is_empty() {
                out.push_str(text);
            } else {
                out.push_str(&format!("\x1b[{code}m{text}\x1b[0m"));
            }
        }
    }

    /// The inks are those of the palette of the user, but for the logo.
    fn code(&self, style: Style) -> String {
        let mut codes = Vec::new();
        if style.bold {
            codes.push("1");
        }
        if style.italic {
            codes.push("3");
        }
        codes.extend(match style.ink {
            Ink::Plain => None,
            Ink::Quiet => Some("90"),
            Ink::Accent => Some("36"),
            Ink::Good => Some("32"),
            Ink::Bad => Some("31"),
            Ink::Warn => Some("33"),
            Ink::Shade(_) => None,
        });
        let shade;
        if let Ink::Shade(place) = style.ink {
            let [red, green, blue] = super::logo::colour(place, self.light);
            shade = format!("38;2;{red};{green};{blue}");
            codes.push(&shade);
        }
        codes.extend(match (style.ground, self.light) {
            (Ground::None, _) => None,
            (Ground::User, false) => Some("48;2;38;48;58"),
            (Ground::User, true) => Some("48;2;226;238;248"),
            (Ground::Added, false) => Some("48;2;20;44;30"),
            (Ground::Added, true) => Some("48;2;220;244;226"),
            (Ground::Removed, false) => Some("48;2;56;26;30"),
            (Ground::Removed, true) => Some("48;2;252;226;226"),
        });
        codes.join(";")
    }
}

fn size() -> (u16, u16) {
    crossterm::terminal::size().unwrap_or((80, 24))
}

fn send(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

/// From the first call until the end, the keys come one by one. Gives the terminal back at the end,
/// also after a panic.
pub struct Raw;

impl Raw {
    pub fn new() -> anyhow::Result<Self> {
        anyhow::ensure!(
            crossterm::ansi_support::supports_ansi(),
            "this terminal is too old for a conversation: use `nunc run`"
        );
        crossterm::terminal::enable_raw_mode()?;
        let usual = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = crossterm::terminal::disable_raw_mode();
            send("\x1b[?2026l\x1b[?25h\r\n");
            usual(info);
        }));
        Ok(Self)
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
        send("\x1b[?25h");
    }
}

/// Asks the terminal for the colour behind the text. The second question is one that all answer:
/// what comes before is the answer to the first, or nothing. Unknown: dark.
pub fn is_light() -> bool {
    use crossterm::event::{Event, KeyCode, KeyEventKind, poll, read};
    use std::time::{Duration, Instant};
    send("\x1b]11;?\x1b\\\x1b[c");
    let end = Instant::now() + Duration::from_millis(300);
    let mut told = String::new();
    while !told.ends_with('c') || !told.contains('?') {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() || !poll(left).unwrap_or(false) {
            break;
        }
        if let Ok(Event::Key(key)) = read()
            && key.kind == KeyEventKind::Press
            && let KeyCode::Char(c) = key.code
        {
            told.push(c);
        }
    }
    reads_light(&told)
}

fn reads_light(told: &str) -> bool {
    let Some((_, colours)) = told.split_once("rgb:") else {
        return false;
    };
    let mut parts = colours.split(|c: char| !c.is_ascii_hexdigit()).take(3).map(|part| {
        let most = 16u32.pow(part.len().clamp(1, 4) as u32) - 1;
        u32::from_str_radix(part, 16).map_or(0.0, |it| f64::from(it) / f64::from(most))
    });
    let mut next = || parts.next().unwrap_or_default();
    0.3 * next() + 0.6 * next() + 0.1 * next() > 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &Line) -> String {
        line.iter().map(|(_, text)| &**text).collect()
    }

    #[test]
    fn lines_are_cut_between_words_and_keep_their_styles() {
        let one = vec![(BOLD, "one two".into()), (PLAIN, " three four".into())];
        let rows = wrap(&one, 9, 2, true);
        assert_eq!(rows.iter().map(text).collect::<Vec<_>>(), ["one two ", "  three ", "  four"]);
        assert_eq!(rows[0][0], (BOLD, "one two".into()));
        let rows = wrap(&line(PLAIN, "abcdefghijkl"), 10, 0, true);
        assert_eq!(rows.iter().map(text).collect::<Vec<_>>(), ["abcdefghij", "kl"]);
        // A wide letter takes two columns.
        assert_eq!(wrap(&line(PLAIN, "日本語日本語"), 8, 0, false).len(), 2);
        assert_eq!(text(&clip(line(PLAIN, "abcdefghijkl"), 10)), "abcdefghi…");
    }

    #[test]
    fn only_what_changed_is_written_and_nothing_is_left_behind() {
        let size = (20, 8);
        let cells = |count| std::num::NonZero::new(count).unwrap();
        let mut screen = Screen {
            live: Vec::new(),
            at: (0, 0),
            last: Default::default(),
            light: false,
            plain: true,
        };
        let mut seen = vt100::Parser::new(cells(size.1), cells(size.0), 100);
        let lines = |all: &[&str]| all.iter().map(|it| line(PLAIN, *it)).collect::<Vec<_>>();
        // What stays above, what changes, and what must then be seen.
        let mut stays: Vec<String> = Vec::new();
        for (done, live) in [
            (&[][..], &["one", "box", "foot"][..]),
            (&[], &["one more", "box", "foot"]),
            (&[], &["", "box", "foot"]),
            (&["a long line here"], &["two", "box", "foot"]),
            (&["b"], &["box", "foot"]),
            (&["c", "", "d"], &["words", "", "list 1", "list 2", "box", "foot"]),
            (&[], &["words", "", "box", "foot"]),
            (&["ends at the edge ...", "e"], &["box", "foot"]),
            (&[], &["box"]),
        ] {
            let at = (live.len().saturating_sub(2), 1);
            let out = screen.paint(&lines(done), lines(live), at, size).unwrap();
            seen.process(out.as_bytes());
            stays.extend(done.iter().map(|it| it.to_string()));
            let all = stays.iter().cloned().chain(live.iter().map(|it| it.to_string()));
            let all: Vec<_> = all.collect();
            let shown = seen.screen().contents();
            let shown: Vec<_> = shown.lines().map(str::trim_end).collect();
            assert!(
                all.iter().rev().zip(shown.iter().rev()).all(|(a, b)| a == b),
                "{shown:?} {all:?}"
            );
            assert!(shown.len() <= all.len(), "{shown:?} {all:?}");
            assert!(shown.len() >= live.len(), "{shown:?}");
        }
        // A word more does not touch the rows below.
        screen.paint(&[], lines(&["a", "box", "foot"]), (1, 1), size).unwrap();
        let out = screen.paint(&[], lines(&["a b", "box", "foot"]), (1, 1), size).unwrap();
        assert!(
            !out.contains("box") && !out.contains("foot") && !out.contains("\x1b[J"),
            "{out:?}"
        );
        assert!(screen.paint(&[], lines(&["a b", "box", "foot"]), (1, 1), size).is_none());
    }

    #[test]
    fn the_logo_has_its_colours_unless_they_are_refused() {
        let mut screen = Screen::new(false);
        let written = |screen: &Screen| {
            let mut out = String::new();
            screen.write(&line(PLAIN.ink(Ink::Shade(0)), "⣿"), &mut out);
            out
        };
        screen.plain = false;
        assert_eq!(written(&screen), "\x1b[38;2;94;234;232m⣿\x1b[0m");
        screen.plain = true;
        assert_eq!(written(&screen), "⣿");
    }

    #[test]
    fn a_text_cannot_drive_the_terminal() {
        assert_eq!(plain("rm x\r\u{1b}[2K\u{202e}ls\n\ty"), "rm x[2Kls\n    y");
    }

    #[test]
    fn the_ground_of_the_terminal_is_read() {
        assert!(reads_light("]11;rgb:ffff/fafa/f0f0\\[?61;4c"));
        assert!(!reads_light("]11;rgb:0c0c/0c0c/0c0c\\[?61;4c"));
        assert!(!reads_light("[?61;4c"));
    }
}
