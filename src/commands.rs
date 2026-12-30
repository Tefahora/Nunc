//! What the user can ask with a word that begins with `/`.

use std::{os::windows::process::CommandExt, path::Path, process::Stdio, time::Duration};

use anyhow::{Result, bail};
use serde_json::{Value, json};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::{context, files, shell, words::Words};

/// One of them, with what follows it.
#[derive(Clone, Debug, PartialEq)]
pub enum Order {
    Compact(String),
    Init,
    Status,
    Mcp,
    Review(String),
}

/// Anything else is a message for the model, as a path that begins with `/`.
pub fn read(text: &str) -> Option<Order> {
    let text = text.trim();
    let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let rest = rest.trim().to_string();
    match name {
        "/compact" => Some(Order::Compact(rest)),
        "/init" => Some(Order::Init),
        "/status" => Some(Order::Status),
        "/mcp" => Some(Order::Mcp),
        "/review" => Some(Order::Review(rest)),
        _ => None,
    }
}

/// As ACP offers them.
pub fn offered(words: &Words) -> Value {
    json!([
        { "name": "compact", "description": words.compact,
            "input": { "hint": words.what_to_keep } },
        { "name": "init", "description": words.init },
        { "name": "review", "description": words.review,
            "input": { "hint": words.what_to_review } },
        { "name": "status", "description": words.status },
        { "name": "mcp", "description": words.mcp },
    ])
}

/// What `/init` asks the model.
pub fn init() -> String {
    format!(
        "{}: the user asks for /init]\nWrite the file AGENTS.md at the root of the first project \
         folder: what a coding agent must know to work here, and would not find by itself in a \
         minute.\n\
         - Look first: the README, the files of the build and of the tests, the settings, the \
         main folders, and the instructions that already exist for other agents.\n\
         - Say how to build, to run, to check, and to run one test alone, with exact commands.\n\
         - Say how the parts fit together when this needs several files to be seen, and the \
         conventions and traps that are particular to this project.\n\
         - Leave out what any developer knows, lists of files, and what you did not see: invent \
         nothing. Aim at less than 60 lines, in the language of the documents of the project.\n\
         - If AGENTS.md exists, keep what the user wrote there and only correct or complete it.\n\
         Then tell in a few lines what you wrote.",
        context::OURS
    )
}

const GIT: Duration = Duration::from_secs(30);
/// Of the changes, in letters: the beginning and the end.
const SHOWN: (usize, usize) = (60_000, 15_000);
const NAMES: usize = 100;

