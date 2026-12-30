//! `nunc` in a terminal: a conversation. It is a client of Nunc over ACP, as SEMPER is, so there is
//! one way to work and nothing here decides anything.

mod changes;
mod clipboard;
mod editor;
pub mod login;
mod logo;
mod markdown;
mod menu;
mod screen;
mod step;

use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, IsTerminal, Write},
    os::windows::process::CommandExt,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde_json::{Map, Value, json};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use editor::Editor;
use login::Login;
use markdown::Markdown;
use menu::{Item, Kind, Picker};
use screen::{
    ACCENT, BOLD, Ground, Ink, Line, PLAIN, QUIET, Raw, Screen, bare, clip, fill, line, plain, wrap,
};
use step::{Diff, Step};

pub const HELP: &str = "\
nunc [options]            a conversation in this terminal; without a terminal, speaks ACP on the
                          standard streams, for a client such as SEMPER

  --model PROVIDER/MODEL   the one of config.toml by default
  --effort LEVEL           if the model has several
  --cwd FOLDER             the project, the current folder by default
  --mode MODE              auto, edits or ask: what is done without a question
  --continue               goes on with the last conversation of the project
  --session ID             goes on with this one";

pub const OPTIONS: [&str; 6] =
    ["--model", "--effort", "--cwd", "--mode", "--continue", "--session"];

/// Those of the terminal, beside those of the agent.
const COMMANDS: [(&str, &str); 16] = [
    ("model", "Choose the model of this conversation"),
    ("effort", "Choose how much the model thinks"),
    ("mode", "Choose what is done without a question"),
    ("login", "Add a provider of models, change or forget a key"),
    ("settings", "Change the settings of this conversation"),
    ("new", "Begin another conversation, with the same model"),
    ("clear", "The same as /new"),
    ("resume", "Go on with an earlier conversation"),
    ("rewind", "Go back before one of your messages, in a copy; the files stay as they are"),
    ("rename", "Give a name to this conversation: /rename NAME"),
    ("diff", "What is not committed in the project"),
    ("copy", "Copy the last answer"),
    ("cost", "The same as /status"),
    ("help", "The keys and the commands"),
    ("exit", "Leave"),
    ("quit", "The same as /exit"),
];

const TURNS: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const TURN: Duration = Duration::from_millis(100);
const MOST_WRITTEN: usize = 10;
const MOST_OFFERED: usize = 8;
/// The files are listed again after this.
const FRESH: Duration = Duration::from_secs(15);
/// A question that comes while the user writes takes no key before such a pause.
const PAUSE: Duration = Duration::from_millis(600);
/// The next keys of a paste come before this.
const PASTE: Duration = Duration::from_millis(10);

pub fn is_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Gives the exit code.
pub fn run(arguments: Vec<String>) -> i32 {
    match open(arguments).and_then(Chat::run) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("nunc: {error:#}");
            1
        }
    }
}

enum Heard {
    /// What came together: a paste is many keys at once.
    Keys(Vec<Event>),
    Agent(Value),
    AgentLeft,
    Files(Vec<Item>),
    Changes(Result<crate::commands::Changes>),
}

/// What an answer is for.
enum Asked {
    Hello,
    New,
    Load,
    /// For the user to choose in, or to take the last one.
    List(bool),
    Prompt,
    Steer(String),
    Mode,
    Setting(String),
    /// The models, after `/login`.
    Refresh,
    Turns,
    /// A copy, with the conversation that was left and the message to write again.
    Fork(String, String),
    Name,
    Closed,
}

struct Agent {
    child: Child,
    input: ChildStdin,
    next: u64,
    waiting: HashMap<u64, Asked>,
    /// The last words of its error output.
    errors: Arc<Mutex<VecDeque<String>>>,
}

impl Agent {
    fn start(send: &mpsc::Sender<Heard>) -> Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .context("cannot start the agent")?;
        let (output, send) = (child.stdout.take().unwrap(), send.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(output).split(b'\n').map_while(Result::ok) {
                if let Ok(message) = serde_json::from_slice(&line)
                    && send.send(Heard::Agent(message)).is_err()
                {
                    return;
                }
            }
            let _ = send.send(Heard::AgentLeft);
        });
        let errors = Arc::new(Mutex::new(VecDeque::new()));
        let (told, kept) = (child.stderr.take().unwrap(), errors.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(told).split(b'\n').map_while(Result::ok) {
                let mut kept = kept.lock().unwrap();
                kept.push_back(String::from_utf8_lossy(&line).trim_end().to_string());
                if kept.len() > 20 {
                    kept.pop_front();
                }
            }
        });
        let input = child.stdin.take().unwrap();
        Ok(Self { child, input, next: 0, waiting: HashMap::new(), errors })
    }

    fn send(&mut self, message: &Value) {
        // If it left, its output says so.
        let _ = writeln!(self.input, "{message}").and_then(|()| self.input.flush());
    }

    fn ask(&mut self, asked: Asked, method: &str, params: Value) {
        self.next += 1;
        self.waiting.insert(self.next, asked);
        let id = self.next;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    }
}

struct Question {
    id: Value,
    step: String,
    options: Vec<(char, String, String)>,
}

/// The questions of the model, one after the other.
struct Form {
    id: Value,
    fields: VecDeque<(String, Picker)>,
    content: Map<String, Value>,
    /// The user stopped writing since it came: a key is an answer.
    ready: bool,
}

/// What is offered below the message.
struct Offer {
    items: Vec<Item>,
    /// Where the word that is completed begins. None: a command.
    from: Option<usize>,
}

/// What was written last: another kind begins after an empty line.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    User,
    Text,
    Step,
    Note,
}

struct Chat {
    agent: Agent,
    heard: mpsc::Receiver<Heard>,
    screen: Screen,
    /// To write above what changes.
    done: Vec<Line>,
    last: Option<Part>,
    /// The step of the question that was written last.
    last_asked: Option<String>,
    empty_last: bool,

    session: Option<String>,
    cwd: String,
    /// What the options of the command line ask.
    choices: Vec<Value>,
    options: Vec<Value>,
    modes: Vec<Item>,
    mode: String,
    /// None: another conversation. An empty text: the last one.
    wanted: Option<String>,
    /// The conversation that is left, with its mode, until the next one is there.
    left: Option<(String, String)>,
    is_first: bool,
    model: Option<(String, Option<String>)>,
    used: Option<(u64, u64, f64)>,
    commands: Vec<(String, String)>,

    editor: Editor,
    /// The place in what is offered, and the message for which it was closed.
    offered: usize,
    closed: Option<String>,
    files: Vec<Item>,
    listed: Option<Instant>,
    wake: mpsc::Sender<Heard>,
    picker: Option<Picker>,
    form: Option<Form>,
    login: Option<Login>,
    /// The next messages that were guessed, and what each one means.
    guesses: Vec<Item>,
    /// Sent when the work at hand ends.
    queue: VecDeque<String>,
    /// Since when it works.
    work: Option<Instant>,
    stopping: bool,
    thinks: bool,
    /// The end of the answer that is not a whole line yet.
    words: String,
    /// The last answer as the model wrote it, and whether the next words begin another one.
    answer: String,
    is_answered: bool,
    /// The work only tells the state of Nunc: this is no answer to copy.
    is_told: bool,
    markdown: Markdown,
    steps: Vec<Step>,
    plan: Vec<Value>,
    questions: VecDeque<Question>,
    last_key: Instant,
    /// The whole of the last result, for who wants to see it.
    detail: Option<(String, String)>,
    /// The first of the two keys that leave.
    leaving: bool,
    over: Option<Result<()>>,
}

