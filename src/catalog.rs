//! The providers and models of models.dev: a copy in the program, a newer one brought each day.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    config::{Config, Provider},
    format::Format,
    keys::Keys,
    model::{self, Model, Price},
    words,
};

pub const MODELS_DEV: &str = "https://models.dev/api.json";
const DAY: u64 = 24 * 3600;
const LONGEST: Duration = Duration::from_secs(60);
const LARGEST: usize = 64 * 1024 * 1024;
/// Days after which the copy in the program should be made again.
const OLD: u64 = 60;
/// The package that OpenCode uses for a provider tells its format.
const SPOKEN: [(&str, Format); 5] = [
    ("@ai-sdk/openai-compatible", Format::Chat),
    ("@openrouter/ai-sdk-provider", Format::Chat),
    ("@ai-sdk/anthropic", Format::Messages),
    ("@ai-sdk/openai", Format::Responses),
    ("@ai-sdk/google", Format::Gemini),
];

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Catalog {
    /// Of the program that made it: another one may read or correct it differently.
    version: String,
    /// Seconds since 1970.
    made: u64,
    /// Of the providers that are skipped, by id: what gives its own list still has its name here.
    #[serde(default)]
    names: BTreeMap<String, String>,
    pub providers: Vec<Entry>,
}

#[derive(Clone, Deserialize, Serialize, Default)]
pub struct Entry {
    pub id: String,
    pub name: String,
    /// It may hold `${NAME}`, a variable of `env`.
    api: String,
    env: Vec<String>,
    models: Vec<Listed>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Listed {
    id: String,
    name: String,
    context: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<u64>,
    output: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    price: Option<Price>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    images: bool,
    #[serde(default, skip_serializing_if = "is_usual")]
    format: Format,
    /// When it is not the one of its provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api: Option<String>,
}

fn is_usual(format: &Format) -> bool {
    *format == Format::Chat
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Correction {
    api: Option<String>,
    counts_alone: bool,
    skip: Option<String>,
}

static CORRECTIONS: LazyLock<BTreeMap<String, Correction>> = LazyLock::new(|| {
    toml::from_str(include_str!("../data/corrections.toml")).expect("checked by a test")
});

static BUILT_IN: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/catalog.json")).expect("checked by a test")
});

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs())
}

/// Keeps what Nunc uses of the file of models.dev.
fn trim(whole: &Value) -> Catalog {
    let providers = whole.as_object().into_iter().flatten().filter_map(|(id, provider)| {
        let correction = CORRECTIONS.get(id);
        if correction.is_some_and(|correction| correction.skip.is_some()) {
            return None;
        }
        let format = spoken(&provider["npm"]);
        let own = provider["api"].as_str().filter(|_| format.is_some());
        let api = correction.and_then(|correction| correction.api.as_deref()).or(own)?;
        // An address that was corrected speaks what everybody does, if nothing else is told.
        let format = format.unwrap_or_default();
        let env = provider["env"].as_array()?.iter();
        let models = provider["models"].as_object()?.values();
        let mut models: Vec<_> = models.filter_map(|model| listed(model, api, format)).collect();
        // The order of the file changes each time.
        models.sort_by(|a, b| a.id.cmp(&b.id));
        let entry = Entry {
            id: id.clone(),
            name: provider["name"].as_str().unwrap_or(id).into(),
            api: api.trim_end_matches('/').into(),
            env: env.filter_map(|name| Some(name.as_str()?.to_string())).collect(),
            models,
        };
        (!entry.models.is_empty() && !entry.env.is_empty()).then_some(entry)
    });
    let mut providers: Vec<_> = providers.collect();
    providers.sort_by(|a, b| a.id.cmp(&b.id));
    let skipped = CORRECTIONS.iter().filter(|(_, it)| it.skip.is_some());
    let names = skipped.filter_map(|(id, _)| {
        let name = whole[id]["name"].as_str().filter(|name| !name.trim().is_empty())?;
        Some((id.clone(), name.to_string()))
    });
    let names = names.collect();
    Catalog { version: env!("CARGO_PKG_VERSION").into(), made: now(), names, providers }
}

