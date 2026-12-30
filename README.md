<p align="center"><img src="docs/logo.svg" width="96" alt=""></p>
<h1 align="center">Nunc</h1>
<p align="center"><strong>Any model. At work, now.</strong><br>
A coding agent for Windows, in one program. In your terminal, or in <a href="https://github.com/Tefahora/Semper">Semper</a>.</p>

![A conversation in the terminal: Nunc reads two files, changes a line, runs the tests, and offers three answers to its question](docs/work.webp)

A model thinks, Nunc does: it reads the project, changes the files, runs the commands, and checks. You bring the key of the provider that you
want, or a model of your own computer, and change it whenever another one is better.

- **Any model.** About 300 providers, Ollama without any setting, and any service that you give by its address. Each model is spoken to in its own
  language: that of OpenAI, of Anthropic, of Google, or the one that nearly all the others share.
- **It works alone, and asks when it matters.** What only looks passes. A second look is taken at the other commands. A `git push`, a file of keys or
  a deletion outside the project is always for you to decide.
- **You see what it costs.** The price and the size of the conversation are always shown.
- **It checks its work.** Give the command that must pass, such as your tests: Nunc runs it, and corrects until it does, three times at most.
- **Several at once.** It can send up to four helpers to read and search, and have its changes read again by one that knows nothing of the conversation.
- **It stays light.** One program of 23 MB in Rust, nothing to install beside it but Git.
- **It follows you.** A message sent while it works joins the work. You can go back to an earlier one, resume, rename or compact a conversation.
- **Made to be driven.** It speaks the [Agent Client Protocol](https://agentclientprotocol.com): Semper shows it in a window, and `nunc run` does one
  task in a script.

| It asks before it sends | What changed |
|---|---|
| ![Nunc asks before git push: allow, always allow, or reject](docs/question.webp) | ![The changes of the project, line by line](docs/diff.webp) |
| **Providers and keys** | **Models and their prices** |
| ![The list of providers, those in use first](docs/login.webp) | ![The models found with the word glm, with their prices](docs/models.webp) |

## Your keys and your computer

- Your keys are in the vault of Windows, never in a file, and never given to the commands that the agent runs.
- A key never goes by itself to a new address: if the list of providers changes one, Nunc asks you first.
- It has no server and no account. Your conversations stay on your computer, and go only to the provider that you chose.
- Nunc asks models.dev and OpenCode for their lists of models. It tells them nothing about you.
- It is not a sandbox: a command that is accepted has all your rights. See [what it does alone and what it asks](docs/GUIDE.md#what-it-does-alone-and-what-it-asks).

## Install

In a terminal of Windows (PowerShell):

```powershell
irm https://github.com/Tefahora/Nunc/releases/latest/download/install.ps1 | iex
```

It puts the program in `.nunc\bin`, in your user folder, and adds that folder to your path: `nunc` then works in every new terminal. The same line
brings the newest version. [What it does](install.ps1) can be read first. Nunc also needs [Git](https://git-scm.com).

The program is not signed yet: if Windows warns about it, that is why. To remove it, delete `.nunc` (your settings and conversations are there too),
after `nunc logout`, which forgets your keys.

### From the source

With [Git](https://git-scm.com) and [Rust](https://rustup.rs) 1.100 or later with the C++ tools of Visual Studio:

```powershell
git clone https://github.com/Tefahora/Nunc
cd Nunc
cargo build --release
```

The program is then `target\release\nunc.exe`.

## Begin

In the folder of a project:

```powershell
nunc
```

1. Type `/login`, choose a provider and paste its key: it is tried without any cost. With Ollama running, there is nothing to do.
2. Choose a model. `/model` changes it later.
3. Say what you want. `/` shows the commands, `@` the files, and `/help` the keys.

For one task, or in a script: `nunc run "fix the test that fails"`. **In Semper**: Settings, Agents, **Add an agent**, Nunc.

Everything else is in [the guide](docs/GUIDE.md): the keys and commands, the settings, the permissions, the tools of other programs.

> [!NOTE]
> Nunc is young and still being tried out. It is made for Windows 11: Windows 10 was not tried, and other systems do not work.

## Work on it

`cargo test` tries everything with a false model: no key, no cost. The rules of the project are in [AGENTS.md](AGENTS.md), its decisions in
[NOTES.md](NOTES.md), and what is left to do in [ROADMAP.md](ROADMAP.md). To help, see [CONTRIBUTING.md](CONTRIBUTING.md); to report a flaw,
[SECURITY.md](SECURITY.md).

## License

[Apache License 2.0](LICENSE). Copyright 2026 Tefahora. What Nunc takes from others is in [THIRD-PARTY.txt](THIRD-PARTY.txt).

Nunc is an independent project. It is not made, supported or approved by any of the providers and makers of models that it names. Nunc is Latin
for "now", as Semper is for "always".