fn open(arguments: Vec<String>) -> Result<Chat> {
    let mut choices = Vec::new();
    let mut cwd = std::env::current_dir()?;
    let (mut mode, mut wanted) = (None, None);
    let mut arguments = arguments.into_iter();
    while let Some(name) = arguments.next() {
        if name == "--continue" {
            wanted = Some(String::new());
            continue;
        }
        let value = arguments.next().with_context(|| format!("{name} needs a value"))?;
        match &*name {
            "--cwd" => cwd = cwd.join(value),
            "--mode" => mode = Some(value),
            "--session" => wanted = Some(value),
            "--model" | "--effort" => {
                choices.push(json!({ "configId": &name[2..], "value": value }));
            }
            _ => bail!("unknown option {name}\n\n{HELP}"),
        }
    }
    anyhow::ensure!(cwd.is_dir(), "{} is not a folder", cwd.display());
    if let Some(mode) = &mode {
        crate::tools::Mode::named(mode).context("--mode is auto, edits or ask")?;
    }
    anyhow::ensure!(is_terminal(), "a conversation needs a terminal: use `nunc run`");
    let (send, heard) = mpsc::channel();
    let agent = Agent::start(&send)?;
    let raw = Raw::new()?;
    let screen = Screen::new(screen::is_light());
    let wake = send.clone();
    std::thread::spawn(move || {
        while let Ok(first) = event::read() {
            let mut all = vec![first];
            while event::poll(PASTE).unwrap_or(false) {
                match event::read() {
                    Ok(event) => all.push(event),
                    Err(_) => break,
                }
            }
            if send.send(Heard::Keys(all)).is_err() {
                return;
            }
        }
    });
    // Until the end of the conversation, which gives the terminal back.
    std::mem::forget(raw);
    Ok(Chat {
        agent,
        heard,
        screen,
        done: Vec::new(),
        last: None,
        last_asked: None,
        empty_last: true,
        session: None,
        cwd: cwd.to_string_lossy().into_owned(),
        choices,
        options: Vec::new(),
        modes: Vec::new(),
        mode: mode.unwrap_or_default(),
        wanted,
        left: None,
        is_first: true,
        model: None,
        used: None,
        commands: Vec::new(),
        editor: Editor::default(),
        offered: 0,
        closed: None,
        files: Vec::new(),
        listed: None,
        wake,
        picker: None,
        form: None,
        login: None,
        guesses: Vec::new(),
        queue: VecDeque::new(),
        work: None,
        stopping: false,
        thinks: false,
        words: String::new(),
        answer: String::new(),
        is_answered: false,
        is_told: false,
        markdown: Markdown::default(),
        steps: Vec::new(),
        plan: Vec::new(),
        questions: VecDeque::new(),
        last_key: Instant::now(),
        detail: None,
        leaving: false,
        over: None,
    })
}

impl Chat {
    fn run(mut self) -> Result<()> {
        let _raw = Raw;
        self.agent.ask(
            Asked::Hello,
            "initialize",
            json!({ "protocolVersion": 1, "clientInfo": { "name": "nunc-terminal",
                "version": env!("CARGO_PKG_VERSION") },
                "_meta": { "nunc": { "language": "en" } },
                "clientCapabilities": { "elicitation": { "form": {} },
                    "session": { "compaction": {}, "promptSuggestions": {},
                        "configOptions": { "boolean": {} } } } }),
        );
        while self.over.is_none() {
            self.listen_to_login();
            self.draw();
            let heard = self.heard.recv_timeout(TURN);
            for heard in heard.into_iter().chain(self.heard.try_iter().collect::<Vec<_>>()) {
                match heard {
                    Heard::Keys(events) => self.keys(events),
                    Heard::Agent(message) => self.hear(&message),
                    Heard::Files(files) => self.files = files,
                    Heard::Changes(Ok(changes)) => {
                        let rows = changes::rows(&changes, Screen::width());
                        if rows.is_empty() {
                            self.note(Ink::Good, "●", "Everything is committed");
                        } else {
                            self.put(Part::Note, [Line::new()]);
                            self.put(Part::Note, rows);
                        }
                    }
                    Heard::Changes(Err(error)) => {
                        self.note(Ink::Warn, "!", &format!("{error:#}"));
                    }
                    Heard::AgentLeft => {
                        let told = self.agent.errors.lock().unwrap();
                        let told: Vec<_> = told.iter().map(|line| plain(line)).collect();
                        self.over =
                            Some(Err(anyhow::anyhow!("the agent left\n{}", told.join("\n"))));
                    }
                }
            }
        }
        if self.over.as_ref().is_some_and(Result::is_ok)
            && self.used.is_some()
            && let Some(session) = &self.session
        {
            let text = format!("To go on: nunc --session {session}");
            self.put(Part::Note, [line(QUIET, text)]);
        }
        // Only what stays is left in the terminal.
        self.end_text();
        self.end_steps(true);
        let done = std::mem::take(&mut self.done);
        self.screen.draw(&done, Vec::new(), (0, 0));
        // At the end of its input it stops its commands, and leaves.
        drop(self.agent.input);
        let end = Instant::now() + Duration::from_secs(3);
        while self.agent.child.try_wait().is_ok_and(|left| left.is_none()) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.agent.child.kill();
        self.over.unwrap_or(Ok(()))
    }

    // What stays in the terminal.

    fn put(&mut self, part: Part, lines: impl IntoIterator<Item = Line>) {
        let mut lines = lines.into_iter().peekable();
        if lines.peek().is_none() {
            return;
        }
        if self.last.is_some_and(|last| last != part || part == Part::User) && !self.empty_last {
            self.done.push(Line::new());
            self.empty_last = true;
        }
        for line in lines {
            let empty = line.iter().all(|(_, text)| text.trim().is_empty());
            if empty && self.empty_last {
                continue;
            }
            self.empty_last = empty;
            self.done.push(line);
        }
        self.last = Some(part);
        self.last_asked = None;
    }

    fn note(&mut self, ink: Ink, mark: &str, text: &str) {
        let width = Screen::width();
        let mut rows = Vec::new();
        for (place, text) in plain(text).lines().enumerate() {
            let mark = if place == 0 { format!("{mark} ") } else { "  ".into() };
            let row = vec![(PLAIN.ink(ink), mark), (PLAIN, text.to_string())];
            rows.extend(wrap(&row, width, 2, true));
        }
        self.put(Part::Note, rows);
    }

    fn welcome(&mut self) {
        let mut about = vec![Line::new(); 2];
        about.push(vec![
            (BOLD, "Nunc".into()),
            (QUIET, concat!(" ", env!("CARGO_PKG_VERSION")).into()),
        ]);
        about.push(line(QUIET, plain(&self.cwd)));
        // These rows stay as they are: nothing that a choice would make untrue.
        about.extend(match &self.model {
            Some((name, effort)) => {
                let effort =
                    effort.as_ref().map(|it| format!(" · {it} effort")).unwrap_or_default();
                Some(vec![(PLAIN, plain(name)), (QUIET, effort)])
            }
            None if self.session.is_none() => Some(line(QUIET, "An earlier conversation")),
            None => None,
        });
        about.push(line(QUIET, "/ commands   @ files"));
        let width = Screen::width();
        let rows = logo::rows().into_iter().enumerate().map(|(place, logo)| {
            let mut row = line(PLAIN, " ");
            row.extend(logo);
            row.push((PLAIN, "   ".into()));
            row.extend(about.get(place).cloned().unwrap_or_default());
            clip(row, width)
        });
        let rows: Vec<_> = rows.collect();
        self.done.push(Line::new());
        self.empty_last = true;
        self.put(Part::Text, rows);
        if self.session.is_some()
            && self.model.is_none()
            && self.choices.iter().all(|it| it["configId"] != "model")
        {
            if self.has_models() {
                self.note(Ink::Accent, "●", "Choose a model to begin. /login adds a provider.");
                if self.editor.is_empty() {
                    self.offer_values("model");
                }
            } else {
                self.note(Ink::Warn, "!", "There is no model yet: add a provider with /login.");
            }
        }
    }

    fn has_models(&self) -> bool {
        let all = self.option("model").map(values).unwrap_or_default();
        all.iter().any(|it| it.value.contains('/'))
    }

    /// The first model that the user chooses serves the next conversations too. One that is in the
    /// settings stays there, even if it is not offered now: its provider may only be off.
    fn keep_model(&self) -> Result<bool> {
        let all = self.option("model").map(values).unwrap_or_default();
        let Some(model) = all.iter().find(|it| it.on && it.value.contains('/')) else {
            return Ok(false);
        };
        if crate::config::Config::load()?.model.is_some() {
            return Ok(false);
        }
        crate::settings::set(&crate::config::home()?, "model", &model.value)?;
        Ok(true)
    }

    fn help(&mut self) {
        let keys = [
            ("Enter", "sends, also while Nunc works: it then takes it into account"),
            ("Shift+Enter, Ctrl+J", "a new line"),
            ("Esc", "stops the work"),
            ("/ and @", "a command, a file of the project"),
            ("Tab", "takes what is offered or suggested"),
            ("Shift+Tab", "another mode: auto, ask, edits"),
            ("Ctrl+O", "the whole of the last result"),
            ("Up, Down", "your earlier messages"),
            ("Ctrl+C twice", "leaves"),
        ];
        let keys = keys.iter().map(|(key, about)| ((*key).to_string(), (*about).to_string()));
        let commands = self.offered_commands().into_iter().map(|it| (it.name, it.about));
        let width = Screen::width();
        let rows: Vec<_> = keys
            .chain(commands)
            .flat_map(|(name, about)| {
                wrap(&vec![(ACCENT, format!("  {name:<21} ")), (PLAIN, about)], width, 24, true)
            })
            .collect();
        self.put(Part::Note, [line(BOLD, "Keys and commands")]);
        self.put(Part::Note, rows);
    }

