//! The journal of a session: one JSON line for each thing that happened, never changed.
//!
//! It is also the session itself: reading it again gives the conversation back.

use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::{context, files, media};

const FILE: &str = "journal.jsonl";
/// The conversation in a form that the model can read again.
const HISTORY: &str = "history.md";

pub struct Journal {
    file: File,
}

/// What a journal gives back.
#[derive(Default)]
pub struct Past {
    pub messages: Vec<Value>,
    /// The first words of the user.
    pub title: String,
    /// The one that the client gave.
    pub named: Option<String>,
    pub cwd: PathBuf,
    /// Dollars.
    pub cost: f64,
    /// Those of its last request.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Tokens of the conversation. None: it changed since they were counted.
    pub used: Option<u64>,
    /// What the user refused, by its title.
    pub refused: Vec<String>,
}

/// In milliseconds.
pub fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as u64)
}

/// When something was last written, in seconds since 1970.
pub fn changed(folder: &Path) -> u64 {
    let changed = std::fs::metadata(folder.join(FILE)).and_then(|about| about.modified()).ok();
    changed.and_then(|it| it.duration_since(UNIX_EPOCH).ok()).map_or(0, |it| it.as_secs())
}

/// As ISO 8601 writes it.
pub fn date(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // The days since the first of March of the year 0, in eras of 400 years.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    let (hour, minute, second) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// How long ago a date of ISO 8601 was, for the user. Empty when it is not one.
pub fn ago(date: &str, now: u64) -> String {
    let part = |from: usize, to: usize| date.get(from..to)?.parse::<u64>().ok();
    let seconds = || {
        let (year, month, day) = (part(0, 4)?, part(5, 7)?, part(8, 10)?);
        let (hour, minute, second) = (part(11, 13)?, part(14, 16)?, part(17, 19)?);
        let year = if month > 2 { year } else { year.checked_sub(1)? };
        let days = (153 * ((month + 9) % 12) + 2) / 5 + day;
        let days = days + 365 * year + year / 4 + year / 400 - year / 100;
        Some(days.checked_sub(719_469)? * 86_400 + hour * 3600 + minute * 60 + second)
    };
    let Some(since) = seconds().map(|then| now.saturating_sub(then)) else {
        return String::new();
    };
    match since {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", since / 60),
        3600..86_400 => format!("{} h ago", since / 3600),
        _ => format!("{} d ago", since / 86_400),
    }
}

/// An identifier comes from outside: it must not lead to another place.
pub fn folder(home: &Path, session: &str) -> Result<PathBuf> {
    if uuid::Uuid::try_parse(session).is_err() {
        bail!("unknown session");
    }
    Ok(home.join("sessions").join(session))
}

impl Journal {
    pub fn open(folder: &Path) -> Result<Self> {
        std::fs::create_dir_all(folder)?;
        let path = folder.join(FILE);
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        // After a crash, the last line may be cut: the next one must not join it.
        if !std::fs::read(&path)?.last().is_none_or(|last| *last == b'\n') {
            file.write_all(b"\n")?;
        }
        Ok(Self { file })
    }

    pub fn write(&mut self, kind: &str, mut what: Value) {
        what["type"] = kind.into();
        what["at"] = now().into();
        if let Err(error) = self.file.write_all(format!("{what}\n").as_bytes()) {
            eprintln!("journal: {error}");
        }
    }
}

/// The lines with their places, which never change.
fn lines(folder: &Path) -> Vec<(usize, Value)> {
    let text = std::fs::read(folder.join(FILE)).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let lines = text.lines().enumerate();
    lines.filter_map(|(place, line)| Some((place, serde_json::from_str(line).ok()?))).collect()
}

/// Whether the user wrote it, and not the harness in their place.
pub fn is_own(message: &Value) -> bool {
    message["role"] == "user" && !media::text(&message["content"]).starts_with(context::OURS)
}

pub fn read(folder: &Path) -> Result<Past> {
    if !folder.join(FILE).is_file() {
        bail!("unknown session");
    }
    let mut past = Past::default();
    for (_, mut line) in lines(folder) {
        match line["type"].as_str() {
            Some("session") => {
                past.cwd = line["cwd"].as_str().unwrap_or_default().into();
            }
            Some("message") => {
                let message = &line["message"];
                if past.title.is_empty() && message["role"] == "user" {
                    past.title = match line["prompt"][0]["text"].as_str() {
                        Some(typed) => title(typed),
                        None => title(&media::text(&message["content"])),
                    };
                }
                if message["role"] != "tool" {
                    close(&mut past.messages);
                }
                past.messages.push(message.clone());
            }
            Some("command") if past.title.is_empty() => {
                past.title = title(line["prompt"][0]["text"].as_str().unwrap_or_default());
            }
            Some("tool") if line["decision"] == "refused" => {
                past.refused.push(line["title"].as_str().unwrap_or_default().into());
            }
            Some("title") => past.named = line["title"].as_str().map(String::from),
            // What was spent before belongs to the other session.
            Some("forked") => past.cost = 0.0,
            Some("delegate" | "guard" | "suggestion") => {
                past.cost += line["cost"].as_f64().unwrap_or(0.0)
            }
            Some("model") => {
                past.cost += line["cost"].as_f64().unwrap_or(0.0);
                past.model = line["model"].as_str().map(String::from);
                past.effort = line["effort"].as_str().map(String::from);
                if line["error"].is_null() {
                    let tokens = |name: &str| line[name].as_u64().unwrap_or(0);
                    past.used = Some(tokens("input") + tokens("output"));
                }
            }
            Some("compacted") => {
                past.used = None;
                let from = line["from"].as_u64().unwrap_or(0) as usize;
                past.messages.drain(..from.min(past.messages.len()));
                let mut message = line["message"].take();
                // In a copy of the session, the history is elsewhere. Written as the session at work
                // does, or the beginning of the conversation would change.
                if let (Some(old), Some(text)) =
                    (line["history"].as_str(), message["content"].as_str())
                {
                    let folder = files::chosen(&folder.to_string_lossy())?;
                    let here = history(&folder).display().to_string();
                    message["content"] = text.replace(old, &here).into();
                }
                past.messages.insert(0, message);
            }
            Some("dropped") => {
                past.used = None;
                past.messages.pop();
            }
            Some("shortened") => {
                past.used = None;
                let places = line["places"].as_array().into_iter().flatten();
                for place in places.filter_map(Value::as_u64) {
                    if let Some(message) = past.messages.get_mut(place as usize) {
                        crate::context::shorten(message);
                    }
                }
            }
            _ => {}
        }
    }
    close(&mut past.messages);
    Ok(past)
}

/// What the user saw: every message, also those that a summary replaced, what the tools and the
/// helpers did, the plans and the summaries. With their places in the journal.
pub fn story(folder: &Path) -> Vec<(usize, Value)> {
    const TOLD: [&str; 7] =
        ["message", "tool", "plan", "command", "answer", "delegate", "compacted"];
    let mut lines = lines(folder);
    lines.retain(|(_, line)| TOLD.iter().any(|kind| line["type"] == *kind));
    lines
}

/// The words of a line of the story that the user wrote.
pub fn is_from_user(line: &Value) -> bool {
    line["type"] == "command"
        || line["type"] == "message" && (line["prompt"].is_array() || is_own(&line["message"]))
}

/// The messages of the user, with the place before each one. Before the first there is nothing to
/// copy: its place is empty.
pub fn turns(folder: &Path) -> Vec<Value> {
    let story = story(folder).into_iter().filter(|(_, line)| is_from_user(line));
    let turns = story.enumerate().map(|(count, (place, line))| {
        let text = match line["prompt"][0]["text"].as_str() {
            Some(typed) => typed.to_string(),
            None => media::text(&line["message"]["content"]),
        };
        let cursor = if count == 0 { String::new() } else { cursor(place) };
        json!({ "cursorId": cursor, "text": text, "at": line["at"] })
    });
    turns.collect()
}

/// Every request of the user since the beginning, also those that summaries replaced.
pub fn requests(folder: &Path) -> Vec<String> {
    let lines = lines(folder).into_iter();
    let own = lines.filter(|(_, line)| line["type"] == "message" && is_own(&line["message"]));
    own.map(|(_, line)| {
        let text = media::text(&line["message"]["content"]);
        text.split(context::UNFINISHED).next().unwrap_or_default().to_string()
    })
    .collect()
}

/// The same, with only what the user typed: a file that they join may say anything.
pub fn said(folder: &Path) -> Vec<String> {
    let lines = lines(folder).into_iter();
    let own = lines.filter(|(_, line)| line["type"] == "message" && is_own(&line["message"]));
    let texts = own.map(|(_, line)| match line["prompt"].as_array() {
        Some(blocks) => {
            let texts = crate::prompt::shown(blocks, folder).into_iter();
            let texts = texts.filter(|block| block["type"] == "text");
            let texts = texts.filter_map(|block| Some(block["text"].as_str()?.to_string()));
            texts.collect::<Vec<_>>().join("\n")
        }
        None => {
            let text = media::text(&line["message"]["content"]);
            text.split(context::UNFINISHED).next().unwrap_or_default().to_string()
        }
    });
    texts.filter(|text| !text.trim().is_empty()).collect()
}

pub fn history(folder: &Path) -> PathBuf {
    folder.join(HISTORY)
}

/// Writes the whole conversation as a text, for the time when the model only has a summary.
pub fn tell(folder: &Path) -> Result<PathBuf> {
    let cut = |text: &str, most: usize| crate::shell::shorten(text, most, most / 4, "cut here");
    let mut all = String::new();
    for (_, line) in lines(folder) {
        if line["type"] != "message" {
            continue;
        }
        let message = &line["message"];
        let text = media::text(&message["content"]);
        let (who, most) = match message["role"].as_str() {
            Some("user") if is_own(message) => ("User", 40_000),
            Some("user") => ("Harness", 4_000),
            Some("assistant") => ("Agent", 20_000),
            _ => ("Result", 4_000),
        };
        if !text.trim().is_empty() {
            all.push_str(&format!("## {who}\n\n{}\n\n", cut(text.trim(), most)));
        }
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            let call = &call["function"];
            let name = call["name"].as_str().unwrap_or_default();
            let with = cut(call["arguments"].as_str().unwrap_or_default(), 2_000);
            all.push_str(&format!("## Call of {name}\n\n{with}\n\n"));
        }
    }
    let path = history(folder);
    std::fs::write(&path, all).context("cannot write the history")?;
    Ok(path)
}