/// None if Git refuses, is missing or lasts too long.
async fn git(root: &Path, arguments: &[&str]) -> Option<String> {
    let mut command = std::process::Command::new("git");
    // A project must not start its own programs here.
    command
        .args(["-c", "core.fsmonitor=false", "-c", "core.quotepath=false", "--no-pager"])
        .args(arguments)
        .current_dir(root)
        .stdin(Stdio::null())
        .envs(shell::git_settings())
        .creation_flags(CREATE_NO_WINDOW);
    for name in shell::secrets() {
        command.env_remove(name);
    }
    let output = tokio::process::Command::from(command).kill_on_drop(true).output();
    let output = tokio::time::timeout(GIT, output).await.ok()?.ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The changes between a commit and the files as they are, or those of the commit itself, without
/// what usually holds keys.
async fn changes(root: &Path, commit: &str, itself: bool) -> Option<String> {
    let plain = ["--no-ext-diff", "--no-textconv", "--no-color"];
    let head = if itself { vec!["show", "--format=%s%n%b"] } else { vec!["diff"] };
    let mut secret = keys_in(root, &[head[0], commit]).await?;
    for _ in 0..3 {
        let without: Vec<_> =
            secret.iter().map(|name| format!(":(exclude,top,literal){name}")).collect();
        let without: Vec<&str> = without.iter().map(String::as_str).collect();
        let words = [&head[..], &plain, &["--stat", "--patch", commit, "--"], &without].concat();
        let shown = git(root, &words).await?;
        // One may have changed between the two.
        let now = keys_in(root, &[head[0], commit]).await?;
        if now == secret {
            return Some(shown);
        }
        secret = now;
    }
    None
}

async fn keys_in(root: &Path, words: &[&str]) -> Option<Vec<String>> {
    let names = touched(root, words).await?;
    Some(names.into_iter().filter(|name| files::is_secret(Path::new(name))).collect())
}

/// What is not committed.
pub struct Changes {
    /// As Git writes it.
    pub known: String,
    /// The files that Git does not follow yet.
    pub new: Vec<String>,
    /// Files that may hold keys: they changed, and are not shown.
    pub hidden: usize,
}

/// The files whose changes a command of Git shows.
pub async fn touched(root: &Path, words: &[&str]) -> Option<Vec<String>> {
    let (verb, rest) = words.split_first()?;
    let mut all = vec![*verb, "--no-ext-diff", "--no-textconv", "--name-only", "-z"];
    if *verb != "diff" {
        all.push("--format=");
    }
    all.extend(rest);
    let names = git(root, &all).await?;
    Some(
        names
            .split('\0')
            .map(|name| name.trim_start_matches('\n').to_string())
            .filter(|it| !it.is_empty())
            .collect(),
    )
}

pub async fn uncommitted(root: &Path) -> Result<Changes> {
    if git(root, &["rev-parse", "--is-inside-work-tree"]).await.is_none() {
        bail!("this folder is not under Git");
    }
    // The whole repository, also from one of its folders.
    let top = git(root, &["rev-parse", "--show-toplevel"]).await.unwrap_or_default();
    let top = if top.trim().is_empty() { root } else { Path::new(top.trim()) };
    let begun = git(top, &["rev-parse", "--verify", "--quiet", "HEAD"]).await.is_some();
    let mut listed = vec!["ls-files", "-z", "--others", "--exclude-standard"];
    if !begun {
        // Before the first commit, all is new.
        listed.push("--cached");
    }
    let new = git(top, &listed).await.unwrap_or_default();
    let new = new.split('\0').filter(|name| !name.is_empty()).map(String::from).collect();
    let (mut known, mut hidden) = (String::new(), 0);
    if begun {
        let told = changes(top, "HEAD", false).await;
        let (Some(told), Some(keys)) = (told, keys_in(top, &["diff", "HEAD"]).await) else {
            bail!("Git does not tell the changes");
        };
        (known, hidden) = (told, keys.len());
    }
    Ok(Changes { known, new, hidden })
}

/// What a reviewer is asked. It did not see the work, and is told nothing of its reasons.
pub async fn review(root: &Path, what: &str, language: &str) -> Result<String> {
    let is_git = git(root, &["rev-parse", "--is-inside-work-tree"]).await.is_some();
    if !is_git && what.is_empty() {
        bail!("this folder is not under Git: say what to look at, such as /review src/main.rs");
    }
    let one_word =
        !what.is_empty() && !what.starts_with('-') && !what.contains(char::is_whitespace);
    let base = match one_word && is_git {
        true => {
            let commit = format!("{what}^{{commit}}");
            let found = git(root, &["rev-parse", "--verify", "--quiet", &commit]).await;
            match found {
                // What was done on the other branch since is not a change of this one.
                Some(found) => {
                    Some(git(root, &["merge-base", found.trim(), "HEAD"]).await.unwrap_or(found))
                }
                None => None,
            }
        }
        false => None,
    };
    let mut subject = "Review the changes that are not committed".to_string();
    let mut shown = None;
    let mut new = String::new();
    if is_git {
        let from = base.as_deref().map_or("HEAD", str::trim);
        shown = changes(root, from, false).await.filter(|text| !text.trim().is_empty());
        new = git(root, &["ls-files", "--others", "--exclude-standard"]).await.unwrap_or_default();
        if base.is_some() {
            subject = format!("Review the changes since {what}");
        } else if !what.is_empty() {
            subject = format!("Review {what}");
        } else if shown.is_none() && new.trim().is_empty() {
            subject = "Review the last commit".into();
            shown = changes(root, "HEAD", true).await;
        }
        if shown.is_none() && new.trim().is_empty() && (what.is_empty() || base.is_some()) {
            bail!("there is no change to look at");
        }
    } else {
        subject = format!("Review {what}");
    }
    let mut task = format!(
        "{subject}\n\nYou did not see how this was made, and nobody can explain it: judge what is \
         there.\n\
         - Look for real defects: wrong results, crashes, lost data, cases that were forgotten, \
         security, something else that these changes break.\n\
         - Check each one in the files before you tell it: read what is around, and who uses it.\n\
         - For each one, the worst first: the file and the line, what makes it happen, what \
         happens then, and how to repair it. Say when you are not sure.\n\
         - No praise, no taste, no summary of the changes. If nothing is wrong, say so in one line, \
         with what you checked.\n"
    );
    task.push_str(language);
    let new: Vec<_> = new.lines().collect();
    if !new.is_empty() {
        let more = new.len().saturating_sub(NAMES);
        let names = new[..new.len().min(NAMES)].join("\n");
        let more = if more > 0 { format!("\n... and {more} more") } else { String::new() };
        task.push_str(&format!("\nNew files, not in Git yet: read them.\n{names}{more}\n"));
    }
    if let Some(shown) = shown {
        let shown = shell::shorten(&shown, SHOWN.0, SHOWN.1, "read the files for the rest");
        task.push_str(&format!("\n<changes>\n{shown}\n</changes>\n"));
    }
    Ok(task)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_commands_are_taken() {
        assert_eq!(read(" /compact keep names "), Some(Order::Compact("keep names".into())));
        assert_eq!(read("/review\nsrc"), Some(Order::Review("src".into())));
        for other in ["/etc/hosts is wrong", "/compacted", "look at /status", ""] {
            assert_eq!(read(other), None, "{other}");
        }
    }

    #[tokio::test]
    async fn a_review_gets_the_changes_and_no_key() {
        let root = std::env::temp_dir().join(format!("nunc-review-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        assert!(review(&root, "", "").await.is_err());
        let run = |arguments: &[&str]| {
            let name = ["-c", "user.name=a", "-c", "user.email=a@b.c"];
            let mut git = std::process::Command::new("git");
            let done = git.args(name).args(arguments).current_dir(&root).output().unwrap();
            assert!(done.status.success(), "{done:?}");
        };
        run(&["init", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        std::fs::write(root.join(".env"), "KEY=old\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "first"]);
        let last = review(&root, "", "").await.unwrap();
        assert!(last.starts_with("Review the last commit") && last.contains("+one"), "{last}");
        assert!(!last.contains("KEY=old"), "{last}");
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        std::fs::write(root.join(".env"), "KEY=new\n").unwrap();
        std::fs::write(root.join("b.txt"), "b\n").unwrap();
        let now = review(&root, "", "- Answer in Bonjour.").await.unwrap();
        for word in ["not committed", "+two", "b.txt", "Bonjour"] {
            assert!(now.contains(word), "{word}: {now}");
        }
        assert!(!now.contains("KEY="), "{now}");
        run(&["checkout", "-b", "side"]);
        run(&["commit", "-am", "second"]);
        let since = review(&root, "main", "").await.unwrap();
        assert!(since.contains("since main") && since.contains("+two"), "{since}");
        std::fs::remove_dir_all(root).unwrap();
    }
}
