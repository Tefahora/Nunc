//! "Chat completions", the language of nearly everybody.

use serde_json::{Value, json};

use super::{Body, KEPT, most};
use crate::model::{Answer, Call, Request, Said, Usage};

pub fn body(request: &Request<'_>, name: &str) -> Body {
    let mut messages = request.messages.clone();
    // Strict services refuse a field that they do not know.
    for message in messages.iter_mut().filter_map(Value::as_object_mut) {
        message.remove(KEPT);
    }
    let mut body = json!({
        "model": name,
        "messages": messages,
        "tools": request.tools,
        "stream": true,
        "max_tokens": most(request),
    });
    // Some services refuse an empty list.
    if request.tools.as_array().is_some_and(Vec::is_empty) {
        body.as_object_mut().unwrap().remove("tools");
    }
    if !request.model.provider.counts_alone {
        body["stream_options"] = json!({ "include_usage": true });
    }
    if let Some(effort) = request.effort {
        body["reasoning_effort"] = effort.into();
    }
    Body { body, before: String::new() }
}

pub fn add(answer: &mut Answer, chunk: &Value, say: &mut impl FnMut(Said)) {
    if let Some(usage) = usage(&chunk["usage"]) {
        answer.usage = Some(usage);
    }
    let choice = &chunk["choices"][0];
    if let Some(finish) = choice["finish_reason"].as_str() {
        answer.finish = finish.into();
    }
    let delta = &choice["delta"];
    for name in ["reasoning_content", "reasoning_details", "reasoning"] {
        match &delta[name] {
            Value::String(more) if !more.is_empty() => {
                let kept = answer.reasoning.entry(name).or_insert_with(|| "".into());
                if let Value::String(kept) = kept {
                    kept.push_str(more);
                }
                say(Said::Thought(more));
            }
            Value::Array(more) if !more.is_empty() => {
                let kept = answer.reasoning.entry(name).or_insert_with(|| json!([]));
                if let Value::Array(kept) = kept {
                    kept.extend(more.iter().cloned());
                }
                for text in more.iter().filter_map(|part| part["text"].as_str()) {
                    say(Said::Thought(text));
                }
            }
            _ => {}
        }
    }
    if let Some(more) = delta["content"].as_str().filter(|more| !more.is_empty()) {
        answer.text.push_str(more);
        say(Said::Text(more));
    }
    // Mistral gives parts when it thinks.
    for part in delta["content"].as_array().into_iter().flatten() {
        if let Some(more) = part["text"].as_str() {
            answer.text.push_str(more);
            say(Said::Text(more));
        }
        for thought in part["thinking"].as_array().into_iter().flatten() {
            say(Said::Thought(thought["text"].as_str().unwrap_or_default()));
        }
    }
    for part in delta["tool_calls"].as_array().into_iter().flatten() {
        let id = part["id"].as_str().unwrap_or_default();
        // Some providers give no place: a new name then begins a new call.
        let place = match part["index"].as_u64() {
            Some(index) => index as usize,
            None if !id.is_empty() && answer.calls.last().is_none_or(|last| last.id != id) => {
                answer.calls.len()
            }
            None => answer.calls.len().saturating_sub(1),
        };
        if place > 200 {
            continue;
        }
        if answer.calls.len() <= place {
            answer.calls.resize_with(place + 1, Call::default);
        }
        let call = &mut answer.calls[place];
        if call.id.is_empty() {
            call.id = id.into();
        }
        if call.name.is_empty() {
            call.name = part["function"]["name"].as_str().unwrap_or_default().into();
        }
        if !part["extra_content"].is_null() {
            call.extra = part["extra_content"].clone();
        }
        match &part["function"]["arguments"] {
            Value::String(more) => call.arguments.push_str(more),
            Value::Object(whole) => call.arguments = json!(whole).to_string(),
            _ => {}
        }
    }
}

fn usage(usage: &Value) -> Option<Usage> {
    let input = usage["prompt_tokens"].as_u64()?;
    let cached = usage["prompt_tokens_details"]["cached_tokens"]
        .as_u64()
        .or(usage["prompt_cache_hit_tokens"].as_u64());
    Some(Usage {
        input,
        cached: cached.unwrap_or(0).min(input),
        output: usage["completion_tokens"].as_u64().unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_come_in_pieces_with_or_without_a_place() {
        let mut answer = Answer::default();
        let mut thoughts = String::new();
        let part = |value: Value| json!({ "choices": [{ "delta": value }] });
        for chunk in [
            part(json!({ "reasoning_content": "hm" })),
            part(json!({ "tool_calls": [{ "index": 0, "id": "a",
                "function": { "name": "one", "arguments": "{\"x\"" } }] })),
            part(json!({ "tool_calls": [{ "index": 0, "function": { "arguments": ":1}" } }] })),
            part(json!({ "tool_calls": [{ "id": "b",
                "extra_content": { "sign": "s" },
                "function": { "name": "two", "arguments": "{" } }] })),
            part(json!({ "content": [{ "type": "thinking", "thinking": [{ "text": "!" }] },
                { "type": "text", "text": "yes" }] })),
            part(json!({ "tool_calls": [{ "function": { "arguments": "}" } }] })),
        ] {
            add(&mut answer, &chunk, &mut |said| {
                if let Said::Thought(text) = said {
                    thoughts.push_str(text);
                }
            });
        }
        let calls: Vec<_> = answer.calls.iter().map(|c| (&*c.name, &*c.arguments)).collect();
        assert_eq!(calls, [("one", "{\"x\":1}"), ("two", "{}")]);
        assert_eq!((&*thoughts, &*answer.text), ("hm!", "yes"));
        assert_eq!(answer.message()["tool_calls"][1]["extra_content"]["sign"], "s");
        assert_eq!(answer.message()["reasoning_content"], "hm");
    }
}