/// The name that a client uses for the place just before a line of the journal.
pub fn cursor(place: usize) -> String {
    format!("before:{place}")
}

/// Why a place cannot be used.
#[derive(Debug)]
pub struct NoPlace;

impl std::fmt::Display for NoPlace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "this cursor is not one of this session")
    }
}

impl std::error::Error for NoPlace {}

/// Copies a session, whole or as it was before a message of the user. Gives the new one.
pub fn fork(home: &Path, session: &str, from: Option<&str>) -> Result<String> {
    let old = folder(home, session)?;
    let text = std::fs::read(old.join(FILE)).context("unknown session")?;
    let mut kept: Vec<&[u8]> = text.split_inclusive(|byte| *byte == b'\n').collect();
    if let Some(from) = from {
        let story = story(&old);
        // Before the first there is nothing to copy.
        let own = story.iter().filter(|(_, line)| is_from_user(line)).skip(1);
        let place = own.map(|(place, _)| *place).find(|place| cursor(*place) == from);
        kept.truncate(place.ok_or(NoPlace)?);
    }
    let id = uuid::Uuid::new_v4().to_string();
    let new = folder(home, &id)?;
    let made = (|| {
        std::fs::create_dir_all(&new)?;
        for part in ["images", "files", "helpers"] {
            copy(&old.join(part), &new.join(part))?;
        }
        if history(&old).is_file() {
            std::fs::copy(history(&old), history(&new))?;
        }
        std::fs::write(new.join(FILE), kept.concat())?;
        anyhow::Ok(())
    })();
    if let Err(error) = made {
        let _ = std::fs::remove_dir_all(&new);
        return Err(error.context("cannot copy the session"));
    }
    Journal::open(&new)?.write("forked", json!({ "from": session, "cursor": from }));
    Ok(id)
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    if !from.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let to = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

/// A call without a result makes the provider refuse the whole conversation.
/// Gives how many were added at the end.
pub fn close(messages: &mut Vec<Value>) -> usize {
    let Some(last) = messages.iter().rposition(|message| message["role"] != "tool") else {
        return 0;
    };
    let calls = messages[last]["tool_calls"].as_array().into_iter().flatten();
    let answered = |id: &Value| messages[last + 1..].iter().any(|told| told["tool_call_id"] == *id);
    let missing: Vec<Value> =
        calls.map(|call| call["id"].clone()).filter(|id| !answered(id)).collect();
    let count = missing.len();
    messages.extend(missing.into_iter().map(|id| {
        json!({ "role": "tool", "tool_call_id": id, "content": "Not done: the work was stopped." })
    }));
    count
}

pub fn title(text: &str) -> String {
    let line = text.lines().find(|line| !line.trim().is_empty());
    let line = line.unwrap_or_default().trim();
    line.chars().take(80).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_is_written() {
        assert_eq!(date(0), "1970-01-01T00:00:00Z");
        assert_eq!(date(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(date(1_798_504_496), "2026-12-29T00:34:56Z");
        for then in [951_782_400, 1_735_689_599, 1_798_504_496] {
            assert_eq!(ago(&date(then), then + 7199), "1 h ago");
            assert_eq!(ago(&date(then), then + 60), "1 min ago");
            assert_eq!(ago(&date(then), then + 3 * 86_400), "3 d ago");
        }
        assert_eq!(ago("yesterday", 5), "");
    }

    #[test]
    fn a_summary_is_the_same_when_the_folder_is_reached_by_a_link() {
        let top = std::env::temp_dir().join(format!("nunc-journal-{}", uuid::Uuid::new_v4()));
        let (home, link) = (top.join("home"), top.join("link"));
        std::fs::create_dir_all(&home).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &home])
            .output()
            .unwrap();
        assert!(made.status.success());
        let folder = folder(&link, &uuid::Uuid::new_v4().to_string()).unwrap();
        let mut journal = Journal::open(&folder).unwrap();
        let told = history(&files::chosen(&folder.to_string_lossy()).unwrap());
        let summary = context::summary("Blue.", &[], 1000, Some(&told));
        journal.write("compacted", json!({ "from": 0, "message": summary, "history": told }));
        assert_eq!(read(&folder).unwrap().messages, [summary]);
        std::fs::remove_dir(link).unwrap();
        std::fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn a_session_cut_in_the_middle_can_go_on() {
        let home = std::env::temp_dir().join(format!("nunc-journal-{}", uuid::Uuid::new_v4()));
        let id = uuid::Uuid::new_v4().to_string();
        assert!(folder(&home, "..").is_err());
        let folder = folder(&home, &id).unwrap();
        let mut journal = Journal::open(&folder).unwrap();
        journal.write("session", json!({ "cwd": "C:/x" }));
        let calls = json!([{ "id": "a" }, { "id": "b" }]);
        for message in [
            json!({ "role": "user", "content": "\n Hello\nyou" }),
            json!({ "role": "assistant", "content": "", "tool_calls": calls }),
            json!({ "role": "tool", "tool_call_id": "a", "content": "x".repeat(5000) }),
        ] {
            journal.write("message", json!({ "message": message }));
        }
        journal.write("shortened", json!({ "places": [2] }));
        journal.write("message", json!({ "message": { "role": "assistant", "content": "cut" } }));
        journal.write("dropped", json!({}));
        journal.file.write_all(b"{\"type\":\"mess").unwrap();
        drop(journal);
        let mut journal = Journal::open(&folder).unwrap();
        journal.write("message", json!({ "message": { "role": "user", "content": "more" } }));

        let past = read(&folder).unwrap();
        assert_eq!((&*past.title, past.cwd), ("Hello", PathBuf::from("C:/x")));
        let roles: Vec<_> = past.messages.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "assistant", "tool", "tool", "user"]);
        assert_eq!(past.messages[3]["tool_call_id"], "b");
        assert!(past.messages[2]["content"].as_str().unwrap().len() < 1500);

        // The place of a message of the user leads back to just before it.
        let story = story(&folder);
        let more = story.iter().rfind(|(_, line)| is_from_user(line)).unwrap().0;
        let copy = fork(&home, &id, Some(&cursor(more))).unwrap();
        let copied = read(&super::folder(&home, &copy).unwrap()).unwrap();
        assert_eq!((copied.messages.len(), &*copied.title), (4, "Hello"));
        assert_eq!(read(&folder).unwrap().messages.len(), 5);
        let whole = fork(&home, &id, None).unwrap();
        assert_eq!(read(&super::folder(&home, &whole).unwrap()).unwrap().messages.len(), 5);
        // Neither the first message, nor the answer of the model.
        for wrong in [cursor(1), cursor(2), "x".into()] {
            assert!(fork(&home, &id, Some(&wrong)).unwrap_err().is::<NoPlace>());
        }
        std::fs::remove_dir_all(home).unwrap();
    }
}
