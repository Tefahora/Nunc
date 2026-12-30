//! The providers of models that the user has: listed, added and removed. For the terminal (`chat/login.rs`)
//! and for a client that shows them itself (`_providers/...` in `acp.rs`).

use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::{
    catalog,
    config::{self, Config, Own, Provider},
    keys::{self, Keys, Place, Verdict},
    model::{self, Model},
    ollama, settings,
};

/// Those that most people look for, in this order, before the others.
pub const FIRST: [&str; 11] = [
    "zen",
    "openrouter",
    "anthropic",
    "openai",
    "google",
    "deepseek",
    "mistral",
    "xai",
    "groq",
    "moonshotai",
    "zai",
];
const LONGEST_LIST: Duration = Duration::from_secs(10);
/// The field of the key: the others have the name of their variable.
const KEY: &str = "key";

/// A service that the catalog does not have.
#[derive(Clone, Default)]
pub struct Service {
    /// Before `/models` and `/chat/completions`.
    pub base: String,
    pub key: Option<String>,
    /// Those that the user wrote, when it gives no list.
    pub models: Vec<String>,
    /// How many it lists.
    pub count: usize,
    /// The user said that it wants no key.
    pub free: bool,
}

impl Service {
    pub fn is_known(&self) -> bool {
        self.count > 0 || !self.models.is_empty()
    }
}

pub enum Problem {
    /// It wants a key, or another one.
    Key,
    NoList(String),
}

/// The variable of its key. No provider of the catalog begins so: its key stays its own.
fn variable(id: &str) -> String {
    format!("NUNC_{}_KEY", id.to_uppercase().replace('-', "_"))
}

/// Those that want a key, and the services of the user that want none.
pub fn places(config: &Config, home: &Path) -> Vec<Place> {
    let free = config.providers.iter().filter(|it| it.key_env.is_none()).map(Place::free);
    free.chain(keys::places(config, home)).collect()
}

/// Whether a key can be sent there without being read on its way.
pub fn is_private(base: &str) -> bool {
    base.starts_with("https://") || model::is_local(base)
}

/// What comes before `/models`, from what the user wrote.
pub fn base(typed: &str) -> Result<String> {
    let typed = typed.trim();
    ensure!(!typed.is_empty(), "the address is missing");
    let whole = match typed.contains("://") {
        true => typed.to_string(),
        // The computers of the house rarely have a certificate.
        false => {
            let host = typed.split(['/', ':']).next().unwrap_or_default();
            let near = host == "localhost" || host.parse::<std::net::Ipv4Addr>().is_ok();
            format!("{}://{typed}", if near { "http" } else { "https" })
        }
    };
    let url = reqwest::Url::parse(&whole).ok().context("this is not an address")?;
    ensure!(
        ["http", "https"].contains(&url.scheme()),
        "the address begins with https:// or http://"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "write the address without the key"
    );
    ensure!(url.query().is_none() && url.fragment().is_none(), "write it without ? nor #");
    let whole = whole.trim_end_matches('/');
    let whole = whole.strip_suffix("/chat/completions").unwrap_or(whole);
    Ok(whole.strip_suffix("/models").unwrap_or(whole).trim_end_matches('/').into())
}

/// Its models. Without a place in the address, `/v1` is the usual one.
pub async fn look(
    http: &reqwest::Client,
    mut service: Service,
) -> (Service, Result<usize, Problem>) {
    let base = service.base.clone();
    let bare = model::origin(&base) == Some(&*base);
    let tried = if bare { vec![format!("{base}/v1"), base] } else { vec![base] };
    let mut first = None;
    for base in tried {
        let mut request = http.get(format!("{base}/models")).timeout(LONGEST_LIST);
        if let Some(key) = &service.key {
            request = request.bearer_auth(key);
        }
        let problem = match request.send().await {
            Ok(answer) if [401, 403].contains(&answer.status().as_u16()) => {
                service.base = base;
                return (service, Err(Problem::Key));
            }
            Ok(answer) if !answer.status().is_success() => {
                format!("it answered {}", answer.status().as_u16())
            }
            Ok(answer) => {
                let list = answer.json::<Value>().await.unwrap_or_default();
                let models = list["data"].as_array().into_iter().flatten();
                let count = models.filter(|it| it["id"].is_string()).count();
                if count > 0 {
                    service.base = base;
                    return (service, Ok(count));
                }
                "it names none".into()
            }
            Err(_) => "it does not answer".into(),
        };
        first.get_or_insert((base, problem));
    }
    let (base, problem) = first.unwrap_or_default();
    service.base = base;
    (service, Err(Problem::NoList(problem)))
}

