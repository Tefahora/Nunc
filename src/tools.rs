//! The tools of the model: what it is told of them, what each one may do alone, and their work.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use rmcp::service::{Peer, RoleClient};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    files, mcp, media,
    model::Call,
    shell::{Kind, Shells},
    talk::{self, Question},
};

const WAIT: u64 = 10;
const LONGEST_WAIT: u64 = 600;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// Every command and every change is asked.
    Ask,
    /// Changes in the project pass, commands are asked.
    Edits,
    /// As before, and the rest passes too when nothing speaks against it: see `guard`.
    Auto,
}

impl Mode {
    pub fn named(name: &str) -> Option<Self> {
        [Self::Ask, Self::Edits, Self::Auto].into_iter().find(|mode| mode.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Edits => "edits",
            Self::Auto => "auto",
        }
    }
}

/// Those who work at the same time.
pub const HELPERS: usize = 4;
/// For one answer of the model.
const TASKS: usize = 8;
/// All that one of them has.
const TO_LOOK: [&str; 3] = ["read_file", "find_files", "search"];

/// Many models give one task as a plain text.
fn tasks(arguments: &Value) -> Vec<String> {
    let list = match &arguments["tasks"] {
        Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
        one => Vec::from_iter(one.as_str()),
    };
    list.into_iter().filter(|task| !task.trim().is_empty()).map(String::from).collect()
}

/// Models also ask several helpers with several calls. They become one, in the place of the
/// first, so that all work at the same time. Gives the places that it answers.
pub fn join_helpers(calls: &mut [Call]) -> Vec<usize> {
    let read = |call: &Call| tasks(&serde_json::from_str(&call.arguments).unwrap_or_default());
    let mut places: Vec<_> =
        (0..calls.len()).filter(|place| calls[*place].name == "delegate").collect();
    if places.len() < 2 {
        return Vec::new();
    }
    let all: Vec<_> = places.iter().flat_map(|place| read(&calls[*place])).collect();
    let first = places.remove(0);
    calls[first].arguments = json!({ "tasks": all }).to_string();
    places
}

/// What only looks, for a helper.
pub fn list_to_look() -> Value {
    let mut tools = list(true, false, false, false);
    if let Value::Array(tools) = &mut tools {
        tools.retain(|tool| TO_LOOK.iter().any(|name| tool["function"]["name"] == *name));
    }
    tools
}

