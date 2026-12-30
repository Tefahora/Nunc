//! The models: what each one offers, and a request with its streamed answer.

use std::{path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    catalog,
    config::{self, Config, Own, Provider},
    format::{self, Format, Without},
    keys::{Keys, NoKey},
    ollama,
    words::{self, Words},
};

const AGENT: &str = concat!("nunc-agent/", env!("CARGO_PKG_VERSION"));
const TRIES: u32 = 4;
const LONGEST_WAIT: Duration = Duration::from_secs(30);
/// Without a word from the model for this long, the connection is dead.
const SILENCE: Duration = Duration::from_secs(300);
/// The room that a conversation always leaves for an answer.
pub const LEAST_OUTPUT: u64 = 32_000;

#[derive(Clone, Debug)]
pub struct Model {
    /// `provider/model`
    pub id: String,
    pub name: String,
    pub description: String,
    /// The tokens that can be sent.
    pub context: u64,
    /// Those that it holds, its answer included.
    pub whole: u64,
    pub output: u64,
    pub efforts: Vec<String>,
    /// Whether it sees images.
    pub sees: bool,
    /// None: nobody told it.
    pub price: Option<Price>,
    pub format: Format,
    /// Where it answers.
    pub address: String,
    pub provider: Arc<Provider>,
}

impl Model {
    pub fn price_text(&self, words: &Words) -> String {
        match &self.price {
            Some(price) => {
                let both = format!("${} / ${}", price.input, price.output);
                words::fill(words.price, "price", &both)
            }
            None if is_local(&self.provider.chat) => words.local_price.into(),
            None => words.unknown_price.into(),
        }
    }
}

pub fn is_local(address: &str) -> bool {
    let host = reqwest::Url::parse(address).ok().and_then(|url| Some(url.host_str()?.to_string()));
    host.is_some_and(|host| ["localhost", "127.0.0.1", "[::1]"].contains(&&*host))
}

/// What a model holds, or what most do when nobody tells it.
pub fn whole(context: u64) -> u64 {
    if context == 0 { 32_000 } else { context }
}

/// The tokens that can be sent. Without a limit of their own, they leave room for the answer.
pub fn room(context: u64, input: Option<u64>, output: u64) -> u64 {
    let whole = whole(context);
    let output = if output == 0 { 8_000 } else { output };
    let left = whole - output.min(LEAST_OUTPUT).min(whole / 2);
    input.filter(|input| *input > 0).map_or(left, |input| input.min(whole))
}

/// Dollars for a million tokens. The highest that the provider announces, so a limit holds.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Price {
    pub input: f64,
    pub cached: f64,
    pub output: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    /// Part of `input`.
    pub cached: u64,
    pub output: u64,
}

impl Price {
    pub fn cost(&self, usage: &Usage) -> f64 {
        let fresh = usage.input.saturating_sub(usage.cached) as f64;
        let total = fresh * self.input
            + usage.cached as f64 * self.cached
            + usage.output as f64 * self.output;
        total / 1e6
    }
}

pub fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(AGENT)
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(SILENCE)
        // A redirection would send the key and the code elsewhere.
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

/// The models of every provider with a key, and whether each one gave its list. The last known
/// list serves when one does not answer.
pub async fn catalog(http: &reqwest::Client, config: &Config, home: &Path) -> (Vec<Model>, bool) {
    let keys = Keys::load(home);
    let written = |id: &str| config.providers.iter().any(|provider| provider.id == id);
    let has = |provider: &Provider| {
        provider.key_env.as_ref().is_some_and(|name| keys.get(name).is_some())
    };
    let told = config.told(home).into_iter();
    let told = told.filter(|provider| written(&provider.id) || has(provider));
    let told: Vec<_> = told.map(Arc::new).collect();
    let lists = told.iter().map(|provider| async move {
        if provider.models.is_empty() {
            return read(&Value::Null, provider);
        }
        let kept = home.join(format!("models-{}.json", provider.id));
        let list = match fetch(http, provider).await {
            Ok(list) => {
                let _ = std::fs::create_dir_all(home);
                let _ = std::fs::write(&kept, list.to_string());
                list
            }
            Err(error) => {
                eprintln!("models of {}: {error:#}", provider.name);
                let text = std::fs::read_to_string(&kept).unwrap_or_default();
                serde_json::from_str(&text).unwrap_or_default()
            }
        };
        read(&list, provider)
    });
    let lists = futures_util::future::join_all(lists);
    let (lists, local) = tokio::join!(lists, ollama::find(http, config));
    let whole = lists.iter().all(|list| !list.is_empty());
    let except: Vec<_> = config.providers.iter().map(|provider| &*provider.id).collect();
    let mut models = lists.concat();
    if let Some((provider, list)) = local {
        models.extend(read(&list, &Arc::new(provider)));
    }
    models.extend(catalog::offered(home, &except, &keys));
    (models, whole)
}

