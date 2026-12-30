# What is left

What is done and why is in `NOTES.md`.

## First
1. Use it on real projects, and fix what gets in the way.
2. Install it in one click from Semper. It needs a place where the program can be downloaded, which a private repository is not.
3. An icon and a signature for `nunc.exe`.

## On the day a program is given to others
- `LIBRARIES.txt` and `THIRD-PARTY.txt` go with `nunc.exe`: `cargo run --example licenses` writes the first one.
- On GitHub: private reports of flaws (`SECURITY.md` leads to them), alerts on the libraries, `docs/social.png` as the picture of the page.
- `tests.yml` starts by itself, on `pull_request` and on a push to `main`: it is free for a public repository.

## Known, not done
- Interactive programs in a command: they get no keyboard, and end or wait until they are stopped.
- Sign-in with an account (OAuth) to MCP servers: a header with a key works.
- A sandbox.
- A service added without a key must be removed and added again to give it one.
- A service of your own that is down is asked again at each message.

## Not tried yet
Ollama with a real model, `/copy` in every terminal, and most of the providers of the list with a real key.