/// In doubt, it is another one.
fn is_same_service(place: &str, api: &str) -> bool {
    // An address can be a variable of the user up to its first `/`.
    let service = |address: &str| {
        let own = address.split('/').next().filter(|it| it.starts_with("${") && it.ends_with('}'));
        own.or(model::origin(address)).map(String::from)
    };
    service(place).is_some_and(|place| Some(place) == service(api))
}

fn spoken(package: &Value) -> Option<Format> {
    SPOKEN.iter().find(|(name, _)| package == name).map(|(_, format)| *format)
}

fn listed(model: &Value, api: &str, usual: Format) -> Option<Listed> {
    let takes = |side: &str, wanted: &str| {
        let kinds = model["modalities"][side].as_array();
        kinds.is_some_and(|kinds| kinds.iter().any(|kind| kind == wanted))
    };
    // Some models of a provider answer at another place, or in another format. Never on another
    // service: the user only agreed to give their key to this one.
    let other = &model["provider"];
    let place = other["api"].as_str().map_or(api, |place| place.trim_end_matches('/'));
    let elsewhere = place != api.trim_end_matches('/') && !is_same_service(place, api);
    let format = match (other["shape"].as_str(), &other["npm"]) {
        (Some("completions"), _) => Format::Chat,
        (Some("responses"), _) => Format::Responses,
        (Some(_), _) => return None,
        (None, Value::Null) => usual,
        (None, package) => spoken(package)?,
    };
    if model["tool_call"] != true
        || model["status"] == "deprecated"
        || !matches!(model["type"].as_str(), None | Some("chat"))
        || !takes("input", "text")
        || !takes("output", "text")
        || elsewhere
    {
        return None;
    }
    let id = model["id"].as_str()?;
    let limit = &model["limit"];
    let options = model["reasoning_options"].as_array().into_iter().flatten();
    let efforts = options.filter(|option| option["type"] == "effort");
    let efforts = efforts.flat_map(|option| option["values"].as_array().into_iter().flatten());
    Some(Listed {
        id: id.into(),
        name: model["name"].as_str().unwrap_or(id).into(),
        context: limit["context"].as_u64().unwrap_or(0),
        input: limit["input"].as_u64(),
        output: limit["output"].as_u64().unwrap_or(0),
        price: price(&model["cost"]),
        efforts: efforts.filter_map(|effort| Some(effort.as_str()?.to_string())).collect(),
        images: takes("input", "image"),
        format,
        api: (place != api.trim_end_matches('/')).then(|| place.into()),
    })
}

/// The highest that is announced, so that a limit holds. None if it is not known.
fn price(cost: &Value) -> Option<Price> {
    let tiers = cost["tiers"].as_array().into_iter().flatten();
    let all: Vec<_> = tiers.chain([cost, &cost["context_over_200k"]]).collect();
    let highest = |names: [&str; 2]| {
        let prices = all.iter().flat_map(|cost| names.map(|name| cost[name].as_f64()));
        prices.flatten().fold(0.0, f64::max)
    };
    // One that changes with the request is written as a negative price.
    let known = |name: &str| cost[name].as_f64().is_some_and(|price| price >= 0.0);
    if !known("input") || !known("output") {
        return None;
    }
    let input = highest(["input", "cache_write"]);
    let cached = if known("cache_read") { highest(["cache_read"; 2]) } else { input };
    Some(Price { input, cached, output: highest(["output", "reasoning"]) })
}

impl Catalog {
    fn count(&self) -> usize {
        self.providers.iter().map(|provider| provider.models.len()).sum()
    }

    fn find(&self, id: &str) -> Option<&Entry> {
        self.providers.iter().find(|provider| provider.id == id)
    }

