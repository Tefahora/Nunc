//! "Messages", the language of Anthropic.
//! https://platform.claude.com/docs/en/api/messages

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::{Body, Format, Mark, Part, Reader, Without, id, most, parts, schema};
use crate::model::{Answer, Call, Request, Said, Usage};

pub const VERSION: &str = "2023-06-01";

pub fn body(request: &Request<'_>, name: &str, without: Without) -> Body {
    let model = request.model;
    let tools = request.tools.as_array().into_iter().flatten().map(|tool| {
        json!({ "name": tool["function"]["name"], "description": tool["function"]["description"],
            "input_schema": schema(tool) })
    });
    let tools: Vec<_> = tools.collect();
    let mut system = Vec::new();
    let mut messages: Vec<Value> = Vec::new();
    let mut mark = Mark::new(&json!(tools));
    for message in &request.messages {
        let role = message["role"].as_str().unwrap_or_default();
        let blocks = match role {
            "system" => content(&message["content"]),
            "assistant" => {
                let before = if without.thoughts { String::new() } else { mark.told() };
                said(parts(message, Format::Messages, &model.id, &before))
            }
            "tool" => {
                let mut result =
                    json!({ "type": "tool_result", "tool_use_id": id(&message["tool_call_id"]) });
                let told = content(&message["content"]);
                if !told.is_empty() {
                    result["content"] = told.into();
                }
                vec![result]
            }
            _ => content(&message["content"]),
        };
        for block in blocks.iter().filter(|block| !is_thought(block)) {
            mark.add(block);
        }
        if role == "system" {
            system.extend(blocks);
            continue;
        }
        // Thoughts alone are no answer.
        if blocks.iter().all(is_thought) {
            continue;
        }
        let role = if role == "assistant" { role } else { "user" };
        mark.add(&role.into());
        // The results of all the calls of one answer must be in one message.
        match messages.last_mut().filter(|last| role == "user" && last["role"] == role) {
            Some(last) => last["content"].as_array_mut().unwrap().extend(blocks),
            None => messages.push(json!({ "role": role, "content": blocks })),
        }
    }
    let before = mark.told();

    // What does not change, then the end of this request and of the one before: the cache of the
    // service is only looked for at these places.
    let mut ends: Vec<_> = system.last_mut().into_iter().collect();
    let asked = messages.iter_mut().rev().filter(|message| message["role"] == "user").take(2);
    ends.extend(asked.filter_map(|message| message["content"].as_array_mut()?.last_mut()));
    for end in ends {
        end["cache_control"] = json!({ "type": "ephemeral" });
    }

    let mut body = json!({
        "model": name,
        "max_tokens": most(request),
        "stream": true,
        "messages": messages,
    });
    if !system.is_empty() {
        body["system"] = system.into();
    }
    if !tools.is_empty() {
        body["tools"] = tools.into();
    }
    // The older models have no effort `max`. They think only within a budget, and refuse this.
    if model.efforts.iter().any(|effort| effort == "max") {
        body["thinking"] = json!({ "type": "adaptive" });
        if !without.summary {
            body["thinking"]["display"] = "summarized".into();
        }
    }
    if let Some(effort) = request.effort {
        body["output_config"] = json!({ "effort": effort });
    }
    Body { body, before }
}

fn is_thought(block: &Value) -> bool {
    matches!(block["type"].as_str(), Some("thinking" | "redacted_thinking"))
}

/// The service refuses an empty text.
fn text(text: &str) -> Option<Value> {
    (!text.trim().is_empty()).then(|| json!({ "type": "text", "text": text }))
}

