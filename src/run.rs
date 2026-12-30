//! `nunc run`: one task from a terminal. The answer goes to the standard output, the rest to
//! the error output.

use std::{
    io::{IsTerminal, Read, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    agent::{ADDRESS, Choices, Limits, Session, Shows, Tools},
    catalog,
    client::Client,
    config::{self, Config},
    files,
    journal::{self, Past},
    model,
    prompt::Prompt,
    tools::Mode,
};

pub const HELP: &str = "\
nunc run [options] TASK   does one task; the task is read from the input when it is -

  --model PROVIDER/MODEL   the one of config.toml by default
  --effort LEVEL           if the model has several
  --cwd FOLDER             the project, the current folder by default
  --mode MODE              auto, edits or ask: what is done without a question
  --edits                  the same as --mode edits
  --allow-all              asks nothing at all: commands have all your rights
  --session ID             goes on with an earlier session
  --json                   gives one JSON line at the end, instead of the text

Without a terminal to ask in, what needs a permission is refused.
Exit code: 0 done, 1 error, 2 not finished or the check of the project fails, 130 stopped.";

const DONE: i32 = 0;
const ERROR: i32 = 1;
const UNFINISHED: i32 = 2;
const STOPPED: i32 = 130;

#[derive(Default)]
struct Order {
    task: String,
    model: Option<String>,
    effort: Option<String>,
    cwd: Option<String>,
    mode: Option<Mode>,
    allow_all: bool,
    session: Option<String>,
    json: bool,
}

fn read(arguments: Vec<String>) -> Result<Order> {
    let mut order = Order::default();
    let mut words = Vec::new();
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        let mut value = || arguments.next().with_context(|| format!("{argument} needs a value"));
        match argument.as_str() {
            "--model" => order.model = Some(value()?),
            "--effort" => order.effort = Some(value()?),
            "--cwd" => order.cwd = Some(value()?),
            "--session" => order.session = Some(value()?),
            "--mode" => {
                order.mode = Some(Mode::named(&value()?).context("--mode is auto, edits or ask")?);
            }
            "--edits" => order.mode = Some(Mode::Edits),
            "--allow-all" => order.allow_all = true,
            "--json" => order.json = true,
            "--" => words.extend(arguments.by_ref()),
            option if option.starts_with("--") => bail!("unknown option {option}"),
            _ => words.push(argument),
        }
    }
    order.task = words.join(" ");
    anyhow::ensure!(!order.task.trim().is_empty(), "no task was given\n\n{HELP}");
    Ok(order)
}

struct Console {
    /// Nobody can answer: a refusal.
    answers: bool,
    allow_all: bool,
    json: bool,
    refused: AtomicUsize,
    /// Whether the last thing written ends its line.
    fresh: Mutex<bool>,
}