    fn show_user(&mut self, text: &str) {
        let width = Screen::width();
        let style = PLAIN.on(Ground::User);
        let mut rows = Vec::new();
        for text in plain(text).lines() {
            for row in wrap(&line(style, text), width.saturating_sub(3), 0, true) {
                let row = [line(ACCENT.on(Ground::User), "▌ "), row].concat();
                rows.push(fill(row, width, Ground::User));
            }
        }
        self.put(Part::User, rows);
        self.is_answered = true;
    }

    // The work.

    fn send(&mut self, text: String) {
        let Some(session) = self.session.clone() else {
            if ["/exit", "/quit", "/help"].contains(&text.trim()) {
                self.is_own(&text);
                return;
            }
            self.queue.push_back(text);
            return;
        };
        if self.is_own(&text) {
            return;
        }
        self.guesses.clear();
        let prompt = self.prompt(&text);
        if self.work.is_none() {
            self.show_user(&text);
            self.is_told = ["/status", "/mcp"].iter().any(|it| text.trim().starts_with(it));
            self.work = Some(Instant::now());
            (self.stopping, self.thinks) = (false, false);
            let params = json!({ "sessionId": session, "prompt": prompt });
            self.agent.ask(Asked::Prompt, "session/prompt", params);
        } else if self.stopping || self.is_command(&text) {
            self.queue.push_back(text);
        } else {
            let params = json!({ "sessionId": session, "prompt": prompt,
                "_meta": { "steering": { "idleBehavior": "promptRequired" } } });
            self.agent.ask(Asked::Steer(text), "_session/steering", params);
        }
    }

    /// The files that it names are given as links, for the model to know that they exist.
    fn prompt(&self, text: &str) -> Value {
        let mut blocks = vec![json!({ "type": "text", "text": text })];
        for (at, _) in text.match_indices('@') {
            if text[..at].ends_with(|c: char| !c.is_whitespace()) {
                continue;
            }
            let rest = &text[at + 1..];
            let name = match rest.strip_prefix('"') {
                Some(rest) => rest.split('"').next().unwrap_or_default(),
                None => rest.split_whitespace().next().unwrap_or_default(),
            };
            let name = name.trim_end_matches([',', ';', ':', '?', '!', ')']);
            let path = std::path::Path::new(&self.cwd).join(name.trim_end_matches('.'));
            if !name.is_empty() && path.is_file() {
                blocks.push(json!({ "type": "resource_link", "name": name,
                    "uri": path.to_string_lossy().replace('/', "\\") }));
            }
        }
        blocks.into()
    }

    /// Does what is for the terminal, and not for the agent.
    fn is_own(&mut self, text: &str) -> bool {
        let text = text.trim();
        let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let Some(word) = word.strip_prefix('/') else {
            return false;
        };
        match word {
            "exit" | "quit" => self.over = Some(Ok(())),
            "help" => self.help(),
            "model" | "effort" => {
                self.offer_values(word);
                if let Some(picker) = &mut self.picker
                    && !rest.trim().is_empty()
                {
                    picker.write(rest.trim());
                }
            }
            "mode" => {
                let modes =
                    self.modes.iter().map(|it| Item { on: it.value == self.mode, ..it.clone() });
                self.picker = Some(Picker::new(Kind::Mode, "Mode", modes.collect()));
            }
            "settings" => self.offer_settings(),
            "login" => self.open_login(rest.trim()),
            "new" | "clear" | "resume" | "rewind" if self.work.is_some() => {
                self.note(Ink::Warn, "!", "Nunc is at work: Esc stops it first");
            }
            "new" | "clear" => self.begin(None),
            "resume" => {
                self.agent.ask(Asked::List(true), "session/list", json!({ "cwd": self.cwd }));
            }
            "rewind" => {
                let params = json!({ "sessionId": self.session });
                self.agent.ask(Asked::Turns, "_nunc/turns", params);
            }
            "rename" if rest.trim().is_empty() => {
                self.note(Ink::Warn, "!", "Write the name after it: /rename NAME");
            }
            "rename" => {
                let params = json!({ "sessionId": self.session, "title": rest.trim() });
                self.agent.ask(Asked::Name, "session/set_title", params);
            }
            "diff" => {
                let (root, wake) = (std::path::PathBuf::from(&self.cwd), self.wake.clone());
                tokio::spawn(async move {
                    let changes = crate::commands::uncommitted(&root).await;
                    let _ = wake.send(Heard::Changes(changes));
                });
            }
            "copy" => match self.answer.trim() {
                "" => self.note(Ink::Warn, "!", "There is no answer to copy yet"),
                answer => match clipboard::copy(&bare(answer)) {
                    Ok(()) => self.note(Ink::Good, "●", "The last answer is copied"),
                    Err(error) => self.note(Ink::Bad, "✗", &format!("{error:#}")),
                },
            },
            "cost" => self.send("/status".into()),
            _ => return false,
        }
        true
    }

    /// What the user chose, for the conversation that follows.
    fn settings(&self) -> Vec<Value> {
        let all = self.options.iter().map(|option| {
            let mut choice = json!({ "configId": option["id"], "value": option["currentValue"] });
            if choice["value"].is_boolean() {
                choice["type"] = "boolean".into();
            }
            choice
        });
        all.filter(|choice| choice["value"] != "none").collect()
    }

    /// The next one could not begin: the conversation goes on where it was.
    fn stay(&mut self) -> bool {
        self.wanted = None;
        let Some((session, mode)) = self.left.take() else { return false };
        (self.session, self.mode) = (Some(session), mode);
        self.choices.clear();
        self.send_next();
        true
    }

    /// Leaves the conversation for another one, or for this earlier one. It is closed only once
    /// the other one is there.
    fn begin(&mut self, earlier: Option<(String, String)>) {
        if let Some(session) = self.session.take() {
            self.left = Some((session, self.mode.clone()));
            if earlier.is_none() {
                self.choices = self.settings();
            } else {
                self.mode.clear();
            }
        }
        self.used = None;
        self.guesses.clear();
        self.detail = None;
        self.answer.clear();
        let mut params = json!({ "cwd": self.cwd, "mcpServers": [] });
        if !self.choices.is_empty() {
            params["configOptions"] = json!(self.choices);
        }
        let Some((id, title)) = earlier else {
            self.agent.ask(Asked::New, "session/new", params);
            return;
        };
        if self.is_first {
            self.model = None;
            self.welcome();
        }
        if !title.is_empty() {
            self.note(Ink::Accent, "↺", &title);
        }
        params["sessionId"] = json!(id);
        self.wanted = Some(id);
        self.agent.ask(Asked::Load, "session/load", params);
    }

    fn option(&self, id: &str) -> Option<&Value> {
        self.options.iter().find(|option| option["id"] == id)
    }

    fn offer_settings(&mut self) {
        let items = self.options.iter().map(|option| {
            let word = |name: &str| option[name].as_str().unwrap_or_default();
            let value = match option["currentValue"].as_bool() {
                Some(on) => if on { "on" } else { "off" }.to_string(),
                None => values(option).iter().find(|it| it.on).map_or("", |it| &it.name).into(),
            };
            let about = match word("description") {
                "" => value,
                more => format!("{value} · {more}"),
            };
            Item { name: word("name").into(), about, value: word("id").into(), on: false }
        });
        let picker = Picker::new(Kind::Settings, "Settings of this conversation", items.collect());
        self.picker = Some(picker);
    }

    fn offer_values(&mut self, id: &str) {
        let Some(option) = self.option(id) else {
            self.note(Ink::Warn, "!", &format!("This model has no choice of {id}"));
            return;
        };
        if let Some(on) = option["currentValue"].as_bool() {
            self.set(id, json!(!on));
            return;
        }
        let title = option["name"].as_str().unwrap_or_default().to_string();
        self.picker = Some(Picker::new(Kind::Setting(id.into()), title, values(option)));
    }

    fn set(&mut self, id: &str, value: Value) {
        let mut params = json!({ "sessionId": self.session, "configId": id, "value": value });
        if value.is_boolean() {
            params["type"] = "boolean".into();
        }
        self.agent.ask(Asked::Setting(id.into()), "session/set_config_option", params);
    }

