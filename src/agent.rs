//! The loop: ask the model, do what it asks if it is allowed, tell it the result, again.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, atomic::AtomicBool},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    client::Client,
    commands::{self, Order},
    config::{Config, Mcp},
    context, files,
    guard::{self, First},
    journal::{self, Journal, Past},
    mcp::{self, Connected, Servers},
    media,
    model::{self, Answer, Call, Model, Said, TooLong},
    prompt::{self, Prompt},
    shell::Shells,
    suggest::{self, Guess},
    talk,
    tools::{self, Action, Desk, Misuse, Mode, Outcome, Plan},
    words::{self, Words},
};

/// How long the check of the mode auto is waited for: after, the user is asked.
const PATIENCE: Duration = Duration::from_secs(45);
/// Calls badly made in one turn after which the user is told.
const MISUSES: usize = 3;
/// The check of a project that fails this often is left to the user.
const CHECKS: usize = 3;
/// An answer that is cut on its way is asked again this often, after 2, 4 and 8 seconds.
const AGAIN: u32 = 3;
const CUT: &str =
    "\n\n[Nunc: the answer was cut before its end: it took all the tokens that it may.]";

/// What the user chose for a session.
#[derive(Clone)]
pub struct Choices {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Mode,
    pub limits: Limits,
}

/// Settings that a client can change for a session. Without a value, that of the user's file holds.
#[derive(Clone, Default)]
pub struct Limits {
    pub language: Option<String>,
    pub compact_at: Option<u64>,
    pub delegate: Option<bool>,
    /// An empty name is the model of the session.
    pub delegate_model: Option<String>,
    pub suggestions: Option<bool>,
}

impl Limits {
    pub fn on(&self, config: &Config) -> Config {
        let mut config = config.clone();
        if let Some(language) = &self.language {
            config.language = language.clone();
        }
        config.compact_at = self.compact_at.unwrap_or(config.compact_at);
        config.suggestions = self.suggestions.unwrap_or(config.suggestions);
        config.delegate = self.delegate.unwrap_or(config.delegate);
        if let Some(model) = &self.delegate_model {
            config.delegate_model = (!model.is_empty()).then(|| model.clone());
        }
        config
    }
}

pub struct Session {
    pub id: String,
    pub roots: Vec<PathBuf>,
    pub choices: Mutex<Choices>,
    pub busy: AtomicBool,
    /// Messages of the user for the turn at work.
    inbox: Mutex<Inbox>,
    /// Stops the turn at work.
    pub cancel: Mutex<CancellationToken>,
    pub shells: Shells,
    /// The helpers at work, to stop one alone.
    helpers: Mutex<HashMap<String, CancellationToken>>,
    /// Whether the client shows a guess of the next message.
    guessed: Mutex<bool>,
    /// Whether the check of the project passed, the last time it ran.
    pub checked: Mutex<Option<bool>>,
    pub folder: PathBuf,
    home: PathBuf,
    /// The real place of `home`, to compare with others.
    settings: PathBuf,
    servers: Servers,
    instructions: String,
    /// It works for another agent: it only looks.
    helper: bool,
    /// Held during a whole turn.
    state: tokio::sync::Mutex<State>,
}

#[derive(Default)]
struct Inbox {
    open: bool,
    texts: Vec<Prompt>,
}

struct State {
    messages: Vec<Value>,
    journal: Journal,
    read: HashMap<PathBuf, u64>,
    allowed: HashSet<String>,
    /// Tokens of the last request with its answer, and how many messages they cover.
    counted: (u64, usize),
    /// The tokens that the journal told, until the first request.
    before: Option<u64>,
    /// Dollars, for the whole session.
    cost: f64,
    calls: u64,
    /// Those of the harness and of the user, then those of the servers.
    instructions: String,
    /// The servers that do not work were told.
    warned: bool,
    /// Calls badly made in this turn.
    misused: usize,
    /// The last turn was one of the model, not a command that Nunc answers itself.
    worked: bool,
    /// The model that does not use the tools well, as told.
    clumsy: Option<String>,
    /// What the user did not want, for the check of the mode auto.
    refused: Vec<String>,
}

/// Follows the changes of a turn, for the checks that the user set.
struct Watch {
    checks: Vec<(PathBuf, String)>,
    state: u64,
    failures: usize,
}

impl Watch {
    async fn look(&self) -> Result<u64> {
        let folders: Vec<_> = self.checks.iter().map(|(folder, _)| folder.clone()).collect();
        let look = move || {
            let all = folders.iter().map(|folder| files::state(folder));
            all.fold(0, |all: u64, one| all.rotate_left(1) ^ one)
        };
        Ok(tokio::task::spawn_blocking(look).await?)
    }
}

impl State {
    /// What the user sent, also in the form that shows it again.
    fn hear(&mut self, prompt: Prompt) {
        let message = json!({ "role": "user", "content": prompt.content });
        self.journal.write("message", json!({ "message": message, "prompt": prompt.blocks }));
        self.messages.push(message);
    }

    fn push(&mut self, message: Value) {
        self.journal.write("message", json!({ "message": message }));
        self.messages.push(message);
    }

    /// Tokens of the next request.
    fn size(&self) -> u64 {
        let (tokens, covered) = self.counted;
        let since = self.messages.iter().skip(covered);
        tokens + since.map(context::tokens).sum::<u64>()
    }

    /// Leaves out the last answer. The user still sees it.
    fn drop_last(&mut self) {
        if let Some(last) = self.messages.pop() {
            self.journal.write("dropped", json!({}));
            let tokens = self.counted.0.saturating_sub(context::tokens(&last));
            self.counted = (tokens, self.messages.len());
        }
    }

    fn shorten(&mut self, recent: Option<usize>) -> bool {
        let before: u64 = self.messages.iter().map(context::tokens).sum();
        let places = context::shorten_old(&mut self.messages, recent);
        let after: u64 = self.messages.iter().map(context::tokens).sum();
        self.counted.0 = self.counted.0.saturating_sub(before - after);
        if !places.is_empty() {
            self.journal.write("shortened", json!({ "places": places }));
        }
        !places.is_empty()
    }
}

/// Begins the name of the question about an address. `--allow-all` does not answer that one.
pub const ADDRESS: &str = "address-";

/// What a client said it can show.
#[derive(Clone, Copy, Default)]
pub struct Shows {
    /// Settings that are on or off.
    pub switches: bool,
    pub forms: bool,
    /// Plans with a name. The others get the older kind.
    pub plans: bool,
    /// Summaries, apart from what the model says.
    pub summaries: bool,
    /// The work of helpers, each in a session of its own.
    pub helpers: bool,
    /// Places where a session can be copied.
    pub cursors: bool,
    /// The next message of the user, as guessed.
    pub suggestions: bool,
    /// In its language.
    pub words: &'static Words,
}

pub struct Tools<'a> {
    pub client: &'a dyn Client,
    pub http: &'a reqwest::Client,
    pub config: &'a Config,
    pub models: &'a [Model],
    pub shows: Shows,
}

/// What a helper gave.
struct Report {
    text: String,
    failed: bool,
    cost: f64,
    /// For the journal, to show it again.
    line: Value,
}

/// How a summary ended.
enum Summary {
    Done,
    Nothing,
    Failed(String),
}

/// What a call gave the model.
struct Given {
    text: String,
    images: Vec<Vec<u8>>,
}

impl From<String> for Given {
    fn from(text: String) -> Self {
        Self { text, images: Vec::new() }
    }
}

/// What the one who delegated sees of a helper.
struct Watcher<'a> {
    place: usize,
    show: &'a (dyn Fn(usize, String) + Send + Sync),
    /// For a client that shows the work of each one.
    client: Option<&'a dyn Client>,
}

impl Client for Watcher<'_> {
    fn update(&self, session: &str, update: Value) {
        if let Some(client) = self.client
            && update["sessionUpdate"] != "usage_update"
        {
            client.update(session, update.clone());
        }
        if update["sessionUpdate"] == "tool_call" {
            let title = update["title"].as_str().unwrap_or_default();
            (self.show)(self.place, title.into());
        }
    }

    fn permission(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async { bail!("a helper has nobody to ask") })
    }
}

/// In doubt, it does.
async fn shows_keys(command: &str, cwd: &Path) -> bool {
    for words in guard::shown_changes(command) {
        match commands::touched(cwd, &words).await {
            Some(names) if !names.iter().any(|name| files::is_secret(Path::new(name))) => {}
            // Outside a repository, there is nothing to show.
            None if commands::touched(cwd, &["diff"]).await.is_none() => {}
            _ => return true,
        }
    }
    false
}