/// What a model writes must not drive the terminal, nor hide a part of a command.
fn plain(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

impl Console {
    fn note(&self, text: &str) {
        let mut fresh = self.fresh.lock().unwrap();
        // Of the answer, which goes on below.
        if !*fresh {
            println!();
        }
        *fresh = true;
        eprintln!("{}", plain(text));
    }

    fn question(&self, call: &Value, always: bool) {
        self.note("");
        self.note(&format!("? {}", call["title"].as_str().unwrap_or_default()));
        let diff = &call["content"][0];
        if diff["type"] == "diff" {
            self.note(&format!("  in {}", diff["path"].as_str().unwrap_or_default()));
            for (sign, side) in [("-", "oldText"), ("+", "newText")] {
                for line in diff[side].as_str().unwrap_or_default().lines() {
                    self.note(&format!("  {sign} {line}"));
                }
            }
        } else if call["kind"] != "execute" {
            self.note(&format!("  {}", call["rawInput"]));
        }
        for said in call["content"].as_array().into_iter().flatten() {
            if let Some(text) = said["content"]["text"].as_str() {
                self.note(&format!("  {text}"));
            }
        }
        let always = if always { ", [a]lways in this session" } else { "" };
        eprint!("  [y]es{always}, [n]o: ");
        let _ = std::io::stderr().flush();
    }
}

impl Client for Console {
    fn update(&self, _: &str, update: Value) {
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") if !self.json => {
                let text = plain(update["content"]["text"].as_str().unwrap_or_default());
                if !text.is_empty() {
                    let mut fresh = self.fresh.lock().unwrap();
                    print!("{text}");
                    let _ = std::io::stdout().flush();
                    *fresh = text.ends_with('\n');
                }
            }
            Some("tool_call") => {
                let title = update["title"].as_str().unwrap_or_default();
                self.note(&format!("> {}", title.replace('\n', "\n  ")));
            }
            Some("tool_call_update") if update["status"] == "failed" => self.note("  failed"),
            Some("plan") => {
                let steps = update["entries"].as_array().map(Vec::as_slice).unwrap_or_default();
                let at = steps.iter().position(|step| step["status"] == "in_progress");
                if let Some(at) = at {
                    let step = steps[at]["content"].as_str().unwrap_or_default();
                    self.note(&format!("[{}/{}] {step}", at + 1, steps.len()));
                }
            }
            _ => {}
        }
    }

    fn permission(&self, question: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            let options = question["options"].as_array().into_iter().flatten();
            let always = options.into_iter().any(|option| option["optionId"] == "always");
            let id = question["toolCall"]["toolCallId"].as_str().unwrap_or_default();
            let address = id.starts_with(ADDRESS);
            let choice = if self.allow_all && !address {
                "once"
            } else if !self.answers {
                self.note(match address {
                    true => "  refused: answer this once in a terminal, or in your client",
                    false => "  refused: nobody can answer here (see --mode and --allow-all)",
                });
                "no"
            } else {
                self.question(&question["toolCall"], always);
                let (send, answer) = tokio::sync::oneshot::channel();
                // A thread of its own: a read cannot be cancelled.
                std::thread::spawn(move || {
                    let mut line = String::new();
                    let _ = std::io::stdin().read_line(&mut line);
                    let _ = send.send(line);
                });
                match answer.await.unwrap_or_default().trim().to_lowercase().as_str() {
                    "y" | "yes" | "o" | "oui" => "once",
                    "a" | "always" if always => "always",
                    _ => "no",
                }
            };
            self.refused.fetch_add(usize::from(choice == "no"), SeqCst);
            Ok(json!({ "outcome": { "outcome": "selected", "optionId": choice } }))
        })
    }
}

/// Gives the exit code.
pub async fn run(arguments: Vec<String>) -> i32 {
    match work(arguments).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("nunc: {error:#}");
            ERROR
        }
    }
}

