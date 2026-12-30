//! `nunc config`: reads and changes the simple settings of `config.toml`, and leaves the rest of
//! the file as the user wrote it.

use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, Result, bail, ensure};
use toml::{Spanned, Value};

use crate::config::{self, Config, EXAMPLE, Provider};

pub const HELP: &str = "\
nunc config                  shows the settings
nunc config NAME VALUE       changes one, for the next conversation
nunc config NAME --usual     goes back to its usual value";

/// Those with one value. The others are blocks, to write in the file.
fn all(config: &Config) -> Vec<(&'static str, Value)> {
    let text = |text: Option<&str>| Value::String(text.unwrap_or_default().into());
    let number = |number: u64| Value::Integer(number as i64);
    let bash = config.bash.as_ref().map(|path| path.to_string_lossy());
    vec![
        ("model", text(config.model.as_deref())),
        ("mode", text(Some(&config.mode))),
        ("auto_model", text(config.auto_model.as_deref())),
        ("language", text(Some(&config.language))),
        ("compact_at", number(config.compact_at)),
        ("context_limit", number(config.context_limit)),
        ("delegate", Value::Boolean(config.delegate)),
        ("delegate_model", text(config.delegate_model.as_deref())),
        ("suggestions", Value::Boolean(config.suggestions)),
        ("file_tools", Value::Boolean(config.file_tools)),
        ("bash", text(bash.as_deref())),
        ("check_seconds", number(config.check_seconds)),
        ("catalog", text(Some(&config.catalog))),
    ]
}