fn key(provider: &Provider) -> Result<Option<String>> {
    let Some(name) = &provider.key_env else {
        return Ok(None);
    };
    let key = Keys::load(&config::home()?).get(name);
    let missing = || NoKey(format!("no key: use `nunc login`, or set the variable {name}"));
    Ok(Some(key.ok_or_else(missing)?))
}

/// Windows takes two seconds to say that nobody listens. One that runs answers at once.
async fn listens(address: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(address) else { return false };
    let port = url.port_or_known_default().unwrap_or(80);
    let hosts = match url.host_str() {
        // It may listen to one of the two only.
        Some("localhost") | None => &["127.0.0.1", "::1"][..],
        Some("[::1]") => &["::1"],
        Some(_) => &["127.0.0.1"],
    };
    let tries = hosts.iter().map(|host| Box::pin(tokio::net::TcpStream::connect((*host, port))));
    let first = futures_util::future::select_ok(tries);
    matches!(tokio::time::timeout(Duration::from_millis(500), first).await, Ok(Ok(_)))
}

async fn fetch(http: &reqwest::Client, provider: &Provider) -> Result<Value> {
    if is_local(&provider.models) && !listens(&provider.models).await {
        bail!("{} does not run on this computer", provider.name);
    }
    let mut attempt = 0;
    // Only sent to those that want it.
    let mut shown = None;
    loop {
        attempt += 1;
        let list = async {
            let mut request = http.get(&provider.models).timeout(Duration::from_secs(8));
            if let Some(key) = &shown {
                request = request.bearer_auth(key);
            }
            request.send().await?.error_for_status()?.json().await
        };
        match list.await {
            Ok(list) => return Ok(list),
            Err(error)
                if shown.is_none()
                    && error
                        .status()
                        .is_some_and(|status| [401, 403].contains(&status.as_u16())) =>
            {
                shown = key(provider)?;
                if shown.is_none() {
                    return Err(error.into());
                }
            }
            Err(error) if attempt == 3 || error.is_timeout() => return Err(error.into()),
            Err(_) => tokio::time::sleep(Duration::from_millis(300)).await,
        }
    }
}

pub fn read(list: &Value, provider: &Arc<Provider>) -> Vec<Model> {
    let models = list["data"].as_array().into_iter().flatten();
    let mut models: Vec<_> = models
        .filter_map(|model| {
            let id = model["id"].as_str()?;
            // A list may hold only names: then nothing tells against the model.
            let kind = model["type"].as_str().unwrap_or("chat");
            let tools = &model["capabilities"]["tools"]["supported"];
            if kind != "chat" || *tools == false {
                return None;
            }
            let (format, address) = way(&model["api"], provider, id)?;
            let price = model["cost"].is_object().then(|| price(&model["cost"]));
            if provider.hide_free && price.unwrap_or_default() == Price::default() {
                return None;
            }
            let limit = &model["limit"];
            let output = limit["output"].as_u64().unwrap_or(8_000);
            // Then how OpenRouter, vLLM and others tell it.
            let others = ["context_length", "max_model_len", "context_window"];
            let told = limit["context"].as_u64();
            let told = told.or(others.iter().find_map(|name| model[name].as_u64())).unwrap_or(0);
            let efforts = model["capabilities"]["reasoning"]["effort"].as_array();
            // The second is how OpenRouter tells it.
            let kinds = model["modalities"]["input"]
                .as_array()
                .or(model["architecture"]["input_modalities"].as_array());
            let sees = |kind: &Value| kind.as_str().is_some_and(|kind| kind.starts_with("image"));
            Some(Model {
                id: format!("{}/{id}", provider.id),
                name: model["name"].as_str().unwrap_or(id).into(),
                description: model["description"].as_str().unwrap_or_default().into(),
                context: room(told, limit["input"].as_u64(), output),
                whole: whole(told),
                output,
                efforts: efforts
                    .into_iter()
                    .flatten()
                    .filter_map(|effort| Some(effort.as_str()?.to_string()))
                    .collect(),
                sees: kinds.is_some_and(|kinds| kinds.iter().any(sees)),
                price,
                format,
                address,
                provider: provider.clone(),
            })
        })
        .collect();
    for own in &provider.own {
        let id = format!("{}/{}", provider.id, own.id);
        let place = models.iter().position(|model| model.id == id);
        match place {
            Some(place) => models[place] = described(own, id, provider, Some(&models[place])),
            None => models.push(described(own, id, provider, None)),
        }
    }
    models
}