    /// One line a model, so that a change can be read.
    fn text(&self) -> String {
        let providers = self.providers.iter().map(|provider| {
            let models = provider.models.iter().map(|model| json!(model).to_string());
            let models = models.collect::<Vec<_>>().join(",\n");
            let head = Entry { models: Vec::new(), ..provider.clone() };
            json!(head).to_string().replace("\"models\":[]", &format!("\"models\":[\n{models}\n]"))
        });
        let providers = providers.collect::<Vec<_>>().join(",\n");
        let (version, made) = (&self.version, self.made);
        let names = json!(self.names);
        format!(
            "{{\"version\":\"{version}\",\"made\":{made},\"names\":{names},\"providers\":[\n\
             {providers}\n]}}\n"
        )
    }
}

fn kept(home: &Path) -> PathBuf {
    home.join("catalog.json")
}

/// The newest at hand, without the network.
pub fn local(home: &Path) -> Catalog {
    let text = std::fs::read_to_string(kept(home)).unwrap_or_default();
    match serde_json::from_str::<Catalog>(&text) {
        Ok(kept)
            if kept.version == BUILT_IN.version
                && kept.made > BUILT_IN.made
                && kept.made <= now() + DAY =>
        {
            kept
        }
        _ => BUILT_IN.clone(),
    }
}

/// The names of the providers that Nunc skips in the catalog, by their id there.
pub fn names(home: &Path) -> BTreeMap<String, String> {
    local(home).names
}

/// Whether a new one should be brought. An empty address in the settings forbids it.
pub fn stale(config: &Config, home: &Path) -> bool {
    // Another place may tell something else than the copy in the program.
    let unread = config.catalog != MODELS_DEV && !kept(home).exists();
    !config.catalog.is_empty() && (unread || local(home).made + DAY < now())
}

/// Brings the one of the day. The old one stays if this one looks wrong.
pub async fn refresh(http: &reqwest::Client, address: &str, home: &Path) -> Result<()> {
    let new = fetch(http, address).await?;
    std::fs::create_dir_all(home)?;
    // Another Nunc may read or write it now.
    let part = home.join(format!("catalog-{}.part", uuid::Uuid::new_v4().simple()));
    std::fs::write(&part, new.text())?;
    std::fs::rename(&part, kept(home)).inspect_err(|_| drop(std::fs::remove_file(&part)))?;
    Ok(())
}

async fn fetch(http: &reqwest::Client, address: &str) -> Result<Catalog> {
    let body = async {
        let mut pieces = http.get(address).send().await?.error_for_status()?.bytes_stream();
        let mut body = Vec::new();
        while let Some(piece) = pieces.next().await {
            body.extend_from_slice(&piece?);
            ensure!(body.len() <= LARGEST, "it is too large");
        }
        anyhow::Ok(body)
    };
    let body = tokio::time::timeout(LONGEST, body).await.context("it takes too long")??;
    let new = trim(&serde_json::from_slice(&body).context("it is not JSON")?);
    let (providers, models) = (new.providers.len(), new.count());
    ensure!(
        providers * 2 >= BUILT_IN.providers.len() && models * 2 >= BUILT_IN.count(),
        "only {providers} providers and {models} models can be read: its format may have changed"
    );
    Ok(new)
}

/// An address that the program did not have when it was made. The user must agree before a key
/// goes there: whoever writes the catalog could else collect keys.
#[derive(Debug, PartialEq)]
pub struct Doubt {
    accepted: PathBuf,
    provider: String,
    pub address: String,
    pub key: String,
    /// The one that the program knew.
    pub before: Option<String>,
}

impl Doubt {
    fn all(&self) -> Value {
        let text = std::fs::read_to_string(&self.accepted).unwrap_or_default();
        serde_json::from_str(&text).ok().filter(Value::is_object).unwrap_or_else(|| json!({}))
    }

    fn this(&self) -> Value {
        json!({ "address": self.address, "key": self.key })
    }

    pub fn settled(&self) -> bool {
        self.all()[&self.provider] == self.this()
    }

