//! The Agent Client Protocol, version 1: JSON-RPC, one message a line, on the standard streams.

use std::{
    collections::HashMap,
    io::{BufRead, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::{
    agent::{Choices, Limits, Session, Shows, Tools},
    catalog,
    client::Client,
    commands,
    config::{self, Config, Provider},
    files,
    journal::{self, Journal, NoPlace, Past},
    keys::{self, Keys, NoKey},
    mcp,
    model::{self, Model},
    ollama,
    prompt::Prompt,
    providers,
    tools::Mode,
    words,
};

const LONGEST_TITLE: usize = 200;
const NO_MODEL: &str = "none";
const USUAL: &str = "default";
/// What a client offers for this one. The value of the file is added when it is another one.
const PARTS: [u64; 5] = [40, 50, 60, 70, 80];
const LANGUAGES: [&str; 11] = [
    "English",
    "Deutsch",
    "español",
    "français",
    "italiano",
    "Nederlands",
    "polski",
    "português",
    "中文",
    "日本語",
    "한국어",
];
/// After a catalog that could not be brought.
const AGAIN: Duration = Duration::from_secs(3600);

/// The other side: what it is told, and what it is asked.
#[derive(Default)]
pub struct Link {
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, oneshot::Sender<Value>>>,
}

impl Link {
    fn send(&self, message: Value) {
        let mut out = std::io::stdout().lock();
        // If nobody listens any more, the end of the input says so.
        let _ = writeln!(out, "{message}").and_then(|()| out.flush());
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next.fetch_add(1, SeqCst);
        let (answer, answered) = oneshot::channel();
        self.waiting.lock().unwrap().insert(id, answer);
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let answer = answered.await.context("the client left")?;
        if !answer["error"].is_null() {
            anyhow::bail!("{method}: {}", answer["error"]["message"]);
        }
        Ok(answer["result"].clone())
    }
}

impl Client for Link {
    fn update(&self, session: &str, update: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": session, "update": update } }));
    }

    fn permission(&self, question: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(self.request("session/request_permission", question))
    }

    fn form(&self, question: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(self.request("elicitation/create", question))
    }
}

/// Held while a session answers a message: it takes one at a time.
struct Busy(Arc<Session>);

impl Busy {
    fn take(session: &Arc<Session>) -> Option<Self> {
        let free = !session.busy.swap(true, SeqCst);
        free.then(|| {
            session.listen(true);
            Self(session.clone())
        })
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.listen(false);
        self.0.busy.store(false, SeqCst);
    }
}

struct Offer {
    /// The names of the keys that it was made with, and the services of the user.
    keys: Vec<String>,
    services: Vec<Provider>,
    models: Arc<Vec<Model>>,
}

struct Server {
    client: Link,
    http: reqwest::Client,
    config: Config,
    home: PathBuf,
    /// None until every provider gave its list.
    models: tokio::sync::Mutex<Option<Offer>>,
    /// When the catalog was last asked for.
    renewed: Mutex<Option<Instant>>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    shows: Mutex<Shows>,
}

/// Settings that cannot be read are told to who asks: a client does not show why a program ends.
fn explain(error: &anyhow::Error) {
    eprintln!("{error:#}");
    for line in std::io::stdin().lock().split(b'\n').map_while(Result::ok) {
        let id = serde_json::from_slice::<Value>(&line).map(|it| it["id"].clone());
        if let Ok(id) = id
            && !id.is_null()
        {
            Link::default().send(json!({ "jsonrpc": "2.0", "id": id,
                "error": { "code": -32603, "message": format!("{error:#}") } }));
        }
    }
}

pub async fn serve(config: Result<Config>, home: PathBuf) -> Result<()> {
    let config = match config {
        Ok(config) => config,
        Err(error) => {
            explain(&error);
            return Ok(());
        }
    };
    config::example(&home);
    let server = Arc::new(Server {
        client: Link::default(),
        http: model::client()?,
        config,
        home,
        models: tokio::sync::Mutex::default(),
        renewed: Mutex::default(),
        sessions: Mutex::default(),
        shows: Mutex::default(),
    });
    let (send, mut lines) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().split(b'\n').map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    while let Some(line) = lines.recv().await {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&line) else {
            server.client.send(json!({ "jsonrpc": "2.0", "id": null,
                "error": { "code": -32700, "message": "not JSON" } }));
            continue;
        };
        server.clone().receive(message);
    }
    // The client left: nothing may stay behind.
    for session in server.sessions.lock().unwrap().values() {
        session.cancel.lock().unwrap().cancel();
        session.shells.stop_all();
    }
    Ok(())
}

impl Server {
    fn receive(self: Arc<Self>, message: Value) {
        let id = message["id"].clone();
        let Some(method) = message["method"].as_str().map(str::to_string) else {
            let waiting =
                id.as_u64().and_then(|id| self.client.waiting.lock().unwrap().remove(&id));
            if let Some(waiting) = waiting {
                let _ = waiting.send(message);
            }
            return;
        };
        let params = message["params"].clone();
        let session = params["sessionId"].as_str().unwrap_or_default();
        let id_of = session;
        let session = self.sessions.lock().unwrap().get(id_of).cloned();
        if method == "session/cancel" {
            if let Some(session) = session {
                session.cancel.lock().unwrap().cancel();
            } else {
                // A helper is known by the one that sent it.
                for session in self.sessions.lock().unwrap().values() {
                    session.stop_helper(id_of);
                }
            }
            return;
        }
        if id.is_null() {
            return;
        }
        // Made here and not in the task: a cancel that follows at once must find it.
        let cancel = CancellationToken::new();
        let mut busy = None;
        if method == "session/prompt"
            && let Some(session) = &session
        {
            busy = Busy::take(session);
            if busy.is_none() {
                self.client.send(json!({ "jsonrpc": "2.0", "id": id, "error":
                    { "code": -32600, "message": "this session is already working" } }));
                return;
            }
            // A guess may still be made for the message before.
            std::mem::replace(&mut *session.cancel.lock().unwrap(), cancel.clone()).cancel();
            session.take_back(&self.client);
        }
        tokio::spawn(async move {
            let asker = session.clone().filter(|_| method == "session/prompt");
            let answer = self.answer(&method, &params, session, cancel.clone()).await;
            let done = answer.as_ref().is_ok_and(|result| result["stopReason"] == "end_turn");
            // Free before the answer: the next message may follow at once.
            drop(busy);
            let mut opened = None;
            if let Ok(result) = &answer
                && ["session/new", "session/load", "session/resume", "session/fork"]
                    .contains(&&*method)
            {
                let id = result["sessionId"].as_str().or(params["sessionId"].as_str());
                opened = id.map(String::from);
            }
            let answer = match answer {
                Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                Err(error) => {
                    let code = match () {
                        () if error.is::<Unknown>() => -32601,
                        () if error.is::<Wrong>() || error.is::<NoPlace>() => -32602,
                        // The client then offers to sign in.
                        () if error.chain().any(|error| error.is::<NoKey>()) => -32000,
                        () => -32603,
                    };
                    eprintln!("{method}: {error:#}");
                    json!({ "jsonrpc": "2.0", "id": id,
                        "error": { "code": code, "message": format!("{error:#}") } })
                }
            };
            self.client.send(answer);
            // Only now does the client know the session.
            if let Some(id) = opened {
                let update = json!({ "sessionUpdate": "available_commands_update",
                    "availableCommands": commands::offered(self.shows().words) });
                self.client.update(&id, update);
            }
            if let Some(session) = asker.filter(|_| done) {
                let config = session.choices().limits.on(&self.config);
                let models = self.models().await;
                session.suggest(&self.tools(&config, &models), &cancel).await;
            }
        });
    }

    /// In the background. The next session has the new list.
    fn renew(self: &Arc<Self>) {
        let mut renewed = self.renewed.lock().unwrap();
        if renewed.is_some_and(|last| last.elapsed() < AGAIN)
            || !catalog::stale(&self.config, &self.home)
        {
            return;
        }
        *renewed = Some(Instant::now());
        let server = self.clone();
        tokio::spawn(async move {
            let address = &server.config.catalog;
            match catalog::refresh(&server.http, address, &server.home).await {
                Ok(()) => *server.models.lock().await = None,
                Err(error) => eprintln!("the list of models was not renewed: {error:#}"),
            }
        });
    }

    async fn models(self: &Arc<Self>) -> Arc<Vec<Model>> {
        self.renew();
        let mut kept = self.models.lock().await;
        // The user may have given one meanwhile.
        let names = Keys::load(&self.home).names();
        let config = self.config();
        if let Some(offer) = &*kept
            && offer.keys == names
            && offer.services == config.providers
        {
            return offer.models.clone();
        }
        let other = kept.is_some();
        let (models, whole) = model::catalog(&self.http, &config, &self.home).await;
        let models = Arc::new(models);
        // One that did not answer is asked again the next time.
        if whole {
            *kept = Some(Offer { keys: names, services: config.providers, models: models.clone() });
        }
        if other {
            self.tell(&models);
        }
        models
    }

    async fn refresh(self: &Arc<Self>) {
        *self.models.lock().await = None;
        let models = self.models().await;
        self.tell(&models);
    }

    /// Ollama may have started, stopped or received a model since the list was made. Asked aside:
    /// a new session does not wait for it.
    fn look_for_ollama(self: &Arc<Self>) {
        let server = self.clone();
        tokio::spawn(async move {
            let config = server.config();
            if config.providers.iter().any(|provider| provider.id == "ollama") {
                return;
            }
            let mut now = match ollama::find(&server.http, &config).await {
                Some((provider, list)) => model::read(&list, &Arc::new(provider)),
                None => Vec::new(),
            };
            now.sort_by(|a, b| a.id.cmp(&b.id));
            let models = server.models().await;
            let mut before: Vec<_> =
                models.iter().filter(|model| model.provider.id == "ollama").collect();
            before.sort_by(|a, b| a.id.cmp(&b.id));
            if !before.iter().map(|it| &it.id).eq(now.iter().map(|it| &it.id)) {
                server.refresh().await;
            }
        });
    }

    fn tell(&self, models: &[Model]) {
        let sessions: Vec<_> = self.sessions.lock().unwrap().values().cloned().collect();
        for session in sessions {
            let options = self.options(&session.choices.lock().unwrap(), models);
            let update =
                json!({ "sessionUpdate": "config_option_update", "configOptions": options });
            self.client.update(&session.id, update);
        }
    }

    /// With the services that the user has now: `nunc login` may have added one.
    fn config(&self) -> Config {
        let now = Config::load().map(|config| config.providers);
        let providers = now.unwrap_or_else(|_| self.config.providers.clone());
        Config { providers, ..self.config.clone() }
    }

    async fn answer(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
        session: Option<Arc<Session>>,
        cancel: CancellationToken,
    ) -> Result<Value> {
        let known = || session.clone().context("unknown session");
        Ok(match method {
            "initialize" => {
                let client = &params["clientCapabilities"];
                // The terminal is in English everywhere: it asks for it.
                let language = params["_meta"]["nunc"]["language"].as_str();
                let words = language.map_or_else(words::of_windows, words::of);
                *self.shows.lock().unwrap() = Shows {
                    switches: client["session"]["configOptions"]["boolean"].is_object(),
                    forms: client["elicitation"]["form"].is_object(),
                    plans: client["plan"].is_object(),
                    summaries: client["session"]["compaction"].is_object(),
                    helpers: client["subagents"].is_object(),
                    cursors: client["session"]["cursors"].is_object(),
                    suggestions: client["session"]["promptSuggestions"].is_object(),
                    words,
                };
                let mut auth = json!({ "status": {} });
                // Those of the environment are not its own to forget.
                if !Keys::load(&self.home).names().is_empty() {
                    auth["logout"] = json!({});
                }
                let mut ways = Vec::new();
                if params["clientCapabilities"]["auth"]["terminal"] == true {
                    ways.push(json!({ "id": "key", "name": words.sign_in, "type": "terminal",
                        "description": "OpenCode, OpenRouter, DeepSeek, Ollama...",
                        "args": ["login"] }));
                }
                json!({
                "protocolVersion": 1,
                "agentInfo": { "name": "nunc", "title": "Nunc",
                    "version": env!("CARGO_PKG_VERSION") },
                "agentCapabilities": {
                    "auth": auth,
                    "loadSession": true,
                    "mcpCapabilities": { "http": true },
                    "promptCapabilities": { "embeddedContext": true, "image": true },
                    "sessionCapabilities": { "resume": {}, "list": {}, "close": {}, "delete": {},
                        "options": {}, "fork": {}, "title": {},
                        "additionalDirectories": {} },
                },
                "authMethods": ways,
                "_meta": { "steering": { "supported": true }, "providers": {} },
                })
            }
            "auth/status" => {
                let config = self.config();
                let local = ollama::find(&self.http, &config).await.is_some();
                keys::status(&config, &self.home, local)
            }
            // For the terminal, after `/login`: a key was replaced, or Ollama started.
            "_nunc/refresh" => {
                self.refresh().await;
                json!({})
            }
            // Not in ACP yet: its `providers/set` replaces an address, and knows neither names nor keys.
            "_providers/list" => {
                let models = self.models().await;
                providers::list(&self.config(), &self.home, &models)
            }
            "_providers/set" => {
                let config = self.config();
                let mut told = providers::set(&config, &self.home, &self.http, params).await?;
                if told["outcome"] == "kept" {
                    self.refresh().await;
                    told["list"] =
                        providers::list(&self.config(), &self.home, &self.models().await);
                }
                told
            }
            "_providers/remove" => {
                let id = params["id"].as_str().unwrap_or_default();
                providers::forget(&self.config(), &self.home, id)?;
                self.refresh().await;
                providers::list(&self.config(), &self.home, &self.models().await)
            }
            // For the terminal: where `session/fork` can go back to.
            "_nunc/turns" => {
                let id = params["sessionId"].as_str().unwrap_or_default();
                json!({ "turns": journal::turns(&journal::folder(&self.home, id)?) })
            }
            "logout" => {
                keys::forget_all(&self.home)?;
                json!({})
            }
            "session/options" => self.state(&self.usual()).await,
            "session/new" => {
                let id = uuid::Uuid::new_v4().to_string();
                let session = self.open(id.clone(), params, Past::default())?;
                self.begin(&session, params).await;
                let mut state = self.state(&session.choices()).await;
                state["sessionId"] = id.into();
                self.look_for_ollama();
                state
            }
            "session/fork" => {
                let from = params["sessionId"].as_str().unwrap_or_default();
                let id = journal::fork(&self.home, from, params["cursorId"].as_str())?;
                let folder = journal::folder(&self.home, &id)?;
                let session = match journal::read(&folder)
                    .and_then(|past| self.open(id.clone(), params, past))
                {
                    Ok(session) => session,
                    Err(error) => {
                        let _ = std::fs::remove_dir_all(folder);
                        return Err(error);
                    }
                };
                self.begin(&session, params).await;
                let mut state = self.state(&session.choices()).await;
                state["sessionId"] = id.into();
                state
            }
            "session/set_title" => {
                let id = params["sessionId"].as_str().unwrap_or_default();
                let folder = journal::folder(&self.home, id)?;
                anyhow::ensure!(folder.is_dir(), "unknown session");
                let title = params["title"].as_str().unwrap_or_default();
                let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
                let title: String = title.chars().take(LONGEST_TITLE).collect();
                if title.is_empty() {
                    return Err(Wrong("the title is empty".into()).into());
                }
                // Not through the session, which may be at work for long.
                Journal::open(&folder)?.write("title", json!({ "title": title }));
                json!({ "title": title })
            }
            "session/resume" | "session/load" => {
                let id = params["sessionId"].as_str().unwrap_or_default().to_string();
                let session = match session {
                    Some(session) => session,
                    None => {
                        let past = journal::read(&journal::folder(&self.home, &id)?)?;
                        self.open(id, params, past)?
                    }
                };
                if method == "session/load" {
                    session.replay(&self.client, self.shows()).await;
                }
                self.begin(&session, params).await;
                let state = self.state(&session.choices()).await;
                let config = session.choices().limits.on(&self.config);
                session.measure(&self.client, &self.models().await, &config);
                state
            }
            // Not in ACP yet, but known to the clients of Claude and Codex.
            "_session/steering" => {
                let session = known()?;
                let prompt = Prompt::read(&params["prompt"], &session.folder);
                anyhow::ensure!(!prompt.is_empty(), "the message is empty");
                if session.steer(prompt) {
                    return Ok(json!({ "outcome": "injected" }));
                }
                let idle = &params["_meta"]["steering"]["idleBehavior"];
                anyhow::ensure!(idle == "promptRequired", "no work to join: use session/prompt");
                json!({ "outcome": "promptRequired", "reason": "noRunningTurn" })
            }
            "session/prompt" => {
                let session = known()?;
                let models = self.models().await;
                if models.is_empty()
                    && keys::status(&self.config(), &self.home, false)["state"] == "unauthenticated"
                {
                    return Err(NoKey("Nunc has no key of a provider of models".into()).into());
                }
                let config = session.choices().limits.on(&self.config);
                let tools = self.tools(&config, &models);
                let prompt = Prompt::read(&params["prompt"], &session.folder);
                json!({ "stopReason": session.turn(prompt, &tools, &cancel).await? })
            }
            "session/set_mode" => {
                let mode = params["modeId"].as_str().and_then(Mode::named);
                known()?.choices.lock().unwrap().mode = mode.context("unknown mode")?;
                json!({})
            }
            "session/set_config_option" => {
                let session = known()?;
                let models = self.models().await;
                let mut choices = session.choices.lock().unwrap();
                choose(&mut choices, &models, &params["configId"], &params["value"])?;
                if choices.limits.suggestions == Some(false) {
                    session.take_back(&self.client);
                }
                json!({ "configOptions": self.options(&choices, &models) })
            }
            "session/list" => self.list(params),
            "session/close" => {
                if let Some(session) = session {
                    self.shut(&session);
                }
                json!({})
            }
            "session/delete" => {
                let id = params["sessionId"].as_str().unwrap_or_default();
                let folder = journal::folder(&self.home, id)?;
                if let Some(session) = session {
                    self.shut(&session);
                }
                if folder.exists() {
                    std::fs::remove_dir_all(folder).context("cannot delete the session")?;
                }
                json!({})
            }
            _ => return Err(Unknown(method.into()).into()),
        })
    }

    fn shut(&self, session: &Session) {
        session.cancel.lock().unwrap().cancel();
        session.shells.stop_all();
        self.sessions.lock().unwrap().remove(&session.id);
    }

    fn open(&self, id: String, params: &Value, past: Past) -> Result<Arc<Session>> {
        let others = params["additionalDirectories"].as_array().into_iter().flatten();
        let roots = std::iter::once(&params["cwd"]).chain(others).map(|folder| {
            let folder = folder.as_str().context("cwd is missing")?;
            let real = files::chosen(folder)?;
            anyhow::ensure!(real.is_dir(), "{folder} is not a folder");
            Ok(real)
        });
        let roots = roots.collect::<Result<_>>()?;
        let mut choices = self.usual();
        choices.model = past.model.clone().or(choices.model);
        choices.effort = past.effort.clone();
        let servers = mcp::given(&params["mcpServers"], &params["_meta"]["nunc"]["allow"]);
        let session =
            Session::new(id.clone(), roots, choices, &self.config, &self.home, past, servers)?;
        let session = Arc::new(session);
        self.sessions.lock().unwrap().insert(id, session.clone());
        Ok(session)
    }

    fn tools<'a>(&'a self, config: &'a Config, models: &'a [Model]) -> Tools<'a> {
        Tools { client: &self.client, http: &self.http, config, models, shows: self.shows() }
    }

    fn shows(&self) -> Shows {
        *self.shows.lock().unwrap()
    }

    fn usual(&self) -> Choices {
        let limits = Limits::default();
        Choices { model: self.config.model.clone(), effort: None, mode: self.config.mode(), limits }
    }

    /// What the client chose before the session began. One that is gone keeps the usual value.
    async fn begin(self: &Arc<Self>, session: &Session, params: &Value) {
        let wanted = params["configOptions"].as_array().into_iter().flatten();
        let mut wanted: Vec<_> = wanted.collect();
        if wanted.is_empty() {
            return;
        }
        let models = self.models().await;
        // The model first: the levels are its own.
        wanted.sort_by_key(|option| option["configId"] != "model");
        let mut choices = session.choices.lock().unwrap();
        for option in wanted {
            if let Err(error) = choose(&mut choices, &models, &option["configId"], &option["value"])
            {
                eprintln!("a choice was left out: {error:#}");
            }
        }
    }

    async fn state(self: &Arc<Self>, choices: &Choices) -> Value {
        let words = self.shows().words;
        let modes = json!({ "currentModeId": choices.mode.name(), "availableModes": [
            { "id": "auto", "name": words.auto,
                "description": words.about_auto },
            { "id": "ask", "name": words.ask,
                "description": words.about_ask },
            { "id": "edits", "name": words.edits,
                "description": words.about_edits },
        ] });
        let options = self.options(choices, &self.models().await);
        json!({ "modes": modes, "configOptions": options })
    }

    fn options(&self, choices: &Choices, models: &[Model]) -> Value {
        let words = self.shows().words;
        let groups = models.chunk_by(|a, b| a.provider.id == b.provider.id).map(|models| {
            let provider = &models[0].provider;
            let models = models.iter().map(|model| {
                let about = format!("{}. {}", model.price_text(words), model.description);
                json!({ "value": model.id, "name": model.name, "description": about.trim() })
            });
            json!({ "group": provider.id, "name": provider.name,
                "options": models.collect::<Vec<_>>() })
        });
        let mut groups: Vec<_> = groups.collect();
        let mut helpers = groups.clone();
        let current = choices.model.as_deref();
        let model = models.iter().find(|model| Some(&*model.id) == current);
        if model.is_none() {
            let word = if models.is_empty() { words.no_key } else { words.choose_model };
            groups.insert(
                0,
                json!({ "group": NO_MODEL, "name": "",
                "options": [{ "value": NO_MODEL, "name": word }] }),
            );
        }
        let mut options = vec![json!({ "id": "model", "name": words.model, "category": "model",
            "type": "select", "currentValue": model.map_or(NO_MODEL, |model| &model.id),
            "options": groups })];
        if let Some(model) = model.filter(|model| !model.efforts.is_empty()) {
            let effort = choices.effort.as_deref().filter(|e| model.efforts.iter().any(|m| m == e));
            let levels = std::iter::once(USUAL).chain(model.efforts.iter().map(String::as_str));
            let word = |it| if it == USUAL { words.usual_effort } else { it };
            let levels: Vec<_> =
                levels.map(|it| json!({ "value": it, "name": word(it) })).collect();
            options
                .push(json!({ "id": "effort", "name": words.effort, "category": "thought_level",
                "type": "select", "currentValue": effort.unwrap_or(USUAL), "options": levels }));
        }
        let config = choices.limits.on(&self.config);
        let set = config.language.trim();
        let mut languages = LANGUAGES.to_vec();
        if !set.is_empty() && !languages.contains(&set) {
            languages.insert(0, set);
        }
        let mut languages: Vec<_> =
            languages.iter().map(|it| json!({ "value": it, "name": it })).collect();
        languages.insert(0, json!({ "value": USUAL, "name": words.same_as_messages }));
        options.push(json!({ "id": "language", "name": words.language,
            "type": "select", "currentValue": if set.is_empty() { USUAL } else { set },
            "options": languages }));
        let mut parts = PARTS.to_vec();
        if !parts.contains(&config.compact_at) {
            parts.push(config.compact_at);
            parts.sort();
        }
        let parts =
            parts.iter().map(|it| json!({ "value": it.to_string(), "name": format!("{it}%") }));
        let limit = config.context_limit;
        options.push(json!({ "id": "compact_at", "name": words.compact_at, "type": "select",
            "description": words::fill(words.about_compact_at, "limit", &limit.to_string()),
            "currentValue": config.compact_at.to_string(), "options": parts.collect::<Vec<_>>() }));
        if self.shows().switches {
            options.push(json!({ "id": "delegate", "name": words.delegate, "type": "boolean",
                "description": words.about_delegate,
                "currentValue": config.delegate }));
            if self.shows().suggestions {
                options.push(
                    json!({ "id": "suggestions", "name": words.suggestions, "type": "boolean",
                    "description": words.about_suggestions,
                    "currentValue": config.suggestions }),
                );
            }
        }
        if config.delegate && !models.is_empty() {
            let chosen = config.delegate_model.as_deref();
            let chosen = chosen.filter(|id| models.iter().any(|model| model.id == *id));
            helpers.insert(
                0,
                json!({ "group": USUAL, "name": "",
                "options": [{ "value": USUAL, "name": words.same_model }] }),
            );
            options.push(json!({ "id": "delegate_model", "name": words.delegate_model,
                "type": "select", "currentValue": chosen.unwrap_or(USUAL), "options": helpers }));
        }
        options.into()
    }

    fn list(&self, params: &Value) -> Value {
        let folders = std::fs::read_dir(self.home.join("sessions")).into_iter().flatten();
        let wanted = params["cwd"].as_str();
        let wanted = wanted.and_then(|cwd| files::chosen(cwd).ok());
        let sessions = folders.filter_map(|folder| {
            let folder = folder.ok()?;
            let past = journal::read(&folder.path()).ok()?;
            // One without a message has nothing to show.
            if past.title.is_empty() || wanted.as_ref().is_some_and(|cwd| *cwd != past.cwd) {
                return None;
            }
            let changed = journal::changed(&folder.path());
            Some((
                changed,
                json!({ "sessionId": folder.file_name().to_str()?, "cwd": past.cwd,
                    "title": past.named.unwrap_or(past.title), "updatedAt": journal::date(changed) }),
            ))
        });
        let mut sessions: Vec<_> = sessions.collect();
        sessions.sort_by_key(|(changed, _)| std::cmp::Reverse(*changed));
        json!({ "sessions": sessions.into_iter().map(|(_, it)| it).collect::<Vec<_>>() })
    }
}

