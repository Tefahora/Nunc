//! The keys of the user: those given to `nunc login`, in the vault that Windows locks with their
//! session, then those of the environment. No key is ever shown, nor written in a file.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use windows_sys::Win32::{
    Foundation::{ERROR_NOT_FOUND, GetLastError},
    Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredEnumerateW,
        CredFree, CredWriteW,
    },
};

use crate::{
    catalog::{self, Trial},
    chat,
    config::{self, Config},
    format::{self, Format},
    model, providers,
};

/// What Windows accepts, in bytes.
const LONGEST: usize = 2560;
const LONGEST_TRIAL: Duration = Duration::from_secs(10);
/// Its list of models is for everybody. This says what a key may spend, and costs nothing.
const OPENROUTER: [&str; 2] =
    ["https://openrouter.ai/api/v1/models", "https://openrouter.ai/api/v1/key"];

pub const HELP: &str = "\
nunc login                   the providers: gives, tries, changes or forgets a key
nunc login PROVIDER          the same for this one; the key is read from the input of a script
nunc logout [PROVIDER]       forgets the key of a provider, or all those it keeps";

/// There is no key, or the provider refuses it: the user has to give one.
#[derive(Debug)]
pub struct NoKey(pub String);

impl std::fmt::Display for NoKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoKey {}

/// Values by the name of their variable. The ones that the user gave to Nunc come first.
#[derive(Default)]
pub struct Keys(BTreeMap<String, String>);

impl Keys {
    pub fn load(home: &Path) -> Self {
        Self(kept(home).unwrap_or_else(|error| {
            eprintln!("the vault of Windows cannot be read: {error:#}");
            BTreeMap::new()
        }))
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let own = || std::env::var(name).ok();
        let value = self.0.get(name).cloned().or_else(own)?;
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_string())
    }

    pub fn holds(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    pub fn names(&self) -> Vec<String> {
        self.0.keys().cloned().collect()
    }
}

/// Windows can lose what one thread writes while another one uses the vault.
fn alone() -> MutexGuard<'static, ()> {
    static USED: Mutex<()> = Mutex::new(());
    USED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Another folder of settings has its own keys, as for another account.
fn prefix(home: &Path) -> String {
    let home = home.to_string_lossy().to_lowercase().replace('/', "\\");
    format!("Nunc {} ", home.trim_end_matches('\\'))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn failure(what: &str) -> anyhow::Error {
    anyhow::Error::new(std::io::Error::last_os_error()).context(what.to_string())
}

fn kept(home: &Path) -> Result<BTreeMap<String, String>> {
    let prefix = prefix(home);
    let filter = wide(&format!("{prefix}*"));
    let (mut count, mut list) = (0, std::ptr::null_mut());
    let _alone = alone();
    // SAFETY: on success, Windows gives `count` pointers to structures that stay until
    // `CredFree`. Each one has a name that ends with 0, and as many bytes as it says.
    unsafe {
        if CredEnumerateW(filter.as_ptr(), 0, &mut count, &mut list) == 0 {
            if GetLastError() == ERROR_NOT_FOUND {
                return Ok(BTreeMap::new());
            }
            return Err(failure("cannot list the keys"));
        }
        let mut found = BTreeMap::new();
        for one in std::slice::from_raw_parts(list, count as usize) {
            let one = &**one;
            let mut length = 0;
            while *one.TargetName.add(length) != 0 {
                length += 1;
            }
            let target = std::slice::from_raw_parts(one.TargetName, length);
            let target = String::from_utf16_lossy(target);
            let bytes = match one.CredentialBlobSize as usize {
                0 => &[][..],
                size => std::slice::from_raw_parts(one.CredentialBlob, size),
            };
            // With a space, it is of a folder whose name only begins as this one.
            if let (Some(name), Ok(value)) = (target.get(prefix.len()..), str::from_utf8(bytes))
                && !name.contains(' ')
            {
                found.insert(name.to_string(), value.to_string());
            }
        }
        CredFree(list.cast());
        Ok(found)
    }
}

pub fn keep(home: &Path, name: &str, value: &str) -> Result<()> {
    ensure!(value.len() <= LONGEST, "it is too long for the vault of Windows");
    let mut target = wide(&format!("{}{name}", prefix(home)));
    let mut bytes = value.as_bytes().to_vec();
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: bytes.len() as u32,
        CredentialBlob: bytes.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    let _alone = alone();
    // SAFETY: the pointers live until the call returns, and Windows only reads them.
    match unsafe { CredWriteW(&credential, 0) } {
        0 => Err(failure("cannot keep the key")),
        _ => Ok(()),
    }
}

pub fn forget(home: &Path, name: &str) -> Result<()> {
    let target = wide(&format!("{}{name}", prefix(home)));
    let _alone = alone();
    // SAFETY: the name lives until the call returns.
    match unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } {
        0 => Err(failure("cannot forget the key")),
        _ => Ok(()),
    }
}