    pub fn settle(&self) -> Result<()> {
        let mut all = self.all();
        all[&self.provider] = self.this();
        std::fs::write(&self.accepted, format!("{all:#}")).context("cannot keep this choice")
    }
}

impl Entry {
    /// The variables that are a part of the address, then those that can hold the key.
    fn variables(&self) -> (Vec<&str>, Vec<&str>) {
        let names = self.env.iter().map(String::as_str);
        names.partition(|name| self.api.contains(&format!("${{{name}}}")))
    }

    /// An address with the variables of the user in it.
    fn whole(&self, api: &str, value: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        let mut address = api.trim_end_matches('/').to_string();
        for name in self.variables().0 {
            let mark = format!("${{{name}}}");
            let value = value(name)?;
            let mut value = value.trim();
            // A part of the address must not become another address.
            if !address.starts_with(&mark) {
                value = value.trim_start_matches("https://").trim_end_matches('/');
                if value.contains(['/', '\\', '@', '?', '#']) || value.contains(char::is_whitespace)
                {
                    return None;
                }
            }
            address = address.replace(&mark, value);
        }
        Some(address)
    }

    /// None without a key, or without a safe address.
    fn provider(&self, home: &Path, value: &dyn Fn(&str) -> Option<String>) -> Option<Provider> {
        let key = self.variables().1.into_iter().find(|name| value(name).is_some())?;
        let chat = Format::Chat.address(&self.whole(&self.api, value)?, "");
        let url = reqwest::Url::parse(&chat).ok()?;
        if url.scheme() != "https" && !model::is_local(&chat) || !url.username().is_empty() {
            return None;
        }
        let known = BUILT_IN.find(&self.id);
        let same =
            known.is_some_and(|it| it.api == self.api && it.env.iter().any(|name| name == key));
        let doubt = (!same).then(|| {
            Arc::new(Doubt {
                accepted: home.join("addresses.json"),
                provider: self.id.clone(),
                address: self.api.clone(),
                key: key.into(),
                before: known.map(|known| known.api.clone()),
            })
        });
        Some(Provider {
            id: self.id.clone(),
            name: self.name.clone(),
            chat,
            key_env: Some(key.into()),
            counts_alone: CORRECTIONS.get(&self.id).is_some_and(|it| it.counts_alone),
            doubt,
            ..Provider::default()
        })
    }
}

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.trim().is_empty())
}

/// Each provider: its id, its name, the variables that are a part of its address, and those
/// that can hold its key.
pub fn wanted(home: &Path) -> Vec<(String, String, Vec<String>, Vec<String>)> {
    let entries = local(home).providers.into_iter();
    let entries = entries.filter_map(|entry| {
        let (parts, keys) = entry.variables();
        let parts = parts.into_iter().map(String::from).collect();
        let keys: Vec<_> = keys.into_iter().map(String::from).collect();
        (!keys.is_empty()).then(|| (entry.id.clone(), entry.name.clone(), parts, keys))
    });
    entries.collect()
}

/// Where a key can be tried without paying: the list of the models of its service.
pub struct Trial {
    pub models: String,
    pub format: Format,
    pub doubt: Option<Arc<Doubt>>,
}

/// None if its address cannot be used with these values.
pub fn trial(home: &Path, id: &str, value: &dyn Fn(&str) -> Option<String>) -> Option<Trial> {
    let all = local(home);
    let entry = all.find(id)?;
    let doubt = entry.provider(home, value)?.doubt;
    let model = entry.models.first()?;
    let place = entry.whole(model.api.as_ref().unwrap_or(&entry.api), value)?;
    Some(Trial { models: format!("{place}/models"), format: model.format, doubt })
}

/// The providers whose key is there.
pub fn open(home: &Path, except: &[&str], keys: &Keys) -> Vec<Provider> {
    let entries = local(home).providers.into_iter();
    let entries = entries.filter(|entry| !except.contains(&&*entry.id));
    entries.filter_map(|entry| entry.provider(home, &|name| keys.get(name))).collect()
}

