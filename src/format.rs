//! The languages that the services speak. The conversation is kept in the first one, "chat
//! completions": the others are made from it for each request, and their answers put back into it.

mod chat;
mod gemini;
mod messages;
mod responses;

use std::hash::{DefaultHasher, Hash, Hasher};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::{Answer, LEAST_OUTPUT, Request, Said};

pub use messages::VERSION;

/// What a model must get back as it gave it, and that has no place in "chat completions".
pub const KEPT: &str = "nunc";
/// Tokens that stay free at least, as the count of the service may be higher.
const MARGIN: u64 = 4_096;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    /// Nearly everybody.
    #[default]
    Chat,
    /// Anthropic.
    Messages,
    /// OpenAI.
    Responses,
    /// Google.
    Gemini,
}

/// A request in the language of its service.
pub struct Body {
    pub body: Value,
    /// Marks what stood before the answer.
    before: String,
}

/// What can be left out when a service refuses it.
#[derive(Clone, Copy, Default)]
pub struct Without {
    /// The thoughts of earlier answers.
    pub thoughts: bool,
    /// A summary of the thoughts, for the user.
    pub summary: bool,
}

impl Format {
    /// Where a model answers, at the address of a service.
    pub fn address(self, service: &str, model: &str) -> String {
        let service = service.trim_end_matches('/');
        match self {
            Self::Chat => format!("{service}/chat/completions"),
            Self::Messages => format!("{service}/messages"),
            Self::Responses => format!("{service}/responses"),
            Self::Gemini => format!("{service}/models/{model}:streamGenerateContent?alt=sse"),
        }
    }

    /// The same, from the whole address that the user wrote. That of Google changes with the model.
    pub fn given(self, address: &str, model: &str) -> String {
        if self == Self::Gemini { self.address(address, model) } else { address.into() }
    }

    pub fn body(self, request: &Request<'_>, name: &str, without: Without) -> Body {
        match self {
            Self::Chat => chat::body(request, name),
            Self::Messages => messages::body(request, name, without),
            Self::Responses => responses::body(request, name, without),
            Self::Gemini => gemini::body(request, without),
        }
    }

    pub fn reader(self) -> Reader {
        Reader { format: self, ..Reader::default() }
    }
}

/// Reads a streamed answer.
#[derive(Default)]
pub struct Reader {
    format: Format,
    /// The parts of the answer in their order: see `Kept`.
    parts: Vec<Value>,
    /// The part that comes now.
    open: Value,
    /// Where its text begins in the answer.
    from: usize,
    /// Letters that came, for an answer that is stopped before it is counted.
    letters: usize,
    counted: u64,
}

impl Reader {
    /// Gives whether the answer is whole.
    pub fn read(
        &mut self,
        event: &Value,
        answer: &mut Answer,
        say: &mut impl FnMut(Said),
    ) -> Result<bool> {
        match self.format {
            Format::Chat => {
                chat::add(answer, event, say);
                Ok(false)
            }
            Format::Messages => self.message(event, answer, say),
            Format::Responses => self.response(event, answer, say),
            // The count may come after the end.
            Format::Gemini => self.content(event, answer, say).map(|()| false),
        }
    }

    /// Keeps with the answer what must go back with it.
    pub fn end(self, answer: &mut Answer, model: &str, body: &Body) {
        let signed = |part: &Value| part["thought"].is_object() || part["with"].is_object();
        let thinks = self.parts.iter().any(signed);
        if thinks {
            let kept = json!({ "format": self.format, "model": model, "before": body.before,
                "parts": self.parts });
            answer.reasoning.insert(KEPT.into(), kept);
        }
    }
}

/// One part of an earlier answer.
enum Part<'a> {
    /// As the service gave it.
    Thought(&'a Value),
    /// The second holds what else the service told of it.
    Text(&'a str, &'a Value),
    Call(&'a Value, &'a Value),
}

/// The parts of an answer in their order. Its thoughts only go back to the model that had them,
/// and after the same conversation: the services check it, and refuse them after a change.
fn parts<'a>(message: &'a Value, format: Format, model: &str, before: &str) -> Vec<Part<'a>> {
    const NOTHING: &Value = &Value::Null;
    let text = message["content"].as_str().unwrap_or_default();
    let calls = message["tool_calls"].as_array().map_or(&[][..], Vec::as_slice);
    let kept = &message[KEPT];
    let same = kept["format"] == json!(format) && kept["model"] == model;
    if same && kept["before"] == before {
        let mut found = Vec::new();
        let (mut at, mut called) = (0, 0);
        for part in kept["parts"].as_array().into_iter().flatten() {
            if part["thought"].is_object() {
                found.push(Part::Thought(&part["thought"]));
            } else if let Some(length) = part["text"].as_u64() {
                let end = at + length as usize;
                found.extend(text.get(at..end).map(|text| Part::Text(text, &part["with"])));
                at = end;
            } else {
                found.extend(calls.get(called).map(|call| Part::Call(call, &part["with"])));
                called += 1;
            }
        }
        // Else the answer was changed since.
        if at == text.len() && called == calls.len() {
            return found;
        }
    }
    let text = (!text.is_empty()).then_some(Part::Text(text, NOTHING));
    text.into_iter().chain(calls.iter().map(|call| Part::Call(call, NOTHING))).collect()
}

/// Follows a conversation, to know later whether it is still the same.
struct Mark(DefaultHasher);