impl Session {
    pub fn new(
        id: String,
        roots: Vec<PathBuf>,
        choices: Choices,
        config: &Config,
        home: &Path,
        past: Past,
        mut servers: Vec<Mcp>,
    ) -> Result<Self> {
        let folder = journal::folder(home, &id)?;
        // Those of the client come first.
        let own = config.mcp.iter().filter(|own| servers.iter().all(|it| it.name != own.name));
        let own: Vec<_> = own.cloned().collect();
        servers.extend(own);
        let servers = Servers::start(servers, roots[0].clone(), folder.clone());
        let shells = Shells::new(config.bash.clone(), folder.join("commands"), roots[0].clone());
        let instructions = context::instructions(home, &roots, shells.has_bash(), config);
        let home = home.to_path_buf();
        Self::open(id, folder, home, roots, choices, past, servers, shells, instructions, false)
    }

    /// Stops one of its helpers.
    pub fn stop_helper(&self, id: &str) {
        if let Some(helper) = self.helpers.lock().unwrap().get(id) {
            helper.cancel();
        }
    }

    /// One that looks for this one.
    fn helper(&self, model: &Model) -> Result<Self> {
        let id = uuid::Uuid::new_v4().to_string();
        let folder = self.folder.join("helpers").join(&id);
        let effort = self.choices.lock().unwrap().effort.clone();
        let choices = Choices {
            model: Some(model.id.clone()),
            effort,
            mode: Mode::Ask,
            limits: Limits::default(),
        };
        let roots = self.roots.clone();
        let shells = Shells::new(None, folder.join("commands"), roots[0].clone());
        let instructions = context::helper(&roots);
        let past = Past::default();
        let (servers, home) = (Servers::none(), self.home.clone());
        Self::open(id, folder, home, roots, choices, past, servers, shells, instructions, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        id: String,
        folder: PathBuf,
        home: PathBuf,
        roots: Vec<PathBuf>,
        choices: Choices,
        past: Past,
        servers: Servers,
        shells: Shells,
        instructions: String,
        helper: bool,
    ) -> Result<Self> {
        let mut journal = Journal::open(&folder)?;
        // As the tools compare it.
        let folder = files::chosen(&folder.to_string_lossy())?;
        let settings = files::chosen(&home.to_string_lossy()).unwrap_or_else(|_| home.clone());
        journal.write("session", json!({ "cwd": roots[0], "folders": roots }));
        Ok(Self {
            id,
            roots,
            choices: Mutex::new(choices),
            busy: AtomicBool::new(false),
            inbox: Mutex::default(),
            cancel: Mutex::default(),
            shells,
            helpers: Mutex::default(),
            guessed: Mutex::default(),
            checked: Mutex::default(),
            folder,
            settings,
            home,
            servers,
            instructions,
            helper,
            state: tokio::sync::Mutex::new(State {
                messages: past.messages,
                journal,
                read: HashMap::new(),
                allowed: HashSet::new(),
                counted: (0, 0),
                before: past.used,
                cost: past.cost,
                calls: 0,
                instructions: String::new(),
                warned: false,
                misused: 0,
                worked: false,
                clumsy: None,
                refused: past.refused,
            }),
        })
    }

    fn say(&self, with: &Tools<'_>, text: &str) {
        let content = json!({ "type": "text", "text": text });
        let update = json!({ "sessionUpdate": "agent_message_chunk", "content": content });
        with.client.update(&self.id, update);
    }

    /// From when a message is received until its answer: others can join it.
    pub fn listen(&self, open: bool) {
        self.inbox.lock().unwrap().open = open;
    }

    /// Gives the turn at work another message of the user. False: none is at work.
    pub fn steer(&self, text: Prompt) -> bool {
        let mut inbox = self.inbox.lock().unwrap();
        if inbox.open {
            inbox.texts.push(text);
        }
        inbox.open
    }

    /// Whether messages came for this turn. They are now in the conversation.
    fn heard(&self, state: &mut State) -> bool {
        let texts = std::mem::take(&mut self.inbox.lock().unwrap().texts);
        let any = !texts.is_empty();
        for text in texts {
            state.hear(text);
        }
        any
    }

    /// Whether the turn is over. A message that comes later begins another one.
    fn over(&self) -> bool {
        let mut inbox = self.inbox.lock().unwrap();
        inbox.open &= !inbox.texts.is_empty();
        inbox.texts.is_empty()
    }

    fn show_plan(&self, client: &dyn Client, shows: Shows, entries: &Value) {
        let update = match shows.plans {
            true => json!({ "sessionUpdate": "plan_update",
                "plan": { "type": "items", "planId": "plan", "entries": entries } }),
            false => json!({ "sessionUpdate": "plan", "entries": entries }),
        };
        client.update(&self.id, update);
    }

    /// The size and the cost of a conversation that is opened again.
    pub fn measure(&self, client: &dyn Client, models: &[Model], config: &Config) {
        // One at work tells them itself.
        let Ok(state) = self.state.try_lock() else {
            return;
        };
        let chosen = self.choices().model;
        let model = models.iter().find(|model| Some(&model.id) == chosen.as_ref());
        if let Some(model) = model
            && !state.messages.is_empty()
        {
            let used = match state.before {
                Some(before) if state.counted.1 == 0 => before,
                _ => state.size(),
            };
            self.tell_size(client, model, config, used, state.cost);
        }
    }

    fn tell_size(&self, client: &dyn Client, model: &Model, config: &Config, used: u64, cost: f64) {
        client.update(
            &self.id,
            json!({ "sessionUpdate": "usage_update", "used": used,
                "size": model.context.min(config.context_limit),
                "cost": { "amount": cost, "currency": "USD" } }),
        );
    }

    pub fn choices(&self) -> Choices {
        self.choices.lock().unwrap().clone()
    }

    /// The last words of the model, and the dollars of the session.
    pub async fn outcome(&self) -> (String, f64) {
        let state = self.state.lock().await;
        let last = state.messages.iter().rfind(|message| message["role"] == "assistant");
        let text = last.and_then(|last| last["content"].as_str()).unwrap_or_default();
        (text.into(), state.cost)
    }

    /// Answers one message of the user. Gives why it stopped, in the words of ACP.
    pub async fn turn(
        &self,
        mut prompt: Prompt,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> Result<&'static str> {
        let mut state = self.state.lock().await;
        let state = &mut *state;
        state.worked = false;
        let order = if self.helper { None } else { commands::read(prompt.typed()) };
        if matches!(order, Some(Order::Compact(_) | Order::Status | Order::Mcp | Order::Review(_)))
        {
            // No work that another message could join.
            self.listen(false);
        }
        if let Some(Order::Status | Order::Mcp) = &order {
            state.journal.write("command", json!({ "prompt": prompt.blocks }));
            let text = match order {
                Some(Order::Mcp) => tokio::select! {
                    servers = self.servers.ready() => tell_servers(&servers),
                    () = cancel.cancelled() => return Ok("cancelled"),
                },
                _ => self.status(state, with),
            };
            self.answer(state, with, &text);
            self.heard(state);
            return Ok("end_turn");
        }
        let chosen = self.choices.lock().unwrap().model.clone();
        let chosen =
            chosen.context("no model is chosen: choose one in the settings of the agent")?;
        let model = with.models.iter().find(|model| model.id == chosen);
        let model = model.with_context(|| format!("the model {chosen} is not offered now"))?;
        self.trust(model, with, cancel).await?;

        let servers = tokio::select! {
            servers = self.servers.ready() => servers,
            () = cancel.cancelled() => return Ok("cancelled"),
        };
        // A helper is told by the one that sends it.
        let closing = match self.helper {
            true => String::new(),
            false if with.config.suggestions && with.shows.suggestions => {
                format!("{}{}", suggest::ASKING, context::closing(&with.config.language))
            }
            false => context::closing(&with.config.language),
        };
        let identity = context::identity(&model.name, &model.id, &model.provider.name);
        state.instructions =
            format!("{}{}{identity}{closing}", self.instructions, servers.instructions);
        if !std::mem::replace(&mut state.warned, true) {
            for problem in &servers.problems {
                self.say(with, &format!("[Nunc: {problem}]\n\n"));
                state.journal.write("problem", json!({ "problem": problem }));
            }
        }
        for problem in &prompt.problems {
            self.say(with, &format!("[Nunc: an image was left out: {problem}]\n\n"));
        }
        if !model.sees && prompt.blocks.iter().any(|block| block["type"] == "image_url") {
            self.say(
                with,
                "[Nunc: this model does not see images. Choose another one to have them looked \
                 at.]\n\n",
            );
        }
        state.worked = !matches!(order, Some(Order::Compact(_)));
        let done = match order {
            Some(Order::Compact(keep)) => {
                state.journal.write("command", json!({ "prompt": prompt.blocks }));
                self.compact_now(state, model, &servers, &keep, with, cancel).await
            }
            Some(Order::Review(what)) => {
                let last = journal::requests(&self.folder).pop();
                state.hear(prompt);
                self.review(state, model, &what, last.as_deref(), with, cancel).await
            }
            order => {
                if order == Some(Order::Init) {
                    prompt.content = commands::init().into();
                }
                if let Some(left) = self.shells.left() {
                    prompt.add(&format!("{}\n{left}", context::UNFINISHED));
                }
                state.hear(prompt);
                self.work(state, model, &servers, with, cancel).await
            }
        };
        // Whatever happened, the conversation can go on.
        let from = state.messages.len();
        if journal::close(&mut state.messages) > 0 {
            for message in &state.messages[from..] {
                state.journal.write("message", json!({ "message": message }));
            }
        }
        // What came too late for this turn is there for the next one.
        self.listen(false);
        self.heard(state);
        if cancel.is_cancelled() {
            self.shells.stop_all();
            state.journal.write("end", json!({ "why": "cancelled" }));
            return Ok("cancelled");
        }
        match &done {
            Ok(why) => state.journal.write("end", json!({ "why": why, "cost": state.cost })),
            Err(error) => state.journal.write("error", json!({ "error": format!("{error:#}") })),
        }
        done
    }

    /// What Nunc says itself to the user. The model does not get it.
    fn answer(&self, state: &mut State, with: &Tools<'_>, text: &str) {
        self.say(with, text);
        state.journal.write("answer", json!({ "text": text }));
    }

    /// Once for each model: else the user only sees a work that goes nowhere.
    fn tell_misuse(&self, state: &mut State, model: &Model, with: &Tools<'_>) {
        if state.misused < MISUSES || state.clumsy.as_ref() == Some(&model.id) {
            return;
        }
        state.clumsy = Some(model.id.clone());
        let problem = format!(
            "{} does not use the tools well: {} of its calls in this turn were badly made. If the \
             work does not advance, choose another model.",
            model.name, state.misused
        );
        self.say(with, &format!("\n\n[Nunc: {problem}]\n\n"));
        state.journal.write("problem", json!({ "problem": problem }));
    }

    fn status(&self, state: &State, with: &Tools<'_>) -> String {
        let choices = self.choices();
        let config = with.config;
        let model = with.models.iter().find(|model| Some(&model.id) == choices.model.as_ref());
        let effort = choices.effort.map(|effort| format!(", effort {effort}")).unwrap_or_default();
        let mut lines = vec![format!("**Nunc {}**", env!("CARGO_PKG_VERSION"))];
        lines.push(match model {
            Some(model) => {
                format!(
                    "- Model: {} (`{}`){effort}, {}",
                    model.name,
                    model.id,
                    model.price_text(words::of("en"))
                )
            }
            None => "- Model: none is chosen".into(),
        });
        lines.push(match choices.mode {
            Mode::Ask => "- Mode: asks before each command and each change".into(),
            Mode::Auto => format!(
                "- Mode: auto, {} looks at what is not plainly safe",
                match &config.auto_model {
                    Some(model) => format!("`{model}`"),
                    None => "the same model".into(),
                }
            ),
            Mode::Edits => "- Mode: changes files of the project alone, asks commands".into(),
        });
        let used = match state.before {
            Some(before) if state.counted.1 == 0 => before,
            _ => state.size(),
        };
        if let Some(model) = model {
            lines.push(format!(
                "- Conversation: about {used} tokens. Summarized at {}, the model holds {}",
                config.full(model.context),
                model.context
            ));
        }
        if !config.language.is_empty() {
            lines.push(format!("- Language: {}", config.language));
        }
        lines.push(format!(
            "- Cost: ${:.4} in this session{}",
            state.cost,
            match model {
                Some(model) if model.price.is_none() && !model::is_local(&model.provider.chat) =>
                    ", without this model: its price is unknown",
                _ => "",
            }
        ));
        lines.push(format!(
            "- Helpers: {}",
            match (config.delegate, &config.delegate_model) {
                (false, _) => "off".into(),
                (true, Some(model)) => format!("on, with `{model}`"),
                (true, None) => "on, with the same model".into(),
            }
        ));
        for root in &self.roots {
            lines.push(format!("- Folder: `{}`", root.display()));
        }
        for (path, place) in context::written(&self.home, &self.roots) {
            lines.push(format!("- Instructions: `{}`, for {place}", path.display()));
        }
        for (folder, command) in &config.checks {
            lines.push(format!("- Check: `{command}` in `{folder}`"));
        }
        lines.push(format!("- Session: `{}`", self.id));
        lines.join("\n")
    }

    async fn compact_now(
        &self,
        state: &mut State,
        model: &Model,
        servers: &Connected,
        keep: &str,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> Result<&'static str> {
        let (tools, base) = self.kit(state, servers, with);
        let done = self.compact(state, model, &tools, base, Some(keep), with, cancel).await?;
        match done {
            Summary::Done => {
                self.tell_size(with.client, model, with.config, state.size(), state.cost)
            }
            Summary::Nothing => self.answer(state, with, "There is nothing to summarize yet."),
            Summary::Failed(why) if !cancel.is_cancelled() => {
                bail!("the conversation was not summarized, and nothing changed: {why}")
            }
            Summary::Failed(_) => {}
        }
        Ok("end_turn")
    }

    /// Has the changes looked at by one that knows nothing of this conversation.
    async fn review(
        &self,
        state: &mut State,
        model: &Model,
        what: &str,
        last_words: Option<&str>,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> Result<&'static str> {
        let language = context::language(&with.config.language, last_words);
        let task = match commands::review(&self.roots[0], what, &language).await {
            Ok(task) => task,
            Err(error) => {
                let text = format!("Nothing was reviewed: {error:#}.");
                self.say(with, &text);
                state.push(json!({ "role": "assistant", "content": text }));
                return Ok("end_turn");
            }
        };
        let shown = uuid::Uuid::new_v4().to_string();
        let update = |kind: &str, mut fields: Value| {
            fields["sessionUpdate"] = kind.into();
            fields["toolCallId"] = shown.clone().into();
            with.client.update(&self.id, fields);
        };
        let title = task.lines().next().unwrap_or_default().to_string();
        update("tool_call", json!({ "title": title, "kind": "think", "status": "in_progress" }));
        let show = |text: String| {
            let content = json!({ "type": "text", "text": text });
            update(
                "tool_call_update",
                json!({ "content": [{ "type": "content", "content": content }] }),
            );
        };
        let tasks = [task];
        let reports = self.delegate(&tasks, model, with, cancel, &show).await;
        self.count_helpers(state, &reports);
        let report = &reports[0];
        update(
            "tool_call_update",
            json!({ "status": if report.failed { "failed" } else { "completed" } }),
        );
        if cancel.is_cancelled() {
            return Ok("cancelled");
        }
        self.say(with, &report.text);
        state.push(json!({ "role": "assistant", "content": report.text }));
        self.tell_size(with.client, model, with.config, state.size(), state.cost);
        Ok("end_turn")
    }

    fn count_helpers(&self, state: &mut State, reports: &[Report]) {
        let cost = reports.iter().map(|report| report.cost).sum::<f64>();
        state.cost += cost;
        let lines: Vec<_> = reports.iter().map(|report| report.line.clone()).collect();
        state.journal.write("delegate", json!({ "helpers": lines, "cost": cost }));
    }

    /// The tools, and the tokens that they take with the instructions.
    fn kit(&self, state: &State, servers: &Connected, with: &Tools<'_>) -> (Value, u64) {
        let config = with.config;
        let mut tools = match self.helper {
            true => tools::list_to_look(),
            false => tools::list(
                config.file_tools,
                self.shells.has_bash(),
                config.delegate,
                with.shows.forms,
            ),
        };
        if let Value::Array(tools) = &mut tools {
            tools.extend(servers.tools.iter().map(|tool| tool.told.clone()));
        }
        let base = state.instructions.len() as u64 / 3 + context::tokens(&tools);
        (tools, base)
    }

    async fn work(
        &self,
        state: &mut State,
        model: &Model,
        servers: &Connected,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> Result<&'static str> {
        let config = with.config;
        let mut full = config.full(model.context);
        let (tools, base) = self.kit(state, servers, with);
        if state.counted.1 == 0 {
            state.counted.0 = base;
        }
        let mut watch = self.watch(config).await?;
        let mut silent = false;
        let mut squeezed = false;
        let mut recovered = false;
        state.misused = 0;
        let say = |text: &str| self.say(with, text);
        loop {
            if self.heard(state) {
                silent = false;
            }
            if state.size() > full * 2 / 3 {
                state.shorten(None);
            }
            if state.size() > full {
                state.shorten(Some(1));
                if state.size() > full * 5 / 6 {
                    self.compact(state, model, &tools, base, None, with, cancel).await?;
                    // What cannot be made smaller is not summarized again at each step.
                    full = full.max(state.size() * 5 / 4);
                }
                if cancel.is_cancelled() {
                    return Ok("cancelled");
                }
                if state.size() > model.context * 95 / 100 {
                    say("\n\n[Nunc: the conversation is full. Go on in a new one.]");
                    return Ok("max_tokens");
                }
            }
            let answer = match self.ask(state, model, &tools, with, cancel).await {
                Ok(answer) => answer,
                Err(_) if cancel.is_cancelled() => return Ok("cancelled"),
                // The estimate was wrong: once, with the least.
                Err(error) if error.is::<TooLong>() && !squeezed && state.shorten(Some(1)) => {
                    squeezed = true;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let cut = answer.finish == "length";
            recovered &= cut;
            if answer.calls.is_empty() && !cut && tools::is_written_call(&answer.text, &tools) {
                state.misused += 1;
                self.tell_misuse(state, model, with);
                if state.misused >= MISUSES {
                    return Ok("max_turn_requests");
                }
                let said = format!(
                    "{}: you wrote a call in your text: nothing was done. Make it as a real \
                     call of a tool.]",
                    context::OURS
                );
                state.push(json!({ "role": "user", "content": said }));
                continue;
            }
            if answer.calls.is_empty() {
                if answer.text.trim().is_empty() && !cut && !silent {
                    silent = true;
                    continue;
                }
                if cut {
                    // It stopped before what the model can write: the context had no more room.
                    let written = answer.usage.map_or(0, |usage| usage.output);
                    if !std::mem::replace(&mut recovered, true) && written < model.output {
                        state.drop_last();
                        let done =
                            self.compact(state, model, &tools, base, None, with, cancel).await?;
                        if cancel.is_cancelled() {
                            return Ok("cancelled");
                        }
                        if matches!(done, Summary::Done) {
                            continue;
                        }
                    }
                    say(CUT);
                    return Ok("max_tokens");
                }
                // Before the check: there may be more to change.
                if self.heard(state) {
                    continue;
                }
                let Some(watch) = &mut watch else {
                    if self.over() {
                        return Ok("end_turn");
                    }
                    continue;
                };
                match self.check(state, watch, with, cancel).await? {
                    Some(problem) if watch.failures < CHECKS => {
                        state.push(json!({ "role": "user", "content": problem }));
                        continue;
                    }
                    Some(_) => {
                        say(&format!("\n\n[Nunc: the check still fails after {CHECKS} tries.]"))
                    }
                    None if watch.failures > 0 && *self.checked.lock().unwrap() == Some(false) => {
                        say("\n\n[Nunc: the check still fails.]");
                    }
                    None => {}
                }
                if self.over() {
                    return Ok("end_turn");
                }
                continue;
            }
            silent = false;
            let mut calls = answer.calls.clone();
            let joined = tools::join_helpers(&mut calls);
            let mut images = Vec::new();
            for (place, call) in calls.iter().enumerate() {
                let result = if cut {
                    // Its arguments may be cut and still look whole: half a file, half a command.
                    "Not done: your answer was longer than allowed and was cut. Do it in smaller parts."
                        .into()
                } else if joined.contains(&place) {
                    "Answered with the first call of delegate.".into()
                } else {
                    let given = self.call(state, call, model, servers, with, cancel).await?;
                    images.extend(given.images.into_iter().map(|image| (call.name.clone(), image)));
                    given.text
                };
                if cancel.is_cancelled() {
                    state.push(told(call, &result));
                    return Ok("cancelled");
                }
                state.push(told(call, &result));
            }
            // The result of a tool is only a text for many providers.
            if !images.is_empty() {
                let names: Vec<_> = images.iter().map(|(name, _)| &**name).collect();
                let text = format!("{}: images of {}, in order]", context::OURS, names.join(", "));
                let mut parts = vec![json!({ "type": "text", "text": text })];
                for (_, image) in &images {
                    parts.push(media::keep(&self.folder, image)?);
                }
                state.push(json!({ "role": "user", "content": parts }));
            }
        }
    }

    async fn ask(
        &self,
        state: &mut State,
        model: &Model,
        tools: &Value,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> Result<Answer> {
        let messages = state.messages.clone();
        let (mut answer, usage, done) =
            self.request(state, model, tools, messages, true, with, cancel).await;
        if let Err(error) = done {
            // What was said stays, without the calls: they may be cut.
            answer.calls.clear();
            if !answer.text.trim().is_empty() {
                state.push(answer.message());
            }
            return Err(error);
        }
        state.push(answer.message());
        state.counted = (usage.input + usage.output, state.messages.len());
        let used = usage.input + usage.output;
        self.tell_size(with.client, model, with.config, used, state.cost);
        Ok(answer)
    }

    /// What is sent for a conversation. Always the same way: the cache of the provider needs it.
    fn whole(&self, instructions: &str, conversation: Vec<Value>, model: &Model) -> Vec<Value> {
        let mut messages = vec![json!({ "role": "system", "content": instructions })];
        messages.extend(conversation);
        for message in &mut messages {
            media::fill(message, &self.folder, model.sees);
        }
        messages
    }

    fn effort(&self, model: &Model) -> Option<String> {
        let effort = self.choices.lock().unwrap().effort.clone();
        effort.filter(|effort| model.efforts.contains(effort))
    }

    /// Guesses the next message of the user, after a work that went well. `cancel` is the one of
    /// that work: the next message stops this too. A failure is only written in the journal.
    pub async fn suggest(&self, with: &Tools<'_>, cancel: &CancellationToken) {
        if !with.config.suggestions || !with.shows.suggestions || self.helper {
            return;
        }
        let chosen = self.choices.lock().unwrap().model.clone();
        let Some(model) = with.models.iter().find(|model| Some(&model.id) == chosen.as_ref())
        else {
            return;
        };
        // Chosen meanwhile, and the user was not asked yet.
        if model.provider.doubt.as_ref().is_some_and(|doubt| !doubt.settled()) {
            return;
        }
        let servers = self.servers.ready().await;
        // Not held while the model answers: the next message never waits for a guess.
        let (said, conversation, messages, tools) = {
            let state = self.state.lock().await;
            let last = state.messages.last().filter(|last| last["role"] == "assistant");
            let said = last.and_then(|last| last["content"].as_str()).unwrap_or_default();
            let said = said.to_string();
            if cancel.is_cancelled()
                || !state.worked
                || suggest::has_choices(&state.messages)
                || said.trim().is_empty()
                || state.size() > model.context * 9 / 10
            {
                return;
            }
            let conversation = state.messages.clone();
            let mut told = conversation.clone();
            told.push(json!({ "role": "user", "content": suggest::order(&said) }));
            let messages = self.whole(&state.instructions, told, model);
            (said, conversation, messages, self.kit(&state, &servers, with).0)
        };
        let size = context::tokens(&json!(messages)) + context::tokens(&tools);
        let effort = self.effort(model);
        let request = model::Request {
            http: with.http,
            model,
            effort: effort.as_deref(),
            session: &self.id,
            messages,
            tools: &tools,
            used: size,
        };
        let mut answer = Answer::default();
        let start = Instant::now();
        let done = tokio::select! {
            done = model::ask(&request, &mut answer, |_| ()) => done,
            () = tokio::time::sleep(suggest::PATIENCE) => Err(anyhow::anyhow!("no answer in time")),
            () = cancel.cancelled() => Err(anyhow::anyhow!("cancelled")),
        };
        let mut guesses = match &done {
            Ok(()) => suggest::read(&answer),
            Err(_) => Vec::new(),
        };
        suggest::keep(&mut guesses, &said, &conversation);
        let wanted = self.choices().limits.suggestions != Some(false);
        if wanted && !guesses.is_empty() {
            // Held until it is sent: a message that comes now takes it back after, not before.
            let mut guessed = self.guessed.lock().unwrap();
            if !cancel.is_cancelled() {
                *guessed = true;
                self.tell_guesses(with.client, &guesses);
            }
        }
        let usage = answer.usage.unwrap_or_else(|| model::Usage {
            input: size,
            cached: 0,
            output: context::tokens(&answer.message()),
        });
        let sent = done.is_ok() || answer.began();
        let cost = if sent { model.price.map_or(0.0, |price| price.cost(&usage)) } else { 0.0 };
        let texts: Vec<_> = guesses.iter().map(|guess| &guess.text).collect();
        let mut state = self.state.lock().await;
        state.cost += cost;
        state.journal.write(
            "suggestion",
            json!({ "texts": texts, "raw": answer.text, "model": model.id, "cost": cost,
                "ms": start.elapsed().as_millis() as u64, "input": usage.input,
                "cached": usage.cached, "output": usage.output,
                "error": done.as_ref().err().map(|error| format!("{error:#}")) }),
        );
        if cost > 0.0 {
            self.tell_size(with.client, model, with.config, state.size(), state.cost);
        }
    }

    fn tell_guesses(&self, client: &dyn Client, guesses: &[Guess]) {
        let all = guesses.iter().map(|guess| {
            let mut told = json!({ "prompt": [{ "type": "text", "text": guess.text }] });
            // ACP has no place for these. A client that does not know them shows the text.
            if guess.about.is_some() || guess.advised {
                let more = json!({ "about": guess.about, "advised": guess.advised });
                told["_meta"] = json!({ "reply": more });
            }
            told
        });
        let update = json!({ "sessionUpdate": "prompt_suggestions_update",
            "suggestions": all.collect::<Vec<_>>() });
        client.update(&self.id, update);
    }

    /// The guess that the client shows is over.
    pub fn take_back(&self, client: &dyn Client) {
        if std::mem::take(&mut *self.guessed.lock().unwrap()) {
            self.tell_guesses(client, &[]);
        }
    }

    /// Sends a conversation, and counts what it costs. If the connection is lost on the way, what
    /// had come is left, and all is asked again: ACP cannot take back what was shown, so it is
    /// told.
    #[allow(clippy::too_many_arguments)]
    async fn request(
        &self,
        state: &mut State,
        model: &Model,
        tools: &Value,
        conversation: Vec<Value>,
        show: bool,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> (Answer, model::Usage, Result<()>) {
        let messages = self.whole(&state.instructions, conversation, model);
        let effort = self.effort(model);
        let request = model::Request {
            http: with.http,
            model,
            effort: effort.as_deref(),
            session: &self.id,
            messages,
            tools,
            used: state.size(),
        };
        let mut again = 0;
        loop {
            let (answer, usage, done) = self.try_request(state, &request, show, with, cancel).await;
            let cut = done.as_ref().is_err_and(|error| error.is::<model::Cut>());
            if !cut || again == AGAIN || cancel.is_cancelled() {
                return (answer, usage, done);
            }
            again += 1;
            let wait = 1 << again;
            if show {
                // Else all that follows would be shown as code.
                let open = answer.text.lines().filter(|line| line.trim().starts_with("```"));
                let end = if open.count() % 2 == 1 { "\n```" } else { "" };
                self.say(
                    with,
                    &format!(
                        "{end}\n\n[Nunc: the connection was cut. The answer is asked again in \
                         {wait} s ({again}/{AGAIN}).]\n\n"
                    ),
                );
            }
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(wait)) => {}
                () = cancel.cancelled() => return (answer, usage, done),
            }
        }
    }

    async fn try_request(
        &self,
        state: &mut State,
        request: &model::Request<'_>,
        show: bool,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> (Answer, model::Usage, Result<()>) {
        let model = request.model;
        let mut answer = Answer::default();
        let start = Instant::now();
        let done = {
            let say = |said: Said| {
                if !show {
                    return;
                }
                let (kind, text) = match said {
                    Said::Text(text) => ("agent_message_chunk", text),
                    Said::Thought(text) => ("agent_thought_chunk", text),
                };
                let content = json!({ "type": "text", "text": text });
                with.client.update(&self.id, json!({ "sessionUpdate": kind, "content": content }));
            };
            tokio::select! {
                done = model::ask(request, &mut answer, say) => done,
                () = cancel.cancelled() => Err(anyhow::anyhow!("cancelled")),
            }
        };
        let estimated = answer.usage.is_none();
        // A provider that counts nothing, or an answer that was cut: it was paid all the same.
        let usage = answer.usage.unwrap_or_else(|| model::Usage {
            input: state.size(),
            cached: 0,
            output: context::tokens(&answer.message()),
        });
        let sent = done.is_ok() || answer.began();
        let cost = if sent { model.price.map_or(0.0, |price| price.cost(&usage)) } else { 0.0 };
        state.cost += cost;
        state.journal.write(
            "model",
            json!({ "model": model.id, "effort": request.effort,
                "ms": start.elapsed().as_millis() as u64,
                "input": usage.input, "cached": usage.cached, "output": usage.output,
                "estimated": estimated, "cost": cost, "finish": answer.finish,
                "error": done.as_ref().err().map(|error| format!("{error:#}")) }),
        );
        (answer, usage, done)
    }

    /// Puts a summary in the place of the old messages. Nothing changes if it fails.
    ///
    /// `asked` is what the user wants it to keep, when they asked for it themselves: then nothing
    /// is left whole.
    #[allow(clippy::too_many_arguments)]
    async fn compact(
        &self,
        state: &mut State,
        model: &Model,
        tools: &Value,
        base: u64,
        asked: Option<&str>,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> Result<Summary> {
        let full = with.config.full(model.context);
        let from = context::recent(&state.messages, if asked.is_some() { 0 } else { full / 4 });
        if from == 0 || asked.is_some() && state.messages.len() < 2 {
            return Ok(Summary::Nothing);
        }
        let id = uuid::Uuid::new_v4().to_string();
        let tell = |status: &str, mut more: Value| {
            if with.shows.summaries {
                more["sessionUpdate"] = "compaction_update".into();
                more["compactionId"] = id.clone().into();
                more["status"] = status.into();
                with.client.update(&self.id, more);
            }
        };
        tell("in_progress", json!({}));
        let mut order = context::SUMMARIZE.to_string();
        if let Some(keep) = asked.filter(|keep| !keep.is_empty()) {
            order.push_str(&format!("\n\nThe user wants this to be kept above all: {keep}"));
        }
        let language = with.config.language.trim();
        if !language.is_empty() {
            order.push_str(&format!("\n\nWrite it in this language: {language}."));
        }
        let mut told = state.messages[..from].to_vec();
        told.push(json!({ "role": "user", "content": order }));
        let (answer, _, done) = self.request(state, model, tools, told, false, with, cancel).await;
        let problem = match done {
            Err(error) => Some(format!("{error:#}")),
            Ok(()) if answer.finish == "length" => Some("the summary was cut".into()),
            Ok(()) if answer.text.trim().is_empty() => Some("the model wrote nothing".into()),
            Ok(()) => None,
        };
        if let Some(problem) = problem {
            match cancel.is_cancelled() {
                true => tell("cancelled", json!({})),
                false => tell("failed", json!({ "error": problem })),
            }
            state.journal.write("problem", json!({ "problem": problem }));
            return Ok(Summary::Failed(problem));
        }
        let text = answer.text.trim();
        let kept = state.messages.split_off(from);
        let mut requests = journal::requests(&self.folder);
        let whole = kept.iter().filter(|message| journal::is_own(message)).count();
        requests.truncate(requests.len().saturating_sub(whole));
        let history = match journal::tell(&self.folder) {
            Ok(history) => Some(history),
            Err(error) => {
                eprintln!("history: {error:#}");
                None
            }
        };
        let summary = context::summary(text, &requests, full / 5, history.as_deref());
        state.journal.write(
            "compacted",
            json!({ "id": id, "from": from, "message": summary, "summary": text,
                "history": history }),
        );
        state.messages = std::iter::once(summary).chain(kept).collect();
        state.counted = (base, 0);
        state.before = None;
        // The model no longer has the files before it.
        state.read.clear();
        tell("completed", json!({ "summary": [{ "type": "text", "text": text }] }));
        if !with.shows.summaries {
            self.say(with, "\n\n[Nunc: the old part of the conversation was summarized.]\n\n");
        }
        Ok(Summary::Done)
    }

    /// None when no check is set for these folders.
    async fn watch(&self, config: &Config) -> Result<Option<Watch>> {
        if self.helper {
            return Ok(None);
        }
        let checks = config.checks.iter().filter_map(|(folder, command)| {
            let folder = files::real(folder, Path::new("C:/")).ok()?;
            self.roots.contains(&folder).then(|| (folder, command.clone()))
        });
        let mut watch = Watch { checks: checks.collect(), state: 0, failures: 0 };
        if watch.checks.is_empty() {
            return Ok(None);
        }
        watch.state = watch.look().await?;
        Ok(Some(watch))
    }

    /// Runs the checks if files changed since the last time. Gives what the model must repair.
    async fn check(
        &self,
        state: &mut State,
        watch: &mut Watch,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> Result<Option<String>> {
        if watch.look().await? == watch.state {
            return Ok(None);
        }
        let longest = Duration::from_secs(with.config.check_seconds);
        let mut problem = None;
        for (folder, command) in &watch.checks {
            let shown = uuid::Uuid::new_v4().to_string();
            let update = |kind: &str, mut fields: Value| {
                fields["sessionUpdate"] = kind.into();
                fields["toolCallId"] = shown.clone().into();
                with.client.update(&self.id, fields);
            };
            let content = |text: &str| json!([{ "type": "content", "content": { "type": "text", "text": text } }]);
            update(
                "tool_call",
                json!({ "title": format!("Check: {command}"), "kind": "execute",
                    "status": "in_progress", "rawInput": { "command": command } }),
            );
            let start = Instant::now();
            let show = |text: String| {
                update("tool_call_update", json!({ "content": content(&text) }));
            };
            let report = self.shells.run_apart(command, folder, longest, cancel, show).await;
            let (text, passed) = match report {
                Ok(report) => (report.text, report.code == Some(0)),
                Err(error) => (format!("Error: {error:#}"), false),
            };
            let status = if passed { "completed" } else { "failed" };
            update("tool_call_update", json!({ "status": status, "content": content(&text) }));
            state.journal.write(
                "check",
                json!({ "command": command, "passed": passed,
                    "ms": start.elapsed().as_millis() as u64 }),
            );
            if cancel.is_cancelled() {
                return Ok(None);
            }
            if !passed {
                problem = Some(format!(
                    "{}: the check of the project fails]\n$ {command}\n{text}\n\nRepair the cause, \
                     not the check. If it is not due to your changes, or you cannot, say so.",
                    context::OURS
                ));
                break;
            }
        }
        *self.checked.lock().unwrap() = Some(problem.is_none());
        watch.failures += usize::from(problem.is_some());
        // A check can write files too.
        watch.state = watch.look().await?;
        Ok(problem)
    }

    /// Sends helpers, all at the same time. Boxed, because a helper is a session too.
    fn delegate<'a>(
        &'a self,
        tasks: &'a [String],
        model: &'a Model,
        with: &'a Tools<'a>,
        cancel: &'a CancellationToken,
        show: &'a (dyn Fn(String) + Send + Sync),
    ) -> BoxFuture<'a, Vec<Report>> {
        Box::pin(async move {
            let config = with.config;
            let first = |task: &str| -> String {
                task.lines().next().unwrap_or_default().chars().take(80).collect()
            };
            let at = Mutex::new(vec!["waits".to_string(); tasks.len()]);
            let tell = |place: usize, what: String| {
                // The client then shows each one apart.
                if with.shows.helpers {
                    return;
                }
                let mut at = at.lock().unwrap();
                at[place] = what;
                let lines = at.iter().zip(tasks).enumerate();
                let lines = lines.map(|(place, (what, task))| {
                    format!("{}. {}\n   {what}", place + 1, first(task))
                });
                show(lines.collect::<Vec<_>>().join("\n"));
            };
            let seats = tokio::sync::Semaphore::new(tools::HELPERS);
            let work = tasks.iter().enumerate().map(|(place, task)| {
                let (config, tell, seats, first) = (config, &tell, &seats, &first);
                async move {
                    let _seat = seats.acquire().await;
                    let helper = match self.helper(model) {
                        Ok(helper) => helper,
                        Err(error) => {
                            let text = format!("Error: {error:#}");
                            return Report { text, failed: true, cost: 0.0, line: Value::Null };
                        }
                    };
                    let id = helper.id.clone();
                    // It can be stopped alone.
                    let stop = cancel.child_token();
                    self.helpers.lock().unwrap().insert(id.clone(), stop.clone());
                    let announce = |fields: Value| {
                        if with.shows.helpers {
                            let mut update = fields;
                            update["sessionUpdate"] = "subagent_update".into();
                            update["sessionId"] = id.clone().into();
                            with.client.update(&self.id, update);
                        }
                    };
                    let title = first(task);
                    announce(json!({ "title": title, "capabilities": { "cancel": {} },
                        "state": { "state": "running" } }));
                    let done = {
                        let client = with.shows.helpers.then_some(with.client);
                        let client = Watcher { place, show: tell, client };
                        let (http, models) = (with.http, with.models);
                        let shows = Shows::default();
                        let with = Tools { client: &client, http, config, models, shows };
                        helper.turn(Prompt::plain(task), &with, &stop).await
                    };
                    self.helpers.lock().unwrap().remove(&id);
                    let (text, cost) = helper.outcome().await;
                    tell(place, "done".into());
                    let state = match &done {
                        Ok(why) => json!({ "state": "idle", "stopReason": why }),
                        Err(error) => json!({ "state": "idle", "stopReason": "error",
                            "error": { "code": -32603, "message": format!("{error:#}") } }),
                    };
                    announce(json!({ "capabilities": {}, "state": state }));
                    let line = json!({ "id": id, "title": title, "state": state });
                    let (text, failed) = match done {
                        Ok("end_turn") => (text, false),
                        Ok("cancelled") => {
                            (format!("{text}\n[the user stopped this helper]"), true)
                        }
                        Ok(why) => (format!("{text}\n[not finished: {why}]"), true),
                        Err(error) => (format!("Error: {error:#}"), true),
                    };
                    Report { text, failed, cost, line }
                }
            });
            futures_util::future::join_all(work).await
        })
    }

    /// The model of helpers, and what to say when it is not there.
    async fn for_helpers<'a>(
        &self,
        model: &'a Model,
        with: &Tools<'a>,
        cancel: &CancellationToken,
    ) -> Result<(&'a Model, &'static str)> {
        let wanted = with.config.delegate_model.as_ref();
        let found = with.models.iter().find(|model| Some(&model.id) == wanted);
        let missing = wanted.is_some() && found.is_none();
        let model = found.unwrap_or(model);
        // Asked here: a helper has nobody to ask.
        self.trust(model, with, cancel).await?;
        let note = "[The model of `delegate_model` is not offered: yours was used.]\n\n";
        Ok((model, if missing { note } else { "" }))
    }

    /// One call of the model, from the check to the words it gets back.
    async fn call(
        &self,
        state: &mut State,
        call: &Call,
        model: &Model,
        servers: &Connected,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> Result<Given> {
        state.calls += 1;
        // Those of the model can come twice in a conversation.
        let shown = format!("{}-{}", &uuid::Uuid::new_v4().simple().to_string()[..8], state.calls);
        let start = Instant::now();
        // Some models give nothing when a tool needs nothing.
        let given = if call.arguments.trim().is_empty() { "{}" } else { &call.arguments };
        let mut arguments: Result<Value> = serde_json::from_str(given)
            .map_err(|error| Misuse(format!("the arguments are not valid JSON: {error}")).into());
        let remote = servers.tools.iter().find(|tool| tool.name == call.name);
        if let (Ok(arguments), Some(tool)) = (&mut arguments, remote) {
            mcp::fit(arguments, &tool.schema, &tool.schema);
        }
        let raw = arguments.as_ref().cloned().unwrap_or(Value::Null);
        if call.name == "update_plan" && !self.helper {
            return Ok(match arguments.and_then(|arguments| talk::plan(&arguments)) {
                Ok(entries) => {
                    self.show_plan(with.client, with.shows, &entries);
                    state.journal.write("plan", json!({ "entries": entries }));
                    "Shown.".into()
                }
                Err(error) => format!("Error: {error:#}"),
            }
            .into());
        }
        // Looked for in the conversation: a summary, or a cut of old results, takes it away.
        if let Some(guide) = remote.and_then(|tool| tool.guide.as_ref())
            && !state.messages.iter().any(|it| it["content"].as_str() == Some(&**guide))
        {
            state.journal.write("tool", json!({ "name": call.name, "explained": true }));
            return Ok(guide.clone().into());
        }
        let mode = self.choices.lock().unwrap().mode;
        let desk = Desk {
            roots: &self.roots,
            shells: &self.shells,
            mode,
            read: &state.read,
            remote: &servers.tools,
            helper: self.helper,
            own: &self.folder,
            settings: &self.settings,
        };
        // Models also call what they were not offered, from what they saw before.
        let off = call.name == "delegate" && !with.config.delegate
            || call.name == "ask_user" && !with.shows.forms;
        let plan = match off {
            true => Err(anyhow::anyhow!("there is no tool named {}", call.name)),
            false => arguments.and_then(|arguments| desk.plan(&call.name, &arguments)),
        };
        let update = |fields: Value| with.client.update(&self.id, fields);
        let content = |text: &str| json!([{ "type": "content", "content": { "type": "text", "text": text } }]);
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                if error.is::<Misuse>() {
                    state.misused += 1;
                    self.tell_misuse(state, model, with);
                }
                let said = format!("Error: {error:#}");
                update(json!({ "sessionUpdate": "tool_call", "toolCallId": shown,
                    "title": call.name, "kind": tools::kind(&call.name), "status": "failed", "rawInput": raw,
                    "content": content(&said) }));
                state.journal.write("tool", json!({ "name": call.name, "refused": said }));
                return Ok(said.into());
            }
        };
        let mut told = json!({ "toolCallId": shown, "title": plan.title, "kind": plan.kind,
            "status": "pending", "rawInput": raw, "locations": plan.locations });
        if let Some(diff) = &plan.diff {
            told["content"] = json!([diff]);
        }
        let mut first = told.clone();
        first["sessionUpdate"] = "tool_call".into();
        update(first);

        let known = plan.always.as_ref().is_some_and(|always| state.allowed.contains(always));
        let decision = if !plan.ask {
            "free"
        } else if known {
            "allowed before"
        } else if mode == Mode::Auto
            && let Some(decision) =
                self.passes(state, &plan, &raw, &mut told, model, with, cancel).await
        {
            decision
        } else if cancel.is_cancelled() {
            update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": shown,
                "status": "failed" }));
            return Ok("Not done: the user stopped the work.".to_string().into());
        } else {
            match self.permission(&plan, told, with, cancel).await? {
                Some("always") => {
                    state.allowed.extend(plan.always.clone());
                    "allowed for the session"
                }
                Some("once") => "allowed",
                _ => {
                    state.refused.push(plan.title.chars().take(500).collect());
                    update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": shown,
                        "status": "failed" }));
                    state.journal.write(
                        "tool",
                        json!({ "name": call.name, "title": plan.title, "decision": "refused",
                            "locations": plan.locations }),
                    );
                    return Ok("Not done: the user refused.".to_string().into());
                }
            }
        };
        update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": shown,
            "status": "in_progress" }));
        let is_edit = plan.diff.is_some();
        let show = |text: String| {
            update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": shown,
                "content": content(&text) }));
        };
        let done = match plan.action {
            Action::Delegate { tasks } => match self.for_helpers(model, with, cancel).await {
                Ok((model, note)) => {
                    let reports = self.delegate(&tasks, model, with, cancel, &show).await;
                    self.count_helpers(state, &reports);
                    let texts = reports.iter().enumerate().map(|(place, report)| {
                        let text = &report.text;
                        let text = crate::shell::shorten(text, 8_000, 4_000, "ask again for less");
                        format!("## Helper {}\n{text}", place + 1)
                    });
                    Ok(Outcome {
                        text: format!("{note}{}", texts.collect::<Vec<_>>().join("\n\n")),
                        failed: reports.iter().all(|report| report.failed),
                        known: None,
                        images: Vec::new(),
                    })
                }
                Err(error) => Err(error),
            },
            Action::Ask { questions } => {
                let form = talk::form(&self.id, &shown, &questions, with.shows.words);
                let answer = tokio::select! {
                    answer = with.client.form(form) => answer,
                    () = cancel.cancelled() => Ok(Value::Null),
                };
                answer.map(|answer| Outcome {
                    text: talk::answers(&questions, &answer),
                    failed: false,
                    known: None,
                    images: Vec::new(),
                })
            }
            action => tools::act(action, &self.shells, cancel, show).await,
        };
        let (mut text, mut images, failed) = match done {
            Ok(outcome) => {
                state.read.extend(outcome.known);
                (outcome.text, outcome.images, outcome.failed)
            }
            Err(error) => (format!("Error: {error:#}"), Vec::new(), true),
        };
        let mut end = json!({ "sessionUpdate": "tool_call_update", "toolCallId": shown,
            "status": if failed { "failed" } else { "completed" } });
        // A change already shows its lines.
        if !is_edit || failed {
            end["content"] = content(&text);
            if let Value::Array(shown) = &mut end["content"] {
                let blocks = images.iter().map(|image| media::block(image));
                shown.extend(blocks.map(|it| json!({ "type": "content", "content": it })));
            }
        }
        update(end);
        state.journal.write(
            "tool",
            json!({ "name": call.name, "title": plan.title, "decision": decision,
                "locations": plan.locations,
                "failed": failed, "ms": start.elapsed().as_millis() as u64 }),
        );
        if !images.is_empty() && !model.sees {
            images.clear();
            text.push_str("\n[You do not see images: say so if it matters.]");
        }
        Ok(Given { text, images })
    }

    /// Asks before a key goes to an address that only the catalog tells.
    async fn trust(
        &self,
        model: &Model,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let Some(doubt) = model.provider.doubt.as_ref().filter(|doubt| !doubt.settled()) else {
            return Ok(());
        };
        let (key, address) = (&doubt.key, &doubt.address);
        let id = format!("{ADDRESS}{}", uuid::Uuid::new_v4().simple());
        let words = with.shows.words;
        let title = words::fill(words.send_key, "key", key);
        let title = words::fill(&title, "address", address);
        let why = match &doubt.before {
            Some(before) => words::fill(words.address_changed, "before", before),
            None => words.address_is_new.into(),
        };
        let call = json!({ "toolCallId": id, "kind": "fetch", "status": "pending",
            "title": title,
            "content": [{ "type": "content", "content": { "type": "text", "text": why } }],
            "rawInput": { "provider": model.provider.name, "address": address, "why": why } });
        let mut first = call.clone();
        first["sessionUpdate"] = "tool_call".into();
        with.client.update(&self.id, first);
        let options = json!([
            { "optionId": "once", "name": words.allow_address, "kind": "allow_always" },
            { "optionId": "no", "name": words.reject, "kind": "reject_once" }]);
        let question = json!({ "sessionId": self.id, "toolCall": call, "options": options });
        let answer = tokio::select! {
            answer = with.client.permission(question) => answer?,
            () = cancel.cancelled() => Value::Null,
        };
        let agreed = answer["outcome"]["optionId"] == "once";
        let status = if agreed { "completed" } else { "failed" };
        with.client.update(
            &self.id,
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": status }),
        );
        anyhow::ensure!(agreed, "the key was not sent to {address}: you did not agree to it");
        doubt.settle()
    }

    /// In the mode auto: how the action was allowed, or None when the user has to say. Then the
    /// reason is added to what they are shown.
    #[allow(clippy::too_many_arguments)]
    async fn passes(
        &self,
        state: &mut State,
        plan: &Plan,
        raw: &Value,
        told: &mut Value,
        model: &Model,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> Option<&'static str> {
        let root = &self.roots[0];
        let is_key = |path: &Path| files::is_secret(path) || path.starts_with(&self.settings);
        let first = match &plan.action {
            Action::Run { kind, command, .. } => guard::first(command, *kind, root, &self.roots),
            Action::Write { .. } => First::Ask("This file is not one of the project."),
            Action::Read { path, .. } if is_key(path) => {
                First::Ask("This file may have keys or settings of yours.")
            }
            Action::Find { folder, .. } | Action::Search { folder, .. } if is_key(folder) => {
                First::Ask("This folder may have keys or settings of yours.")
            }
            _ => First::Judge,
        };
        let why = match first {
            // Git may show the changes of a file with keys, though the command does not name it.
            First::Pass
                if matches!(&plan.action, Action::Run { command, .. }
                if shows_keys(command, root).await) =>
            {
                "This shows changes of a file where keys usually are.".to_string()
            }
            First::Pass => return Some("only looks"),
            First::Ask(why) => why.to_string(),
            First::Judge => {
                // Where a path of this action begins.
                let mut action = json!({ "what": plan.title, "asked": raw, "folder": root });
                if let Action::Run { kind, command, .. } = &plan.action {
                    action["shell"] = format!("{kind:?}").into();
                    let (scripts, left) = guard::scripts(command, root, &self.roots);
                    action["scripts"] = scripts;
                    if !left.is_empty() {
                        action["scripts_not_shown"] = json!(left);
                    }
                }
                match self.judge(state, action, model, with, cancel).await {
                    Ok(None) => return Some("checked"),
                    Ok(Some(why)) => why,
                    Err(error) => format!("The check did not work: {error:#}"),
                }
            }
        };
        let said = json!({ "type": "content",
            "content": { "type": "text", "text": format!("Nunc asks you: {why}") } });
        match told["content"].as_array_mut() {
            Some(content) => content.push(said),
            None => told["content"] = json!([said]),
        }
        // Where agents usually say why: clients show it beside the question.
        if let Some(input) = told["rawInput"].as_object_mut() {
            input.entry("description").or_insert_with(|| why.into());
        }
        None
    }

    /// Has a model look at an action. None: nothing speaks against it.
    async fn judge(
        &self,
        state: &mut State,
        action: Value,
        model: &Model,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> Result<Option<String>> {
        let model = match &with.config.auto_model {
            Some(wanted) => {
                let found = with.models.iter().find(|model| model.id == *wanted);
                found.with_context(|| format!("the model {wanted} is not offered now"))?
            }
            None => model,
        };
        self.trust(model, with, cancel).await?;
        let title = action["what"].clone();
        let refused = &state.refused[state.refused.len().saturating_sub(10)..];
        let (requests, left_out) = guard::words(journal::said(&self.folder));
        let shown = json!({ "project_folders": self.roots, "refused": refused,
            "requests": requests, "older_requests_left_out": left_out, "action": action });
        let mut order = guard::PROMPT.to_string();
        if !with.config.language.trim().is_empty() {
            order.push_str(&format!("\nThe reason is in {}.", with.config.language.trim()));
        } else {
            order.push_str("\nThe reason is in the language of the user.");
        }
        let messages = vec![
            json!({ "role": "system", "content": order }),
            json!({ "role": "user", "content": shown.to_string() }),
        ];
        let size = context::tokens(&json!(messages));
        // It is a small question: thinking for long would only make the user wait.
        let effort = ["none", "minimal", "low"]
            .into_iter()
            .find(|effort| model.efforts.iter().any(|known| known == effort));
        let session = format!("{}-guard", self.id);
        let request = model::Request {
            http: with.http,
            model,
            effort,
            session: &session,
            messages,
            tools: &json!([]),
            used: size,
        };
        let mut answer = Answer::default();
        let start = Instant::now();
        let done = tokio::select! {
            done = model::ask(&request, &mut answer, |_| ()) => done,
            () = tokio::time::sleep(PATIENCE) => Err(anyhow::anyhow!("no answer in time")),
            () = cancel.cancelled() => Err(anyhow::anyhow!("cancelled")),
        };
        let usage = answer.usage.unwrap_or_else(|| model::Usage {
            input: size,
            cached: 0,
            output: context::tokens(&answer.message()),
        });
        let sent = done.is_ok() || answer.began();
        let cost = if sent { model.price.map_or(0.0, |price| price.cost(&usage)) } else { 0.0 };
        state.cost += cost;
        let verdict = done.map(|()| guard::verdict(&answer.text));
        state.journal.write(
            "guard",
            json!({ "title": title, "model": model.id, "cost": cost,
                "ms": start.elapsed().as_millis() as u64,
                "why": verdict.as_ref().ok(),
                "error": verdict.as_ref().err().map(|error| format!("{error:#}")) }),
        );
        verdict
    }

    /// None if the user refuses, or stops everything.
    async fn permission(
        &self,
        plan: &Plan,
        call: Value,
        with: &Tools<'_>,
        cancel: &CancellationToken,
    ) -> Result<Option<&'static str>> {
        let words = with.shows.words;
        let mut options =
            vec![json!({ "optionId": "once", "name": words.allow, "kind": "allow_once" })];
        if let Some(always) = &plan.always {
            let name = match always.as_str() {
                "edits" => words.allow_edits,
                mcp if mcp.starts_with("mcp ") => words.allow_tool,
                _ => words.allow_command,
            };
            options.push(json!({ "optionId": "always", "name": name, "kind": "allow_always" }));
        }
        options.push(json!({ "optionId": "no", "name": words.reject, "kind": "reject_once" }));
        let question = json!({ "sessionId": self.id, "toolCall": call, "options": options });
        let answer = tokio::select! {
            answer = with.client.permission(question) => answer?,
            () = cancel.cancelled() => return Ok(None),
        };
        let outcome = &answer["outcome"];
        Ok(match (outcome["outcome"].as_str(), outcome["optionId"].as_str()) {
            (Some("selected"), Some("once")) => Some("once"),
            (Some("selected"), Some("always")) if plan.always.is_some() => Some("always"),
            (Some("selected"), _) => None,
            (Some("cancelled"), _) => {
                cancel.cancel();
                None
            }
            _ => bail!("the client gave no answer to a permission"),
        })
    }

    /// The conversation as ACP tells it again.
    pub async fn replay(&self, client: &dyn Client, shows: Shows) {
        // Held, so that nothing is written meanwhile.
        let _state = self.state.lock().await;
        self.tell_again(&self.folder, &self.id, client, shows);
    }

    /// The story of this session or of one of its helpers.
    fn tell_again(&self, folder: &Path, id: &str, client: &dyn Client, shows: Shows) {
        let update = |update: Value| client.update(id, update);
        let mut calls: Vec<Value> = Vec::new();
        let mut done = Value::Null;
        let mut plan = Value::Null;
        let mut first = true;
        for (place, mut line) in journal::story(folder) {
            if journal::is_from_user(&line) {
                let message = format!("m{place}");
                let blocks = match line["prompt"].as_array() {
                    Some(blocks) => prompt::shown(blocks, folder),
                    // Written by an older version.
                    None => {
                        let text = media::text(&line["message"]["content"]);
                        let text = text.split(context::UNFINISHED).next().unwrap_or_default();
                        vec![json!({ "type": "text", "text": text })]
                    }
                };
                for block in blocks {
                    update(json!({ "sessionUpdate": "user_message_chunk", "messageId": message,
                        "content": block }));
                }
                if !std::mem::replace(&mut first, false) && shows.cursors {
                    update(json!({ "sessionUpdate": "cursor_update",
                        "cursorId": journal::cursor(place), "capabilities": { "fork": {} },
                        "anchor": { "type": "user_message", "messageId": message,
                            "position": "before" } }));
                }
                continue;
            }
            let say = |text: &str| {
                if !text.is_empty() {
                    let content = json!({ "type": "text", "text": text });
                    update(json!({ "sessionUpdate": "agent_message_chunk", "content": content }));
                }
            };
            match line["type"].as_str() {
                Some("tool") => done = line,
                Some("plan") => plan = line["entries"].take(),
                Some("answer") => say(line["text"].as_str().unwrap_or_default()),
                Some("compacted") if shows.summaries => {
                    let id = line["id"].as_str().map_or(format!("s{place}"), String::from);
                    let mut told = json!({ "sessionUpdate": "compaction_update",
                        "compactionId": id, "status": "completed" });
                    if let Some(text) = line["summary"].as_str() {
                        told["summary"] = json!([{ "type": "text", "text": text }]);
                    }
                    update(told);
                }
                Some("delegate") if shows.helpers => {
                    for helper in line["helpers"].as_array().into_iter().flatten() {
                        let Some(id) = helper["id"].as_str() else {
                            continue;
                        };
                        update(json!({ "sessionUpdate": "subagent_update", "sessionId": id,
                            "title": helper["title"], "state": helper["state"] }));
                        self.tell_again(
                            &folder.join("helpers").join(id),
                            id,
                            client,
                            shows.inner(),
                        );
                    }
                }
                Some("message") if line["message"]["role"] == "assistant" => {
                    calls = line["message"]["tool_calls"].as_array().cloned().unwrap_or_default();
                    say(line["message"]["content"].as_str().unwrap_or_default());
                }
                Some("message") if line["message"]["role"] == "tool" => {
                    let id = &line["message"]["tool_call_id"];
                    let call = calls.iter().find(|call| call["id"] == *id);
                    // Without a line of its own, the user never saw it.
                    if let (Some(call), false) = (call, done.is_null()) {
                        let text = line["message"]["content"].as_str().unwrap_or_default();
                        update(again(&call["function"], &done, text));
                    }
                    done = Value::Null;
                }
                _ => {}
            }
        }
        if !plan.is_null() {
            self.show_plan(client, shows, &plan);
        }
    }
}

