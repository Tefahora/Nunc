//! Ollama on this computer: its models are offered as soon as it runs, without any setting.

use std::time::Duration;

use serde_json::{Value, json};

use crate::config::{Config, Provider};

/// Windows takes two seconds to say that nobody listens. Ollama answers at once.
const THERE: Duration = Duration::from_millis(400);
const LONGEST: Duration = Duration::from_secs(3);

/// Where it listens, as its own variable says. Only on this computer: for another one, the user
/// gives the address themself.
fn address(told: Option<&str>) -> Option<String> {
    let told = told.unwrap_or_default().trim();
    let place = told.strip_prefix("http://").unwrap_or(told).trim_end_matches('/');
    let (host, port) = place.rsplit_once(':').unwrap_or((place, "11434"));
    let port: u16 = port.parse().ok()?;
    let here = ["", "localhost", "127.0.0.1", "0.0.0.0"].contains(&host);
    here.then(|| format!("http://127.0.0.1:{port}"))
}

/// None if the user described it themself: their words count.
fn place(config: &Config) -> Option<String> {
    let place = address(std::env::var("OLLAMA_HOST").ok().as_deref())?;
    let port = place.rsplit(':').next()?.to_string();
    let same = |provider: &Provider| {
        let url = reqwest::Url::parse(&provider.chat).ok();
        let its = url.and_then(|url| url.port_or_known_default());
        let same = its.is_some_and(|it| it.to_string() == port);
        provider.id == "ollama" || same && crate::model::is_local(&provider.chat)
    };
    (!config.providers.iter().any(same)).then_some(place)
}

/// Whether it is looked for: not when the user describes it, nor on another computer.
pub fn is_looked_for(config: &Config) -> bool {
    place(config).is_some()
}

async fn read(request: reqwest::RequestBuilder, longest: Duration) -> Option<Value> {
    let answer = request.timeout(longest).send().await.ok()?;
    answer.error_for_status().ok()?.json().await.ok()
}

/// Its models, in the words of the other lists. None if it does not run.
pub async fn find(http: &reqwest::Client, config: &Config) -> Option<(Provider, Value)> {
    let place = place(config)?;
    let list = read(http.get(format!("{place}/api/tags")), THERE).await?;
    let names = list["models"].as_array()?.iter().filter_map(|it| it["name"].as_str());
    let running = read(http.get(format!("{place}/api/ps")), LONGEST).await.unwrap_or_default();
    let models = names.map(|name| {
        let ask = http.post(format!("{place}/api/show")).json(&json!({ "model": name }));
        let running = &running;
        async move { described(name, &read(ask, LONGEST).await.unwrap_or_default(), running) }
    });
    let models = futures_util::future::join_all(models).await;
    let provider = Provider {
        id: "ollama".into(),
        name: "Ollama".into(),
        chat: format!("{place}/v1/chat/completions"),
        ..Provider::default()
    };
    Some((provider, json!({ "data": models })))
}

fn described(name: &str, told: &Value, running: &Value) -> Value {
    let can = told["capabilities"].as_array();
    let has = |what: &str| can.is_none_or(|can| can.iter().any(|it| it == what));
    let sees = can.is_some() && has("vision");
    let known = told["model_info"].as_object().into_iter().flatten();
    let most = known.filter(|(name, _)| name.ends_with(".context_length"));
    let most = most.filter_map(|(_, size)| size.as_u64()).next();
    // It cuts the conversation at what it was set to, which it only tells of a model at work.
    let now = running["models"].as_array().into_iter().flatten();
    let now = now.filter(|it| it["name"] == name).find_map(|it| it["context_length"].as_u64());
    let context = now.or(most.map(|most| most.min(32_000))).unwrap_or(0);
    json!({ "id": name, "limit": { "context": context },
        "capabilities": { "tools": { "supported": has("tools") && has("completion") } },
        "modalities": { "input": if sees { json!(["text", "image"]) } else { json!(["text"]) } } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_only_looked_for_on_this_computer() {
        let usual = Some("http://127.0.0.1:11434".to_string());
        for told in [None, Some(""), Some("0.0.0.0"), Some("http://localhost:11434/")] {
            assert_eq!(address(told), usual, "{told:?}");
        }
        assert_eq!(address(Some(":80")), Some("http://127.0.0.1:80".into()));
        assert_eq!(address(Some("192.168.1.5:11434")), None);
        assert_eq!(address(Some("https://ollama.example")), None);
    }

    #[test]
    fn a_model_is_told_with_the_context_that_it_really_has() {
        let told = json!({ "capabilities": ["completion", "tools", "vision"],
            "model_info": { "qwen3.context_length": 262_144 } });
        let model = described("q", &told, &Value::Null);
        assert_eq!(model["limit"]["context"], 32_000);
        assert_eq!(model["modalities"]["input"][1], "image");
        let running = json!({ "models": [{ "name": "q", "context_length": 4096 }] });
        assert_eq!(described("q", &told, &running)["limit"]["context"], 4096);
        let told = json!({ "capabilities": ["embedding"] });
        assert_eq!(described("e", &told, &running)["capabilities"]["tools"]["supported"], false);
    }
}
