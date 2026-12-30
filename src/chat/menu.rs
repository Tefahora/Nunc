//! Lists to choose in: commands and files while the user writes, and those that take the place of
//! the message.

use std::path::Path;

use super::screen::{ACCENT, BOLD, Ink, Line, PLAIN, QUIET, clip, line, plain, wide, wrap};

const MOST_FILES: usize = 50_000;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub name: String,
    pub about: String,
    pub value: String,
    /// The one in use, or that was ticked.
    pub on: bool,
}

/// How well a name fits what was typed: the lower, the better.
fn rank(name: &str, typed: &str) -> Option<usize> {
    let name = name.to_lowercase();
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    if last.starts_with(typed) {
        return Some(0);
    }
    if last.contains(typed) {
        return Some(1);
    }
    if typed.split_whitespace().all(|word| name.contains(word)) {
        return Some(2);
    }
    let mut letters = name.chars();
    typed.chars().all(|c| letters.any(|it| it == c)).then_some(3)
}

/// Those that fit, the best first.
pub fn sift<'a>(items: impl Iterator<Item = &'a Item>, typed: &str) -> Vec<&'a Item> {
    let typed = typed.to_lowercase();
    let ranked = items.filter_map(|item| {
        let name = rank(&item.name, &typed);
        let value = rank(&item.value, &typed).map(|it| it + 1);
        Some((name.into_iter().chain(value).min()?, item))
    });
    let mut ranked: Vec<_> = ranked.collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, item)| item).collect()
}

/// The rows of a list around the chosen one.
pub fn rows(items: &[&Item], at: usize, most: usize, ticks: bool, width: usize) -> Vec<Line> {
    let first = (at + 1).saturating_sub(most);
    let shown = items.iter().enumerate().skip(first).take(most);
    let widest = shown.clone().map(|(_, item)| wide(&item.name)).max().unwrap_or(0);
    let widest = widest.min(width / 2);
    let mut rows: Vec<_> = shown
        .map(|(place, item)| {
            let chosen = place == at;
            let mut row = line(ACCENT, if chosen { "  › " } else { "    " });
            if ticks {
                row.push((PLAIN, if item.on { "☑ " } else { "☐ " }.into()));
            }
            let name = clip(line(if chosen { BOLD } else { PLAIN }, plain(&item.name)), widest);
            let left = widest.saturating_sub(super::screen::length(&name));
            row.extend(name);
            if item.on && !ticks {
                row.push((PLAIN.ink(Ink::Good), " ✓".into()));
            } else {
                row.push((PLAIN, "  ".into()));
            }
            row.push((QUIET, format!("{}  {}", " ".repeat(left), plain(&item.about))));
            clip(row, width)
        })
        .collect();
    if items.len() > most {
        rows.push(line(QUIET, format!("    {} of {}", at + 1, items.len())));
    }
    rows
}

/// What a list is for.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Settings,
    /// The values of a setting.
    Setting(String),
    Mode,
    Sessions,
    /// The messages of the user.
    Turns,
    /// See `login`.
    Login,
    /// A question of the model: several can be ticked, and another answer can be written.
    Question {
        several: bool,
    },
}

pub struct Picker {
    pub kind: Kind,
    pub title: String,
    pub items: Vec<Item>,
    pub typed: String,
    pub at: usize,
}

impl Picker {
    pub fn new(kind: Kind, title: impl Into<String>, items: Vec<Item>) -> Self {
        let at = items.iter().position(|item| item.on).unwrap_or(0);
        Self { kind, title: title.into(), items, typed: String::new(), at }
    }

    pub fn is_question(&self) -> bool {
        matches!(self.kind, Kind::Question { .. })
    }

    /// What is typed looks for an item, but for a question it is an answer.
    pub fn found(&self) -> Vec<&Item> {
        match self.is_question() || self.typed.trim().is_empty() {
            true => self.items.iter().collect(),
            false => sift(self.items.iter(), self.typed.trim()),
        }
    }

    pub fn chosen(&self) -> Option<Item> {
        self.found().get(self.at).map(|item| (*item).clone())
    }

