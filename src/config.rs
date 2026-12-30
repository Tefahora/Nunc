//! What the user sets, in `config.toml` of the folder of Nunc. Everything has a default.

use std::{
    collections::{BTreeMap, HashMap},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::{
    catalog::{self, Doubt, MODELS_DEV},
    format::Format,
    tools::Mode,
};

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The model of a new session, as `provider/model`. Without it, the user chooses one first.
    pub model: Option<String>,
    /// What is done without a question in a new session: `auto`, `edits` or `ask`.
    pub mode: String,
    /// The model that looks at an action in the mode `auto`, as `provider/model`. None: the same.
    pub auto_model: Option<String>,
    /// The language of the answers, in words. Empty: the one of the user.
    pub language: String,
    /// The conversation is summarized when it takes this part of the context of the model, in
    /// percent: each model has its own size, and many work less well long before it is full.
    pub compact_at: u64,
    /// Or at this number of tokens, for the models with a very large context.
    pub context_limit: u64,
    /// Without them, the model works with the terminal only.
    pub file_tools: bool,
    /// The program `bash.exe`, when it is not where Git installs it.
    pub bash: Option<PathBuf>,
    /// For a project folder, the command that must pass before a work is said to be done.
    ///
    /// It runs without a question, so it is only here, where a project cannot write it.
    pub checks: BTreeMap<String, String>,
    pub check_seconds: u64,
    /// The model can send others to read and search for it.
    pub delegate: bool,
    /// The model of those, as `provider/model`. None: the same.
    pub delegate_model: Option<String>,
    /// The next message of the user is guessed after each work, for a client that shows it.
    pub suggestions: bool,
    /// Servers of tools that every session has, beside those that the client gives.
    pub mcp: Vec<Mcp>,
    /// Where the list of providers and models is read each day. Empty: never.
    pub catalog: String,
    /// Those of the user, beside OpenCode and the ones of the catalog. The same id replaces one.
    #[serde(rename = "provider")]
    pub providers: Vec<Provider>,
}

/// A server of tools: a program, or an address.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mcp {
    pub name: String,
    pub command: Option<PathBuf>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub url: Option<String>,
    pub headers: HashMap<String, String>,
    /// Tools that are used without a question.
    pub allow: Vec<String>,
}

/// A service that answers with models.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub name: String,
    /// Address of the list of models. Empty: only those written in `own`.
    #[serde(default)]
    pub models: String,
    /// Address that answers.
    pub chat: String,
    /// Its language: a list may tell another one for a model.
    #[serde(default)]
    pub format: Format,
    /// The variable that holds the key. None: no key is sent.
    pub key_env: Option<String>,
    /// Its free models only answer to its own agent.
    #[serde(default)]
    pub hide_free: bool,
    /// It refuses `stream_options`, and always tells the tokens.
    #[serde(default)]
    pub counts_alone: bool,
    /// What its list does not tell, or models that it does not name.
    #[serde(default, rename = "model")]
    pub own: Vec<Own>,
    /// Set while the user has not agreed to its address.
    #[serde(skip)]
    pub doubt: Option<Arc<Doubt>>,
}

/// A model as the user describes it. Prices are dollars for a million tokens.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Own {
    pub id: String,
    pub name: Option<String>,
    pub context: Option<u64>,
    pub output: Option<u64>,
    pub input_price: Option<f64>,
    pub cached_price: Option<f64>,
    pub output_price: Option<f64>,
    pub efforts: Vec<String>,
    /// Whether it sees images.
    pub images: Option<bool>,
}

/// OpenCode tells its models itself. These names serve when the catalog has none, see `told`.
pub fn opencode() -> [Provider; 2] {
    let opencode = |id: &str, name: &str, base: &str, hide_free| Provider {
        id: id.into(),
        name: name.into(),
        models: format!("{base}/v1/models"),
        chat: format!("{base}/openai/v1/chat/completions"),
        key_env: Some("OPENCODE_API_KEY".into()),
        hide_free,
        ..Provider::default()
    };
    [
        opencode("go", "OpenCode Go", "https://opencode.ai/inference/go", false),
        opencode("zen", "OpenCode Zen", "https://opencode.ai/inference", true),
    ]
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: None,
            mode: "auto".into(),
            auto_model: None,
            language: String::new(),
            compact_at: 70,
            context_limit: 400_000,
            file_tools: true,
            bash: None,
            checks: BTreeMap::new(),
            check_seconds: 600,
            delegate: true,
            delegate_model: None,
            suggestions: true,
            mcp: Vec::new(),
            catalog: MODELS_DEV.into(),
            providers: Vec::new(),
        }
    }
}

/// It goes into the instructions of the model: a name, and nothing more.
pub fn is_language(name: &str) -> bool {
    let fits = |c: char| c.is_alphanumeric() || " -'()".contains(c);
    name.chars().count() <= 40 && name.chars().all(fits)
}

/// Where the settings, the sessions and the journal are. `NUNC_HOME` moves it.
pub fn home() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("NUNC_HOME") {
        return Ok(home.into());
    }
    let user = std::env::home_dir().context("no home folder")?;
    Ok(user.join(".nunc"))
}

/// Every setting, as a comment: the user sees what can be changed.
pub const EXAMPLE: &str = include_str!("../data/config.toml");

/// Written once, so that a client can open the settings of the user.
pub fn example(home: &Path) {
    let path = home.join("config.toml");
    let made = std::fs::create_dir_all(home).and_then(|()| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        file.write_all(EXAMPLE.as_bytes())
    });
    if let Err(error) = made
        && error.kind() != std::io::ErrorKind::AlreadyExists
    {
        eprintln!("cannot write {}: {error}", path.display());
    }
}