impl Mark {
    fn new(start: &Value) -> Self {
        let mut mark = Self(DefaultHasher::new());
        mark.add(start);
        mark
    }

    fn add(&mut self, value: &Value) {
        value.to_string().hash(&mut self.0);
    }

    fn told(&self) -> String {
        format!("{:016x}", self.0.finish())
    }
}

/// The name of a call, as every service accepts it: another one may have made it.
fn id(id: &Value) -> String {
    let id = id.as_str().unwrap_or_default();
    let fits = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if !id.is_empty() && id.len() <= 64 && id.chars().all(fits) {
        return id.into();
    }
    let mut hash = DefaultHasher::new();
    id.hash(&mut hash);
    format!("call_{:016x}", hash.finish())
}

/// The arguments of a tool. These services want an object, and no choice at its first level.
fn schema(tool: &Value) -> Value {
    let mut schema = tool["function"]["parameters"].clone();
    if !schema.is_object() {
        schema = json!({});
    }
    let fields = schema.as_object_mut().unwrap();
    for name in ["anyOf", "oneOf", "allOf"] {
        fields.remove(name);
    }
    fields.insert("type".into(), "object".into());
    fields.entry("properties").or_insert_with(|| json!({}));
    schema
}

/// The tokens that an answer may take: these services count the thoughts with it.
///
/// All that the model can write, as far as its context has room: the conversation is only
/// estimated, so a part of it is kept free.
fn most(request: &Request<'_>) -> u64 {
    let (model, used) = (request.model, request.used);
    let left = model.whole.saturating_sub(used + MARGIN.max(used * 15 / 100));
    let left = match left >= LEAST_OUTPUT {
        true => left,
        false => model.whole.saturating_sub(used + MARGIN).min(LEAST_OUTPUT),
    };
    model.output.min(left).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;

    pub fn model(format: Format) -> Model {
        Model {
            id: "p/m".into(),
            name: "M".into(),
            description: String::new(),
            context: 968_000,
            whole: 1_000_000,
            output: 128_000,
            efforts: vec!["low".into(), "max".into()],
            sees: true,
            price: None,
            format,
            address: String::new(),
            provider: Default::default(),
        }
    }

    #[test]
    fn an_answer_takes_the_room_that_is_left() {
        let http = &reqwest::Client::new();
        let ask = |whole: u64, output: u64, used: u64| {
            let model = &Model { whole, output, ..model(Format::Chat) };
            let (messages, tools) = (Vec::new(), &json!([]));
            most(&Request { http, model, effort: None, session: "s", messages, tools, used })
        };
        assert_eq!(ask(1_000_000, 384_000, 10_000), 384_000);
        assert_eq!(ask(1_000_000, 8_000, 10_000), 8_000);
        // The answer and the conversation share the context.
        assert_eq!(ask(200_000, 200_000, 100_000), 85_000);
        assert_eq!(ask(200_000, 200_000, 160_000), 32_000);
        assert_eq!(ask(32_000, 32_000, 20_000), 7_904);
        assert_eq!(ask(32_000, 32_000, 40_000), 1);
    }

    pub fn body(model: &Model, messages: &[Value], tools: &Value) -> Body {
        let http = &reqwest::Client::new();
        let messages = messages.to_vec();
        let request =
            Request { http, model, effort: Some("low"), session: "s", messages, tools, used: 0 };
        model.format.body(&request, "m", Without::default())
    }

    pub fn read(format: Format, events: &[Value]) -> (Answer, Reader, String) {
        let (mut answer, mut thoughts) = (Answer::default(), String::new());
        let mut reader = format.reader();
        for event in events {
            let mut say = |said: Said| {
                if let Said::Thought(text) = said {
                    thoughts.push_str(text);
                }
            };
            reader.read(event, &mut answer, &mut say).unwrap();
        }
        (answer, reader, thoughts)
    }

    #[test]
    fn thoughts_only_go_back_after_the_same_conversation() {
        let kept = json!({ "format": "messages", "model": "p/m", "before": "x", "parts": [
            { "thought": { "a": 1 } }, { "text": 2 }, { "thought": { "b": 1 } }, { "text": 1 },
            { "call": true }] });
        let mut message = json!({ "role": "assistant", "content": "été",
            "tool_calls": [{ "id": "1" }], "nunc": kept });
        let count = |message: &Value, format, model: &str, before: &str| {
            parts(message, format, model, before).len()
        };
        // The lengths do not fit the text: only the text and the call are left.
        assert_eq!(count(&message, Format::Messages, "p/m", "x"), 2);
        message["nunc"]["parts"][3]["text"] = 3.into();
        assert_eq!(count(&message, Format::Messages, "p/m", "x"), 5);
        assert_eq!(count(&message, Format::Messages, "p/m", "y"), 2);
        assert_eq!(count(&message, Format::Messages, "p/other", "x"), 2);
        assert_eq!(count(&message, Format::Responses, "p/m", "x"), 2);
    }

    #[test]
    fn the_name_of_a_call_fits_everywhere() {
        assert_eq!(id(&json!("toolu_1-a")), "toolu_1-a");
        let other = id(&json!("functions.read:0"));
        assert!(other.starts_with("call_") && other == id(&json!("functions.read:0")));
        assert!(id(&json!("a".repeat(65))).len() <= 64);
    }
}
