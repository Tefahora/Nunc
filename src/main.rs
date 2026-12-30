//! A coding agent: in a terminal, `nunc` is a conversation, and `nunc run` does one task. Without a
//! terminal, a client such as SEMPER drives it over ACP, on the standard streams.

mod acp;
mod agent;
mod catalog;
mod chat;
mod client;
mod commands;
mod config;
mod context;
mod files;
mod format;
mod guard;
mod journal;
mod keys;
mod mcp;
mod media;
mod model;
mod ollama;
mod prompt;
mod providers;
mod run;
mod settings;
mod shell;
mod suggest;
mod talk;
mod tools;
mod words;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut arguments = std::env::args().skip(1);
    match arguments.next().as_deref() {
        None if chat::is_terminal() => std::process::exit(chat::run(Vec::new())),
        Some(option) if chat::OPTIONS.contains(&option) => {
            std::process::exit(chat::run(std::env::args().skip(1).collect()))
        }
        None => acp::serve(config::Config::load(), config::home()?).await,
        // The commands still at work end with the process.
        Some("run") => std::process::exit(run::run(arguments.collect()).await),
        Some("models") => std::process::exit(catalog::command(arguments.collect()).await?),
        Some("login") => std::process::exit(keys::login(&arguments.collect::<Vec<_>>()).await?),
        Some("logout") => std::process::exit(keys::logout(&arguments.collect::<Vec<_>>())?),
        Some("config") => std::process::exit(settings::command(&arguments.collect::<Vec<_>>())?),
        Some("--version") => {
            println!("nunc {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--help") => {
            let all = [chat::HELP, run::HELP, keys::HELP, settings::HELP, catalog::HELP];
            println!("{}", all.join("\n\n"));
            Ok(())
        }
        Some(other) => anyhow::bail!("unknown argument {other}\n\n{}\n\n{}", chat::HELP, run::HELP),
    }
}