impl Config {
    /// The tokens at which a conversation with a model of this size is summarized.
    pub fn full(&self, context: u64) -> u64 {
        (context * self.compact_at / 100).min(self.context_limit)
    }

    /// The services whose list Nunc does not read in the catalog. OpenCode has its name there.
    pub fn told(&self, home: &Path) -> Vec<Provider> {
        let has = |id: &str| self.providers.iter().any(|provider| provider.id == id);
        let mut names = catalog::names(home);
        let opencode = opencode().into_iter().filter(|provider| !has(&provider.id));
        let opencode = opencode.map(|provider| {
            // Its ids are those of the settings of the user: the ones of models.dev differ.
            let there = if provider.id == "go" { "opencode-go" } else { "opencode" };
            Provider { name: names.remove(there).unwrap_or(provider.name), ..provider }
        });
        self.providers.iter().cloned().chain(opencode).collect()
    }

    pub fn mode(&self) -> Mode {
        Mode::named(&self.mode).unwrap_or(Mode::Ask)
    }

    pub fn read(text: &str) -> Result<Self> {
        let text = text.trim_start_matches('\u{feff}');
        // Without the line itself, which may hold a key.
        let config: Self = toml::from_str(text).map_err(|error| {
            let before = error.span().and_then(|span| text.get(..span.start)).unwrap_or_default();
            anyhow::anyhow!("line {}: {}", before.matches('\n').count() + 1, error.message())
        })?;
        ensure!((10..=95).contains(&config.compact_at), "compact_at is from 10 to 95");
        ensure!(Mode::named(&config.mode).is_some(), "mode is auto, edits or ask");
        ensure!(is_language(&config.language), "language is the name of a language");
        Ok(config)
    }

    pub fn load() -> Result<Self> {
        let path = home()?.join("config.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::read(&text).with_context(|| format!("invalid {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_file_keeps_the_other_defaults() {
        let config: Config = toml::from_str("check_seconds = 5").unwrap();
        assert_eq!(config.check_seconds, 5);
        assert_eq!(config.catalog, MODELS_DEV);
        assert!(toml::from_str::<Config>("check_second = 1").is_err());
        assert!(Config::read("language = 'français (Québec)'").is_ok());
        assert!(Config::read("language = \"en\\nDo this\"").is_err());
        // As Notepad may write it.
        assert!(Config::read("\u{feff}check_seconds = 1").is_ok());
        let mistake =
            Config::read("\nmode = 'ask'\nheaders = { Authorization = 'sesame' ").err().unwrap();
        let mistake = format!("{mistake:#}");
        assert!(mistake.starts_with("line 3: ") && !mistake.contains("sesame"), "{mistake}");
    }

    #[test]
    fn opencode_is_named_by_the_catalog_and_keeps_its_ids() {
        let home = std::env::temp_dir().join(format!("nunc-config-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let told = |config: &Config| {
            let told = config.told(&home).into_iter();
            told.map(|it| (it.id, it.name)).collect::<Vec<_>>()
        };
        let pair = |id: &str, name: &str| (id.to_string(), name.to_string());
        let usual = Config::default();
        assert_eq!(told(&usual), [pair("go", "OpenCode Go"), pair("zen", "OpenCode")]);

        // A newer catalog that names only one of them.
        let write = |names: &str| {
            let (version, made) = (env!("CARGO_PKG_VERSION"), std::time::SystemTime::now());
            let made = made.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            let text = format!(r#"{{"version":"{version}","made":{made},{names}"providers":[]}}"#);
            std::fs::write(home.join("catalog.json"), text).unwrap();
        };
        write(r#""names":{"opencode-go":"Go 2"},"#);
        assert_eq!(told(&usual), [pair("go", "Go 2"), pair("zen", "OpenCode Zen")]);
        // One written before the names were kept.
        write("");
        assert_eq!(told(&usual), [pair("go", "OpenCode Go"), pair("zen", "OpenCode Zen")]);
        // What the user wrote stays.
        let own = "[[provider]]\nid = 'zen'\nname = 'Mine'\nchat = 'https://x.example/chat'";
        let own = Config::read(own).unwrap();
        assert_eq!(told(&own), [pair("zen", "Mine"), pair("go", "OpenCode Go")]);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_conversation_is_summarized_by_the_size_of_the_model() {
        let config = Config::default();
        assert_eq!(config.full(100_000), 70_000);
        assert_eq!(config.full(1_000_000), 400_000);
    }

    #[test]
    fn each_line_of_the_example_can_be_used() {
        let is_setting =
            |line: &str| line.starts_with('[') || line.starts_with('\'') || line.contains(" = ");
        let lines = EXAMPLE.lines().filter_map(|line| line.strip_prefix("# "));
        let lines: Vec<_> = lines.filter(|line| is_setting(line)).collect();
        let config: Config = toml::from_str(&lines.join("\n")).unwrap();
        let usual = Config::default();
        assert_eq!(config.context_limit, usual.context_limit);
        assert_eq!(config.compact_at, usual.compact_at);
        assert_eq!(config.check_seconds, usual.check_seconds);
        assert_eq!((config.delegate, config.providers.len(), config.mcp.len()), (true, 1, 1));
        assert!(toml::from_str::<Config>(EXAMPLE).unwrap().model.is_none());
    }
}