fn shown(value: &Value) -> String {
    match value {
        Value::String(text) if text.is_empty() => "(none)".into(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The line that shows a setting as a comment, without its end.
fn comment<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    // After the first block, a line would belong to it.
    let lines = text.lines().take_while(|line| !line.trim_start().starts_with('['));
    lines.into_iter().find(|line| {
        let rest = line.strip_prefix('#').map(str::trim_start);
        let rest = rest.and_then(|line| line.strip_prefix(name)).map(str::trim_start);
        rest.is_some_and(|rest| rest.starts_with('='))
    })
}

/// The text of the file with this value, or without the setting.
fn change(text: &str, name: &str, value: Option<&Value>) -> Result<String> {
    let there: BTreeMap<String, Spanned<Value>> = toml::from_str(text)?;
    let mut text = text.to_string();
    match (there.get(name).map(Spanned::span), value) {
        (Some(span), Some(value)) => text.replace_range(span, &value.to_string()),
        (Some(span), None) => {
            let start = text[..span.start].rfind('\n').map_or(0, |at| at + 1);
            let end = text[span.end..].find('\n').map_or(text.len(), |at| span.end + at + 1);
            let usual = match comment(text.as_str(), name) {
                Some(_) => None,
                None => comment(EXAMPLE, name),
            };
            text.replace_range(start..end, &usual.map(|it| format!("{it}\n")).unwrap_or_default());
        }
        (None, Some(value)) => {
            let line = format!("{name} = {value}");
            match comment(&text, name) {
                Some(old) => {
                    let start = old.as_ptr() as usize - text.as_ptr() as usize;
                    text.replace_range(start..start + old.len(), &line);
                }
                None => text.insert_str(0, &format!("{line}\n")),
            }
        }
        (None, None) => {}
    }
    Ok(text)
}

pub fn set(home: &Path, name: &str, wanted: &str) -> Result<()> {
    let usual = all(&Config::default());
    let kind = usual.iter().find(|(known, _)| *known == name).map(|(_, value)| value);
    let kind = kind.with_context(|| {
        let names: Vec<_> = usual.iter().map(|(name, _)| *name).collect();
        format!("no simple setting {name}. There are: {}", names.join(", "))
    })?;
    let value = match (wanted, kind) {
        ("--usual", _) => None,
        (_, Value::String(_)) => {
            let is_model = name.ends_with("model");
            ensure!(!is_model || wanted.contains('/'), "a model is written provider/model");
            Some(Value::String(wanted.into()))
        }
        _ => {
            let read = toml::from_str::<BTreeMap<String, Value>>(&format!("value = {wanted}"));
            let read = read.ok().filter(|all| all.len() == 1);
            let read = read.and_then(|mut all| all.remove("value"));
            Some(read.with_context(|| format!("{wanted} is no value for {name}"))?)
        }
    };
    rewrite(home, &format!("{wanted} is no value for {name}"), |text| {
        change(text, name, value.as_ref())
    })
}

/// Adds a service at the end of the file.
pub fn add(home: &Path, service: &Provider) -> Result<()> {
    let text = |text: &str| Value::String(text.into()).to_string();
    let mut block = format!(
        "\n[[provider]]\nid = {}\nname = {}\nmodels = {}\nchat = {}\n",
        text(&service.id),
        text(&service.name),
        text(&service.models),
        text(&service.chat)
    );
    if let Some(key) = &service.key_env {
        block.push_str(&format!("key_env = {}\n", text(key)));
    }
    for own in &service.own {
        block.push_str(&format!("[[provider.model]]\nid = {}\n", text(&own.id)));
    }
    rewrite(home, "this service cannot be written", |old| {
        let end = if old.is_empty() || old.ends_with('\n') { "" } else { "\n" };
        Ok(format!("{old}{end}{block}"))
    })
}

/// Takes a service out of the file, with the settings that name its models.
pub fn remove(home: &Path, id: &str) -> Result<()> {
    rewrite(home, "this service cannot be removed", |text| {
        without(text, id).with_context(|| format!("remove {id} by hand, in config.toml"))
    })?;
    let _ = std::fs::remove_file(home.join(format!("models-{id}.json")));
    let text = std::fs::read_to_string(home.join("config.toml"))?;
    for (name, value) in all(&Config::read(&text)?) {
        let its = value.as_str().and_then(|it| it.split_once('/')).is_some_and(|(it, _)| it == id);
        if its && name.ends_with("model") {
            set(home, name, "--usual")?;
        }
    }
    Ok(())
}

/// None if its block cannot be told from the rest.
fn without(text: &str, id: &str) -> Option<String> {
    let mut wanted: toml::Table = text.parse().ok()?;
    let services = wanted.get_mut("provider")?.as_array_mut()?;
    let index = services.iter().position(|it| it.get("id").and_then(Value::as_str) == Some(id))?;
    services.remove(index);
    if services.is_empty() {
        wanted.remove("provider");
    }

    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let header = |line: &str| line.split('#').next().unwrap_or_default().replace([' ', '\t'], "");
    let begins = |line: &&str| header(line).trim_end() == "[[provider]]";
    let (mut start, _) = lines.iter().enumerate().filter(|(_, line)| begins(line)).nth(index)?;
    let ends = |line: &&str| {
        let line = header(line);
        line.starts_with('[') && !line.starts_with("[provider.") && !line.starts_with("[[provider.")
    };
    let after = lines[start + 1..].iter().position(ends);
    let mut end = after.map_or(lines.len(), |at| start + 1 + at);
    // What is said just before the next block is about that one.
    let is_said = |line: &str| line.trim().is_empty() || line.trim_start().starts_with('#');
    while end > start + 1 && is_said(lines[end - 1]) {
        end -= 1;
    }
    if start > 0 && lines[start - 1].trim().is_empty() {
        start -= 1;
    }
    let new = [&lines[..start], &lines[end..]].concat().concat();
    (new.parse::<toml::Table>().ok()? == wanted).then_some(new)
}

fn rewrite(home: &Path, refused: &str, new: impl Fn(&str) -> Result<String>) -> Result<()> {
    config::example(home);
    let path = home.join("config.toml");
    let shown = path.display();
    let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {shown}"))?;
    let text = text.trim_start_matches('\u{feff}').to_string();
    Config::read(&text).with_context(|| format!("{shown} has a mistake to correct first"))?;
    let new = new(&text)?;
    // Never a file that Nunc would then refuse.
    Config::read(&new).with_context(|| refused.to_string())?;
    if new != text {
        let draft = home.join(format!("config.{}.tmp", std::process::id()));
        let done = std::fs::write(&draft, new).and_then(|()| std::fs::rename(&draft, &path));
        if done.is_err() {
            let _ = std::fs::remove_file(&draft);
        }
        done.with_context(|| format!("cannot write {shown}"))?;
    }
    Ok(())
}

pub fn command(arguments: &[String]) -> Result<i32> {
    let home = config::home()?;
    match arguments {
        [] => {}
        [name, wanted] => set(&home, name, wanted)?,
        _ => bail!("{HELP}"),
    }
    let only = arguments.first();
    let usual = all(&Config::default());
    for ((name, value), (_, usual)) in all(&Config::load()?).iter().zip(&usual) {
        if only.is_none_or(|only| only == name) {
            let mark = if value == usual { "" } else { "  (changed)" };
            println!("{name:<16}{}{mark}", shown(value));
        }
    }
    if only.is_none() {
        println!("\n{}", home.join("config.toml").display());
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_goes_alone() {
        let one = "\n[[provider]] # mine\nid = 'a'\nchat = 'x'\n[[provider.model]]\nid = 'm'\n";
        let two = "\n[[ provider ]]\nid = 'b'\nchat = 'y'\n";
        let rest = "\n# About the tools.\n[[mcp]]\nname = 'a'\n";
        let all = format!("check_seconds = 3\n{one}{two}{rest}");
        assert_eq!(without(&all, "a").unwrap(), format!("check_seconds = 3\n{two}{rest}"));
        assert_eq!(without(&all, "b").unwrap(), format!("check_seconds = 3\n{one}{rest}"));
        assert_eq!(without(&all, "c"), None);
        // Written in another way: not touched.
        assert_eq!(without("provider = [{ id = 'a', chat = 'x' }]", "a"), None);
        assert_eq!(without("x = '''\n[[provider]]\n'''\n[[provider]]\nid = 'a'", "a"), None);
    }

    #[test]
    fn a_setting_changes_alone_and_comes_back() {
        let set = |text: &str, name: &str, value: Value| change(text, name, Some(&value)).unwrap();
        for (name, value) in all(&Config::default()) {
            if name == "file_tools" || name == "catalog" {
                continue;
            }
            // In its place, and everything else as it was.
            let new = set(EXAMPLE, name, value);
            assert_eq!(new.lines().count(), EXAMPLE.lines().count(), "{name}");
            assert!(new.lines().any(|line| line.starts_with(&format!("{name} = "))));
            assert_eq!(change(&new, name, None).unwrap(), EXAMPLE);
        }

        let own =
            "compact_at = 60 # mine\r\n[checks]\r\n# check_seconds = 3\r\n'C:\\a' = \"x\"\r\n";
        let new = set(own, "compact_at", Value::Integer(50));
        assert_eq!(new, own.replace("60", "50"));
        let new = set(own, "check_seconds", Value::Integer(9));
        assert_eq!(new, format!("check_seconds = 9\n{own}"));
        assert_eq!(Config::read(&new).unwrap().check_seconds, 9);
    }
}