pub fn list(file_tools: bool, bash: bool, delegate: bool, forms: bool) -> Value {
    let tool = |name: &str, description: &str, required: &[&str], fields: Value| {
        json!({ "type": "function", "function": { "name": name, "description": description,
            "parameters": { "type": "object", "properties": fields, "required": required,
                "additionalProperties": false } } })
    };
    let wait = json!({ "type": "integer", "description":
        format!("Seconds to wait before it goes on in the background, {WAIT} by default, \
            {LONGEST_WAIT} at most") });
    let path = json!({ "type": "string", "description":
        "From the project folder, or absolute" });
    let shells = if bash { json!(["bash", "powershell"]) } else { json!(["powershell"]) };
    let mut tools = vec![
        tool(
            "terminal",
            "Runs a command from the first project folder. Gives its output, its exit code and its \
             time. A long output is cut in the middle, and whole in a file.",
            &["command"],
            json!({
                "command": { "type": "string" },
                "shell": { "type": "string", "enum": shells },
                "wait_seconds": wait,
            }),
        ),
        tool(
            "terminal_check",
            "Waits for a command that still runs and gives its new output, or stops it.",
            &["id"],
            json!({
                "id": { "type": "integer" },
                "wait_seconds": wait,
                "stop": { "type": "boolean" },
            }),
        ),
    ];
    if file_tools {
        tools.extend([
            tool(
                "read_file",
                "Reads a text file, with the numbers of its lines, or shows you an image.",
                &["path"],
                json!({
                    "path": path,
                    "offset": { "type": "integer", "description": "First line, 1 by default" },
                    "limit": { "type": "integer", "description": "Number of lines" },
                }),
            ),
            tool(
                "edit_file",
                "Replaces a text in a file that was read. old_text is copied exactly from the \
                 file, without the numbers of the lines. It must be there only once, unless \
                 all is true.",
                &["path", "old_text", "new_text"],
                json!({
                    "path": path,
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" },
                    "all": { "type": "boolean", "description": "Replace it everywhere" },
                }),
            ),
            tool(
                "write_file",
                "Writes a whole file. To change a part, use edit_file.",
                &["path", "content"],
                json!({ "path": path, "content": { "type": "string" } }),
            ),
            tool(
                "find_files",
                "Lists the files that a glob names, such as *.cs or src/**/*.rs, without those \
                 that Git ignores.",
                &["glob"],
                json!({
                    "glob": { "type": "string" },
                    "path": { "type": "string", "description": "Folder, the project by default" },
                }),
            ),
            tool(
                "search",
                "Finds the lines that match a regular expression, without the files that Git \
                 ignores.",
                &["pattern"],
                json!({
                    "pattern": { "type": "string" },
                    "path": { "type": "string", "description":
                        "Folder or file, the project by default" },
                    "glob": { "type": "string", "description": "Only these files" },
                }),
            ),
        ]);
    }
    if file_tools && delegate {
        tools.push(tool(
            "delegate",
            "Gives questions to helpers that read and search the project on their own, at the same \
             time, and give only their conclusions. For a question that needs many files, or a \
             review with fresh eyes. For one or two files, read them yourself. A helper knows \
             nothing of this conversation and changes nothing: say all that it needs, and what it \
             must answer.",
            &["tasks"],
            json!({ "tasks": { "type": "array", "items": { "type": "string" }, "minItems": 1,
                "maxItems": TASKS, "description": "One for each helper, independent" } }),
        ));
    }
    let (name, about, required, fields) = talk::plan_tool();
    tools.push(tool(name, about, &required, fields));
    if forms {
        let (name, about, required, fields) = talk::question_tool();
        tools.push(tool(name, about, &required, fields));
    }
    tools.into()
}

/// What a tool does, in the words of ACP.
pub fn kind(name: &str) -> &'static str {
    match name {
        "terminal" => "execute",
        "read_file" => "read",
        "edit_file" | "write_file" => "edit",
        "find_files" | "search" => "search",
        "delegate" => "think",
        _ => "other",
    }
}

/// A call that the model did not make as it was told: no such tool, or a part of it missing.
/// Not one that was well made and could not be done.
#[derive(Debug)]
pub struct Misuse(pub String);

impl std::fmt::Display for Misuse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Misuse {}

/// Whether an answer has a call written in its words, which no provider gives as a call.
/// An example in a block of code is none.
pub fn is_written_call(text: &str, tools: &Value) -> bool {
    const MARKS: [&str; 7] = [
        "<tool_call>",
        "<function=",
        "<function_call",
        "<invoke name=",
        "<|tool_call",
        "<\u{ff5c}tool\u{2581}call",
        "[TOOL_CALLS]",
    ];
    let plain: String = text.split("```").step_by(2).collect();
    let Some(start) = MARKS.iter().filter_map(|mark| plain.find(mark)).min() else {
        return false;
    };
    let tools = tools.as_array().into_iter().flatten();
    let mut names = tools.filter_map(|tool| tool["function"]["name"].as_str());
    names.any(|name| plain[start..].contains(name))
}

/// An action ready to be done, once allowed.
#[derive(Debug)]
pub enum Action {
    Run {
        kind: Kind,
        command: String,
        wait: Duration,
    },
    Check {
        id: u64,
        wait: Duration,
        stop: bool,
    },
    Read {
        path: PathBuf,
        offset: usize,
        limit: usize,
    },
    Write {
        path: PathBuf,
        bytes: Vec<u8>,
        before: Option<u64>,
        done: String,
    },
    Find {
        folder: PathBuf,
        root: PathBuf,
        glob: String,
    },
    Search {
        folder: PathBuf,
        root: PathBuf,
        pattern: String,
        glob: Option<String>,
    },
    /// The tool of an MCP server.
    Remote {
        peer: Peer<RoleClient>,
        name: String,
        arguments: Value,
    },
    Delegate {
        tasks: Vec<String>,
    },
    Ask {
        questions: Vec<Question>,
    },
}