impl Shows {
    /// For the story of a helper: it cannot be copied.
    fn inner(self) -> Self {
        Self { cursors: false, ..self }
    }
}

fn tell_servers(servers: &Connected) -> String {
    let mut lines = Vec::new();
    for name in &servers.names {
        let tools = servers.tools.iter().filter(|tool| tool.server == *name);
        let tools: Vec<_> = tools
            .map(|tool| {
                format!("{}{}", tool.own_name, if tool.free { " (never asked)" } else { "" })
            })
            .collect();
        let list = tools.join(", ");
        lines.push(format!("- **{name}**, {} tools: {list}", tools.len()));
    }
    lines.extend(servers.problems.iter().map(|problem| format!("- Problem: {problem}")));
    if lines.is_empty() {
        lines.push(
            "No server of tools. The client can give some, or `[[mcp]]` in config.toml.".into(),
        );
    }
    lines.join("\n")
}

/// A call that was made, from what the journal has of it.
fn again(function: &Value, done: &Value, result: &str) -> Value {
    let raw = function["arguments"].as_str().unwrap_or_default();
    let raw: Value = serde_json::from_str(raw).unwrap_or_default();
    let name = done["name"].as_str().unwrap_or_default();
    let failed =
        done["failed"] == true || done["decision"] == "refused" || !done["refused"].is_null();
    let title = done["title"].as_str().unwrap_or(name);
    let mut content = json!({ "type": "content", "content": { "type": "text", "text": result } });
    let path = &done["locations"][0]["path"];
    // What a whole file replaced is not known any more.
    if name == "edit_file" && !failed && path.is_string() {
        content = json!({ "type": "diff", "path": path, "oldText": raw["old_text"],
            "newText": raw["new_text"] });
    }
    let mut told = json!({ "sessionUpdate": "tool_call",
        "toolCallId": uuid::Uuid::new_v4().to_string(), "title": title, "kind": tools::kind(name),
        "status": if failed { "failed" } else { "completed" }, "rawInput": raw,
        "content": [content] });
    if done["locations"].is_array() {
        told["locations"] = done["locations"].clone();
    }
    told
}

fn told(call: &Call, result: &str) -> Value {
    json!({ "role": "tool", "tool_call_id": call.id, "content": result })
}
