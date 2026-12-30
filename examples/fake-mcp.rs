//! A small MCP server for the tests. With `old`, it leaves at a question that it does not know. With `long`,
//! its tools take a lot of words.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() {
    let old = std::env::args().any(|argument| argument == "old");
    let long = std::env::args().any(|argument| argument == "long");
    let more = if long { ". Never the same twice".repeat(400) } else { String::new() };
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["id"].is_null() {
            continue;
        }
        let answer = match message["method"].as_str().unwrap() {
            "initialize" => json!({ "result": { "protocolVersion": "2025-06-18",
                "capabilities": { "tools": {} }, "instructions": "Speak of the sea",
                "serverInfo": { "name": "fake", "version": "1" } } }),
            "tools/list" => json!({ "result": { "tools": [
                { "name": "remember", "description": format!("Keeps a word{more}"),
                    "inputSchema": { "type": "object", "properties": {
                        "word": { "type": "string" }, "loud": { "type": "boolean" } } } },
                { "name": "hang", "description": format!("Waits{more}"), "inputSchema": { "type": "object" } },
            ] } }),
            "tools/call" if message["params"]["name"] == "hang" => continue,
            "tools/call" => {
                let word = &message["params"]["arguments"]["word"];
                let loud = message["params"]["arguments"]["loud"] == true;
                let loud = if loud { ", loud" } else { "" };
                let place = std::env::var("FAKE_PLACE").unwrap_or_default();
                let key = std::env::var("TEST_NUNC_KEY").unwrap_or_default();
                let text =
                    format!("{word} in {place}{loud}, key [{key}], process {}", std::process::id());
                json!({ "result": { "content": [{ "type": "text", "text": text }] } })
            }
            _ if old => std::process::exit(1),
            _ => json!({ "error": { "code": -32601, "message": "unknown" } }),
        };
        let mut answer = answer;
        answer["jsonrpc"] = "2.0".into();
        answer["id"] = message["id"].clone();
        println!("{answer}");
        std::io::stdout().flush().unwrap();
    }
}