/// What the user sees of an action, and whether they must agree.
#[derive(Debug)]
pub struct Plan {
    pub action: Action,
    pub title: String,
    pub kind: &'static str,
    pub locations: Value,
    pub diff: Option<Value>,
    pub ask: bool,
    /// What "always" would allow for the rest of the session. None: it is not offered.
    pub always: Option<String>,
}

pub struct Desk<'a> {
    pub roots: &'a [PathBuf],
    pub shells: &'a Shells,
    pub mode: Mode,
    /// The files that the model has read, and their print then.
    pub read: &'a HashMap<PathBuf, u64>,
    pub remote: &'a [mcp::Tool],
    /// A helper only looks, and has nobody to ask.
    pub helper: bool,
    /// Where the session keeps its long outputs and its history: they are its own to read.
    pub own: &'a Path,
    /// The folder of the settings of Nunc, which no project holds.
    pub settings: &'a Path,
}

impl Desk<'_> {
    fn inside(&self, path: &Path) -> bool {
        // Windows does not look at capitals, and the real path has those of the disk.
        self.roots.iter().any(|root| path.starts_with(root))
    }

    fn free_to_read(&self, path: &Path) -> bool {
        let ours = path.starts_with(self.settings);
        (self.inside(path) && !ours || path.starts_with(self.own)) && !files::is_secret(path)
    }

    /// Checks a call and prepares it. Nothing is changed yet.
    pub fn plan(&self, name: &str, arguments: &Value) -> Result<Plan> {
        if self.helper && !TO_LOOK.contains(&name) {
            bail!(Misuse(format!("there is no tool named {name}")));
        }
        let plan = self.prepare(name, arguments)?;
        if self.helper && plan.ask {
            bail!("this place is not open to you: say so in your answer if it matters");
        }
        Ok(plan)
    }

    fn prepare(&self, name: &str, arguments: &Value) -> Result<Plan> {
        let text = |field: &str| arguments[field].as_str();
        let need = |field: &str| {
            text(field).ok_or_else(|| Misuse(format!("{field} is missing, or is not a text")))
        };
        let place = |given: &str| files::real(given, &self.roots[0]);
        let short = |path: &Path| {
            let inside = self.roots.iter().find_map(|root| path.strip_prefix(root).ok());
            let short = inside.filter(|short| !short.as_os_str().is_empty()).unwrap_or(path);
            short.to_string_lossy().replace('\\', "/")
        };
        let at = |path: &Path, line: Option<usize>| match line {
            Some(line) => json!([{ "path": path, "line": line }]),
            None => json!([{ "path": path }]),
        };
        let number = |field: &str, usual: u64| match &arguments[field] {
            Value::String(text) => text.parse().unwrap_or(usual),
            other => other.as_f64().map_or(usual, |number| number.max(0.0) as u64),
        };
        let flag = |field: &str| arguments[field] == true || arguments[field] == "true";
        let wait = Duration::from_secs(number("wait_seconds", WAIT).min(LONGEST_WAIT));
        let base = |action, title: String| Plan {
            action,
            title,
            kind: kind(name),
            locations: json!([]),
            diff: None,
            ask: false,
            always: None,
        };
        Ok(match name {
            "terminal" => {
                let command = need("command")?.to_string();
                if command.trim().is_empty() {
                    bail!("command is empty");
                }
                let shell = match text("shell") {
                    Some("powershell") => Kind::PowerShell,
                    Some("bash") => Kind::Bash,
                    Some(other) => bail!("unknown shell {other}"),
                    None if self.shells.has_bash() => Kind::Bash,
                    None => Kind::PowerShell,
                };
                let title = command.clone();
                Plan {
                    ask: true,
                    always: Some(format!("{shell:?} {command}")),
                    ..base(Action::Run { kind: shell, command, wait }, title)
                }
            }
            "terminal_check" => {
                let id = number("id", 0);
                let stop = flag("stop");
                let title = format!("{} command {id}", if stop { "Stop" } else { "Wait for" });
                base(Action::Check { id, wait, stop }, title)
            }
            "read_file" => {
                let path = place(need("path")?)?;
                let offset = number("offset", 1).max(1) as usize;
                let limit = number("limit", u64::MAX).max(1) as usize;
                Plan {
                    ask: !self.free_to_read(&path),
                    locations: at(&path, Some(offset)),
                    ..base(
                        Action::Read { path: path.clone(), offset, limit },
                        format!("Read {}", short(&path)),
                    )
                }
            }
            "edit_file" | "write_file" => {
                let path = match name {
                    "edit_file" => place(need("path")?)?,
                    _ => files::real(need("path")?, &self.roots[0])?,
                };
                if files::is_remote(&path) && !self.inside(&path) {
                    bail!("a file of another computer is not changed with this tool");
                }
                let exists = path.exists();
                let before = match exists {
                    true => Some(files::load(&path)?),
                    false => None,
                };
                if let Some(before) = &before
                    && self.read.get(&path) != Some(&before.print)
                {
                    bail!("read the file first: it was not read, or it changed since");
                }
                let print = before.as_ref().map(|before| before.print);
                let (bytes, old, new, line, done) = if name == "edit_file" {
                    let file = before
                        .as_ref()
                        .with_context(|| format!("{} does not exist", path.display()))?;
                    let (old, new) = (need("old_text")?, need("new_text")?);
                    let edit = files::edit(file, old, new, flag("all"))?;
                    let done = match edit.places {
                        1 => format!("Changed at line {}.", edit.line),
                        many => format!("Changed in {many} places."),
                    };
                    (edit.bytes, json!(old), new, Some(edit.line), done)
                } else {
                    let content = need("content")?;
                    let bytes = files::rewrite(before.as_ref(), content)?;
                    let old = before.as_ref().map_or(Value::Null, |file| json!(file.text));
                    let done = match exists {
                        true => "Written.".into(),
                        false => format!("Created {}.", path.display()),
                    };
                    (bytes, old, content, None, done)
                };
                let ours = path.starts_with(self.settings);
                let inside = self.inside(&path) && !files::is_git(&path) && !ours;
                let mut diff = json!({ "type": "diff", "path": path, "newText": new });
                if !old.is_null() {
                    diff["oldText"] = old;
                }
                let verb = if exists { "Edit" } else { "Create" };
                Plan {
                    ask: !inside || self.mode == Mode::Ask,
                    // Elsewhere, each change is asked.
                    always: inside.then(|| "edits".into()),
                    locations: at(&path, line),
                    diff: Some(diff),
                    ..base(
                        Action::Write { path: path.clone(), bytes, before: print, done },
                        format!("{verb} {}", short(&path)),
                    )
                }
            }
            "find_files" | "search" => {
                let folder = match text("path").filter(|path| !path.is_empty()) {
                    Some(path) => place(path)?,
                    None => self.roots[0].clone(),
                };
                let root = self.roots[0].clone();
                let ask = !self.free_to_read(&folder);
                let locations = at(&folder, None);
                let glob = text("glob").filter(|glob| !glob.is_empty());
                let (action, title) = if name == "search" {
                    let pattern = need("pattern")?.to_string();
                    let title = format!("Search {pattern}");
                    let glob = glob.map(str::to_string);
                    (Action::Search { folder, root, pattern, glob }, title)
                } else {
                    let glob = glob.unwrap_or("*").to_string();
                    let title = format!("Find {glob}");
                    (Action::Find { folder, root, glob }, title)
                };
                Plan { ask, locations, ..base(action, title) }
            }
            "delegate" => {
                let tasks = tasks(arguments);
                if tasks.is_empty() || tasks.len() > TASKS {
                    bail!("give from 1 to {TASKS} tasks, each a text");
                }
                let title = match tasks.len() {
                    1 => "Send a helper".into(),
                    many => format!("Send {many} helpers"),
                };
                base(Action::Delegate { tasks }, title)
            }
            "ask_user" => {
                let questions = talk::questions(arguments)?;
                let title = questions[0].text.clone();
                base(Action::Ask { questions }, title)
            }
            other => {
                let tool = self.remote.iter().find(|tool| tool.name == other);
                let tool = tool.ok_or_else(|| Misuse(format!("there is no tool named {other}")))?;
                let action = Action::Remote {
                    peer: tool.peer.clone(),
                    name: tool.own_name.clone(),
                    arguments: arguments.clone(),
                };
                Plan {
                    ask: !tool.free,
                    always: Some(format!("mcp {other}")),
                    ..base(action, format!("{}: {}", tool.server, tool.own_name))
                }
            }
        })
    }
}