fn content(content: &Value) -> Vec<Value> {
    let Some(parts) = content.as_array() else {
        return text(content.as_str().unwrap_or_default()).into_iter().collect();
    };
    let block = |part: &Value| match part["image_url"]["url"].as_str() {
        Some(url) => {
            let (kind, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
            Some(json!({ "type": "image",
                "source": { "type": "base64", "media_type": kind, "data": data } }))
        }
        None => text(part["text"].as_str().unwrap_or_default()),
    };
    parts.iter().filter_map(block).collect()
}

fn said(parts: Vec<Part<'_>>) -> Vec<Value> {
    let block = |part| match part {
        Part::Thought(thought) => Some(Value::clone(thought)),
        Part::Text(said, _) => text(said),
        Part::Call(call, _) => {
            let arguments = call["function"]["arguments"].as_str().unwrap_or_default();
            let input = serde_json::from_str(arguments).ok().filter(Value::is_object);
            // A model may have written them wrong: it was told so.
            let input = input.unwrap_or_else(|| json!({ "unreadable": arguments }));
            Some(json!({ "type": "tool_use", "id": id(&call["id"]),
                "name": call["function"]["name"], "input": input }))
        }
    };
    parts.into_iter().filter_map(block).collect()
}

impl Reader {
    pub(super) fn message(
        &mut self,
        event: &Value,
        answer: &mut Answer,
        say: &mut impl FnMut(Said),
    ) -> Result<bool> {
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => self.count(&event["message"]["usage"], answer),
            "content_block_start" => {
                self.open = event["content_block"].clone();
                self.from = answer.text.len();
                match self.open["type"].as_str() {
                    Some("tool_use") => {
                        let word = |name: &str| self.open[name].as_str().unwrap_or_default();
                        let (id, name) = (word("id").to_string(), word("name").to_string());
                        answer.calls.push(Call { id, name, ..Call::default() });
                    }
                    Some("text") => {
                        let text = self.open["text"].as_str().unwrap_or_default().to_string();
                        self.hear(&text, answer, say);
                    }
                    Some("thinking")
                        if self.parts.iter().any(|part| part["thought"].is_object()) =>
                    {
                        say(Said::Thought("\n\n"));
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let delta = &event["delta"];
                for (name, value) in delta.as_object().into_iter().flatten() {
                    let Some(more) = value.as_str().filter(|more| !more.is_empty()) else {
                        continue;
                    };
                    match name.as_str() {
                        "text" => self.hear(more, answer, say),
                        "partial_json" => {
                            if let Some(call) = answer.calls.last_mut() {
                                call.arguments.push_str(more);
                            }
                        }
                        "thinking" | "signature" => {
                            let kept = self.open[name].as_str().unwrap_or_default();
                            self.open[name] = format!("{kept}{more}").into();
                            if name == "thinking" {
                                say(Said::Thought(more));
                            }
                        }
                        _ => continue,
                    }
                    self.letters += more.len();
                }
                self.guess(answer);
            }
            // A thought that was cut has no signature: only those that end are kept.
            "content_block_stop" => {
                let open = self.open.take();
                match open["type"].as_str() {
                    Some("thinking" | "redacted_thinking") => {
                        self.parts.push(json!({ "thought": open }));
                    }
                    Some("text") => {
                        self.parts.push(json!({ "text": answer.text.len() - self.from }));
                    }
                    Some("tool_use") => {
                        // Some services give them whole at the beginning.
                        if let Some(call) = answer.calls.last_mut()
                            && call.arguments.is_empty()
                            && open["input"].as_object().is_some_and(|input| !input.is_empty())
                        {
                            call.arguments = open["input"].to_string();
                        }
                        self.parts.push(json!({ "call": true }));
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                self.count(&event["usage"], answer);
                let why = event["delta"]["stop_reason"].as_str().unwrap_or_default();
                answer.finish = match why {
                    "" => return Ok(false),
                    "max_tokens" | "model_context_window_exceeded" => "length".into(),
                    "tool_use" => "tool_calls".into(),
                    "refusal" => {
                        let details = &event["delta"]["stop_details"];
                        let why = details["explanation"].as_str().or(details["category"].as_str());
                        let why = why.map(|why| format!(": {why}")).unwrap_or_default();
                        bail!("the provider does not let this model answer{why}");
                    }
                    _ => "stop".into(),
                };
            }
            "message_stop" => return Ok(true),
            _ => {}
        }
        Ok(false)
    }

    fn hear(&mut self, more: &str, answer: &mut Answer, say: &mut impl FnMut(Said)) {
        if !more.is_empty() {
            answer.text.push_str(more);
            say(Said::Text(more));
        }
    }

    /// The tokens of the request come first, those of the answer at the end. Some services tell
    /// everything at the end.
    fn count(&mut self, told: &Value, answer: &mut Answer) {
        let count = |name: &str| told[name].as_u64().unwrap_or(0);
        let cached = count("cache_read_input_tokens");
        let input = count("input_tokens") + cached + count("cache_creation_input_tokens");
        let usage = answer.usage.get_or_insert_with(Usage::default);
        if input > 0 {
            (usage.input, usage.cached) = (input, cached);
        }
        self.counted = self.counted.max(count("output_tokens"));
        usage.output = self.counted;
    }

    /// The answer is paid also if the user stops it before the count.
    fn guess(&self, answer: &mut Answer) {
        if let Some(usage) = &mut answer.usage {
            usage.output = self.counted.max(self.letters as u64 / 4);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{model, read};
    use super::*;

    fn events(blocks: &[Value], end: &str) -> Vec<Value> {
        let start = json!({ "type": "message_start", "message": { "usage": {
            "input_tokens": 10, "cache_read_input_tokens": 80, "cache_creation_input_tokens": 5,
            "output_tokens": 1 } } });
        let blocks = blocks.iter().flat_map(|block| {
            let mut empty = block.clone();
            let mut deltas = Vec::new();
            let mut cut = |field: &str, kind: &str, name: &str| {
                if let Some(text) = block[field].as_str() {
                    deltas.push(json!({ "type": kind, name: text }));
                    empty[field] = "".into();
                }
            };
            cut("thinking", "thinking_delta", "thinking");
            cut("signature", "signature_delta", "signature");
            cut("text", "text_delta", "text");
            if block["input"].is_object() {
                let (one, two) = ("{\"a\"", ":1}");
                deltas.extend(
                    [one, two]
                        .map(|part| json!({ "type": "input_json_delta", "partial_json": part })),
                );
                empty["input"] = json!({});
            }
            let deltas = deltas
                .into_iter()
                .map(|delta| json!({ "type": "content_block_delta", "delta": delta }));
            std::iter::once(json!({ "type": "content_block_start", "content_block": empty }))
                .chain(deltas)
                .chain([json!({ "type": "content_block_stop" })])
                .collect::<Vec<_>>()
        });
        let end = json!({ "type": "message_delta", "delta": { "stop_reason": end },
            "usage": { "output_tokens": 7 } });
        let stop = json!({ "type": "message_stop" });
        std::iter::once(start).chain(blocks).chain([end, stop]).collect()
    }

    #[test]
    fn an_answer_goes_back_as_it_came() {
        let model = model(Format::Messages);
        let tools = json!([{ "type": "function", "function": { "name": "read",
            "description": "Reads", "parameters": { "anyOf": [], "properties": { "a": {} } } } }]);
        let ask = |messages: &[Value]| super::super::tests::body(&model, messages, &tools);
        let image = "data:image/png;base64,AAAA";
        let mut messages = vec![
            json!({ "role": "system", "content": "Be good" }),
            json!({ "role": "user", "content": [{ "type": "text", "text": "Look" },
                { "type": "image_url", "image_url": { "url": image } }] }),
        ];
        let first = ask(&messages);
        assert_eq!(first.body["max_tokens"], 128_000);
        assert_eq!(first.body["output_config"]["effort"], "low");
        assert_eq!(first.body["thinking"]["type"], "adaptive");
        let tool = &first.body["tools"][0];
        assert_eq!(tool["input_schema"], json!({ "properties": { "a": {} }, "type": "object" }));
        assert_eq!(first.body["system"][0]["cache_control"]["type"], "ephemeral");
        let asked = &first.body["messages"][0]["content"];
        assert_eq!(asked[1]["source"]["data"], "AAAA");
        assert_eq!(asked[1]["cache_control"]["type"], "ephemeral");

        let blocks = [
            json!({ "type": "thinking", "thinking": "hm", "signature": "s1" }),
            json!({ "type": "text", "text": "Je lis" }),
            json!({ "type": "redacted_thinking", "data": "z" }),
            json!({ "type": "thinking", "thinking": "", "signature": "s2" }),
            json!({ "type": "tool_use", "id": "t1", "name": "read", "input": { "a": 1 } }),
            json!({ "type": "tool_use", "id": "t2", "name": "read", "input": { "a": 1 } }),
        ];
        let (mut answer, reader, thoughts) = read(Format::Messages, &events(&blocks, "tool_use"));
        assert_eq!((&*answer.text, &*answer.finish), ("Je lis", "tool_calls"));
        assert_eq!(thoughts.trim(), "hm");
        assert_eq!(answer.usage, Some(Usage { input: 95, cached: 80, output: 7 }));
        reader.end(&mut answer, &model.id, &first);
        messages.push(answer.message());
        for call in ["t1", "t2"] {
            messages.push(json!({ "role": "tool", "tool_call_id": call, "content": "ok" }));
        }
        messages.push(json!({ "role": "user", "content": "And now?" }));
        let second = ask(&messages);
        let told = &second.body["messages"];
        assert_eq!(told[1]["content"], json!(blocks));
        // The results come together, before what the user adds.
        let kinds: Vec<_> = told[2]["content"].as_array().unwrap().iter().collect();
        assert_eq!(kinds.len(), 3);
        assert_eq!(
            (&kinds[1]["tool_use_id"], &kinds[2]["text"]),
            (&"t2".into(), &"And now?".into())
        );
        // The beginning is the same but for the marks.
        assert_eq!(told[0], first.body["messages"][0]);

        // After a change before it, the service would refuse the thoughts.
        messages[1]["content"] = "Something else".into();
        let left = ask(&messages).body["messages"][1]["content"].clone();
        assert_eq!(left, json!([blocks[1], blocks[4], blocks[5]]));
    }

    #[test]
    fn a_stopped_answer_is_counted_and_a_refusal_is_told() {
        let mut events = events(&[json!({ "type": "text", "text": "x".repeat(400) })], "refusal");
        let end = events.split_off(events.len() - 2);
        let (mut answer, mut reader, _) = read(Format::Messages, &events);
        assert_eq!(answer.usage.unwrap().output, 100);
        assert!(reader.read(&end[0], &mut answer, &mut |_| ()).is_err());
    }
}