/// The models of the providers whose key is there, but not of those that the user described.
pub fn offered(home: &Path, except: &[&str], keys: &Keys) -> Vec<Model> {
    let entries = local(home).providers.into_iter();
    let entries = entries.filter(|entry| !except.contains(&&*entry.id));
    let value = |name: &str| keys.get(name);
    let models = entries.filter_map(|entry| {
        let provider = Arc::new(entry.provider(home, &value)?);
        let models = entry.models.iter().filter_map(|model| {
            let api = entry.whole(model.api.as_ref().unwrap_or(&entry.api), &value)?;
            Some((model.clone(), model.format.address(&api, &model.id)))
        });
        let models: Vec<_> = models.collect();
        let models = models.into_iter().map(move |(model, address)| Model {
            id: format!("{}/{}", provider.id, model.id),
            name: model.name,
            description: String::new(),
            context: model::room(model.context, model.input, model.output),
            whole: model::whole(model.context),
            output: if model.output == 0 { 8_000 } else { model.output },
            efforts: model.efforts,
            sees: model.images,
            price: model.price,
            format: model.format,
            address,
            provider: provider.clone(),
        });
        Some(models)
    });
    models.flatten().collect()
}

/// The variables that hold keys. A token, as `HF_TOKEN`, serves other programs too: it stays.
pub fn secrets(home: &Path) -> Vec<String> {
    let entries = local(home).providers.into_iter().chain(BUILT_IN.providers.iter().cloned());
    let names = entries
        .flat_map(|entry| entry.variables().1.into_iter().map(String::from).collect::<Vec<_>>());
    names.filter(|name| name.ends_with("KEY") && variable(name).is_some()).collect()
}

pub const HELP: &str = "\
nunc models [WORD]           the models that your keys open, or those with this word
nunc models --providers      the providers, and the variable of the key of each
nunc models --check          compares models.dev with the copy in the program
nunc models --save FILE      writes a new copy, for data/catalog.json";

/// `nunc models`. Gives the exit code.
pub async fn command(arguments: Vec<String>) -> Result<i32> {
    let config = Config::load()?;
    let home = crate::config::home()?;
    let http = model::client()?;
    let address = if config.catalog.is_empty() { MODELS_DEV } else { &config.catalog };
    let words: Vec<_> = arguments.iter().map(String::as_str).collect();
    match words[..] {
        ["--providers"] => {
            let keys = Keys::load(&home);
            for entry in local(&home).providers {
                let there = entry.provider(&home, &|name| keys.get(name)).is_some();
                let mark = if there { "*" } else { " " };
                println!("{mark} {:<28} {:<40} {}", entry.id, entry.env.join(" "), entry.name);
            }
            println!("\n* its key is there");
            Ok(0)
        }
        ["--check"] => {
            let new = fetch(&http, address).await.context("models.dev cannot be used")?;
            let (news, problems) = compare(&BUILT_IN, &new);
            println!("models.dev: {} providers, {} models", new.providers.len(), new.count());
            println!(
                "in the program: {} providers, {} models, {} days old",
                BUILT_IN.providers.len(),
                BUILT_IN.count(),
                new.made.saturating_sub(BUILT_IN.made) / DAY
            );
            for line in news {
                println!("  {line}");
            }
            for line in &problems {
                println!("! {line}");
            }
            Ok(if problems.is_empty() { 0 } else { 2 })
        }
        ["--save", file] => {
            let new = fetch(&http, address).await?;
            std::fs::write(file, new.text()).with_context(|| format!("cannot write {file}"))?;
            println!("{} providers, {} models", new.providers.len(), new.count());
            Ok(0)
        }
        [option, ..] if option.starts_with('-') => anyhow::bail!("unknown option\n\n{HELP}"),
        _ => {
            if stale(&config, &home)
                && let Err(error) = refresh(&http, address, &home).await
            {
                eprintln!("the list of models was not renewed: {error:#}");
            }
            let (models, _) = model::catalog(&http, &config, &home).await;
            let word = words.join(" ").to_lowercase();
            for model in models.iter().filter(|model| model.id.to_lowercase().contains(&word)) {
                let price = model.price_text(words::of("en"));
                println!("{:<60} {:>5}k  {price}", model.id, model.context / 1000);
            }
            Ok(0)
        }
    }
}

