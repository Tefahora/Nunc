//! The providers and their keys: a list to choose in, for `nunc login` and for `/login`.

use std::{path::PathBuf, sync::mpsc, time::Duration};

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::{
    menu::{Item, Kind, Picker},
    screen::{ACCENT, BOLD, Ink, Line, PLAIN, QUIET, Raw, Screen, line, plain, wide, wrap},
};
use crate::{
    config::{self, Config},
    keys::{self, Keys, Place, Verdict},
    model, ollama,
    providers::{self, FIRST, Problem, Service, base, is_private, look, places, usual_name},
};

const OLLAMA: &str = "@ollama";
const OTHER: &str = "@other";
/// Before the name of a service.
const REMOVE: &str = "@remove ";
const TURN: Duration = Duration::from_millis(100);

type Given = Vec<(String, String)>;

/// A line that the user writes.
struct Field {
    title: String,
    note: String,
    typed: String,
    /// Shown as dots.
    secret: bool,
}

impl Field {
    fn new(title: impl Into<String>, note: impl Into<String>) -> Self {
        Self { title: title.into(), note: note.into(), typed: String::new(), secret: false }
    }

    fn secret(self) -> Self {
        Self { secret: true, ..self }
    }

    fn with(self, typed: String) -> Self {
        Self { typed, ..self }
    }

    fn rows(&self, width: usize) -> (Vec<Line>, (usize, usize)) {
        let mut rows = wrap(&line(BOLD, format!("  {}", plain(&self.title))), width, 2, true);
        if !self.note.is_empty() {
            rows.extend(wrap(&line(QUIET, format!("  {}", plain(&self.note))), width, 2, true));
        }
        let shown = match self.secret {
            true => "•".repeat(self.typed.chars().count()),
            false => plain(&self.typed),
        };
        let mut room = width.saturating_sub(6);
        let end = shown.chars().rev().take_while(|c| {
            let size = wide(c.encode_utf8(&mut [0; 4]));
            let fits = size <= room;
            room = room.saturating_sub(size);
            fits
        });
        let end: Vec<_> = end.collect();
        let end: String = end.into_iter().rev().collect();
        let at = (rows.len(), 4 + wide(&end));
        rows.push(vec![(ACCENT, "  › ".into()), (PLAIN, end)]);
        rows.push(line(QUIET, "  Enter goes on · Esc goes back"));
        (rows, at)
    }
}

enum Step {
    Places(Picker),
    /// Its key is there, or the user described it: what to do with it.
    Known(Place, Picker),
    /// The parts of the address, one by one, then the key.
    Part(Place, Given, Field),
    Refused(Place, Given, Picker),
    Address(Field),
    ServiceKey(Service, Field),
    ServiceModels(Service, Field),
    ServiceName(Service, Field),
    Waits(String),
}

/// What comes from the network, with the number of what asked for it.
enum Heard {
    Ollama(usize),
    Checked(Place, Given, Verdict),
    Listed(Service, Result<usize, Problem>),
}

pub struct Login {
    config: Config,
    home: PathBuf,
    http: reqwest::Client,
    step: Step,
    places: Vec<Place>,
    /// How many models Ollama has here. None: it does not run.
    ollama: Option<usize>,
    /// Leaves after the first provider.
    once: bool,
    turn: u64,
    send: mpsc::Sender<(u64, Heard)>,
    heard: mpsc::Receiver<(u64, Heard)>,
    /// To write above.
    pub said: Vec<(Ink, &'static str, String)>,
    pub changed: bool,
    pub over: bool,
}

impl Login {
    pub fn new(config: Config, home: PathBuf, only: Option<Place>, once: bool) -> Result<Self> {
        let (send, heard) = mpsc::channel();
        let mut login = Self {
            http: model::client()?,
            places: places(&config, &home),
            config,
            home,
            step: Step::Waits(String::new()),
            ollama: None,
            once,
            turn: 0,
            send,
            heard,
            said: Vec::new(),
            changed: false,
            over: false,
        };
        match only {
            Some(place) => login.open(place),
            None => login.list(),
        }
        let (http, config, send) = (login.http.clone(), login.config.clone(), login.send.clone());
        tokio::spawn(async move {
            if let Some((_, list)) = ollama::find(&http, &config).await {
                let count = list["data"].as_array().map_or(0, |all| {
                    let can =
                        |it: &&serde_json::Value| it["capabilities"]["tools"]["supported"] == true;
                    all.iter().filter(can).count()
                });
                let _ = send.send((0, Heard::Ollama(count)));
            }
        });
        Ok(login)
    }