    /// What the user chose in a list.
    fn choose(&mut self) {
        let Some(picker) = self.picker.take() else {
            return;
        };
        let Some(item) = picker.chosen() else {
            self.picker = Some(picker);
            return;
        };
        match picker.kind {
            Kind::Settings => self.offer_values(&item.value),
            Kind::Setting(id) => self.set(&id, json!(item.value)),
            Kind::Mode => self.set_mode(item.value),
            // A message may have left while the list was read.
            Kind::Sessions if self.work.is_some() => {
                self.note(Ink::Warn, "!", "Nunc is at work: Esc stops it first");
            }
            Kind::Sessions => self.begin(Some((item.value, item.name))),
            Kind::Turns => self.rewind(&item.value),
            Kind::Question { .. } | Kind::Login => {}
        }
    }

    fn offer_turns(&mut self, turns: &Value) {
        let turns = turns.as_array().into_iter().flatten().rev();
        let items = turns.map(|turn| {
            let text = turn["text"].as_str().unwrap_or_default();
            let name = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let date = crate::journal::date(turn["at"].as_u64().unwrap_or(0));
            Item {
                name: plain(&name),
                about: crate::journal::ago(&date, crate::journal::now() / 1000),
                value: turn.to_string(),
                on: false,
            }
        });
        let items: Vec<_> = items.collect();
        if items.is_empty() {
            self.note(Ink::Warn, "!", "There is no message to go back to yet");
        } else {
            self.picker = Some(Picker::new(Kind::Turns, "Go back before this message", items));
        }
    }

    /// The conversation that is left stays as it is, in `/resume`.
    fn rewind(&mut self, turn: &str) {
        if self.work.is_some() {
            return self.note(Ink::Warn, "!", "Nunc is at work: Esc stops it first");
        }
        let turn: Value = serde_json::from_str(turn).unwrap_or_default();
        let text = turn["text"].as_str().unwrap_or_default().to_string();
        match turn["cursorId"].as_str() {
            Some("") | None => {
                self.begin(None);
                self.write_again(&text);
            }
            Some(cursor) => {
                // What is sent meanwhile waits for the copy.
                let Some(old) = self.session.take() else {
                    return;
                };
                let params = json!({ "sessionId": old, "cursorId": cursor, "cwd": self.cwd,
                    "mcpServers": [], "configOptions": self.settings() });
                self.agent.ask(Asked::Fork(old, text), "session/fork", params);
            }
        }
    }

    fn write_again(&mut self, text: &str) {
        if self.editor.is_empty() {
            self.editor.insert(&plain(text));
        }
    }

    /// In the vault and the settings of the user, as `nunc login` does. The agent is told after.
    fn open_login(&mut self, word: &str) {
        let opened = crate::config::home().and_then(|home| {
            let config = crate::config::Config::load()?;
            let word = word.to_lowercase();
            let mut places = crate::providers::places(&config, &home).into_iter();
            let only = places.find(|place| !word.is_empty() && place.is(&word));
            Login::new(config, home, only, true)
        });
        match opened {
            Ok(login) => {
                self.picker = None;
                self.login = Some(login);
            }
            Err(error) => self.note(Ink::Bad, "✗", &format!("{error:#}")),
        }
    }

    fn listen_to_login(&mut self) {
        let Some(login) = &mut self.login else {
            return;
        };
        login.listen();
        let said = std::mem::take(&mut login.said);
        let (over, changed) = (login.over, login.changed);
        for (ink, mark, text) in said {
            self.note(ink, mark, &text);
        }
        if over {
            self.login = None;
            // Ollama may have started since, also when nothing was changed.
            if changed || self.model.is_none() {
                self.agent.ask(Asked::Refresh, "_nunc/refresh", json!({}));
            }
        }
    }

    fn ask_form(&mut self, id: Value, params: &Value) {
        self.end_text();
        let fields = params["requestedSchema"]["properties"].as_object().into_iter().flatten();
        let message = params["message"].as_str().unwrap_or_default();
        let mut all = VecDeque::new();
        for (name, field) in fields {
            let several = field["type"] == "array";
            let choices = if several { &field["items"]["anyOf"] } else { &field["oneOf"] };
            // The others are for the words of the user.
            let Some(choices) = choices.as_array() else {
                continue;
            };
            let items = choices.iter().map(|choice| {
                let word = |name: &str| choice[name].as_str().unwrap_or_default().to_string();
                Item {
                    name: word("title"),
                    about: word("description"),
                    value: word("const"),
                    on: false,
                }
            });
            let title = field["title"].as_str().unwrap_or(message);
            all.push_back((
                name.clone(),
                Picker::new(Kind::Question { several }, title, items.collect()),
            ));
        }
        if all.is_empty() {
            let result = json!({ "action": "decline" });
            self.agent.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
            return;
        }
        // The question and its answer are written in its place.
        self.steps.retain(|step| params["toolCallId"] != *step.id);
        self.form = Some(Form { id, fields: all, content: Map::new(), ready: false });
        self.last_key = Instant::now();
    }

    /// Takes the answer to the first question. Without one, all are left to the model.
    fn fill(&mut self, answers: bool) {
        let Some(mut form) = self.form.take() else {
            return;
        };
        if answers && let Some((name, picker)) = form.fields.pop_front() {
            let own = picker.typed.trim().to_string();
            let ticked: Vec<_> = picker.items.iter().filter(|it| it.on).cloned().collect();
            let chosen = match picker.kind {
                Kind::Question { several: true } => ticked,
                // What they write takes the place of a choice.
                _ if own.is_empty() => Vec::from_iter(picker.chosen()),
                _ => Vec::new(),
            };
            let mut words: Vec<_> = chosen.iter().map(|it| it.name.clone()).collect();
            if picker.kind == (Kind::Question { several: true }) {
                let values: Vec<_> = chosen.iter().map(|it| &it.value).collect();
                form.content.insert(name.clone(), json!(values));
            } else if let Some(one) = chosen.first() {
                form.content.insert(name.clone(), json!(one.value));
            }
            if !own.is_empty() {
                form.content.insert(format!("{name}_custom"), json!(own));
                words.push(own);
            }
            self.note(Ink::Warn, "?", &picker.title);
            let words = if words.is_empty() { "No answer".into() } else { words.join(", ") };
            self.note(Ink::Accent, " ", &words);
            if !form.fields.is_empty() {
                self.form = Some(form);
                return;
            }
        } else if let Some((_, picker)) = form.fields.front() {
            self.note(Ink::Warn, "?", &picker.title);
            self.note(Ink::Accent, " ", "No answer");
        }
        let result = match answers {
            true => json!({ "action": "accept", "content": form.content }),
            false => json!({ "action": "cancel" }),
        };
        self.agent.send(&json!({ "jsonrpc": "2.0", "id": form.id, "result": result }));
    }

    fn offered_commands(&self) -> Vec<Item> {
        let own = COMMANDS.iter().map(|(name, about)| ((*name).to_string(), (*about).to_string()));
        let all = self.commands.iter().cloned().chain(own);
        all.map(|(name, about)| Item { name: format!("/{name}"), about, ..Item::default() })
            .collect()
    }

    /// What can complete the word at the cursor.
    fn offer(&self) -> Option<Offer> {
        let before = self.editor.before_cursor();
        if self.closed.as_deref() == Some(before) {
            return None;
        }
        if before.starts_with('/') && !before.contains(char::is_whitespace) {
            let all = self.offered_commands();
            let begins = all.iter().filter(|it| it.name.starts_with(before)).cloned();
            let mut items: Vec<_> = begins.collect();
            items.sort_by_key(|it| it.name != before);
            return (!items.is_empty()).then_some(Offer { items, from: None });
        }
        let from = before
            .rfind(char::is_whitespace)
            .map_or(0, |at| at + before[at..].chars().next().map_or(1, char::len_utf8));
        let typed = before[from..].strip_prefix('@')?;
        let found = menu::sift(self.files.iter(), typed.trim_start_matches('"'));
        let items: Vec<_> = found.into_iter().take(MOST_OFFERED * 4).cloned().collect();
        (!items.is_empty()).then_some(Offer { items, from: Some(from) })
    }

    /// Writes the one that is chosen. Gives whether the message can go: it is a command.
    fn complete(&mut self, offer: &Offer) -> bool {
        let at = self.offered.min(offer.items.len() - 1);
        let name = &offer.items[at].name;
        self.offered = 0;
        let Some(from) = offer.from else {
            self.editor.replace(0, &format!("{name} "));
            return true;
        };
        let quoted = name.contains(char::is_whitespace);
        let name = if quoted { format!("@\"{name}\" ") } else { format!("@{name} ") };
        self.editor.replace(from, &name);
        false
    }

