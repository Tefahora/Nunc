//! A message of the user: as the client gave it, and as the model gets it.

use std::path::Path;

use serde_json::{Value, json};

use crate::media;

#[derive(Default)]
pub struct Prompt {
    /// The blocks of ACP, for the one who opens the session again. Images are only named.
    pub blocks: Vec<Value>,
    /// A text, or parts when there are images.
    pub content: Value,
    /// Images that could not be taken.
    pub problems: Vec<String>,
}

impl Prompt {
    pub fn plain(text: &str) -> Self {
        let blocks = vec![json!({ "type": "text", "text": text })];
        Self { blocks, content: text.into(), problems: Vec::new() }
    }

    /// Keeps the images and the other files in the folder of the session.
    pub fn read(prompt: &Value, folder: &Path) -> Self {
        let mut all = Self::default();
        let mut parts: Vec<Value> = Vec::new();
        for block in prompt.as_array().into_iter().flatten() {
            let mut kept = block.clone();
            let text = match block["type"].as_str() {
                Some("text") => block["text"].as_str().unwrap_or_default().to_string(),
                Some("image") => {
                    let data = block["data"].as_str().unwrap_or_default();
                    let image = media::decode(data).and_then(|bytes| media::keep(folder, &bytes));
                    match image {
                        Ok(part) => {
                            all.blocks.push(part.clone());
                            parts.push(part);
                            continue;
                        }
                        Err(error) => {
                            kept = Value::Null;
                            all.problems.push(format!("{error:#}"));
                            format!("[an image that could not be used: {error:#}]")
                        }
                    }
                }
                Some("resource_link") => {
                    format!("[file: {}]", block["uri"].as_str().unwrap_or_default())
                }
                Some("resource") => {
                    let resource = &block["resource"];
                    let uri = resource["uri"].as_str().unwrap_or_default();
                    match (resource["text"].as_str(), resource["blob"].as_str()) {
                        (Some(text), _) => format!("<file uri=\"{uri}\">\n{text}\n</file>"),
                        (_, Some(blob)) => {
                            let place = keep(folder, uri, blob);
                            let link = place.as_deref().unwrap_or(uri);
                            kept = json!({ "type": "resource_link", "uri": uri,
                                "name": name(uri) });
                            format!("[file that is not a text: {link}]")
                        }
                        _ => format!("[file that is not a text: {uri}]"),
                    }
                }
                other => format!("[{} not supported by this agent]", other.unwrap_or("content")),
            };
            if !kept.is_null() {
                all.blocks.push(kept);
            }
            // Side by side, texts are one.
            match parts.last_mut() {
                Some(last) if last["type"] == "text" => {
                    last["text"] =
                        format!("{}\n{text}", last["text"].as_str().unwrap_or_default()).into();
                }
                _ => parts.push(json!({ "type": "text", "text": text })),
            }
        }
        all.content = match &mut parts[..] {
            [] => "".into(),
            [one] if one["type"] == "text" => one["text"].take(),
            _ => parts.into(),
        };
        all
    }

    /// What the user typed.
    pub fn typed(&self) -> &str {
        self.blocks.first().and_then(|block| block["text"].as_str()).unwrap_or_default()
    }

    /// For the model alone.
    pub fn add(&mut self, text: &str) {
        match &mut self.content {
            Value::Array(parts) => parts.push(json!({ "type": "text", "text": text })),
            Value::String(all) => all.push_str(text),
            other => *other = text.into(),
        }
    }

    pub fn is_empty(&self) -> bool {
        media::text(&self.content).trim().is_empty()
    }
}

fn name(uri: &str) -> String {
    let name = uri.rsplit(['/', '\\']).next().unwrap_or_default().replace("%20", " ");
    let kept = |c: char| if c.is_alphanumeric() || " .-_()".contains(c) { c } else { '_' };
    let name: String = name.chars().map(kept).collect();
    let name = name.trim_matches([' ', '.']);
    if name.is_empty() { "file".into() } else { name.chars().take(100).collect() }
}

/// So that a command can read it.
fn keep(folder: &Path, uri: &str, blob: &str) -> Option<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let bytes = STANDARD.decode(blob.trim()).ok()?;
    // A folder of its own: two files can have one name, and some names are those of devices.
    let place = folder.join("files").join(uuid::Uuid::new_v4().simple().to_string());
    std::fs::create_dir_all(&place).ok()?;
    let place = place.join(format!("_{}", name(uri)));
    std::fs::write(&place, bytes).ok()?;
    Some(place.display().to_string())
}

/// What the user sees again of a message.
pub fn shown(blocks: &[Value], folder: &Path) -> Vec<Value> {
    let blocks = blocks.iter().filter_map(|block| {
        if block["type"] == "image_url" {
            return media::bytes(folder, block).map(|bytes| media::block(&bytes));
        }
        // Some are for the model alone.
        let audience = block["annotations"]["audience"].as_array();
        let ours = audience.is_none_or(|all| all.is_empty() || all.iter().any(|it| it == "user"));
        ours.then(|| block.clone())
    });
    blocks.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_keeps_a_safe_name() {
        assert_eq!(name("file:///C:/x/My%20plan.pdf"), "My plan.pdf");
        assert_eq!(name("file:///C:/x/.."), "file");
        assert_eq!(name("a:b*c"), "a_b_c");
    }

    #[test]
    fn what_is_for_the_model_is_not_shown_again() {
        let note =
            json!({ "type": "text", "text": "n", "annotations": { "audience": ["assistant"] } });
        let prompt = json!([{ "type": "text", "text": "go" }, note]);
        let prompt = Prompt::read(&prompt, Path::new("x"));
        assert_eq!((prompt.content.as_str(), prompt.typed()), (Some("go\nn"), "go"));
        assert_eq!(shown(&prompt.blocks, Path::new("x")).len(), 1);
    }
}