    fn list(&mut self) {
        let keys = Keys::load(&self.home);
        let mut rows = Vec::new();
        for place in &self.places {
            let id = place.ids.first().cloned().unwrap_or_default();
            let free = place.key.is_empty();
            let mut names = std::iter::once(&place.key).chain(&place.others);
            let given = names.find(|name| keys.get(name).is_some());
            let there = free || given.is_some();
            let about = match (there, keys.holds(&place.key)) {
                _ if free => "in config.toml, without a key".into(),
                (true, true) => "its key is kept".into(),
                (true, false) => format!("by the variable {}", given.unwrap_or(&place.key)),
                _ => String::new(),
            };
            let first = FIRST.iter().position(|it| place.ids.iter().any(|id| id == it));
            let rank = match (there, first) {
                (true, _) => 0,
                (_, Some(at)) => 2 + at,
                _ => 100,
            };
            rows.push((rank, Item { name: place.title(), about, value: id, on: there }));
        }
        let about = match self.ollama {
            Some(1) => "on this computer, 1 model".into(),
            Some(count) => format!("on this computer, {count} models"),
            None if !self.looks_for_ollama() => "as config.toml or OLLAMA_HOST says".into(),
            None => "on this computer, not running".into(),
        };
        let there = self.ollama.is_some();
        let ollama = Item { name: "Ollama".into(), about, value: OLLAMA.into(), on: there };
        rows.push((if there { 1 } else { 98 }, ollama));
        let other = Item {
            name: "Another service".into(),
            about: "by its address: LM Studio, vLLM, a gateway...".into(),
            value: OTHER.into(),
            on: false,
        };
        rows.push((99, other));
        rows.sort_by(|(a, one), (b, two)| {
            let by_name = || one.name.to_lowercase().cmp(&two.name.to_lowercase());
            a.cmp(b).then_with(|| if *a == 100 { by_name() } else { std::cmp::Ordering::Equal })
        });
        let items = rows.into_iter().map(|(_, item)| item).collect();
        self.step = Step::Places(Picker::new(Kind::Login, "Providers of models", items));
    }

    fn looks_for_ollama(&self) -> bool {
        ollama::is_looked_for(&self.config)
    }

    /// Whatever is on its way no longer counts.
    fn back(&mut self) {
        self.turn += 1;
        if self.once && self.changed {
            self.over = true;
        } else {
            self.list();
        }
    }

    fn say(&mut self, ink: Ink, mark: &'static str, text: impl Into<String>) {
        self.said.push((ink, mark, text.into()));
    }

    fn choose(&mut self, item: Item) {
        match &*item.value {
            OLLAMA => {
                let text = match self.ollama {
                    None if !self.looks_for_ollama() => {
                        "Nunc does not look for Ollama: config.toml describes a service at its \
                         place, or OLLAMA_HOST names another computer. For that one, add its \
                         address with \"Another service\""
                    }
                    None => {
                        "Ollama does not run on this computer. Start it (https://ollama.com), then \
                         open this list again: there is nothing to set"
                    }
                    Some(0) => {
                        "Ollama runs, but has no model that can use tools. `ollama pull` brings one"
                    }
                    Some(_) => {
                        "Ollama needs no key: its models are in the list of the models. Give them \
                         a context of 64,000 tokens at least, in the settings of Ollama: the usual \
                         one can be too small for an agent"
                    }
                };
                let good = self.ollama.is_some_and(|count| count > 0);
                let (ink, mark) = if good { (Ink::Good, "●") } else { (Ink::Warn, "!") };
                self.say(ink, mark, text);
            }
            OTHER => self.step = Step::Address(Field::new("Address of the service", ADDRESS)),
            id => {
                let mut all = self.places.iter();
                if let Some(place) = all.find(|place| place.ids.iter().any(|it| it == id)) {
                    self.open(place.clone());
                }
            }
        }
    }

    fn open(&mut self, place: Place) {
        let own = self.config.providers.iter().filter(|it| place.ids.contains(&it.id));
        let own: Vec<_> = own.map(|it| (it.id.clone(), it.name.clone())).collect();
        let held = Keys::load(&self.home).holds(&place.key);
        if !held && own.is_empty() {
            return self.ask(place, Vec::new());
        }
        let item = |name: &str, value: &str| Item {
            name: name.into(),
            value: value.into(),
            ..Item::default()
        };
        let mut items = match (held, place.key.is_empty()) {
            (true, _) => vec![item("Change the key", "change"), item("Forget the key", "forget")],
            (_, false) => vec![item("Give a key", "change")],
            (_, true) => Vec::new(),
        };
        items.extend(own.into_iter().map(|(id, name)| Item {
            about: "takes it out of config.toml".into(),
            ..item(&format!("Remove {name}"), &format!("{REMOVE}{id}"))
        }));
        let picker = Picker::new(Kind::Login, place.title(), items);
        self.step = Step::Known(place, picker);
    }