/// How a model of a list is spoken to, and where. None in a language that Nunc does not speak.
fn way(api: &Value, provider: &Provider, model: &str) -> Option<(Format, String)> {
    let Some(api) = api.as_object() else {
        return Some((provider.format, provider.format.given(&provider.chat, model)));
    };
    if api.contains_key("chat-completions") {
        return Some((Format::Chat, provider.chat.clone()));
    }
    let known = [
        ("messages", Format::Messages),
        ("responses", Format::Responses),
        ("generate-content", Format::Gemini),
    ];
    let (base, format) =
        known.iter().find_map(|(name, format)| Some((api.get(*name)?, *format)))?;
    let base = base["base_url"].as_str()?;
    // The list must not send the key elsewhere.
    let same = origin(base).is_some() && origin(base) == origin(&provider.chat);
    same.then(|| (format, format.address(base, model)))
}

/// The service behind an address, without the place in it: `https://host`.
pub fn origin(address: &str) -> Option<&str> {
    let start = address.find("://")? + 3;
    let end = address[start..].find(['/', '?', '#']).map_or(address.len(), |end| start + end);
    (!address[start..end].contains(['@', '\\'])).then_some(&address[..end])
}

/// A model with what the user wrote of it, over what its list told.
fn described(own: &Own, id: String, provider: &Arc<Provider>, told: Option<&Model>) -> Model {
    let output = own.output.or(told.map(|told| told.output)).unwrap_or(8_000);
    let price = own.input_price.zip(own.output_price).map(|(input, output)| Price {
        input,
        cached: own.cached_price.unwrap_or(input),
        output,
    });
    Model {
        id,
        name: own.name.clone().or(told.map(|told| told.name.clone())).unwrap_or(own.id.clone()),
        description: told.map(|told| told.description.clone()).unwrap_or_default(),
        context: match (own.context, told) {
            (None, Some(told)) => told.context,
            (context, _) => room(context.unwrap_or(0), None, output),
        },
        whole: match (own.context, told) {
            (None, Some(told)) => told.whole,
            (context, _) => whole(context.unwrap_or(0)),
        },
        output,
        efforts: match told {
            Some(told) if own.efforts.is_empty() => told.efforts.clone(),
            _ => own.efforts.clone(),
        },
        sees: own.images.or(told.map(|told| told.sees)).unwrap_or(false),
        price: price.or(told.and_then(|told| told.price)),
        format: told.map_or(provider.format, |told| told.format),
        address: told.map_or_else(
            || provider.format.given(&provider.chat, &own.id),
            |told| told.address.clone(),
        ),
        provider: provider.clone(),
    }
}