    pub fn climb(&mut self, up: bool) {
        let count = self.found().len();
        if count > 0 {
            self.at = (self.at + if up { count - 1 } else { 1 }) % count;
        }
    }

    pub fn write(&mut self, text: &str) {
        self.typed.extend(text.chars().filter(|c| !c.is_control()));
        self.look_again();
    }

    pub fn erase(&mut self) {
        self.typed.pop();
        self.look_again();
    }

    fn look_again(&mut self) {
        if !self.is_question() {
            self.at = 0;
        }
    }

    pub fn tick(&mut self) {
        if let Some(item) = self.items.get_mut(self.at) {
            item.on = !item.on;
        }
    }

    /// The rows, and the place of the cursor in them.
    pub fn rows(&self, most: usize, width: usize) -> (Vec<Line>, (usize, usize)) {
        let mut shown = wrap(&line(BOLD, format!("  {}", plain(&self.title))), width, 2, true);
        let several = self.kind == Kind::Question { several: true };
        let found = self.found();
        shown.extend(rows(&found, self.at, most, several, width));
        if found.is_empty() {
            shown.push(line(QUIET, "    Nothing"));
        }
        let hint = match self.kind {
            Kind::Question { .. } => "another answer",
            _ => "type to search",
        };
        let mut row = line(ACCENT, "  / ");
        let typed = plain(&self.typed);
        let room = width.saturating_sub(6);
        let skip = wide(&typed).saturating_sub(room);
        let end: String = typed.chars().skip(skip).collect();
        let at = 4 + wide(&end);
        match typed.is_empty() {
            true => row.push((QUIET, hint.into())),
            false => row.push((PLAIN, end)),
        }
        shown.push(row);
        let cursor = (shown.len() - 1, at);
        let keys = match self.kind {
            Kind::Question { several: true } => "Space ticks · Enter answers · Esc skips",
            Kind::Question { .. } => "Enter or a number answers · Esc skips",
            _ => "Enter chooses · Esc closes",
        };
        shown.push(line(QUIET, format!("  {keys}")));
        (shown, cursor)
    }
}

/// The files of the project, but those that Git ignores.
pub fn files(folder: &Path) -> Vec<Item> {
    let entries = crate::files::walk(folder).filter_map(Result::ok);
    let files = entries.filter(|entry| entry.file_type().is_some_and(|it| it.is_file()));
    let names = files.filter_map(|entry| {
        let name = entry.path().strip_prefix(folder).ok()?.to_str()?.replace('\\', "/");
        Some(Item { name, ..Item::default() })
    });
    names.take(MOST_FILES).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(names: &[&str]) -> Vec<Item> {
        names.iter().map(|it| Item { name: (*it).into(), ..Item::default() }).collect()
    }

    #[test]
    fn the_best_names_come_first() {
        let all = items(&["src/remodel.rs", "model/a.rs", "src/model.rs", "m/o/x.del", "zzz"]);
        let found = |typed| sift(all.iter(), typed).iter().map(|it| &*it.name).collect::<Vec<_>>();
        assert_eq!(found("Model"), ["src/model.rs", "src/remodel.rs", "model/a.rs", "m/o/x.del"]);
        assert_eq!(found("src rs"), ["src/remodel.rs", "src/model.rs"]);
        assert_eq!(found("mox"), ["m/o/x.del"]);
    }

    #[test]
    fn a_list_turns_and_is_searched() {
        let mut picker = Picker::new(Kind::Mode, "Mode", items(&["one", "two", "three"]));
        picker.climb(true);
        assert_eq!(picker.chosen().unwrap().name, "three");
        picker.write("tw");
        assert_eq!(picker.chosen().unwrap().name, "two");
        picker.write("zz");
        assert_eq!(picker.chosen(), None);
        let (rows, at) = picker.rows(2, 40);
        assert_eq!((rows.len(), at), (4, (2, 8)));

        let mut question =
            Picker::new(Kind::Question { several: true }, "Which", items(&["a", "b"]));
        question.tick();
        question.write("else");
        assert!(question.items[0].on && question.found().len() == 2);
    }
}