    /// For what is still missing.
    fn ask(&mut self, place: Place, given: Given) {
        let field = match place.parts.get(given.len()) {
            Some(part) => Field::new(
                format!("{}: {part}", place.title()),
                "It is a part of the address of this provider",
            ),
            None => Field::new(format!("Key of {}", place.title()), "Paste it: it shows as dots")
                .secret(),
        };
        self.step = Step::Part(place, given, field);
    }

    fn keep(&mut self, place: &Place, given: &Given, verdict: &Verdict) {
        let kept = given.iter().try_for_each(|(name, value)| keys::keep(&self.home, name, value));
        if let Err(error) = kept {
            self.say(Ink::Bad, "✗", format!("{error:#}"));
            return self.back();
        }
        self.changed = true;
        let (ink, mark) = match verdict {
            Verdict::Accepted => (Ink::Good, "●"),
            _ => (Ink::Warn, "!"),
        };
        self.say(ink, mark, format!("{}: {}", place.title(), keys::told(verdict)));
        self.back();
    }

    fn start(&mut self, what: &str, work: impl Future<Output = Heard> + Send + 'static) {
        self.turn += 1;
        self.step = Step::Waits(what.into());
        let (turn, send) = (self.turn, self.send.clone());
        tokio::spawn(async move {
            let _ = send.send((turn, work.await));
        });
    }

    fn try_key(&mut self, place: Place, given: Given) {
        let trial = keys::trial(&self.config, &self.home, &place, &given);
        let http = self.http.clone();
        self.start("Trying the key", async move {
            let key = given.last().map(|(_, key)| key.clone()).unwrap_or_default();
            let verdict = keys::check(&http, trial.as_ref(), &key).await;
            Heard::Checked(place, given, verdict)
        });
    }

    fn look(&mut self, service: Service) {
        let http = self.http.clone();
        self.start("Asking for its models", async move {
            let (service, found) = look(&http, service).await;
            Heard::Listed(service, found)
        });
    }

    /// Takes what came from the network.
    pub fn listen(&mut self) {
        while let Ok((turn, heard)) = self.heard.try_recv() {
            match heard {
                Heard::Ollama(count) => {
                    self.ollama = Some(count);
                    // Not under the fingers of the user.
                    if let Step::Places(picker) = &self.step
                        && picker.typed.is_empty()
                        && picker.at == 0
                    {
                        self.list();
                    }
                }
                _ if turn != self.turn => {}
                Heard::Checked(place, given, Verdict::Refused(why)) => {
                    let item = |name: &str, value: &str| Item {
                        name: name.into(),
                        value: value.into(),
                        ..Item::default()
                    };
                    let items =
                        vec![item("Give another key", "again"), item("Keep it anyway", "keep")];
                    let title = format!("{}: {why}", place.title());
                    self.step = Step::Refused(place, given, Picker::new(Kind::Login, title, items));
                }
                Heard::Checked(place, given, verdict) => self.keep(&place, &given, &verdict),
                Heard::Listed(service, Ok(count)) => self.name(Service { count, ..service }),
                Heard::Listed(service, Err(Problem::Key)) => {
                    let title = match service.key {
                        Some(_) => "This service refuses this key: give another one",
                        None => "This service wants a key",
                    };
                    let field = Field::new(title, key_note(&service.base)).secret();
                    self.step = Step::ServiceKey(service, field);
                }
                Heard::Listed(service, Err(Problem::NoList(why))) => {
                    let field = Field::new(
                        format!("No list of models: {why}"),
                        "Write the names of its models, between commas, if the address is right",
                    );
                    self.step = Step::ServiceModels(service, field);
                }
            }
        }
    }

    /// The last question about a service, after its key if its list came without one.
    fn name(&mut self, service: Service) {
        if service.key.is_none() && !service.free && !model::is_local(&service.base) {
            let title = "Its models are known. If it wants a key to use them, give it";
            let note = format!("{}. Enter alone: no key", key_note(&service.base));
            let field = Field::new(title, note).secret();
            self.step = Step::ServiceKey(service, field);
            return;
        }
        let title = match service.count {
            0 => "Name of this service".to_string(),
            count => format!("Name of this service: {count} models found"),
        };
        let field = Field::new(title, "As it will be shown").with(usual_name(&service.base));
        self.step = Step::ServiceName(service, field);
    }