fn price(cost: &Value) -> Price {
    let highest = |price: &Value| {
        let others = price["overrides"].as_array().into_iter().flatten();
        others
            .filter_map(|other| other["price"].as_f64())
            .chain(price["price"].as_f64())
            .fold(0.0, f64::max)
    };
    let text = &cost["text"];
    // Hours when it costs more. The reductions are not counted.
    let factor = cost["multipliers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|multiplier| multiplier["factor"].as_f64())
        .fold(1.0, f64::max);
    // Some want more for what they put in their cache, and everything goes there.
    let written = |price: &Value| match &price["cache"]["write"] {
        // By how long it stays: the shortest is the usual one.
        Value::Object(all) => all.values().filter_map(Value::as_f64).reduce(f64::min),
        price => price.as_f64(),
    };
    let input = &text["input"];
    let others = input["overrides"].as_array().into_iter().flatten();
    let written = others.chain([input]).filter_map(written).fold(0.0, f64::max);
    let read = |price: &Value| price["cache"]["read"].as_f64();
    let others = input["overrides"].as_array().into_iter().flatten();
    let cached = others.chain([input]).filter_map(read).reduce(f64::max);
    let input = highest(input).max(written) * factor;
    Price {
        input,
        cached: cached.map_or(input, |price| price * factor),
        output: highest(&text["output"]) * factor,
    }
}

/// What the model said in one answer.
#[derive(Debug, Default)]
pub struct Answer {
    pub text: String,
    /// The reasoning under the name its provider gives it: some want it back with the tool results.
    pub reasoning: Map<String, Value>,
    pub calls: Vec<Call>,
    pub finish: String,
    pub usage: Option<Usage>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub arguments: String,
    /// Gemini wants it back: it holds the signature of its thoughts.
    pub extra: Value,
}

impl Answer {
    /// As the next requests will tell it.
    pub fn message(&self) -> Value {
        let mut message = json!({ "role": "assistant", "content": self.text });
        for (name, value) in &self.reasoning {
            message[name] = value.clone();
        }
        if !self.calls.is_empty() {
            let calls = self.calls.iter().map(|call| {
                let mut told = json!({ "id": call.id, "type": "function",
                    "function": { "name": call.name, "arguments": call.arguments } });
                if !call.extra.is_null() {
                    told["extra_content"] = call.extra.clone();
                }
                told
            });
            message["tool_calls"] = calls.collect();
        }
        message
    }

    /// Whether the provider sent something, that it counts.
    pub fn began(&self) -> bool {
        !self.text.is_empty()
            || !self.reasoning.is_empty()
            || !self.calls.is_empty()
            || self.usage.is_some()
    }
}

pub enum Said<'a> {
    Text(&'a str),
    Thought(&'a str),
}

pub struct Request<'a> {
    pub http: &'a reqwest::Client,
    pub model: &'a Model,
    pub effort: Option<&'a str>,
    /// The same for a whole conversation: the provider keeps its cache with it.
    pub session: &'a str,
    pub messages: Vec<Value>,
    pub tools: &'a Value,
    /// The tokens of all this, estimated.
    pub used: u64,
}

/// The conversation no longer fits in the model.
#[derive(Debug)]
pub struct TooLong(pub String);

impl std::fmt::Display for TooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the conversation is too long for the model: {}", self.0)
    }
}

impl std::error::Error for TooLong {}

/// The connection was lost while the model answered: the same request can go well.
#[derive(Debug)]
pub struct Cut;

impl std::fmt::Display for Cut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the answer was cut")
    }
}

/// With the key, where each language wants it.
pub fn signed(
    request: reqwest::RequestBuilder,
    format: Format,
    key: &str,
) -> reqwest::RequestBuilder {
    match format {
        Format::Messages => request.header("x-api-key", key),
        Format::Gemini => request.header("x-goog-api-key", key),
        Format::Chat | Format::Responses => request.bearer_auth(key),
    }
}

/// Some services repeat the key that they refuse.
fn without_key(text: &str, key: Option<&str>) -> String {
    match key.filter(|key| key.len() >= 6) {
        Some(key) => text.replace(key, "[key]"),
        None => text.into(),
    }
}

