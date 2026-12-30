//! "Generate content", the language of Google.
//! https://ai.google.dev/api/generate-content

use std::collections::HashMap;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::{Body, Format, Part, Reader, Without, id, most, parts, schema};
use crate::model::{Answer, Call, Request, Said, Usage};

const SIGN: &str = "thoughtSignature";
/// What Google takes in the place of a signature, for a call that another model made.
const UNSIGNED: &str = "skip_thought_signature_validator";

pub fn body(request: &Request<'_>, without: Without) -> Body {
    let model = request.model;
    let thinks = !model.efforts.is_empty();
    // These thoughts stay good when something changed before them, and a call without its own is
    // refused: the place is not looked at.
    let before = if without.thoughts { "none" } else { "" };
    let mut system = Vec::new();
    let mut contents: Vec<Value> = Vec::new();
    // A result is told with the name of its tool.
    let mut names = HashMap::new();
    for message in &request.messages {
        let (role, parts) = match message["role"].as_str().unwrap_or_default() {
            "system" => {
                system.extend(content(&message["content"]));
                continue;
            }
            "assistant" => {
                for call in message["tool_calls"].as_array().into_iter().flatten() {
                    names.insert(id(&call["id"]), &call["function"]["name"]);
                }
                ("model", said(parts(message, Format::Gemini, &model.id, before), thinks))
            }
            "tool" => {
                let id = id(&message["tool_call_id"]);
                let name = names.get(&id).copied().cloned().unwrap_or_else(|| "tool".into());
                let output = message["content"].as_str().unwrap_or_default();
                let result = json!({ "id": id, "name": name, "response": { "output": output } });
                ("user", vec![json!({ "functionResponse": result })])
            }
            _ => ("user", content(&message["content"])),
        };
        if parts.is_empty() {
            continue;
        }
        // The results of all the calls of one answer must be in one message.
        match contents.last_mut().filter(|last| role == "user" && last["role"] == role) {
            Some(last) => last["parts"].as_array_mut().unwrap().extend(parts),
            None => contents.push(json!({ "role": role, "parts": parts })),
        }
    }
    let tools = request.tools.as_array().into_iter().flatten().map(|tool| {
        let function = &tool["function"];
        json!({ "name": function["name"], "description": function["description"],
            "parametersJsonSchema": schema(tool) })
    });
    let tools: Vec<_> = tools.collect();
    let mut body = json!({
        "contents": contents,
        "generationConfig": { "maxOutputTokens": most(request) },
    });
    if !system.is_empty() {
        body["systemInstruction"] = json!({ "parts": system });
    }
    if !tools.is_empty() {
        body["tools"] = json!([{ "functionDeclarations": tools }]);
    }
    if thinks {
        let mut thinking = json!({ "includeThoughts": !without.summary });
        if let Some(effort) = request.effort {
            thinking["thinkingLevel"] = effort.to_uppercase().into();
        }
        body["generationConfig"]["thinkingConfig"] = thinking;
    }
    Body { body, before: String::new() }
}

