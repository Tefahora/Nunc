//! Images: files in the folder of the session, and only their names in the conversation.
//!
//! They become data again in each request. The journal so stays small and quick to read.

use std::{io::Read, path::Path};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

/// Many providers refuse a larger one.
pub const LARGEST: usize = 5 * 1024 * 1024;
const FOLDER: &str = "images";

/// The type of an image that models see, from its first bytes and not from its name.
fn kind(start: &[u8]) -> Option<(&'static str, &'static str)> {
    match start {
        [0x89, b'P', b'N', b'G', ..] => Some(("image/png", "png")),
        [0xff, 0xd8, 0xff, ..] => Some(("image/jpeg", "jpg")),
        [b'G', b'I', b'F', b'8', ..] => Some(("image/gif", "gif")),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => {
            Some(("image/webp", "webp"))
        }
        _ => None,
    }
}

fn check(bytes: &[u8]) -> Result<(&'static str, &'static str)> {
    let kind = kind(bytes).context("not a PNG, JPEG, GIF or WebP image")?;
    ensure!(bytes.len() <= LARGEST, "the image is larger than 5 MB");
    Ok(kind)
}

pub fn decode(data: &str) -> Result<Vec<u8>> {
    let bytes = STANDARD.decode(data.trim()).context("the image is not valid base64")?;
    check(&bytes)?;
    Ok(bytes)
}

/// None if the file is no image.
pub fn load(path: &Path) -> Option<Result<Vec<u8>>> {
    let mut start = [0; 12];
    let count = std::fs::File::open(path).ok()?.read(&mut start).ok()?;
    kind(&start[..count])?;
    let read = || {
        let size = std::fs::metadata(path)?.len();
        ensure!(size <= LARGEST as u64, "the image is larger than 5 MB: make it smaller first");
        Ok(std::fs::read(path)?)
    };
    Some(read())
}

/// Keeps an image in the folder of a session. Gives its part of a message.
pub fn keep(folder: &Path, bytes: &[u8]) -> Result<Value> {
    let (_, end) = check(bytes)?;
    let name = format!("{FOLDER}/{}.{end}", uuid::Uuid::new_v4().simple());
    std::fs::create_dir_all(folder.join(FOLDER))?;
    std::fs::write(folder.join(&name), bytes).context("cannot keep the image")?;
    Ok(json!({ "type": "image_url", "image_url": { "url": name } }))
}

/// As ACP tells an image.
pub fn block(bytes: &[u8]) -> Value {
    let kind = kind(bytes).map_or("image/png", |(kind, _)| kind);
    json!({ "type": "image", "mimeType": kind, "data": STANDARD.encode(bytes) })
}

/// The bytes behind a part made by `keep`.
pub fn bytes(folder: &Path, part: &Value) -> Option<Vec<u8>> {
    let name = part["image_url"]["url"].as_str()?;
    std::fs::read(folder.join(name)).ok()
}

fn is_image(part: &&Value) -> bool {
    part["type"] == "image_url"
}

pub fn count(message: &Value) -> usize {
    let parts = message["content"].as_array();
    parts.map_or(0, |parts| parts.iter().filter(is_image).count())
}

/// The words of a message, whatever its form.
pub fn text(content: &Value) -> String {
    match content {
        Value::Array(parts) => {
            let parts = parts.iter().map(|part| part["text"].as_str().unwrap_or("[image]"));
            parts.collect::<Vec<_>>().join("\n")
        }
        other => other.as_str().unwrap_or_default().into(),
    }
}

/// Makes a message ready to be sent.
pub fn fill(message: &mut Value, folder: &Path, sees: bool) {
    let Some(parts) = message["content"].as_array_mut() else {
        return;
    };
    for part in parts {
        if !is_image(&&*part) {
            continue;
        }
        *part = match bytes(folder, part) {
            Some(bytes) if sees => {
                let kind = kind(&bytes).map_or("image/png", |(kind, _)| kind);
                let url = format!("data:{kind};base64,{}", STANDARD.encode(bytes));
                json!({ "type": "image_url", "image_url": { "url": url } })
            }
            Some(_) => json!({ "type": "text", "text": "[an image that you cannot see]" }),
            None => json!({ "type": "text", "text": "[an image that is gone]" }),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_is_kept_apart_and_sent_whole() {
        let folder = std::env::temp_dir().join(format!("nunc-media-{}", uuid::Uuid::new_v4()));
        let image = [&[0x89, b'P', b'N', b'G'][..], &[7; 20]].concat();
        assert!(keep(&folder, b"text").is_err());
        assert!(keep(&folder, &[&image[..], &vec![0; LARGEST]].concat()).is_err());
        let part = keep(&folder, &image).unwrap();
        let message = json!({ "role": "user", "content": [{ "type": "text", "text": "a" }, part] });
        assert_eq!((count(&message), &*text(&message["content"])), (1, "a\n[image]"));
        let sent = |sees| {
            let mut message = message.clone();
            fill(&mut message, &folder, sees);
            message["content"][1].clone()
        };
        let url = sent(true)["image_url"]["url"].as_str().unwrap().to_string();
        let data = url.strip_prefix("data:image/png;base64,").unwrap();
        assert_eq!(decode(data).unwrap(), image);
        assert!(sent(false)["text"].as_str().unwrap().contains("cannot see"));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
