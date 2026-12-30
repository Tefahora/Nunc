//! "Responses", the language of OpenAI.
//! https://platform.openai.com/docs/api-reference/responses

use anyhow::Result;
use serde_json::{Value, json};

use super::{Body, Format, Mark, Part, Reader, Without, id, most, parts, schema};
use crate::model::{self, Answer, Call, Request, Said, Usage};

/// What the service tells of a part besides its words.
const BESIDES: [&str; 3] = ["id", "status", "phase"];

pub fn body(request: &Request<'_>, name: &str, without: Without) -> Body {
    let model = request.model;
    let tools = request.tools.as_array().into_iter().flatten().map(|tool| {
        json!({ "type": "function", "name": tool["function"]["name"],
            "description": tool["function"]["description"], "parameters": schema(tool),
            // Else every argument would be required.
            "strict": false })
    });
    let tools: Vec<_> = tools.collect();
    let mut instructions = String::new();
    let mut input: Vec<Value> = Vec::new();
    let mut mark = Mark::new(&json!(tools));
    for message in &request.messages {
        let items = match message["role"].as_str().unwrap_or_default() {
            "system" => {
                let text = message["content"].as_str().unwrap_or_default();
                instructions.push_str(text);
                mark.add(&text.into());
                continue;
            }
            "assistant" => {
                let before = if without.thoughts { String::new() } else { mark.told() };
                let parts = parts(message, Format::Responses, &model.id, &before);
                parts.into_iter().map(said).collect()
            }
            "tool" => vec![json!({ "type": "function_call_output",
                "call_id": id(&message["tool_call_id"]),
                "output": message["content"].as_str().unwrap_or_default() })],
            _ => vec![json!({ "role": "user", "content": content(&message["content"]) })],
        };
        for item in items.iter().filter(|item| item["type"] != "reasoning") {
            mark.add(item);
        }
        input.extend(items);
    }
    let mut body = json!({
        "model": name,
        "instructions": instructions,
        "input": input,
        "stream": true,
        // The service keeps nothing: the conversation is here.
        "store": false,
        "max_output_tokens": most(request),
        "prompt_cache_key": request.session.chars().take(64).collect::<String>(),
    });
    if !tools.is_empty() {
        body["tools"] = tools.into();
    }
    if !model.efforts.is_empty() {
        body["include"] = json!(["reasoning.encrypted_content"]);
        let mut reasoning = json!({});
        if !without.summary {
            reasoning["summary"] = "auto".into();
        }
        if let Some(effort) = request.effort {
            reasoning["effort"] = effort.into();
        }
        body["reasoning"] = reasoning;
    }
    Body { body, before: mark.told() }
}

fn content(content: &Value) -> Value {
    let Some(parts) = content.as_array() else {
        return content.clone();
    };
    let part = |part: &Value| match part["image_url"]["url"].as_str() {
        Some(url) => json!({ "type": "input_image", "detail": "auto", "image_url": url }),
        None => json!({ "type": "input_text", "text": part["text"] }),
    };
    parts.iter().map(part).collect()
}

fn said(part: Part<'_>) -> Value {
    let (mut item, with) = match part {
        Part::Thought(thought) => return thought.clone(),
        Part::Text(text, with) => {
            let item = json!({ "type": "message", "role": "assistant",
                "content": [{ "type": "output_text", "text": text, "annotations": [] }] });
            (item, with)
        }
        Part::Call(call, with) => {
            let function = &call["function"];
            let item = json!({ "type": "function_call", "call_id": id(&call["id"]),
                "name": function["name"], "arguments": function["arguments"] });
            (item, with)
        }
    };
    for (name, value) in with.as_object().into_iter().flatten() {
        item[name] = value.clone();
    }
    item
}