fn content(content: &Value) -> Vec<Value> {
    let text = |text: &str| (!text.is_empty()).then(|| json!({ "text": text }));
    let Some(parts) = content.as_array() else {
        return text(content.as_str().unwrap_or_default()).into_iter().collect();
    };
    let part = |part: &Value| match part["image_url"]["url"].as_str() {
        // The only kind of image of Nunc that Google refuses.
        Some(url) if url.starts_with("data:image/gif") => text("[a GIF, that you cannot see]"),
        Some(url) => {
            let (kind, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
            Some(json!({ "inlineData": { "mimeType": kind, "data": data } }))
        }
        None => text(part["text"].as_str().unwrap_or_default()),
    };
    parts.iter().filter_map(part).collect()
}

fn said(parts: Vec<Part<'_>>, thinks: bool) -> Vec<Value> {
    let mut found = Vec::new();
    let mut called = false;
    for part in parts {
        let (mut part, with) = match part {
            Part::Thought(thought) => (thought.clone(), &Value::Null),
            Part::Text("", with) if with.is_null() => continue,
            Part::Text(text, with) => (json!({ "text": text }), with),
            Part::Call(call, with) => {
                let arguments = call["function"]["arguments"].as_str().unwrap_or_default();
                let args = serde_json::from_str(arguments).ok().filter(Value::is_object);
                let args = args.unwrap_or_else(|| json!({ "unreadable": arguments }));
                let mut part = json!({ "functionCall": { "id": id(&call["id"]),
                    "name": call["function"]["name"], "args": args } });
                // Only the first of several has one.
                if thinks && !std::mem::replace(&mut called, true) {
                    part[SIGN] = UNSIGNED.into();
                }
                (part, with)
            }
        };
        if with[SIGN].is_string() {
            part[SIGN] = with[SIGN].clone();
        }
        found.push(part);
    }
    found
}

impl Reader {
    pub(super) fn content(
        &mut self,
        event: &Value,
        answer: &mut Answer,
        say: &mut impl FnMut(Said),
    ) -> Result<()> {
        const NOT_LET: &str = "the provider does not let this model answer";
        if let Some(usage) = usage(&event["usageMetadata"]) {
            answer.usage = Some(usage);
        }
        if let Some(why) = event["promptFeedback"]["blockReason"].as_str() {
            bail!("{NOT_LET}: {why}");
        }
        let candidate = &event["candidates"][0];
        for part in candidate["content"]["parts"].as_array().into_iter().flatten() {
            self.part(part, answer, say);
        }
        answer.finish = match candidate["finishReason"].as_str().unwrap_or_default() {
            "" => return Ok(()),
            "STOP" if !answer.calls.is_empty() => "tool_calls",
            // It wrote a call that cannot be read: without a word more, it is asked again.
            "STOP" | "MALFORMED_FUNCTION_CALL" | "MALFORMED_RESPONSE" | "UNEXPECTED_TOOL_CALL" => {
                "stop"
            }
            "MAX_TOKENS" | "CONTINUATION" => "length",
            why => match candidate["finishMessage"].as_str() {
                Some(more) => bail!("{NOT_LET}: {why}: {more}"),
                None => bail!("{NOT_LET}: {why}"),
            },
        }
        .into();
        Ok(())
    }

    fn part(&mut self, part: &Value, answer: &mut Answer, say: &mut impl FnMut(Said)) {
        let sign = part[SIGN].as_str().filter(|sign| !sign.is_empty());
        let with = sign.map_or(Value::Null, |sign| json!({ SIGN: sign }));
        let call = &part["functionCall"];
        if call.is_object() {
            let word = |name: &str| call[name].as_str().unwrap_or_default().to_string();
            let args = Some(&call["args"]).filter(|args| args.is_object());
            answer.calls.push(Call {
                id: word("id"),
                name: word("name"),
                arguments: args.map_or_else(|| "{}".into(), Value::to_string),
                ..Call::default()
            });
            self.parts.push(json!({ "call": true, "with": with }));
            return;
        }
        let Some(text) = part["text"].as_str().filter(|text| !text.is_empty() || sign.is_some())
        else {
            return;
        };
        if part["thought"] == true {
            say(Said::Thought(text));
            // Without a signature it is only a summary for the user.
            if sign.is_some() {
                self.parts.push(json!({ "thought": part }));
            }
            return;
        }
        if !text.is_empty() {
            answer.text.push_str(text);
            say(Said::Text(text));
        }
        // A signature stays with the piece it came with.
        let last = self.parts.last_mut().filter(|last| last["with"].is_null());
        match last.filter(|last| last["text"].is_u64() && sign.is_none()) {
            Some(last) => {
                last["text"] = (last["text"].as_u64().unwrap() + text.len() as u64).into()
            }
            None => self.parts.push(json!({ "text": text.len(), "with": with })),
        }
    }
}

fn usage(usage: &Value) -> Option<Usage> {
    let count = |name: &str| usage[name].as_u64().unwrap_or(0);
    let input = usage["promptTokenCount"].as_u64()? + count("toolUsePromptTokenCount");
    let output = count("candidatesTokenCount") + count("thoughtsTokenCount");
    Some(Usage { input, cached: count("cachedContentTokenCount").min(input), output })
}

#[cfg(test)]
mod tests {
    use super::super::tests::{model, read};
    use super::*;

    #[test]
    fn an_answer_goes_back_as_it_came() {
        let model = model(Format::Gemini);
        let tools = json!([{ "type": "function", "function": { "name": "read",
            "description": "Reads", "parameters": { "type": "object" } } }]);
        let ask = |messages: &[Value]| super::super::tests::body(&model, messages, &tools);
        let image = |kind: &str| {
            json!({ "type": "image_url",
                "image_url": { "url": format!("data:image/{kind};base64,AA") } })
        };
        let mut messages = vec![
            json!({ "role": "system", "content": "Be good" }),
            json!({ "role": "user", "content": [image("png"), image("gif")] }),
        ];
        let first = ask(&messages);
        assert_eq!(first.body["systemInstruction"]["parts"][0]["text"], "Be good");
        let thinking = json!({ "includeThoughts": true, "thinkingLevel": "LOW" });
        assert_eq!(first.body["generationConfig"]["thinkingConfig"], thinking);
        let asked = &first.body["contents"][0]["parts"];
        assert_eq!(asked[0]["inlineData"], json!({ "mimeType": "image/png", "data": "AA" }));
        assert!(asked[1]["text"].is_string());

        let call = |id: &str| json!({ "id": id, "name": "read", "args": { "a": 1 } });
        let event = |parts: Value| json!({ "candidates": [{ "content": { "parts": parts } }] });
        let events = [
            event(json!([{ "text": "hm", "thought": true }])),
            event(json!([{ "text": "Je " }])),
            event(json!([{ "text": "lis" }])),
            event(json!([{ "text": "", SIGN: "s0" }])),
            event(
                json!([{ "functionCall": call("c1"), SIGN: "s1" }, { "functionCall": call("c2") }]),
            ),
            json!({ "candidates": [{ "finishReason": "STOP" }], "usageMetadata": {
                "promptTokenCount": 9, "cachedContentTokenCount": 4, "candidatesTokenCount": 2,
                "thoughtsTokenCount": 3 } }),
        ];
        let (mut answer, reader, thoughts) = read(Format::Gemini, &events);
        assert_eq!((&*answer.text, &*answer.finish, &*thoughts), ("Je lis", "tool_calls", "hm"));
        assert_eq!(answer.usage, Some(Usage { input: 9, cached: 4, output: 5 }));
        reader.end(&mut answer, &model.id, &first);
        messages.push(answer.message());
        for call in ["c1", "c2"] {
            messages.push(json!({ "role": "tool", "tool_call_id": call, "content": "ok" }));
        }
        // Also after a change before it.
        messages[1]["content"] = "Something else".into();
        let contents = ask(&messages).body["contents"].clone();
        let whole = json!([{ "text": "Je lis" }, { "text": "", SIGN: "s0" },
            { "functionCall": call("c1"), SIGN: "s1" }, { "functionCall": call("c2") }]);
        assert_eq!(contents[1], json!({ "role": "model", "parts": whole }));
        let results = contents[2]["parts"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        let result = json!({ "id": "c2", "name": "read", "response": { "output": "ok" } });
        assert_eq!(results[1]["functionResponse"], result);

        messages[2]["nunc"]["model"] = "p/other".into();
        let parts = ask(&messages).body["contents"][1]["parts"].clone();
        assert_eq!((parts[1][SIGN].as_str(), parts[2][SIGN].as_str()), (Some(UNSIGNED), None));
    }

    #[test]
    fn what_google_blocks_is_told() {
        let hear = |event: Value| {
            Format::Gemini.reader().read(&event, &mut Answer::default(), &mut |_| ()).map(|_| ())
        };
        let told = hear(json!({ "promptFeedback": { "blockReason": "SAFETY" } })).unwrap_err();
        assert!(told.to_string().ends_with("SAFETY"));
        assert!(hear(json!({ "candidates": [{ "finishReason": "SPII" }] })).is_err());
        assert!(hear(json!({ "candidates": [{ "finishReason": "MAX_TOKENS" }] })).is_ok());
    }
}