    /// Lists the files as soon as one is looked for.
    fn look_for_files(&mut self) {
        let before = self.editor.before_cursor();
        let word = before.rsplit(char::is_whitespace).next().unwrap_or_default();
        let is_fresh = self.listed.is_some_and(|last| last.elapsed() < FRESH);
        // Not again in the middle of a name.
        if !word.starts_with('@') || is_fresh || (self.listed.is_some() && word != "@") {
            return;
        }
        self.listed = Some(Instant::now());
        let (wake, folder) = (self.wake.clone(), std::path::PathBuf::from(&self.cwd));
        std::thread::spawn(move || {
            let _ = wake.send(Heard::Files(menu::files(&folder)));
        });
    }

    fn is_command(&self, text: &str) -> bool {
        let word = text.split_whitespace().next().and_then(|word| word.strip_prefix('/'));
        word.is_some_and(|word| self.commands.iter().any(|(name, _)| name == word))
    }

    fn stop(&mut self) {
        if self.work.is_none() || std::mem::replace(&mut self.stopping, true) {
            return;
        }
        let params = json!({ "sessionId": self.session });
        self.agent.send(&json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": params }));
        for question in std::mem::take(&mut self.questions) {
            let outcome = json!({ "outcome": { "outcome": "cancelled" } });
            self.agent.send(&json!({ "jsonrpc": "2.0", "id": question.id, "result": outcome }));
        }
        self.fill(false);
    }

    fn end_work(&mut self) {
        self.end_text();
        self.end_steps(true);
        self.questions.clear();
        self.form = None;
        self.plan.clear();
        self.work = None;
        self.stopping = false;
        self.send_next();
    }

    fn send_next(&mut self) {
        while self.work.is_none()
            && self.session.is_some()
            && self.over.is_none()
            && let Some(next) = self.queue.pop_front()
        {
            self.send(next);
        }
    }

    // What the agent says.

    fn hear(&mut self, message: &Value) {
        let params = &message["params"];
        match message["method"].as_str() {
            Some("session/update") => {
                // The last words of a conversation that was left.
                let known = self.session.as_ref().or(self.wanted.as_ref());
                if known.is_none_or(|known| params["sessionId"] == **known) {
                    self.update(&params["update"]);
                }
                return;
            }
            Some("elicitation/create") => return self.ask_form(message["id"].clone(), params),
            Some("session/request_permission") => {
                return self.question(message["id"].clone(), params);
            }
            Some(method) => {
                let error =
                    json!({ "code": -32601, "message": format!("unknown method {method}") });
                let id = &message["id"];
                if !id.is_null() {
                    self.agent.send(&json!({ "jsonrpc": "2.0", "id": id, "error": error }));
                }
                return;
            }
            None => {}
        }
        let asked = message["id"].as_u64().and_then(|id| self.agent.waiting.remove(&id));
        let Some(asked) = asked else {
            return;
        };
        let error = &message["error"];
        let failed = error["message"].as_str().map(|text| {
            let more = if error["code"] == -32000 { "\nGive one with /login." } else { "" };
            format!("{text}{more}")
        });
        let result = &message["result"];
        match (asked, failed) {
            (Asked::Hello | Asked::New | Asked::Load, Some(error)) if self.is_first => {
                self.over = Some(Err(anyhow::anyhow!(error)));
            }
            (Asked::Load, Some(error)) => {
                self.note(Ink::Bad, "✗", &error);
                if !self.stay() {
                    self.begin(None);
                }
            }
            (Asked::Hello, _) => match self.wanted.take() {
                None => self.begin(None),
                Some(last) if last.is_empty() => {
                    let params = json!({ "cwd": self.cwd });
                    self.agent.ask(Asked::List(false), "session/list", params);
                }
                Some(id) => self.begin(Some((id, String::new()))),
            },
            (Asked::List(choose), None) => self.list(&result["sessions"], choose),
            (Asked::Closed, _) | (Asked::Refresh, Some(_)) => {}
            (Asked::Turns, None) => self.offer_turns(&result["turns"]),
            (Asked::Name, None) => {
                let name = result["title"].as_str().unwrap_or_default();
                self.note(Ink::Good, "●", &format!("This conversation is called {name}"));
            }
            (Asked::Fork(old, _), Some(error)) => {
                self.session = Some(old);
                self.note(Ink::Bad, "✗", &error);
                self.send_next();
            }
            (Asked::Fork(old, text), None) => {
                self.session = result["sessionId"].as_str().map(String::from);
                self.agent.ask(Asked::Closed, "session/close", json!({ "sessionId": old }));
                self.used = None;
                self.guesses.clear();
                self.detail = None;
                self.answer.clear();
                self.read_options(&result["configOptions"]);
                let usual = result["modes"]["currentModeId"].as_str().unwrap_or("auto").into();
                let wanted = std::mem::replace(&mut self.mode, usual);
                if wanted != self.mode {
                    self.set_mode(wanted);
                }
                let shown: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let shown = clip(line(PLAIN, plain(&shown)), Screen::width().saturating_sub(20));
                let shown: String = shown.into_iter().map(|(_, text)| text).collect();
                self.note(
                    Ink::Accent,
                    "↺",
                    &format!(
                        "Back before: {shown}\nThe files stay as they are. /resume finds the \
                         conversation that you left."
                    ),
                );
                self.write_again(&text);
                self.send_next();
            }
            (Asked::Refresh, None) => {
                if self.model.is_none()
                    && self.picker.is_none()
                    && self.login.is_none()
                    && self.editor.is_empty()
                    && self.work.is_none()
                    && self.has_models()
                {
                    self.offer_values("model");
                }
            }
            (Asked::Setting(id), None) => {
                self.read_options(&result["configOptions"]);
                let chosen = self.option(&id).map(|option| {
                    let value = match option["currentValue"].as_bool() {
                        Some(on) => if on { "on" } else { "off" }.to_string(),
                        None => {
                            let all = values(option);
                            all.into_iter().find(|it| it.on).map_or(String::new(), |it| it.name)
                        }
                    };
                    format!("{}: {value}", option["name"].as_str().unwrap_or_default())
                });
                if let Some(chosen) = chosen {
                    self.note(Ink::Good, "●", &chosen);
                }
                if id == "model" {
                    match self.keep_model() {
                        Ok(true) => self.note(
                            Ink::Good,
                            "●",
                            "It is kept for the next conversations: `nunc config model` tells it",
                        ),
                        Ok(false) => {}
                        Err(error) => {
                            self.note(Ink::Warn, "!", &format!("It is not kept: {error:#}"));
                        }
                    }
                }
            }
            (Asked::New, Some(error)) => {
                self.note(Ink::Bad, "✗", &error);
                self.stay();
            }
            (asked @ (Asked::New | Asked::Load), None) => {
                if let Some((old, _)) = self.left.take() {
                    self.agent.ask(Asked::Closed, "session/close", json!({ "sessionId": old }));
                }
                self.end_text();
                self.end_steps(true);
                let loaded = self.wanted.take();
                self.session = result["sessionId"].as_str().map(String::from).or(loaded);
                self.read_options(&result["configOptions"]);
                let word = |it: &Value| it.as_str().unwrap_or_default().to_string();
                let modes = result["modes"]["availableModes"].as_array().into_iter().flatten();
                let modes = modes.map(|it| Item {
                    name: word(&it["name"]),
                    about: word(&it["description"]),
                    value: word(&it["id"]),
                    on: false,
                });
                self.modes = modes.collect();
                let usual = word(&result["modes"]["currentModeId"]);
                let wanted = std::mem::replace(&mut self.mode, usual);
                if !wanted.is_empty() && wanted != self.mode {
                    self.set_mode(wanted);
                }
                if matches!(asked, Asked::New) {
                    self.welcome();
                }
                self.is_first = false;
                for choice in std::mem::take(&mut self.choices) {
                    let options = result["configOptions"].as_array().into_iter().flatten();
                    let mut options = options.filter(|it| it["id"] == choice["configId"]);
                    if !options.any(|it| it["currentValue"] == choice["value"]) {
                        let (name, value) = (&choice["configId"], &choice["value"]);
                        let text = format!(
                            "The {} {} is not offered. If its provider needs a key, give it with \
                             /login; `nunc models` lists what there is.",
                            name.as_str().unwrap_or_default(),
                            value.as_str().unwrap_or_default()
                        );
                        self.note(Ink::Warn, "!", &text);
                    }
                }
                self.end_work();
            }
            (Asked::Prompt, failed) => {
                self.end_text();
                self.end_steps(true);
                match (failed, result["stopReason"].as_str()) {
                    (Some(error), _) => self.note(Ink::Bad, "✗", &error),
                    (None, Some("cancelled")) => self.note(Ink::Warn, "■", "Stopped"),
                    (None, Some("max_turn_requests")) => {
                        self.note(Ink::Warn, "■", "Stopped before the end. Say to go on.")
                    }
                    _ => {}
                }
                self.end_work();
            }
            (Asked::Steer(text), None) if result["outcome"] == "injected" => {
                self.end_text();
                self.show_user(&text);
            }
            // The work ended meanwhile.
            (Asked::Steer(text), _) => {
                if self.work.is_some() {
                    self.queue.push_back(text);
                } else {
                    self.send(text);
                }
            }
            (
                Asked::Mode | Asked::Setting(_) | Asked::List(_) | Asked::Turns | Asked::Name,
                Some(error),
            ) => self.note(Ink::Bad, "✗", &error),
            (Asked::Mode, None) => {}
        }
    }

    fn list(&mut self, sessions: &Value, choose: bool) {
        let word = |it: &Value| it.as_str().unwrap_or_default().to_string();
        let sessions = sessions.as_array().into_iter().flatten();
        let sessions = sessions.filter(|it| {
            self.session.as_ref() != it["sessionId"].as_str().map(String::from).as_ref()
        });
        let mut sessions = sessions.map(|it| Item {
            name: word(&it["title"]),
            about: crate::journal::ago(&word(&it["updatedAt"]), crate::journal::now() / 1000),
            value: word(&it["sessionId"]),
            on: false,
        });
        if choose {
            let sessions: Vec<_> = sessions.collect();
            if sessions.is_empty() {
                self.note(Ink::Warn, "!", "This project has no earlier conversation");
            } else {
                self.picker = Some(Picker::new(Kind::Sessions, "Earlier conversations", sessions));
            }
            return;
        }
        let last = sessions.next().map(|it| (it.value, it.name));
        self.begin(last);
    }

    fn update(&mut self, update: &Value) {
        let text = || update["content"]["text"].as_str().unwrap_or_default();
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_message_chunk" => {
                self.thinks = false;
                self.end_steps(true);
                if !self.is_told {
                    if std::mem::take(&mut self.is_answered) {
                        self.answer.clear();
                    }
                    self.answer.push_str(text());
                }
                self.words.push_str(&plain(text()));
                while let Some((whole, rest)) = self.words.split_once('\n') {
                    let (whole, rest) = (whole.to_string(), rest.to_string());
                    self.words = rest;
                    let rows = self.markdown.read(&whole, Screen::width());
                    self.put(Part::Text, rows);
                }
            }
            "agent_thought_chunk" => self.thinks = true,
            // Only when an earlier conversation is told again.
            "user_message_chunk" => {
                self.end_text();
                self.end_steps(true);
                match update["content"]["type"].as_str() {
                    Some("text") => self.show_user(text()),
                    Some("image") => self.show_user("[image]"),
                    _ => {}
                }
            }
            "prompt_suggestions_update" => {
                let all = update["suggestions"].as_array().into_iter().flatten();
                let word = |it: &Value| plain(it.as_str().unwrap_or_default());
                let all = all.map(|it| Item {
                    name: word(&it["prompt"][0]["text"]),
                    about: word(&it["_meta"]["reply"]["about"]),
                    ..Item::default()
                });
                self.guesses = all.filter(|it| !it.name.trim().is_empty()).collect();
            }
            "tool_call" => {
                self.end_text();
                self.thinks = false;
                self.is_answered = true;
                let raw = &update["rawInput"];
                let command = raw["command"].as_str();
                self.steps.push(Step {
                    id: update["toolCallId"].as_str().unwrap_or_default().into(),
                    title: plain(update["title"].as_str().unwrap_or_default()),
                    is_command: command.is_some() && command == update["title"].as_str(),
                    asked: false,
                    refused: false,
                    status: String::new(),
                    text: String::new(),
                    diff: None,
                    start: Instant::now(),
                });
                self.change_step(update);
            }
            "tool_call_update" => self.change_step(update),
            "plan" => self.plan = update["entries"].as_array().cloned().unwrap_or_default(),
            "usage_update" => {
                let count = |name: &str| update[name].as_u64().unwrap_or(0);
                let cost = update["cost"]["amount"].as_f64().unwrap_or(0.0);
                self.used = Some((count("used"), count("size"), cost));
            }
            "compaction_update" => match update["status"].as_str() {
                Some("completed") => {
                    self.note(Ink::Good, "●", "The conversation was summarized");
                }
                Some("failed") => self.note(Ink::Bad, "●", "The conversation was not summarized"),
                _ => {}
            },
            "config_option_update" => self.read_options(&update["configOptions"]),
            "current_mode_update" => {
                self.mode = update["currentModeId"].as_str().unwrap_or("auto").into();
            }
            "available_commands_update" => {
                let all = update["availableCommands"].as_array().into_iter().flatten();
                let word = |it: &Value| it.as_str().unwrap_or_default().to_string();
                self.commands =
                    all.map(|it| (word(&it["name"]), word(&it["description"]))).collect();
            }
            _ => {}
        }
    }

    fn read_options(&mut self, options: &Value) {
        self.options = options.as_array().cloned().unwrap_or_default();
        let effort = self.option("effort").and_then(|it| it["currentValue"].as_str());
        let effort = effort.filter(|it| *it != "default").map(String::from);
        // The name of none says that there is none.
        let all = self.option("model").map(values).unwrap_or_default();
        let one = all.into_iter().find(|it| it.on && it.value.contains('/'));
        let name = one.map(|it| it.name);
        self.model = name.map(|name| (name, effort));
    }

    fn change_step(&mut self, update: &Value) {
        let Some(step) = self.steps.iter_mut().find(|step| update["toolCallId"] == *step.id) else {
            return;
        };
        if let Some(status) = update["status"].as_str() {
            step.status = status.into();
        }
        let content = update["content"].as_array().into_iter().flatten();
        let mut texts = Vec::new();
        for block in content {
            if block["type"] == "diff" {
                let side = |name: &str| plain(block[name].as_str().unwrap_or_default());
                let at = update["locations"][0]["line"].as_u64().unwrap_or(1);
                step.diff =
                    Some(Diff { old: side("oldText"), new: side("newText"), line: at as usize });
            } else if let Some(text) = block["content"]["text"].as_str() {
                texts.push(plain(text));
            }
        }
        if !texts.is_empty() {
            step.text = texts.join("\n");
        }
        self.end_steps(false);
    }

    /// Writes the words that wait.
    fn end_text(&mut self) {
        let width = Screen::width();
        let words = std::mem::take(&mut self.words);
        let mut rows = Vec::new();
        if !words.trim().is_empty() {
            rows = self.markdown.read(&words, width);
        }
        rows.extend(self.markdown.end(width));
        self.markdown = Markdown::default();
        self.put(Part::Text, rows);
    }

    /// Writes the steps that are over, in their order.
    fn end_steps(&mut self, all: bool) {
        while let Some(step) = self.steps.first() {
            let over = matches!(&*step.status, "completed" | "failed");
            if !over && !all {
                return;
            }
            let step = self.steps.remove(0);
            // Below its question, its name is not said again.
            let is_told = self.last_asked.as_ref() == Some(&step.id);
            let rows = step.rows(Screen::width(), is_told);
            self.put(if is_told { Part::Note } else { Part::Step }, rows);
            if step.diff.is_none() && !step.text.trim().is_empty() {
                self.detail = Some((step.title, step.text));
            }
        }
    }

    fn question(&mut self, id: Value, params: &Value) {
        let call = &params["toolCall"];
        let width = Screen::width();
        self.end_text();
        let title = plain(call["title"].as_str().unwrap_or_default());
        let mut rows = Vec::new();
        for (place, text) in title.lines().enumerate() {
            let mark = if place == 0 { "? " } else { "  " };
            let row = vec![(PLAIN.ink(Ink::Warn), mark.into()), (BOLD, text.to_string())];
            rows.extend(wrap(&row, width, 2, false));
        }
        let step = self.steps.iter_mut().find(|step| call["toolCallId"] == *step.id);
        let mut shown = false;
        if let Some(step) = step {
            step.asked = true;
            if let Some(diff) = &step.diff {
                rows.extend(diff.rows(width, usize::MAX).2);
                shown = true;
            }
        }
        let quiet = |text: &str| wrap(&line(QUIET, format!("  {text}")), width, 2, true);
        for said in call["content"].as_array().into_iter().flatten() {
            if let Some(text) = said["content"]["text"].as_str() {
                rows.extend(plain(text).lines().flat_map(quiet));
                shown = true;
            }
        }
        if !shown && call["kind"] != "execute" && call["rawInput"].is_object() {
            rows.extend(quiet(&plain(&call["rawInput"].to_string())));
        }
        self.put(Part::Note, rows);
        let options = params["options"].as_array().into_iter().flatten().map(|option| {
            let key = match option["kind"].as_str() {
                _ if option["optionId"] == "once" => 'y',
                Some("allow_once") => 'y',
                Some("allow_always") => 'a',
                _ => 'n',
            };
            let word = |name: &str| option[name].as_str().unwrap_or_default().to_string();
            (key, word("name"), word("optionId"))
        });
        let step = call["toolCallId"].as_str().unwrap_or_default().to_string();
        self.last_asked = Some(step.clone());
        self.questions.push_back(Question { id, step, options: options.collect() });
        self.last_key = Instant::now();
    }

    fn answer(&mut self, key: char) {
        let key = match key.to_ascii_lowercase() {
            'o' => 'y',
            key => key,
        };
        let Some(question) = self.questions.front() else {
            return;
        };
        let Some((_, name, id)) = question.options.iter().find(|(it, ..)| *it == key).cloned()
        else {
            return;
        };
        let question = self.questions.pop_front().unwrap();
        let outcome = json!({ "outcome": { "outcome": "selected", "optionId": id } });
        self.agent.send(&json!({ "jsonrpc": "2.0", "id": question.id, "result": outcome }));
        if let Some(step) = self.steps.iter_mut().find(|step| step.id == question.step) {
            step.start = Instant::now();
            step.refused = key == 'n';
        }
        if key == 'a' {
            self.put(Part::Note, [line(QUIET, format!("  {name}"))]);
            self.last_asked = Some(question.step);
        }
    }

    fn set_mode(&mut self, mode: String) {
        let params = json!({ "sessionId": self.session, "modeId": mode });
        self.agent.ask(Asked::Mode, "session/set_mode", params);
        self.mode = mode;
    }

    // The keys.

    fn keys(&mut self, events: Vec<Event>) {
        let presses = events
            .into_iter()
            .filter(|event| !matches!(event, Event::Key(key) if key.kind == KeyEventKind::Release));
        let presses: Vec<_> = presses.collect();
        let is_enter =
            |event: &Event| matches!(event, Event::Key(key) if key.code == KeyCode::Enter);
        let last = presses.len().saturating_sub(1);
        let is_writing = self.questions.is_empty()
            && self.picker.is_none()
            && self.form.is_none()
            && self.login.is_none();
        let is_paste = is_writing && presses.iter().take(last).any(is_enter);
        for event in presses {
            match event {
                Event::Key(key) if is_paste => match key.code {
                    KeyCode::Char(c) => self.editor.insert(c.encode_utf8(&mut [0; 4])),
                    KeyCode::Enter => self.editor.insert("\n"),
                    KeyCode::Tab => self.editor.insert("    "),
                    _ => {}
                },
                Event::Key(key) => self.key(key),
                Event::Paste(text) if is_writing => {
                    self.editor.insert(&plain(&text.replace("\r\n", "\n")))
                }
                _ => {}
            }
        }
        self.last_key = Instant::now();
        self.look_for_files();
    }

    /// In a list that takes the place of the message.
    fn key_of_list(&mut self, key: KeyEvent) {
        let is_form = self.form.is_some();
        let picker = match &mut self.form {
            Some(form) => &mut form.fields[0].1,
            None => match &mut self.picker {
                Some(picker) => picker,
                None => return,
            },
        };
        let several = picker.kind == Kind::Question { several: true };
        match key.code {
            KeyCode::Up | KeyCode::BackTab => picker.climb(true),
            KeyCode::Down | KeyCode::Tab => picker.climb(false),
            KeyCode::Backspace => picker.erase(),
            KeyCode::Char(' ') if several && picker.typed.is_empty() => picker.tick(),
            KeyCode::Char(c)
                if is_form
                    && !several
                    && picker.typed.is_empty()
                    && c.to_digit(10)
                        .is_some_and(|it| (1..=picker.items.len()).contains(&(it as usize))) =>
            {
                picker.at = c.to_digit(10).unwrap_or(1) as usize - 1;
                self.fill(true);
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    || key.modifiers.contains(KeyModifiers::ALT) =>
            {
                picker.write(c.encode_utf8(&mut [0; 4]));
            }
            KeyCode::Enter if is_form => self.fill(true),
            KeyCode::Enter => self.choose(),
            _ => {}
        }
    }

    fn key(&mut self, key: KeyEvent) {
        let has = |modifier| key.modifiers.contains(modifier);
        let (control, alt) = (has(KeyModifiers::CONTROL), has(KeyModifiers::ALT));
        let shift = has(KeyModifiers::SHIFT);
        let leaving = std::mem::take(&mut self.leaving);
        if self.questions.is_empty()
            && self.form.is_none()
            && let Some(login) = &mut self.login
        {
            return login.key(key);
        }
        // Both together are the third sign of a key: it is a letter.
        let control = control && !alt;
        match key.code {
            KeyCode::Char('c') if control => {
                if !self.editor.is_empty() {
                    self.editor.clear();
                } else if self.work.is_some() && !self.stopping {
                    self.stop();
                } else if leaving {
                    self.over = Some(Ok(()));
                } else {
                    self.leaving = true;
                }
                return;
            }
            KeyCode::Esc if self.questions.is_empty() && self.form.is_some() => {
                return self.fill(false);
            }
            KeyCode::Esc if self.questions.is_empty() && self.picker.is_some() => {
                self.picker = None;
                return;
            }
            KeyCode::Esc if self.questions.is_empty() && self.offer().is_some() => {
                self.closed = Some(self.editor.before_cursor().into());
                return;
            }
            KeyCode::Esc => return self.stop(),
            KeyCode::BackTab if self.picker.is_none() && self.form.is_none() => {
                if self.session.is_some() {
                    let next = match &*self.mode {
                        "auto" => "ask",
                        "ask" => "edits",
                        _ => "auto",
                    };
                    self.set_mode(next.into());
                }
                return;
            }
            KeyCode::Char('o') if control => {
                if let Some((title, text)) = self.detail.clone() {
                    let first = title.lines().next().unwrap_or_default();
                    let width = Screen::width();
                    let rows = text
                        .lines()
                        .flat_map(|text| wrap(&line(QUIET, format!("  {text}")), width, 2, false));
                    let rows: Vec<_> = rows.collect();
                    self.put(Part::Note, [clip(line(BOLD, first), width)]);
                    self.put(Part::Note, rows);
                }
                return;
            }
            _ => {}
        }
        if !self.questions.is_empty() {
            if self.last_key.elapsed() >= PAUSE
                && let KeyCode::Char(c) = key.code
                && !control
            {
                self.answer(c);
            }
            return;
        }
        if let Some(form) = &mut self.form
            && !form.ready
        {
            form.ready = self.last_key.elapsed() >= PAUSE;
            if !form.ready {
                return;
            }
        }
        if self.form.is_some() || self.picker.is_some() {
            return self.key_of_list(key);
        }
        if let Some(offer) = self.offer() {
            let count = offer.items.len();
            let at = self.offered.min(count - 1);
            match key.code {
                KeyCode::Up => self.offered = (at + count - 1) % count,
                KeyCode::Down => self.offered = (at + 1) % count,
                KeyCode::Tab => {
                    self.complete(&offer);
                }
                KeyCode::Enter if !shift && !alt && !control => {
                    if self.complete(&offer) {
                        let text = self.editor.take();
                        self.send(text.trim().into());
                    }
                }
                _ => {
                    self.offered = 0;
                    self.write(key, control, alt, shift);
                }
            }
            return;
        }
        if key.code == KeyCode::Tab && !self.guesses.is_empty() {
            // Again for the next one.
            let at = self.guesses.iter().position(|it| it.name == self.editor.whole());
            let next = at.map_or(0, |at| (at + 1) % self.guesses.len());
            if at.is_some() || self.editor.is_empty() {
                let text = self.guesses[next].name.clone();
                self.editor.clear();
                self.editor.insert(&text);
            }
            return;
        }
        self.write(key, control, alt, shift);
    }

    fn write(&mut self, key: KeyEvent, control: bool, alt: bool, shift: bool) {
        let width = Screen::width().saturating_sub(6);
        let editor = &mut self.editor;
        match key.code {
            KeyCode::Enter if shift || alt || control => editor.insert("\n"),
            KeyCode::Enter => {
                if !editor.view(width).0.concat().trim().is_empty() {
                    let text = editor.take();
                    self.send(text);
                }
            }
            KeyCode::Char('j') if control => editor.insert("\n"),
            KeyCode::Char('d') if control => {
                if editor.is_empty() {
                    self.over = Some(Ok(()));
                } else {
                    editor.delete(false);
                }
            }
            KeyCode::Char('a') if control => editor.home(),
            KeyCode::Char('e') if control => editor.end(),
            KeyCode::Char('w') if control => editor.backspace(true),
            KeyCode::Char('u') if control => editor.erase_to_start(),
            KeyCode::Char('k') if control => editor.erase_to_end(),
            KeyCode::Char(_) if control => {}
            KeyCode::Char(c) => editor.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Backspace => editor.backspace(control || alt),
            KeyCode::Delete => editor.delete(control),
            KeyCode::Left => editor.left(control),
            KeyCode::Right => editor.right(control),
            KeyCode::Up => editor.climb(true, width),
            KeyCode::Down => editor.climb(false, width),
            KeyCode::Home => editor.home(),
            KeyCode::End => editor.end(),
            _ => {}
        }
        if self.closed.is_some() && self.editor.is_empty() {
            self.closed = None;
        }
    }

    // What changes at the bottom.

    fn draw(&mut self) {
        let width = Screen::width();
        let mut live = Vec::new();
        if !self.empty_last {
            live.push(Line::new());
        }
        // As it will be once whole.
        let mut markdown = self.markdown.clone();
        let mut text = Vec::new();
        if !self.words.trim().is_empty() {
            text = markdown.read(&self.words, width);
        }
        text.extend(markdown.end(width));
        if !text.is_empty() {
            if self.last == Some(Part::Text) && !self.empty_last {
                live.clear();
            }
            live.extend(text);
            live.push(Line::new());
        }
        // The one of the question is just above.
        let waits = !self.questions.is_empty();
        let mut steps = self.steps.iter().filter(|step| !(waits && step.asked)).peekable();
        if steps.peek().is_some() {
            live.extend(steps.flat_map(|step| step.live(width)));
            live.push(Line::new());
        }
        let waits = waits || self.form.is_some();
        if let Some(since) = self.work.filter(|_| !waits) {
            live.extend(self.working(since, width));
            live.push(Line::new());
        }
        for text in &self.queue {
            let text = plain(text.lines().next().unwrap_or_default());
            live.push(clip(line(QUIET, format!("  then: {text}")), width));
        }
        let at = match self.questions.front() {
            Some(question) => {
                for (key, name, _) in &question.options {
                    let row = vec![(ACCENT, format!("  {key} ")), (PLAIN, name.clone())];
                    live.push(clip(row, width));
                }
                live.push(Line::new());
                (live.len().saturating_sub(2), 0)
            }
            None => {
                let picker = self.form.as_ref().map(|form| &form.fields[0].1);
                let most = Screen::height().saturating_sub(10).clamp(3, 12);
                let list = match (picker, &self.login) {
                    (None, Some(login)) => Some(login.rows(most, width)),
                    (form, _) => {
                        form.or(self.picker.as_ref()).map(|picker| picker.rows(most, width))
                    }
                };
                match list {
                    Some((rows, at)) => {
                        let top = live.len();
                        live.extend(rows);
                        live.push(Line::new());
                        (top + at.0, at.1)
                    }
                    None => self.draw_editor(&mut live, width),
                }
            }
        };
        live.push(self.foot(width));
        let done = std::mem::take(&mut self.done);
        self.screen.draw(&done, live, at);
    }

    fn working(&self, since: Instant, width: usize) -> Vec<Line> {
        let seconds = since.elapsed().as_secs();
        let turn = TURNS[(since.elapsed().as_millis() / TURN.as_millis()) as usize % TURNS.len()];
        let step = self.plan.iter().find(|step| step["status"] == "in_progress");
        let what = match step.and_then(|step| step["content"].as_str()) {
            _ if self.stopping => "Stopping".into(),
            Some(step) => plain(step),
            None if self.thinks => "Thinking".into(),
            None => "Working".into(),
        };
        let time = match seconds {
            0..60 => format!("{seconds} s"),
            _ => format!("{} min {:02} s", seconds / 60, seconds % 60),
        };
        let more = if self.stopping { "" } else { " · Esc to stop" };
        let mut rows = vec![clip(
            vec![(ACCENT, format!("{turn} {what}")), (QUIET, format!(" · {time}{more}"))],
            width,
        )];
        for step in &self.plan {
            let text = plain(step["content"].as_str().unwrap_or_default());
            let row = match step["status"].as_str() {
                Some("completed") => vec![(PLAIN.ink(Ink::Good), "  ✓ ".into()), (QUIET, text)],
                Some("in_progress") => vec![(ACCENT, "  ▸ ".into()), (PLAIN, text)],
                _ => vec![(QUIET, format!("  · {text}"))],
            };
            rows.push(clip(row, width));
        }
        rows
    }

    fn draw_editor(&self, live: &mut Vec<Line>, width: usize) -> (usize, usize) {
        let inner = width - 2;
        let (rows, (row, column)) = self.editor.view(width.saturating_sub(6));
        let first = (row + 1).saturating_sub(MOST_WRITTEN);
        live.push(line(QUIET, format!("╭{}╮", "─".repeat(inner))));
        let top = live.len();
        for (place, text) in rows.iter().enumerate().skip(first).take(MOST_WRITTEN) {
            let mark = if place == 0 { " › " } else { "   " };
            let mut one = vec![(QUIET, "│".into()), (ACCENT, mark.into()), (PLAIN, plain(text))];
            if self.editor.is_empty() {
                let hint = match (self.leaving, self.work.is_some(), self.guesses.first()) {
                    (true, ..) => "Ctrl+C again to leave".into(),
                    (_, true, _) => "Add something".into(),
                    (_, _, Some(guess)) => {
                        let first = guess.name.lines().next().unwrap_or_default();
                        format!("{first}  (Tab)")
                    }
                    _ => "What do you want to do?".into(),
                };
                one.push((QUIET, hint));
                one = clip(one, width - 1);
            }
            one = fill(one, width - 1, Ground::None);
            one.push((QUIET, "│".into()));
            live.push(one);
        }
        live.push(line(QUIET, format!("╰{}╯", "─".repeat(inner))));
        if let Some(offer) = self.offer() {
            let items: Vec<_> = offer.items.iter().collect();
            let at = self.offered.min(items.len() - 1);
            live.extend(menu::rows(&items, at, MOST_OFFERED, false, width));
        } else if self.guesses.len() > 1 && self.work.is_none() {
            let text = self.editor.whole();
            let at = self.guesses.iter().position(|it| it.name == text);
            if at.is_some() || text.is_empty() {
                let items: Vec<_> = self.guesses.iter().collect();
                live.extend(menu::rows(&items, at.unwrap_or(0), MOST_OFFERED, false, width));
            }
        }
        (top + row - first, 4 + column)
    }

    fn foot(&self, width: usize) -> Line {
        let Some(_) = &self.session else {
            return line(QUIET, "  Starting…");
        };
        let ink = if self.mode == "auto" { Ink::Good } else { Ink::Accent };
        let mode = if self.mode == "edits" { "accept edits" } else { &self.mode };
        let mut left = vec![(PLAIN.ink(ink), "  ● ".into()), (QUIET, mode.to_string())];
        if let Some((name, _)) = &self.model {
            left.push((QUIET, format!(" · {}", plain(name))));
        }
        let right = match self.used {
            Some((used, size, cost)) => {
                let part = (used * 100).div_ceil(size.max(1));
                format!("context {part}% · ${cost:.3}  ")
            }
            None => "Shift+Tab mode · /help keys  ".into(),
        };
        let room = screen::length(&left) + screen::wide(&right);
        if room < width {
            left.push((QUIET, " ".repeat(width - room)));
            left.push((QUIET, right));
        }
        clip(left, width)
    }
}

/// The values of a setting, alone or in groups.
fn values(option: &Value) -> Vec<Item> {
    let mut all = Vec::new();
    for one in option["options"].as_array().into_iter().flatten() {
        let inner = one["options"].as_array();
        for value in inner.map_or(std::slice::from_ref(one), Vec::as_slice) {
            let word = |name: &str| value[name].as_str().unwrap_or_default();
            let mut about = word("description").to_string();
            if inner.is_some() && word("value").contains('/') {
                about = format!("{} · {about}", word("value"));
            }
            all.push(Item {
                name: word("name").into(),
                about,
                value: word("value").into(),
                on: value["value"] == option["currentValue"],
            });
        }
    }
    all
}
