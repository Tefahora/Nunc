//! What the model shows to the user or asks them: its plan, and questions with choices.

use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};

use crate::words::Words;

const MOST_QUESTIONS: usize = 4;
const MOST_CHOICES: usize = 8;
const MOST_STEPS: usize = 30;

pub fn plan_tool() -> (&'static str, &'static str, [&'static str; 1], Value) {
    (
        "update_plan",
        "Shows the user the steps of a long work, and where it is. For a work of three steps or \
         more, not for a short one. Call it again each time that a step begins or is done, not \
         once at the end, with the whole list and one step in progress. Call it with the next \
         action, in the same answer, rather than alone.",
        ["steps"],
        json!({ "steps": { "type": "array", "minItems": 1, "maxItems": MOST_STEPS, "items": {
            "type": "object", "required": ["step", "status"], "additionalProperties": false,
            "properties": {
                "step": { "type": "string", "description": "A few words" },
                "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] },
            } } } }),
    )
}

pub fn question_tool() -> (&'static str, &'static str, [&'static str; 1], Value) {
    (
        "ask_user",
        "Asks the user to choose, and waits. Only for a decision that is theirs and changes the \
         work, when neither the project nor good sense gives the answer. They can always write \
         another answer: do not offer that. Put the choice that you advise first.",
        ["questions"],
        json!({ "questions": { "type": "array", "minItems": 1, "maxItems": MOST_QUESTIONS,
            "items": { "type": "object", "required": ["question", "choices"],
                "additionalProperties": false, "properties": {
                    "question": { "type": "string" },
                    "choices": { "type": "array", "minItems": 2, "maxItems": MOST_CHOICES,
                        "items": { "type": "object", "required": ["label"],
                            "additionalProperties": false, "properties": {
                                "label": { "type": "string" },
                                "description": { "type": "string" },
                            } } },
                    "several": { "type": "boolean", "description": "More than one can be chosen" },
                } } } }),
    )
}

/// The entries of a plan, as ACP names them.
pub fn plan(arguments: &Value) -> Result<Value> {
    let steps = arguments["steps"].as_array().context("steps is missing")?;
    ensure!((1..=MOST_STEPS).contains(&steps.len()), "give from 1 to {MOST_STEPS} steps");
    let entries = steps.iter().map(|step| {
        let text = step["step"].as_str().or(step.as_str()).unwrap_or_default().trim();
        ensure!(!text.is_empty(), "each step has a text `step`");
        let status = step["status"].as_str();
        let status = status.filter(|it| ["in_progress", "completed"].contains(it));
        let status = status.unwrap_or("pending");
        Ok(json!({ "content": text, "priority": "medium", "status": status }))
    });
    Ok(Value::Array(entries.collect::<Result<_>>()?))
}

#[derive(Debug)]
pub struct Question {
    pub text: String,
    /// A label, and what it means.
    choices: Vec<(String, Option<String>)>,
    several: bool,
}

pub fn questions(arguments: &Value) -> Result<Vec<Question>> {
    let all = arguments["questions"].as_array().context("questions is missing")?;
    ensure!((1..=MOST_QUESTIONS).contains(&all.len()), "ask from 1 to {MOST_QUESTIONS} questions");
    let read = |question: &Value| {
        let text = question["question"].as_str().unwrap_or_default().trim();
        ensure!(!text.is_empty(), "each question has a text `question`");
        let mut choices: Vec<(String, Option<String>)> = Vec::new();
        for choice in question["choices"].as_array().into_iter().flatten() {
            // Many models give a plain text.
            let label = choice["label"].as_str().or(choice.as_str()).unwrap_or_default().trim();
            if !label.is_empty() && choices.iter().all(|(known, _)| known != label) {
                let about = choice["description"].as_str().filter(|about| !about.is_empty());
                choices.push((label.into(), about.map(String::from)));
            }
        }
        ensure!(
            (2..=MOST_CHOICES).contains(&choices.len()),
            "give from 2 to {MOST_CHOICES} choices"
        );
        let several = question["several"] == true || question["several"] == "true";
        Ok(Question { text: text.into(), choices, several })
    };
    all.iter().map(read).collect()
}

/// The question as `elicitation/create` takes it. Nothing is required: the user can skip.
pub fn form(session: &str, call: &str, questions: &[Question], words: &Words) -> Value {
    let alone = questions.len() == 1;
    let mut fields = Map::new();
    for (place, question) in questions.iter().enumerate() {
        let choices = question.choices.iter().map(|(label, about)| {
            let mut choice = json!({ "const": label, "title": label });
            if let Some(about) = about {
                choice["description"] = about.as_str().into();
            }
            choice
        });
        let choices: Vec<_> = choices.collect();
        let mut field = match question.several {
            true => json!({ "type": "array", "items": { "anyOf": choices } }),
            false => json!({ "type": "string", "oneOf": choices }),
        };
        // The one of a single question is the message.
        if !alone {
            field["title"] = question.text.as_str().into();
        }
        fields.insert(format!("question_{place}"), field);
        let other = json!({ "type": "string", "title": words.other,
            "description": words.about_other });
        fields.insert(format!("question_{place}_custom"), other);
    }
    let message = if alone { &questions[0].text } else { words.several_questions };
    json!({ "sessionId": session, "toolCallId": call, "mode": "form", "message": message,
        "requestedSchema": { "type": "object", "properties": fields } })
}

/// What the model is told of the answer.
pub fn answers(questions: &[Question], answer: &Value) -> String {
    if answer["action"] != "accept" {
        return "The user did not answer. Go on with what you think best, and say what you chose."
            .into();
    }
    let content = &answer["content"];
    let told = questions.iter().enumerate().map(|(place, question)| {
        let chosen = match &content[format!("question_{place}")] {
            Value::Array(all) => all.iter().filter_map(Value::as_str).collect::<Vec<_>>(),
            one => Vec::from_iter(one.as_str()),
        };
        let own = content[format!("question_{place}_custom")].as_str().unwrap_or_default().trim();
        let answer = match (chosen.is_empty(), own.is_empty()) {
            (true, true) => "(no answer: do what you think best)".into(),
            (true, false) => own.into(),
            (false, true) => chosen.join("; "),
            (false, false) => format!("{}\nThe user adds: {own}", chosen.join("; ")),
        };
        format!("{}\n-> {answer}", question.text)
    });
    told.collect::<Vec<_>>().join("\n\n")
}