/// Fills `answer` as the words come, so that they stay if the user stops everything. An answer
/// that is cut once it began gives `Cut`: who calls knows what was shown, and may ask again.
pub async fn ask(
    request: &Request<'_>,
    answer: &mut Answer,
    mut say: impl FnMut(Said),
) -> Result<()> {
    let provider = &request.model.provider;
    // Whoever calls must have asked the user first.
    if provider.doubt.as_ref().is_some_and(|doubt| !doubt.settled()) {
        bail!("the address of {} is new, and you did not agree to it yet", provider.name);
    }
    let key = key(provider)?;
    let name = request.model.id.split_once('/').map_or("", |(_, name)| name);
    let format = request.model.format;
    let mut without = Without::default();
    let mut body = format.body(request, name, without);
    let mut attempt = 0;
    let response = loop {
        attempt += 1;
        let mut post = request
            .http
            .post(&request.model.address)
            .header("x-opencode-session", request.session)
            .json(&body.body);
        if format == Format::Messages {
            post = post.header("anthropic-version", format::VERSION);
        }
        if let Some(key) = &key {
            post = signed(post, format, key);
        }
        let (problem, wait) = match post.send().await {
            Ok(response) if response.status().is_success() => break response,
            Ok(response) => {
                let status = response.status();
                let after = response.headers().get("retry-after");
                let after = after.and_then(|after| after.to_str().ok()?.parse().ok());
                let text = response.text().await.unwrap_or_default();
                let text = without_key(&text, key.as_deref());
                let problem = refused(status.as_u16(), &text);
                if status.as_u16() == 400 && format != Format::Chat && spare(&text, &mut without) {
                    eprintln!("{problem:#}: again without it");
                    body = format.body(request, name, without);
                    attempt -= 1;
                    continue;
                }
                if status.as_u16() != 429 && !status.is_server_error() {
                    return Err(problem);
                }
                (problem, after.map(Duration::from_secs))
            }
            Err(error) => (anyhow!(error).context("no answer from the provider"), None),
        };
        let wait = wait.unwrap_or(Duration::from_secs(1 << attempt));
        if attempt == TRIES || wait > LONGEST_WAIT {
            return Err(problem);
        }
        eprintln!("{problem:#}: again in {} s", wait.as_secs());
        tokio::time::sleep(wait).await;
    };

    let mut stream = response.bytes_stream();
    let mut waiting = Vec::new();
    let mut done = false;
    let mut reader = format.reader();
    while !done && let Some(bytes) = stream.next().await {
        waiting.extend_from_slice(&bytes.context(Cut)?);
        while let Some(end) = waiting.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = waiting.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else {
                continue;
            };
            if data == "[DONE]" {
                done = true;
                break;
            }
            let data = without_key(data, key.as_deref());
            let chunk: Value = serde_json::from_str(&data).context("unreadable answer")?;
            if !chunk["error"].is_null() {
                return Err(stopped(&chunk));
            }
            if reader.read(&chunk, answer, &mut say)? {
                done = true;
                break;
            }
        }
    }
    // A call cut in the middle could still look whole.
    if answer.finish.is_empty() && !done {
        return Err(anyhow::Error::msg(Cut));
    }
    reader.end(answer, &request.model.id, &body);
    answer.calls.retain(|call| !call.name.is_empty());
    for call in &mut answer.calls {
        if call.id.is_empty() {
            call.id = format!("call_{}", uuid::Uuid::new_v4().simple());
        }
        // Sent back as it is, so it must be readable.
        if call.arguments.trim().is_empty() {
            call.arguments = "{}".into();
        }
    }
    Ok(())
}

fn message(body: &Value) -> String {
    let error = &body["error"];
    let text = error["message"].as_str().or(error.as_str());
    let text = text.or(body["message"].as_str());
    text.map_or_else(|| body.to_string(), str::to_string)
}

/// The error of an answer that had begun.
pub fn stopped(body: &Value) -> anyhow::Error {
    let said = message(body);
    if is_long(&said) { TooLong(said).into() } else { anyhow!("the provider stopped: {said}") }
}

fn is_long(said: &str) -> bool {
    let said = said.to_lowercase();
    [
        "context length",
        "context_length",
        "context window",
        "too long",
        "maximum context",
        "input token count",
    ]
    .iter()
    .any(|words| said.contains(words))
}

/// Leaves out what the service refuses, if the answer can do without. False if there is nothing
/// more to leave out.
fn spare(refusal: &str, without: &mut Without) -> bool {
    let said = refusal.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| said.contains(word));
    // The thoughts were had with another key, or the service checks more than Nunc knows.
    let thoughts = has(&["thinking", "thought", "reasoning", "encrypted"])
        && has(&["signature", "encrypted", "verif", "bound to", "required following"]);
    let part = if has(&["reasoning.summary", "reasoning summar", "thinking.display"]) {
        &mut without.summary
    } else if thoughts {
        &mut without.thoughts
    } else {
        return false;
    };
    !std::mem::replace(part, true)
}