async fn work(arguments: Vec<String>) -> Result<i32> {
    let mut order = read(arguments)?;
    let mut piped = false;
    if order.task == "-" {
        piped = true;
        order.task.clear();
        std::io::stdin().read_to_string(&mut order.task).context("cannot read the task")?;
        anyhow::ensure!(!order.task.trim().is_empty(), "the task is empty");
    }
    let config = Config::load()?;
    let home = config::home()?;
    let here = std::env::current_dir()?;
    let cwd = files::real(order.cwd.as_deref().unwrap_or("."), &here)?;
    anyhow::ensure!(cwd.is_dir(), "{} is not a folder", cwd.display());
    let http = model::client()?;
    let mut fresh = catalog::stale(&config, &home).then(|| {
        let (http, address, home) = (http.clone(), config.catalog.clone(), home.clone());
        tokio::spawn(async move {
            if let Err(error) = catalog::refresh(&http, &address, &home).await {
                eprintln!("the list of models was not renewed: {error:#}");
            }
        })
    });
    let (mut models, _) = model::catalog(&http, &config, &home).await;
    let (id, past) = match order.session {
        Some(id) => {
            let past = journal::read(&journal::folder(&home, &id)?)?;
            anyhow::ensure!(past.cwd == cwd, "this session is of {}", past.cwd.display());
            (id, past)
        }
        None => (uuid::Uuid::new_v4().to_string(), Past::default()),
    };
    let chosen = order.model.or(past.model.clone()).or(config.model.clone());
    let chosen = chosen.context("no model: give --model, or set `model` in config.toml")?;
    // It may be newer than the list.
    if models.iter().all(|model| model.id != chosen)
        && let Some(fresh) = fresh.take()
    {
        let _ = fresh.await;
        models = model::catalog(&http, &config, &home).await.0;
    }
    let known = models.iter().find(|model| model.id == chosen);
    let known = known.with_context(|| {
        if models.is_empty() {
            return format!(
                "no key is set, so {chosen} cannot be used: add one with `nunc login`, or see \
                 `nunc models --providers`"
            );
        }
        let names: Vec<_> = models.iter().map(|model| &*model.id).collect();
        format!(
            "the model {chosen} is not offered: is its key set? There are:\n{}",
            names.join("\n")
        )
    })?;
    if let Some(effort) = &order.effort {
        anyhow::ensure!(known.efforts.contains(effort), "efforts of {chosen}: {:?}", known.efforts);
    }
    let before = past.cost;
    let mode = order.mode.unwrap_or(config.mode());
    let choices = Choices {
        model: Some(chosen.clone()),
        effort: order.effort,
        mode,
        limits: Limits::default(),
    };
    let session =
        Session::new(id, vec![cwd], choices, &config, Path::new(&home), past, Vec::new())?;
    let console = Console {
        answers: !piped && std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
        allow_all: order.allow_all,
        json: order.json,
        refused: AtomicUsize::new(0),
        fresh: Mutex::new(true),
    };
    let cancel = Arc::new(CancellationToken::new());
    let stop = cancel.clone();
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            if stop.is_cancelled() {
                std::process::exit(STOPPED);
            }
            stop.cancel();
        }
    });
    let start = Instant::now();
    let shows = Shows::default();
    let with = Tools { client: &console, http: &http, config: &config, models: &models, shows };
    let done = session.turn(Prompt::plain(&order.task), &with, &cancel).await;
    let (text, cost) = session.outcome().await;
    let seconds = start.elapsed().as_secs_f64();
    let check = *session.checked.lock().unwrap();
    let refused = console.refused.load(SeqCst);
    if let Some(fresh) = fresh {
        let _ = tokio::time::timeout(Duration::from_secs(5), fresh).await;
    }
    let code = match &done {
        Ok("end_turn") if check == Some(false) => UNFINISHED,
        Ok("end_turn") => DONE,
        Ok("cancelled") => STOPPED,
        Ok(_) => UNFINISHED,
        Err(_) => ERROR,
    };
    let spent = cost - before;
    if order.json {
        let error = done.as_ref().err().map(|error| format!("{error:#}"));
        println!(
            "{}",
            json!({ "session": session.id, "model": chosen, "stop": done.as_ref().ok(),
                "error": error, "text": text, "check": check, "refused": refused,
                "cost": spent, "seconds": seconds })
        );
    }
    if let Err(error) = &done {
        console.note(&format!("nunc: {error:#}"));
    }
    let id = &session.id;
    console.note(&format!("\n[{chosen} | {seconds:.1} s | ${spent:.4} | session {id}]"));
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_order_is_read_and_mistakes_are_told() {
        let read = |line: &str| read(line.split(' ').map(String::from).collect());
        let order = read("--edits fix --model a/b the bug -- --json").unwrap();
        assert_eq!((&*order.task, order.model.as_deref()), ("fix the bug --json", Some("a/b")));
        assert!(order.mode == Some(Mode::Edits) && !order.json && !order.allow_all);
        for wrong in ["--edit fix", "fix --model", "--json", "--max-cost 1 fix"] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_command_cannot_hide_a_part_of_itself() {
        assert_eq!(plain("rm x\r\u{1b}[2Kls\n"), "rm x[2Kls\n");
    }
}
