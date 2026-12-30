# Nunc

A coding agent for Windows, in Rust: an ACP v1 server, and a conversation in the terminal. Code, comments and documents in English.
Decisions and pitfalls are in `NOTES.md`, what is left in `ROADMAP.md`, and what the user can do in `docs/GUIDE.md`.

## Rules

- The agent has one behaviour. The terminal is a client of Nunc over ACP, as Semper is: what one can do goes through `acp.rs`, never around it.
- No provider has a place of its own in the loop. What is special to a language is in `format/`, to a provider in `data/corrections.toml`.
- What the user set is never changed by itself, and a key is never written in a file, a journal, a message or an error.
- A key never goes to an address that the program or the user did not give.
- Everything that acts goes through the rules of `tools.rs` and `guard.rs`. In doubt, the user is asked. Nothing in a project can widen them.
- What comes from the network, a project, a tool or a model can be wrong or hostile: bounded in size, in time, and cleaned before it is shown.
- Stop means no process left.
- The beginning of a conversation does not change between two requests, or the cache of the provider is lost.
- A new library must do its job alone. Check its license and its size first.

## Layout

Each file of `src` says at its top what it is for. `agent.rs` is the loop, `acp.rs` the protocol, `chat.rs` and `chat/` the terminal, `format/` the four
languages of the services. `data` holds the copy of models.dev, its corrections, and the first `config.toml`.
`tests/acp.rs` drives the real program over ACP, `tests/terminal` in a real terminal, both with a false provider. `examples/fake-mcp.rs` serves them.
`examples/licenses.rs` writes the notices of the libraries for the package.

## Commands

- `cargo test` tries everything: no key, no cost. `cargo test --bin nunc` for the parts alone, `cargo test --test acp` for the program.
- `cargo test --bin nunc -- --ignored` writes in the clipboard: only when it holds nothing that matters.
- `cargo fmt` and `cargo clippy --all-targets -- -D warnings` before each commit.
- Before a version: `nunc models --check` tells what changed at models.dev (code 2 if it must be looked at), and
  `nunc models --save data/catalog.json` makes the copy again.
- To give a version: its number in `Cargo.toml`, then a tag such as `v0.1.0`. `release.yml` tries it, builds it and puts it online with `install.ps1`.
  `gh workflow run release.yml` does the same without putting it online, and `package.ps1` makes the package here, in `target/package`.
- To try by hand without touching your own settings and keys: `NUNC_HOME`, another folder.

A change that the user sees is also written in `docs/GUIDE.md`.