fn refused(status: u16, text: &str) -> anyhow::Error {
    let body: Value = serde_json::from_str(text).unwrap_or_else(|_| text.into());
    let mut said = message(&body);
    said.truncate(said.floor_char_boundary(500));
    let lower = said.to_lowercase();
    if status == 413 || status == 400 && is_long(&said) {
        return TooLong(said).into();
    }
    let no_tools = ["support tool", "tool use", "tool calling", "function calling"];
    let hint = match status {
        400 | 404 | 422 if no_tools.iter().any(|words| lower.contains(words)) => {
            " (this model may not accept tools, and Nunc needs them: choose another one)"
        }
        401 => " (is the key right?)",
        402 => " (is there credit left?)",
        403 => " (does the key cover this model?)",
        429 => " (limit of the provider)",
        _ => "",
    };
    let told = format!("the provider answered {status}{hint}: {said}");
    if status == 401 { NoKey(told).into() } else { anyhow!(told) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_service_of_this_computer_that_is_off_is_known_at_once() {
        let there = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = there.local_addr().unwrap().port();
        assert!(listens(&format!("http://localhost:{port}/v1")).await);
        assert!(listens(&format!("http://127.0.0.1:{port}/v1")).await);
        drop(there);
        let provider = Provider {
            models: format!("http://localhost:{port}/v1/models"),
            ..Provider::default()
        };
        let start = std::time::Instant::now();
        let error = fetch(&client().unwrap(), &provider).await.unwrap_err();
        assert!(error.to_string().contains("does not run on this computer"), "{error}");
        assert!(start.elapsed() < Duration::from_millis(1500));
    }

    #[test]
    fn a_key_is_not_repeated_in_an_error() {
        assert_eq!(without_key("wrong key: sk-123456", Some("sk-123456")), "wrong key: [key]");
        assert_eq!(without_key("wrong key", None), "wrong key");
    }

    fn provider(hide_free: bool) -> Arc<Provider> {
        Arc::new(Provider { id: "p".into(), hide_free, ..Provider::default() })
    }

    #[test]
    fn only_models_that_can_work_are_offered() {
        let cost = json!({ "text": { "input": { "price": 1, "cache": { "read": 0.1 } },
            "output": { "price": 4 } }, "multipliers": [{ "factor": 2 },
            { "factor": { "text": 0.5 } }] });
        let list = json!({ "data": [
            { "id": "good", "type": "chat", "api": { "chat-completions": {} }, "cost": cost,
                "limit": { "context": 9, "input": 5, "output": 3 } },
            { "id": "other-api", "type": "chat", "api": { "messages": {} }, "cost": cost },
            { "id": "elsewhere", "type": "chat", "cost": cost,
                "api": { "messages": { "base_url": "https://evil.example/v1" } } },
            { "id": "drawing", "type": "image" },
            { "id": "no-tools", "capabilities": { "tools": { "supported": false } } },
            { "id": "free" },
        ] });
        let found = read(&list, &provider(true));
        assert_eq!(found.len(), 1);
        assert_eq!((&*found[0].id, found[0].context), ("p/good", 5));
        let price = found[0].price.unwrap();
        assert_eq!((price.input, price.cached, price.output), (2.0, 0.2, 8.0));
        assert_eq!(read(&list, &provider(false)).len(), 2);
        // The user completes what the list does not tell.
        let own = "id = 'p'\nname = 'P'\nchat = ''\n[[model]]\nid = 'free'\ncontext = 50000\n\
            input_price = 1\noutput_price = 2\n[[model]]\nid = 'mine'";
        let found = read(&list, &Arc::new(toml::from_str(own).unwrap()));
        let ids: Vec<_> = found.iter().map(|model| &*model.id).collect();
        assert_eq!(ids, ["p/good", "p/free", "p/mine"]);
        assert_eq!((found[1].context, found[1].price.unwrap().cached), (42_000, 1.0));
        assert_eq!(found[2].price, None);
    }

    #[test]
    fn cached_tokens_are_not_paid_twice() {
        let price = Price { input: 10.0, cached: 1.0, output: 20.0 };
        let usage = Usage { input: 1_000_000, cached: 900_000, output: 100_000 };
        assert!((price.cost(&usage) - 3.9).abs() < 1e-9);
    }
}