/// Those that Nunc keeps. The ones of the environment are not its own.
pub fn forget_all(home: &Path) -> Result<()> {
    kept(home)?.keys().try_for_each(|name| forget(home, name))
}

/// A provider that wants a key.
#[derive(Clone)]
pub struct Place {
    pub ids: Vec<String>,
    names: Vec<String>,
    /// Variables that are a part of its address.
    pub parts: Vec<String>,
    pub key: String,
    /// Other variables that can hold it.
    pub others: Vec<String>,
}

impl Place {
    /// A service of the user that wants no key.
    pub fn free(provider: &config::Provider) -> Self {
        Self {
            ids: vec![provider.id.clone()],
            names: vec![provider.name.clone()],
            parts: Vec::new(),
            key: String::new(),
            others: Vec::new(),
        }
    }

    pub fn title(&self) -> String {
        self.names.join(", ")
    }

    pub fn is(&self, word: &str) -> bool {
        let mut names = self.ids.iter().chain(&self.names);
        names.any(|name| name.to_lowercase() == word)
    }
}

/// Those of the user and OpenCode, then those of the catalog. One for a key that serves several.
pub fn places(config: &Config, home: &Path) -> Vec<Place> {
    let mut places: Vec<Place> = Vec::new();
    for provider in config.told(home) {
        let Some(key) = provider.key_env else { continue };
        match places.iter_mut().find(|place| place.key == key) {
            Some(place) => {
                place.ids.push(provider.id);
                place.names.push(provider.name);
            }
            None => places.push(Place {
                ids: vec![provider.id],
                names: vec![provider.name],
                parts: Vec::new(),
                key,
                others: Vec::new(),
            }),
        }
    }
    let replaced = |id: &str| config.providers.iter().any(|provider| provider.id == id);
    for (id, name, parts, mut keys) in catalog::wanted(home) {
        if !replaced(&id) {
            let key = keys.remove(0);
            places.push(Place { ids: vec![id], names: vec![name], parts, key, others: keys });
        }
    }
    places
}

/// Where the key of a provider can be tried. `given` holds it, with the parts of the address.
pub fn trial(
    config: &Config,
    home: &Path,
    place: &Place,
    given: &[(String, String)],
) -> Option<Trial> {
    let mut told = config.told(home).into_iter();
    if let Some(told) =
        told.find(|it| it.key_env.as_ref() == Some(&place.key) && place.ids.contains(&it.id))
    {
        let listed = !told.models.is_empty();
        return listed.then_some(Trial { models: told.models, format: told.format, doubt: None });
    }
    let value = |name: &str| given.iter().find(|(it, _)| it == name).map(|(_, it)| it.clone());
    catalog::trial(home, place.ids.first()?, &value)
}

/// What a service says of a key.
#[derive(Debug, PartialEq)]
pub enum Verdict {
    Accepted,
    Refused(String),
    /// Why it cannot be known.
    Unknown(String),
}

/// A key may be good for the models, and not for their list.
fn is_refusal(status: u16, text: &str) -> bool {
    let text = text.to_lowercase();
    match status {
        400 => text.contains("api key"),
        _ => !["scope", "permission", "country", "region"].iter().any(|it| text.contains(it)),
    }
}