/// What an action gave.
pub struct Outcome {
    pub text: String,
    pub failed: bool,
    /// The file that the model now knows.
    pub known: Option<(PathBuf, u64)>,
    pub images: Vec<Vec<u8>>,
}

pub async fn act(
    action: Action,
    shells: &Shells,
    cancel: &CancellationToken,
    show: impl FnMut(String),
) -> Result<Outcome> {
    let plain = |text| Outcome { text, failed: false, known: None, images: Vec::new() };
    let from_shell = |report: crate::shell::Report| Outcome {
        failed: report.code.is_some_and(|code| code != 0),
        ..plain(report.text)
    };
    Ok(match action {
        Action::Run { kind, command, wait } => {
            from_shell(shells.run(kind, &command, wait, cancel, show).await?)
        }
        Action::Check { id, wait, stop } => {
            let outcome = from_shell(shells.check(id, wait, stop, cancel, show).await?);
            // Stopped as it was asked: that is no failure, whatever the exit code.
            Outcome { failed: outcome.failed && !stop, ..outcome }
        }
        Action::Read { path, offset, limit } => {
            if let Some(image) = media::load(&path) {
                return Ok(Outcome { images: vec![image?], ..plain("[image]".into()) });
            }
            let file = files::load(&path)?;
            Outcome {
                known: Some((path, file.print)),
                ..plain(files::page(&file.text, offset, limit))
            }
        }
        Action::Write { path, bytes, before, done } => {
            let print = files::save(&path, &bytes, before)?;
            Outcome { known: Some((path, print)), ..plain(done) }
        }
        Action::Find { folder, root, glob } => {
            let cancel = cancel.clone();
            let work = move || files::find(&folder, &root, &glob, &cancel);
            plain(tokio::task::spawn_blocking(work).await??)
        }
        Action::Search { folder, root, pattern, glob } => {
            let cancel = cancel.clone();
            let work = move || files::search(&folder, &root, &pattern, glob.as_deref(), &cancel);
            plain(tokio::task::spawn_blocking(work).await??)
        }
        Action::Remote { peer, name, arguments } => {
            let (text, images, failed) = mcp::call(&peer, name, arguments, cancel).await?;
            Outcome { failed, images, ..plain(text) }
        }
        Action::Delegate { .. } | Action::Ask { .. } => bail!("only a session can do this"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_written_in_words_is_seen_and_an_example_is_not() {
        let tools = list(true, true, true, false);
        let call = "<tool_call>{\"name\": \"read_file\", \"arguments\": {}}</tool_call>";
        assert!(is_written_call(&format!("I look.\n{call}"), &tools));
        assert!(is_written_call("<function=terminal><parameter=command>ls", &tools));
        for other in [
            format!("It is written so:\n```\n{call}\n```"),
            "read_file gave `<tool_call>`".into(),
            "<tool_call>{\"name\": \"something\"}".into(),
            "Done.".into(),
        ] {
            assert!(!is_written_call(&other, &tools), "{other}");
        }
    }

    #[test]
    fn what_must_be_asked_is_asked() {
        let top = std::env::temp_dir().join(format!("nunc-tools-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(top.join("in/.git")).unwrap();
        std::fs::create_dir_all(top.join("inner")).unwrap();
        let top = files::real(top.to_str().unwrap(), Path::new("C:/")).unwrap();
        let root = top.join("in");
        for name in ["in/a.txt", "in/.env", "in/.git/config", "inner/b.txt"] {
            std::fs::write(top.join(name), "text").unwrap();
        }
        let shells = Shells::new(None, top.join("log"), root.clone());
        let roots = [root.clone()];
        let own = top.join("log");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("1.log"), "text").unwrap();
        let read: HashMap<_, _> = ["in/a.txt", "in/.git/config", "inner/b.txt"]
            .iter()
            .map(|name| (top.join(name), files::load(&top.join(name)).unwrap().print))
            .collect();
        let nest = root.join(".nunc");
        let desk = |mode| Desk {
            roots: &roots,
            shells: &shells,
            mode,
            read: &read,
            remote: &[],
            helper: false,
            own: &own,
            settings: &nest,
        };
        let asks = |mode, name: &str, arguments| {
            let plan = desk(mode).plan(name, &arguments).unwrap();
            (plan.ask, plan.always.is_some())
        };
        use Mode::{Ask, Edits};
        let write = |path: &str| json!({ "path": path, "content": "new" });
        assert_eq!(asks(Ask, "read_file", json!({ "path": "a.txt" })), (false, false));
        assert_eq!(asks(Edits, "read_file", json!({ "path": ".env" })), (true, false));
        assert_eq!(asks(Edits, "read_file", json!({ "path": "../inner/b.txt" })), (true, false));
        assert_eq!(asks(Edits, "search", json!({ "pattern": "x", "path": ".." })), (true, false));
        assert_eq!(asks(Ask, "read_file", json!({ "path": "../log/1.log" })), (false, false));
        assert_eq!(asks(Ask, "write_file", write("a.txt")), (true, true));
        assert_eq!(asks(Edits, "write_file", write("a.txt")), (false, true));
        assert_eq!(asks(Edits, "write_file", write("A.TXT")), (false, true));
        assert_eq!(asks(Edits, "write_file", write("new/c.txt")), (false, true));
        assert_eq!(asks(Edits, "write_file", write(".git/config")), (true, false));
        assert_eq!(asks(Edits, "write_file", write("../inner/b.txt")), (true, false));
        // When the home of the user is the project.
        assert_eq!(asks(Edits, "write_file", write(".nunc/config.toml")), (true, false));
        assert_eq!(asks(Edits, "read_file", json!({ "path": ".nunc/x" })), (true, false));
        let far = r"\\nobody.invalid\s\x";
        assert_eq!(asks(Edits, "read_file", json!({ "path": far })), (true, false));
        assert!(desk(Edits).plan("write_file", &write(far)).is_err());
        assert_eq!(asks(Edits, "terminal", json!({ "command": "ls" })), (true, true));
        // Never read by the model.
        assert!(desk(Edits).plan("write_file", &write(".env")).is_err());
        assert!(desk(Edits).plan("format_disk", &json!({})).is_err());
        // A helper only looks, and only at what is free.
        let helper = Desk { helper: true, ..desk(Edits) };
        assert!(helper.plan("read_file", &json!({ "path": "a.txt" })).is_ok());
        assert!(helper.plan("read_file", &json!({ "path": ".env" })).is_err());
        assert!(helper.plan("write_file", &write("a.txt")).is_err());
        assert!(helper.plan("terminal", &json!({ "command": "ls" })).is_err());
        assert!(helper.plan("delegate", &json!({ "tasks": ["x"] })).is_err());

        // A junction does not make another folder a part of the project.
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([root.join("link"), top.join("inner")])
            .output()
            .unwrap();
        assert!(made.status.success());
        assert_eq!(asks(Edits, "write_file", write("link/b.txt")), (true, false));
        assert_eq!(asks(Edits, "write_file", write("link/new.txt")), (true, false));
        std::fs::remove_dir(root.join("link")).unwrap();
        std::fs::remove_dir_all(top).unwrap();
    }
}