    fn save(&mut self, service: Service, name: &str) -> Result<()> {
        let id = providers::save(&self.config, &self.home, &service, name)?;
        self.renew()?;
        self.say(Ink::Good, "●", format!("{name} is added, in config.toml, as `{id}`"));
        Ok(())
    }

    fn remove(&mut self, place: &Place, id: &str) -> Result<()> {
        providers::remove(&self.home, place, id)?;
        self.renew()
    }

    fn renew(&mut self) -> Result<()> {
        self.changed = true;
        self.config = Config::load()?;
        self.places = places(&self.config, &self.home);
        Ok(())
    }

    pub fn key(&mut self, key: KeyEvent) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT);
        if control && key.code == KeyCode::Char('c') {
            self.over = true;
            return;
        }
        if key.code == KeyCode::Esc {
            match &self.step {
                Step::Places(_) => self.over = true,
                _ => self.back(),
            }
            return;
        }
        match &mut self.step {
            Step::Places(picker) | Step::Known(_, picker) | Step::Refused(_, _, picker) => {
                match key.code {
                    KeyCode::Up | KeyCode::BackTab => picker.climb(true),
                    KeyCode::Down | KeyCode::Tab => picker.climb(false),
                    KeyCode::Backspace => picker.erase(),
                    KeyCode::Char(c) if !control => picker.write(c.encode_utf8(&mut [0; 4])),
                    KeyCode::Enter => {
                        if let Some(item) = picker.chosen() {
                            self.enter_choice(item);
                        }
                    }
                    _ => {}
                }
            }
            Step::Part(_, _, field)
            | Step::Address(field)
            | Step::ServiceKey(_, field)
            | Step::ServiceModels(_, field)
            | Step::ServiceName(_, field) => match key.code {
                KeyCode::Backspace => drop(field.typed.pop()),
                KeyCode::Char('u') if control => field.typed.clear(),
                KeyCode::Char(c) if !control && !c.is_control() => field.typed.push(c),
                KeyCode::Enter => self.enter_field(),
                _ => {}
            },
            Step::Waits(_) => {}
        }
    }

    fn enter_choice(&mut self, item: Item) {
        match std::mem::replace(&mut self.step, Step::Waits(String::new())) {
            Step::Places(picker) => {
                self.step = Step::Places(picker);
                self.choose(item);
            }
            Step::Known(place, _) if item.value == "forget" => {
                match keys::forget(&self.home, &place.key) {
                    Ok(()) => {
                        self.changed = true;
                        let variable = Keys::load(&self.home).get(&place.key).is_some();
                        let more = match variable {
                            true => format!(", but the variable {} still gives one", place.key),
                            false => String::new(),
                        };
                        let text = format!("The key of {} is forgotten{more}", place.title());
                        self.say(Ink::Good, "●", text);
                    }
                    Err(error) => self.say(Ink::Bad, "✗", format!("{error:#}")),
                }
                self.back();
            }
            Step::Known(place, _) if item.value.starts_with(REMOVE) => {
                match self.remove(&place, &item.value[REMOVE.len()..]) {
                    Ok(()) => {
                        let name = item.name.trim_start_matches("Remove ");
                        self.say(Ink::Good, "●", format!("{name} is removed"));
                    }
                    Err(error) => self.say(Ink::Bad, "✗", format!("{error:#}")),
                }
                self.back();
            }
            Step::Known(place, _) => self.ask(place, Vec::new()),
            Step::Refused(place, given, _) if item.value == "keep" => {
                let why = "the provider refused it".to_string();
                self.keep(&place, &given, &Verdict::Unknown(why));
            }
            Step::Refused(place, mut given, _) => {
                given.pop();
                self.ask(place, given);
            }
            step => self.step = step,
        }
    }

    fn enter_field(&mut self) {
        let result = match std::mem::replace(&mut self.step, Step::Waits(String::new())) {
            Step::Part(place, mut given, field) => {
                let name = place.parts.get(given.len()).cloned();
                let value = match &name {
                    Some(name) if field.typed.trim().is_empty() => {
                        Err(anyhow::anyhow!("{name} is needed"))
                    }
                    Some(_) => Ok(field.typed.trim().to_string()),
                    None => keys::read(&field.typed),
                };
                match value {
                    Ok(value) => {
                        given.push((name.clone().unwrap_or_else(|| place.key.clone()), value));
                        match name {
                            Some(_) => self.ask(place, given),
                            None => self.try_key(place, given),
                        }
                        Ok(())
                    }
                    Err(error) => {
                        self.ask(place, given);
                        Err(error)
                    }
                }
            }
            Step::Address(field) => match base(&field.typed) {
                Ok(base) => {
                    self.look(Service { base, ..Service::default() });
                    Ok(())
                }
                Err(error) => {
                    self.step = Step::Address(field);
                    Err(error)
                }
            },
            Step::ServiceKey(mut service, field)
                if service.is_known() && field.typed.trim().is_empty() =>
            {
                service.free = true;
                self.name(service);
                Ok(())
            }
            Step::ServiceKey(mut service, field) => match keys::read(&field.typed) {
                // Its list proves nothing: it was given without a key.
                Ok(key) if service.is_known() => {
                    service.key = Some(key);
                    self.name(service);
                    Ok(())
                }
                Ok(key) => {
                    service.key = Some(key);
                    self.look(service);
                    Ok(())
                }
                Err(error) => {
                    self.step = Step::ServiceKey(service, field);
                    Err(error)
                }
            },
            Step::ServiceModels(mut service, field) => {
                let names = field.typed.split(',').map(str::trim).filter(|it| !it.is_empty());
                service.models = names.map(String::from).collect();
                if service.models.is_empty() {
                    self.step = Step::ServiceModels(service, field);
                    Err(anyhow::anyhow!("write one model at least, or go back with Esc"))
                } else {
                    self.name(service);
                    Ok(())
                }
            }
            Step::ServiceName(service, field) => {
                let name = field.typed.trim().to_string();
                if name.is_empty() {
                    self.step = Step::ServiceName(service, field);
                    Err(anyhow::anyhow!("it needs a name"))
                } else {
                    let saved = self.save(service, &name);
                    self.back();
                    saved
                }
            }
            step => {
                self.step = step;
                Ok(())
            }
        };
        if let Err(error) = result {
            self.say(Ink::Bad, "✗", format!("{error:#}"));
        }
    }

    /// The rows, and the place of the cursor in them.
    pub fn rows(&self, most: usize, width: usize) -> (Vec<Line>, (usize, usize)) {
        match &self.step {
            Step::Places(picker) | Step::Known(_, picker) | Step::Refused(_, _, picker) => {
                picker.rows(most, width)
            }
            Step::Part(_, _, field)
            | Step::Address(field)
            | Step::ServiceKey(_, field)
            | Step::ServiceModels(_, field)
            | Step::ServiceName(_, field) => field.rows(width),
            Step::Waits(what) => {
                let rows = vec![line(ACCENT, format!("  {what}…")), line(QUIET, "  Esc goes back")];
                (rows, (0, 0))
            }
        }
    }
}