#[derive(Debug)]
struct Unknown(String);

impl std::fmt::Display for Unknown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown method {}", self.0)
    }
}

impl std::error::Error for Unknown {}

/// What was sent cannot be used.
#[derive(Debug)]
struct Wrong(String);

impl std::fmt::Display for Wrong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Wrong {}

fn choose(choices: &mut Choices, models: &[Model], option: &Value, value: &Value) -> Result<()> {
    let switch = match option.as_str() {
        Some("delegate") => Some(&mut choices.limits.delegate),
        Some("suggestions") => Some(&mut choices.limits.suggestions),
        _ => None,
    };
    if let Some(switch) = switch {
        *switch = Some(value.as_bool().context("this one is on or off")?);
        return Ok(());
    }
    let value = value.as_str().context("a choice is a text")?;
    let known = || {
        anyhow::ensure!(models.iter().any(|model| model.id == value), "unknown model {value}");
        Ok(value.to_string())
    };
    match option.as_str() {
        Some("model") if value == NO_MODEL => choices.model = None,
        Some("model") => choices.model = Some(known()?),
        Some("delegate_model") if value == USUAL => {
            choices.limits.delegate_model = Some(String::new());
        }
        Some("delegate_model") => choices.limits.delegate_model = Some(known()?),
        Some("language") if value == USUAL => choices.limits.language = Some(String::new()),
        Some("language") => {
            anyhow::ensure!(crate::config::is_language(value), "not the name of a language");
            choices.limits.language = Some(value.into());
        }
        Some("compact_at") => {
            let part = value.parse().ok().filter(|part| (10..=95).contains(part));
            choices.limits.compact_at = Some(part.context("a part is from 10 to 95")?);
        }
        Some("effort") => choices.effort = (value != USUAL).then(|| value.into()),
        _ => anyhow::bail!("unknown option"),
    }
    Ok(())
}