impl Reader {
    pub(super) fn response(
        &mut self,
        event: &Value,
        answer: &mut Answer,
        say: &mut impl FnMut(Said),
    ) -> Result<bool> {
        let delta = event["delta"].as_str().unwrap_or_default();
        match event["type"].as_str().unwrap_or_default() {
            "response.output_item.added" => self.from = answer.text.len(),
            "response.output_text.delta" | "response.refusal.delta" if !delta.is_empty() => {
                answer.text.push_str(delta);
                say(Said::Text(delta));
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta"
                if !delta.is_empty() =>
            {
                self.letters += delta.len();
                say(Said::Thought(delta));
            }
            "response.reasoning_summary_part.added" if self.letters > 0 => {
                say(Said::Thought("\n\n"));
            }
            "response.output_item.done" => self.item(&event["item"], answer),
            kind @ ("response.completed" | "response.incomplete") => {
                let response = &event["response"];
                answer.usage = usage(&response["usage"]);
                answer.finish = match response["incomplete_details"]["reason"].as_str() {
                    Some("content_filter") => {
                        anyhow::bail!("the provider does not let this model answer")
                    }
                    _ if kind == "response.incomplete" => "length",
                    _ if answer.calls.is_empty() => "stop",
                    _ => "tool_calls",
                }
                .into();
                return Ok(true);
            }
            "response.failed" => return Err(model::stopped(&event["response"])),
            "error" => return Err(model::stopped(event)),
            _ => {}
        }
        Ok(false)
    }

    fn item(&mut self, item: &Value, answer: &mut Answer) {
        let mut with = json!({});
        for name in BESIDES.iter().filter(|name| item[**name].is_string()) {
            with[name] = item[name].clone();
        }
        match item["type"].as_str().unwrap_or_default() {
            // Without its hidden part, the service would look for it, and it keeps nothing.
            "reasoning" if item["encrypted_content"].is_string() => {
                self.parts.push(json!({ "thought": item }));
            }
            "message" => {
                self.parts.push(json!({ "text": answer.text.len() - self.from, "with": with }));
                self.from = answer.text.len();
            }
            "function_call" => {
                let word = |name: &str| item[name].as_str().unwrap_or_default().to_string();
                answer.calls.push(Call {
                    id: word("call_id"),
                    name: word("name"),
                    arguments: word("arguments"),
                    ..Call::default()
                });
                self.parts.push(json!({ "call": true, "with": with }));
            }
            _ => {}
        }
    }
}

fn usage(usage: &Value) -> Option<Usage> {
    let input = usage["input_tokens"].as_u64()?;
    let cached = usage["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
    let output = usage["output_tokens"].as_u64().unwrap_or(0);
    Some(Usage { input, cached: cached.min(input), output })
}

#[cfg(test)]
mod tests {
    use super::super::tests::{model, read};
    use super::*;

    #[test]
    fn an_answer_goes_back_as_it_came() {
        let model = model(Format::Responses);
        let tools = json!([{ "type": "function", "function": { "name": "read",
            "description": "Reads", "parameters": { "type": "object" } } }]);
        let ask = |messages: &[Value]| super::super::tests::body(&model, messages, &tools);
        let mut messages = vec![
            json!({ "role": "system", "content": "Be good" }),
            json!({ "role": "user", "content": [{ "type": "text", "text": "Look" },
                { "type": "image_url", "image_url": { "url": "data:a" } }] }),
        ];
        let first = ask(&messages);
        assert_eq!(first.body["instructions"], "Be good");
        assert_eq!(first.body["reasoning"], json!({ "summary": "auto", "effort": "low" }));
        assert_eq!(
            (&first.body["store"], &first.body["tools"][0]["strict"]),
            (&false.into(), &false.into())
        );
        assert_eq!(first.body["input"][0]["content"][1]["image_url"], "data:a");

        let items = [
            json!({ "type": "reasoning", "id": "rs", "summary": [], "encrypted_content": "e" }),
            json!({ "type": "message", "role": "assistant", "content": [{ "type": "output_text",
                "text": "Je lis", "annotations": [] }], "id": "msg", "status": "completed",
                "phase": "commentary" }),
            json!({ "type": "function_call", "call_id": "c1", "name": "read",
                "arguments": "{\"a\":1}", "id": "fc", "status": "completed" }),
        ];
        let done = |item: &Value| json!({ "type": "response.output_item.done", "item": item });
        let events = [
            json!({ "type": "response.reasoning_summary_part.added" }),
            json!({ "type": "response.reasoning_summary_text.delta", "delta": "hm" }),
            done(&items[0]),
            json!({ "type": "response.output_item.added" }),
            json!({ "type": "response.output_text.delta", "delta": "Je " }),
            json!({ "type": "response.output_text.delta", "delta": "lis" }),
            done(&items[1]),
            done(&items[2]),
            json!({ "type": "response.completed", "response": { "error": null, "usage": {
                "input_tokens": 9, "input_tokens_details": { "cached_tokens": 4 },
                "output_tokens": 2 } } }),
        ];
        let (mut answer, reader, thoughts) = read(Format::Responses, &events);
        assert_eq!((&*answer.text, &*answer.finish, &*thoughts), ("Je lis", "tool_calls", "hm"));
        assert_eq!(answer.usage, Some(Usage { input: 9, cached: 4, output: 2 }));
        reader.end(&mut answer, &model.id, &first);
        messages.push(answer.message());
        messages.push(json!({ "role": "tool", "tool_call_id": "c1", "content": "ok" }));
        let input = ask(&messages).body["input"].clone();
        assert_eq!(input.as_array().unwrap()[1..4], items);
        assert_eq!(input[4]["output"], "ok");

        // Another model gets the words alone.
        messages[2]["nunc"]["model"] = "p/other".into();
        let input = ask(&messages).body["input"].clone();
        assert_eq!(input.as_array().unwrap().len(), 4);
        assert!(input[1]["id"].is_null() && input[2]["id"].is_null());
    }

    #[test]
    fn a_failure_and_a_cut_are_told() {
        let mut reader = Format::Responses.reader();
        let mut answer = Answer::default();
        let mut hear = |event: Value| reader.read(&event, &mut answer, &mut |_| ());
        let error = json!({ "code": "context_length_exceeded", "message": "Your input exceeds the context window" });
        let failed = hear(json!({ "type": "response.failed", "response": { "error": error } }));
        assert!(failed.unwrap_err().is::<model::TooLong>());
        let cut = json!({ "type": "response.incomplete", "response": {
            "incomplete_details": { "reason": "max_output_tokens" } } });
        assert!(hear(cut).unwrap());
        assert_eq!(answer.finish, "length");
    }
}