/// Asks for the list of models, which is free. It proves something only if the service refuses it
/// to a wrong key.
pub async fn check(http: &reqwest::Client, trial: Option<&Trial>, key: &str) -> Verdict {
    let Some(trial) = trial else {
        return Verdict::Unknown("it has nothing free to try a key with".into());
    };
    if trial.doubt.as_ref().is_some_and(|doubt| !doubt.settled()) {
        return Verdict::Unknown("its address is new, you will be asked before it is used".into());
    }
    let address = if trial.models == OPENROUTER[0] { OPENROUTER[1] } else { &trial.models };
    let ask = async |key: &str| {
        let mut request = http.get(address).timeout(LONGEST_TRIAL);
        if trial.format == Format::Messages {
            request = request.header("anthropic-version", format::VERSION);
        }
        let answer = model::signed(request, trial.format, key).send().await?;
        let status = answer.status();
        // Google and xAI say of a wrong key that the request is wrong.
        let refused = match status.as_u16() {
            400 | 401 | 403 => is_refusal(status.as_u16(), &answer.text().await?),
            _ => false,
        };
        reqwest::Result::Ok((status, refused))
    };
    match ask(key).await {
        Ok((status, true)) => {
            Verdict::Refused(format!("the provider refuses this key ({})", status.as_u16()))
        }
        Ok((status, _)) if status.is_success() => match ask("nunc-wrong-key").await {
            Ok((_, true)) => Verdict::Accepted,
            _ => Verdict::Unknown("this provider only tells with a paid request".into()),
        },
        Ok((status, _)) => Verdict::Unknown(format!("the provider answered {}", status.as_u16())),
        Err(error) if error.is_timeout() || error.is_connect() => {
            Verdict::Unknown("the provider does not answer".into())
        }
        Err(_) => Verdict::Unknown("the answer of the provider cannot be read".into()),
    }
}

/// What the user pasted, or why it cannot be a key.
pub fn read(text: &str) -> Result<String> {
    let key = text.trim().trim_start_matches('\u{feff}');
    ensure!(!key.is_empty(), "no key was given");
    let good = |c: char| !c.is_control() && !c.is_whitespace();
    ensure!(key.chars().all(good), "this is not a key: there is a space or a line in it");
    ensure!(key.len() <= LONGEST, "it is too long for the vault of Windows");
    Ok(key.into())
}

/// The answer to `auth/status`: only names, never a key. `local`: Ollama runs here.
pub fn status(config: &Config, home: &Path, local: bool) -> Value {
    let keys = Keys::load(home);
    let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut told = config.told(home);
    let free = told.iter().any(|provider| provider.key_env.is_none());
    let except: Vec<_> = config.providers.iter().map(|provider| &*provider.id).collect();
    told.extend(catalog::open(home, &except, &keys));
    for provider in told {
        if let Some(key) = provider.key_env.filter(|key| keys.get(key).is_some()) {
            found.entry(key).or_default().push(provider.name);
        }
    }
    let state = match (found.is_empty() && !local, free) {
        (false, _) => "authenticated",
        (true, true) => "not_required",
        (true, false) => "unauthenticated",
    };
    let accounts = found.into_iter().map(|(key, names)| {
        let place = if keys.holds(&key) {
            "Key in the vault of Windows".into()
        } else {
            format!("Variable {key}")
        };
        json!({ "label": names.join(", "), "description": place })
    });
    let local = local.then(|| json!({ "label": "Ollama", "description": "On this computer" }));
    json!({ "state": state, "accounts": accounts.chain(local).collect::<Vec<_>>() })
}

/// From a file or another program: a line for each part of the address, then the key.
async fn give(config: &Config, home: &Path, place: &Place) -> Result<()> {
    let line = || -> Result<String> {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        Ok(line.trim().trim_start_matches('\u{feff}').to_string())
    };
    let mut given = Vec::new();
    for part in &place.parts {
        let value = line()?;
        ensure!(!value.is_empty(), "{part} is needed: it is a part of the address");
        given.push((part.clone(), value));
    }
    let key = read(&line()?)?;
    given.push((place.key.clone(), key.clone()));
    let verdict = check(&model::client()?, trial(config, home, place, &given).as_ref(), &key).await;
    if let Verdict::Refused(why) = &verdict {
        anyhow::bail!("{why}: it was not kept");
    }
    for (name, value) in &given {
        keep(home, name, value)?;
    }
    println!("{}: {}", place.title(), told(&verdict));
    Ok(())
}