pub fn usual_name(base: &str) -> String {
    let host = model::origin(base).and_then(|it| it.split("://").nth(1)).unwrap_or_default();
    host.strip_prefix("api.").unwrap_or(host).into()
}

fn free_id(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let letters = name.to_lowercase();
    let letters = letters.split(|c: char| !c.is_ascii_alphanumeric());
    let id = letters.filter(|it| !it.is_empty()).collect::<Vec<_>>().join("-");
    let id = if id.is_empty() { "service".into() } else { id };
    let more = (2..).map(|count| format!("{id}-{count}"));
    std::iter::once(id.clone()).chain(more).find(|id| !taken(id)).unwrap_or(id)
}

/// Writes a service in the settings, and its key in the vault. Gives its id.
pub fn save(config: &Config, home: &Path, service: &Service, name: &str) -> Result<String> {
    let base = &service.base;
    let kept = Keys::load(home);
    let wanted = catalog::wanted(home);
    let told = config.told(home);
    let taken = |id: &str| {
        id == "ollama"
            || told.iter().any(|it| it.id == id || it.key_env.as_ref() == Some(&variable(id)))
            || kept.get(&variable(id)).is_some()
            || wanted.iter().any(|(it, ..)| it == id)
    };
    let id = free_id(name, taken);
    let key_env = variable(&id);
    let listed = service.models.is_empty();
    let own = service.models.iter().map(|id| Own { id: id.clone(), ..Own::default() });
    let provider = Provider {
        id: id.clone(),
        name: name.into(),
        models: if listed { format!("{base}/models") } else { String::new() },
        chat: format!("{base}/chat/completions"),
        key_env: service.key.is_some().then(|| key_env.clone()),
        own: own.collect(),
        ..Provider::default()
    };
    if let Some(key) = &service.key {
        keys::keep(home, &key_env, key)?;
    }
    if let Err(error) = settings::add(home, &provider) {
        if service.key.is_some() {
            let _ = keys::forget(home, &key_env);
        }
        return Err(error);
    }
    Ok(id)
}

/// Takes a service of the user away, with its key, unless another provider uses it.
pub fn remove(home: &Path, place: &Place, id: &str) -> Result<()> {
    settings::remove(home, id)?;
    let used = places(&Config::load()?, home).iter().any(|it| it.key == place.key);
    if !used && Keys::load(home).holds(&place.key) {
        keys::forget(home, &place.key)?;
    }
    Ok(())
}

/// All of them for a client: those that the user has, then those that can be added. Never a key.
pub fn list(config: &Config, home: &Path, models: &[Model]) -> Value {
    let keys = Keys::load(home);
    let count = |ids: &[String]| models.iter().filter(|it| ids.contains(&it.provider.id)).count();
    let all = places(config, home).into_iter().map(|place| {
        let own = config.providers.iter().any(|it| place.ids.contains(&it.id));
        let mut names = std::iter::once(&place.key).chain(&place.others);
        let given = names.find(|name| !name.is_empty() && keys.get(name).is_some());
        let held = keys.holds(&place.key);
        let from = match given {
            _ if place.key.is_empty() => Some("address"),
            Some(_) if held => Some("vault"),
            Some(_) => Some("variable"),
            None => None,
        };
        let mut fields: Vec<_> = place.parts.iter().map(|it| field(it, it, false, true)).collect();
        if !place.key.is_empty() {
            fields.push(field(KEY, "Key", true, true));
        }
        json!({ "id": place.ids.first(), "name": place.title(), "from": from,
            "variable": given.filter(|_| !held), "models": count(&place.ids),
            "common": FIRST.iter().position(|it| place.ids.iter().any(|id| id == it)),
            "removable": own || held, "fields": fields })
    });
    let mut all: Vec<_> = all.collect();
    if ollama::is_looked_for(config) {
        let count = count(&["ollama".into()]);
        all.push(json!({ "id": "ollama", "name": "Ollama", "models": count, "variable": null,
            "from": if count > 0 { Some("local") } else { None },
            "common": FIRST.len(), "removable": false, "fields": [] }));
    }
    let other = [
        field("address", "Address", false, true),
        field(KEY, "Key", true, false),
        field("name", "Name", false, false),
        field("models", "Models", false, false),
    ];
    json!({ "providers": all, "other": other })
}

fn field(id: &str, name: &str, secret: bool, required: bool) -> Value {
    json!({ "id": id, "name": name, "secret": secret, "required": required })
}