const ADDRESS: &str = "It must speak as OpenAI does (chat completions). \
                       For example http://localhost:1234/v1";

fn key_note(base: &str) -> &'static str {
    match is_private(base) {
        true => "Paste it: it shows as dots",
        false => "Careful: this address is not encrypted, the key can be read on its way",
    }
}

/// `nunc login` in a terminal. Gives the exit code.
pub fn run(config: Config, home: PathBuf, only: Option<Place>) -> Result<i32> {
    config::example(&home);
    let once = only.is_some();
    let mut login = Login::new(config, home, only, once)?;
    let _raw = Raw::new()?;
    let mut screen = Screen::new(false);
    while !login.over {
        login.listen();
        draw(&mut screen, &mut login);
        if !event::poll(TURN)? {
            continue;
        }
        // A pasted key is many of them.
        while !login.over && event::poll(Duration::ZERO)? {
            match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => login.key(key),
                _ => {}
            }
        }
    }
    let done = notes(&mut login);
    screen.draw(&done, Vec::new(), (0, 0));
    Ok(if login.changed { 0 } else { 1 })
}

fn notes(login: &mut Login) -> Vec<Line> {
    let width = Screen::width();
    let said = std::mem::take(&mut login.said).into_iter();
    let rows = said.flat_map(|(ink, mark, text)| {
        let row = vec![(PLAIN.ink(ink), format!("{mark} ")), (PLAIN, plain(&text))];
        wrap(&row, width, 2, true)
    });
    rows.collect()
}

fn draw(screen: &mut Screen, login: &mut Login) {
    let most = Screen::height().saturating_sub(6).clamp(3, 14);
    let done = notes(login);
    let (rows, at) = login.rows(most, Screen::width());
    screen.draw(&done, rows, at);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_never_shown() {
        let field = Field::new("Key", "").secret().with("sesame".into());
        let rows = format!("{:?}", field.rows(40).0);
        assert!(!rows.contains("sesame") && rows.contains("••••••"), "{rows}");
    }
}