/// Of a key that was kept.
pub fn told(verdict: &Verdict) -> String {
    match verdict {
        Verdict::Accepted => "the key works, and is kept in the vault of Windows".into(),
        Verdict::Refused(why) | Verdict::Unknown(why) => {
            format!("the key is kept in the vault of Windows, but not checked: {why}")
        }
    }
}

/// `nunc login`. Gives the exit code.
pub async fn login(arguments: &[String]) -> Result<i32> {
    let (config, home) = (Config::load()?, config::home()?);
    let mut only = None;
    if let [first, ..] = arguments {
        ensure!(!first.starts_with('-'), "unknown option {first}\n\n{HELP}");
        let word = arguments.join(" ").to_lowercase();
        let all = match chat::is_terminal() {
            true => providers::places(&config, &home),
            false => places(&config, &home),
        };
        let place = all.into_iter().find(|place| place.is(&word));
        let place = place.with_context(|| {
            format!("no provider is called {word}: see `nunc models --providers`")
        })?;
        if !chat::is_terminal() {
            give(&config, &home, &place).await?;
            return Ok(0);
        }
        only = Some(place);
    }
    ensure!(chat::is_terminal(), "name the provider: nunc login PROVIDER");
    chat::login::run(config, home, only)
}

/// `nunc logout`. Gives the exit code.
pub fn logout(arguments: &[String]) -> Result<i32> {
    let (config, home) = (Config::load()?, config::home()?);
    if arguments.is_empty() {
        forget_all(&home)?;
        println!("Nunc keeps no key any more. Those of your variables are not its own.");
        return Ok(0);
    }
    let word = arguments.join(" ").to_lowercase();
    let places = places(&config, &home);
    let place = places.iter().find(|place| place.is(&word));
    let place = place.with_context(|| format!("no provider is called {word}"))?;
    ensure!(Keys::load(&home).holds(&place.key), "Nunc keeps no key of {}", place.title());
    forget(&home, &place.key)?;
    println!("Nunc no longer keeps the key of {}.", place.title());
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_kept_replaced_and_forgotten_for_its_folder_only() {
        let home = std::env::temp_dir().join(format!("nunc-keys-{}", uuid::Uuid::new_v4()));
        let other = home.join("other");
        let get = |home: &Path| Keys::load(home).get("NUNC_TEST_KEY");
        assert_eq!(get(&home), None);
        keep(&home, "NUNC_TEST_KEY", "clé").unwrap();
        keep(&home, "NUNC_TEST_KEY", "clé 2").unwrap();
        assert_eq!(get(&home).as_deref(), Some("clé 2"));
        assert_eq!(get(&other), None);
        assert!(keep(&home, "NUNC_TEST_KEY", &"x".repeat(LONGEST + 1)).is_err());
        forget_all(&home).unwrap();
        assert_eq!(get(&home), None);
    }

    #[test]
    fn a_key_that_cannot_read_the_list_is_not_called_wrong() {
        assert!(is_refusal(401, "Incorrect API key provided"));
        assert!(is_refusal(403, ""));
        assert!(!is_refusal(403, "Missing scopes: api.model.read"));
        assert!(!is_refusal(403, "Country, region, or territory not supported"));
        assert!(!is_refusal(400, "limit is wrong"));
    }

    #[test]
    fn a_key_is_of_its_folder_and_not_of_one_that_begins_as_it() {
        let home = std::env::temp_dir().join(format!("nunc-keys-{}", uuid::Uuid::new_v4()));
        let longer = std::path::PathBuf::from(format!("{} two", home.display()));
        keep(&longer, "NUNC_TEST_KEY", "key").unwrap();
        forget_all(&home).unwrap();
        assert_eq!(Keys::load(&longer).get("NUNC_TEST_KEY").as_deref(), Some("key"));
        forget_all(&longer).unwrap();
    }

    #[test]
    fn one_key_opens_both_services_of_opencode() {
        let places = places(&Config::default(), Path::new("x"));
        let place = places.iter().find(|place| place.is("zen")).unwrap();
        assert_eq!((&*place.key, place.ids.len()), ("OPENCODE_API_KEY", 2));
        assert!(places.iter().any(|place| place.is("openrouter")));
        assert!(places.len() > 200);
    }
}