/// Gives a key to a provider, or adds a service when there is no `id`. `outcome` is `kept`, or tells what the
/// user must look at. With `anyway`, they did.
pub async fn set(
    config: &Config,
    home: &Path,
    http: &reqwest::Client,
    params: &Value,
) -> Result<Value> {
    let value = |name: &str| params["values"][name].as_str().unwrap_or_default().trim();
    let anyway = params["anyway"] == true;
    let Some(id) = params["id"].as_str() else {
        return add(config, home, http, &value, anyway).await;
    };
    let place = keys::places(config, home).into_iter().find(|it| it.ids.iter().any(|it| it == id));
    let place = place.context("no such provider")?;
    let mut given = Vec::new();
    for part in &place.parts {
        ensure!(!value(part).is_empty(), "{part} is missing");
        given.push((part.clone(), value(part).to_string()));
    }
    let key = keys::read(value(KEY))?;
    given.push((place.key.clone(), key.clone()));
    let verdict = match anyway {
        true => Verdict::Unknown("the provider refused it".into()),
        false => keys::check(http, keys::trial(config, home, &place, &given).as_ref(), &key).await,
    };
    let reason = match verdict {
        Verdict::Refused(why) => return Ok(json!({ "outcome": "refused", "reason": why })),
        Verdict::Unknown(why) => Some(why),
        Verdict::Accepted => None,
    };
    for (name, value) in &given {
        keys::keep(home, name, value)?;
    }
    Ok(json!({ "outcome": "kept", "id": id, "checked": reason.is_none(), "reason": reason }))
}

async fn add<'a>(
    config: &Config,
    home: &Path,
    http: &reqwest::Client,
    value: &impl Fn(&str) -> &'a str,
    anyway: bool,
) -> Result<Value> {
    let models = value("models").split(',').map(str::trim).filter(|it| !it.is_empty());
    let mut service = Service {
        base: base(value("address"))?,
        models: models.map(String::from).collect(),
        ..Service::default()
    };
    if !value(KEY).is_empty() {
        service.key = Some(keys::read(value(KEY))?);
        // Before anything is sent.
        if !is_private(&service.base) && !anyway {
            return Ok(json!({ "outcome": "unprotected" }));
        }
    }
    if service.models.is_empty() {
        let (found, count) = look(http, service).await;
        service = found;
        match count {
            Ok(_) => {}
            Err(Problem::Key) if service.key.is_some() => {
                return Ok(json!({ "outcome": "refused" }));
            }
            Err(Problem::Key) => return Ok(json!({ "outcome": "needs_key" })),
            Err(Problem::NoList(why)) => {
                return Ok(json!({ "outcome": "no_models", "reason": why }));
            }
        }
    }
    let name = match value("name") {
        "" => usual_name(&service.base),
        name => name.chars().filter(|c| !c.is_control()).take(60).collect(),
    };
    let id = save(config, home, &service, &name)?;
    Ok(json!({ "outcome": "kept", "id": id, "checked": service.count > 0, "reason": null }))
}

/// Forgets the key of a provider, and takes away a service that the user described.
pub fn forget(config: &Config, home: &Path, id: &str) -> Result<()> {
    let place = places(config, home).into_iter().find(|it| it.ids.iter().any(|it| it == id));
    let place = place.context("no such provider")?;
    let own: Vec<&config::Provider> =
        config.providers.iter().filter(|it| place.ids.contains(&it.id)).collect();
    for one in &own {
        remove(home, &place, &one.id)?;
    }
    if own.is_empty() {
        ensure!(Keys::load(home).holds(&place.key), "Nunc keeps no key of this provider");
        keys::forget(home, &place.key)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_read_as_people_write_it() {
        let read = |typed: &str| base(typed).ok();
        for typed in [
            "http://localhost:1234/v1",
            "localhost:1234/v1/",
            " http://localhost:1234/v1/models ",
            "http://localhost:1234/v1/chat/completions",
        ] {
            assert_eq!(read(typed).as_deref(), Some("http://localhost:1234/v1"), "{typed}");
        }
        assert_eq!(read("api.example.com/v1").as_deref(), Some("https://api.example.com/v1"));
        assert_eq!(read("192.168.1.5:8000").as_deref(), Some("http://192.168.1.5:8000"));
        for typed in ["", "ftp://x", "https://key@example.com/v1", "https://x.example/v1?key=a"] {
            assert_eq!(read(typed), None, "{typed}");
        }
        assert_eq!(usual_name("https://api.example.com/v1"), "example.com");
    }

    #[test]
    fn a_service_never_takes_the_place_of_another() {
        let taken = |id: &str| ["openai", "lm-studio", "lm-studio-2"].contains(&id);
        assert_eq!(free_id("LM Studio", taken), "lm-studio-3");
        assert_eq!(free_id("Été 1:80", taken), "t-1-80");
        assert_eq!(free_id("日本", taken), "service");
    }
}