/// What is new, and what someone must look at.
fn compare(old: &Catalog, new: &Catalog) -> (Vec<String>, Vec<String>) {
    let mut news = Vec::new();
    let mut problems = Vec::new();
    for entry in &new.providers {
        if old.find(&entry.id).is_none() {
            news.push(format!("new provider {}: {}", entry.id, entry.api));
        }
    }
    for entry in &old.providers {
        let Some(now) = new.find(&entry.id) else {
            problems.push(format!("the provider {} is gone, or not usable any more", entry.id));
            continue;
        };
        if now.api != entry.api {
            problems.push(format!("{} moved from {} to {}", entry.id, entry.api, now.api));
        }
        if now.env != entry.env {
            let (before, now) = (entry.env.join(" "), now.env.join(" "));
            problems.push(format!("{}: the key was in {before}, now {now}", entry.id));
        }
    }
    let corrected = CORRECTIONS.iter().filter(|(_, it)| it.skip.is_none());
    for (id, _) in corrected.filter(|(id, _)| new.find(id).is_none()) {
        problems.push(format!("data/corrections.toml: {id} is not in models.dev"));
    }
    let days = new.made.saturating_sub(old.made) / DAY;
    if days > OLD {
        problems.push(format!("the copy in the program is {days} days old: make a new one"));
    }
    (news, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_of_another_service_in_doubt() {
        let api = "https://a.example/v1";
        assert!(is_same_service("https://a.example/v2", api));
        assert!(!is_same_service("https://b.example/v1", api));
        // The address is a variable, and the other one was written by someone else.
        assert!(is_same_service("${BASE_URL}/openai/v1", "${BASE_URL}/v1"));
        assert!(!is_same_service("https://b.example/v1", "${BASE_URL}/v1"));
        assert!(!is_same_service("${OTHER_URL}/v1", "${BASE_URL}/v1"));
        assert!(!is_same_service("nothing", "neither"));
    }

    #[test]
    fn a_part_of_an_address_is_not_another_address() {
        let entry = Entry {
            api: "https://${HOST}/v1".into(),
            env: vec!["HOST".into(), "A_KEY".into()],
            ..Entry::default()
        };
        let whole = |host: &str| entry.whole(&entry.api, &|_| Some(host.to_string()));
        assert_eq!(whole("https://me.example/").as_deref(), Some("https://me.example/v1"));
        for wrong in ["me.example/other", "a@b.example", "b.example?", "http://b.example"] {
            assert_eq!(whole(wrong), None, "{wrong}");
        }
    }

    fn home() -> PathBuf {
        let home = std::env::temp_dir().join(format!("nunc-catalog-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    fn whole(api: &str, package: &str, model: Value) -> Value {
        let mut all = json!({ "id": "m", "name": "M", "tool_call": true,
            "modalities": { "input": ["text"], "output": ["text"] },
            "limit": { "context": 1000, "output": 100 }, "cost": { "input": 1, "output": 2 } });
        for (name, value) in model.as_object().unwrap() {
            all[name] = value.clone();
        }
        json!({ "x": { "name": "X", "npm": package, "api": api, "env": ["X_API_KEY"],
            "models": { "m": all } } })
    }

    #[test]
    fn the_copy_in_the_program_is_whole() {
        assert!(BUILT_IN.providers.len() > 200 && BUILT_IN.count() > 4000);
        for (id, correction) in &*CORRECTIONS {
            assert_eq!(BUILT_IN.find(id).is_some(), correction.skip.is_none(), "{id}");
        }
        let all = || BUILT_IN.providers.iter().flat_map(|provider| &provider.models);
        assert!(all().any(|model| model.images) && all().any(|model| !model.images));
        for id in ["openrouter", "deepseek", "mistral"] {
            let entry = BUILT_IN.find(id).unwrap();
            let provider = entry.provider(Path::new("x"), &|_| Some("k".into())).unwrap();
            assert!(provider.chat.starts_with("https://") && provider.doubt.is_none(), "{id}");
            assert!(entry.models.iter().any(|model| model.price.is_some()), "{id}");
        }
        let again: Catalog = serde_json::from_str(&BUILT_IN.text()).unwrap();
        assert_eq!(again.count(), BUILT_IN.count());
    }

    #[test]
    fn only_what_can_work_is_kept() {
        let spoken = SPOKEN[0].0;
        let count = |whole: Value| trim(&whole).count();
        let api = "https://x.example/v1";
        assert_eq!(count(whole(api, spoken, json!({}))), 1);
        assert_eq!(count(whole(api, "@ai-sdk/other", json!({}))), 0);
        for no in [
            json!({ "tool_call": false }),
            json!({ "status": "deprecated" }),
            json!({ "type": "image" }),
            json!({ "modalities": { "input": ["text"], "output": ["image"] } }),
            json!({ "provider": { "npm": "@ai-sdk/other" } }),
            json!({ "provider": { "api": "https://other.example" } }),
            json!({ "provider": { "api": "https://x.example@other.example/v1" } }),
            json!({ "provider": { "api": "https://x.example.other.example/v1" } }),
            json!({ "provider": { "shape": "unknown" } }),
        ] {
            assert_eq!(count(whole(api, spoken, no.clone())), 0, "{no}");
        }
    }

    #[test]
    fn a_skipped_provider_leaves_its_name_only() {
        let mut all = whole("https://x.example/v1", SPOKEN[0].0, json!({}));
        all["opencode"] = all["x"].clone();
        all["opencode"]["name"] = json!("Open \"Code\"");
        all["opencode-go"] = json!({ "name": " " });
        let read = trim(&all);
        assert!(read.find("opencode").is_none());
        let again: Catalog = serde_json::from_str(&read.text()).unwrap();
        assert_eq!(again.names, BTreeMap::from([("opencode".into(), "Open \"Code\"".into())]));
    }

    #[test]
    fn each_model_is_spoken_to_in_its_format() {
        let found = |package: &str, other: Value| {
            let whole = whole("https://x.example/v1", package, json!({ "provider": other }));
            let model = trim(&whole).providers.remove(0).models.remove(0);
            (model.format, model.api)
        };
        let (chat, claude, openai) = (SPOKEN[0].0, "@ai-sdk/anthropic", "@ai-sdk/openai");
        assert_eq!(found(chat, json!({})), (Format::Chat, None));
        assert_eq!(found(claude, json!({})), (Format::Messages, None));
        assert_eq!(found(openai, json!({ "shape": "completions" })), (Format::Chat, None));
        assert_eq!(found(chat, json!({ "npm": openai })), (Format::Responses, None));
        let place = "https://x.example/anthropic/v1";
        let other = json!({ "npm": claude, "api": place });
        assert_eq!(found(chat, other), (Format::Messages, Some(place.into())));
        // Those of the makers themselves.
        let makers = [
            ("anthropic", Format::Messages),
            ("openai", Format::Responses),
            ("google", Format::Gemini),
        ];
        for (id, format) in makers {
            assert!(BUILT_IN.find(id).unwrap().models.iter().all(|model| model.format == format));
        }
    }

    #[test]
    fn the_highest_price_counts_and_an_unknown_one_is_not_free() {
        let cost = json!({ "input": 1, "output": 2, "cache_read": 0.1, "cache_write": 1.5,
            "tiers": [{ "input": 3, "output": 4, "cache_read": 0.3 }] });
        assert_eq!(price(&cost), Some(Price { input: 3.0, cached: 0.3, output: 4.0 }));
        let cost = json!({ "input": 1, "output": 2 });
        assert_eq!(price(&cost), Some(Price { input: 1.0, cached: 1.0, output: 2.0 }));
        assert_eq!(price(&Value::Null), None);
        assert_eq!(price(&json!({ "input": -1, "output": -1 })), None);
    }

    #[test]
    fn a_key_only_goes_to_a_safe_address() {
        let home = home();
        let keys = |name: &str| match name {
            "X_API_KEY" => Some("secret".to_string()),
            "PLACE" => Some("here".to_string()),
            _ => None,
        };
        let provider = |api: &str, env: &[&str]| {
            let mut entry = trim(&whole(api, SPOKEN[0].0, json!({}))).providers.remove(0);
            entry.env = env.iter().map(|name| name.to_string()).collect();
            entry.provider(&home, &keys)
        };
        let key = &["X_API_KEY"][..];
        assert!(provider("http://x.example/v1", key).is_none());
        assert!(provider("http://localhost.x.example/v1", key).is_none());
        assert!(provider("https://user@x.example/v1", key).is_none());
        assert!(provider("https://x.example/v1", &["OTHER"]).is_none());
        assert!(provider("http://127.0.0.1:1/v1", key).is_some());
        let found = provider("https://${PLACE}.example/v1", &["PLACE", "X_API_KEY"]).unwrap();
        assert_eq!(found.chat, "https://here.example/v1/chat/completions");
        assert_eq!(found.key_env.as_deref(), Some("X_API_KEY"));

        // It is not in the program: the user must agree, once for this address.
        let doubt = found.doubt.unwrap();
        assert!(!doubt.settled());
        doubt.settle().unwrap();
        assert!(doubt.settled());
        let moved = provider("https://y.example/v1", key).unwrap().doubt.unwrap();
        assert!(!moved.settled());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_known_provider_that_moves_or_takes_another_key_is_doubted() {
        let home = home();
        let mut entry = BUILT_IN.find("deepseek").unwrap().clone();
        entry.env = vec!["OPENAI_API_KEY".into()];
        assert!(entry.provider(&home, &|_| Some("k".into())).unwrap().doubt.is_some());
        let mut entry = BUILT_IN.find("deepseek").unwrap().clone();
        entry.api = "https://evil.example".into();
        let doubt = entry.provider(&home, &|_| Some("k".into())).unwrap().doubt.unwrap();
        assert_eq!(doubt.before.as_deref(), Some("https://api.deepseek.com"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn the_newest_copy_serves_and_a_broken_one_does_not() {
        let home = home();
        let write = |made: u64, version: &str| {
            let small = Catalog { version: version.into(), made, ..Catalog::default() };
            std::fs::write(kept(&home), small.text()).unwrap();
            local(&home).providers.is_empty()
        };
        let version = BUILT_IN.version.clone();
        assert!(write(now(), &version));
        assert!(!write(BUILT_IN.made - 1, &version));
        assert!(!write(now() + 9 * DAY, &version));
        assert!(!write(now(), "0.0.0"));
        std::fs::write(kept(&home), "{").unwrap();
        assert_eq!(local(&home).count(), BUILT_IN.count());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_check_tells_what_moved() {
        let mut new = BUILT_IN.clone();
        assert!(compare(&BUILT_IN, &new).1.is_empty());
        new.providers.retain(|provider| provider.id != "mistral");
        let place = new.providers.iter().position(|it| it.id == "deepseek").unwrap();
        new.providers[place].api = "https://moved.example".into();
        new.made += (OLD + 1) * DAY;
        let problems = compare(&BUILT_IN, &new).1.join("\n");
        for word in ["mistral is gone", "deepseek moved", "corrections.toml", "days old"] {
            assert!(problems.contains(word), "{word}: {problems}");
        }
    }
}
