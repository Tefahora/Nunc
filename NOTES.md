# Notes

What the code does not say: decisions and pitfalls. By subject.
A decision that changes is corrected here, in its place. What is left to do is in `ROADMAP.md`.

## Base
- Two streams of JSON are enough to be driven: ACP v1, and no server of ours. Without a terminal `nunc` speaks ACP, in a terminal it starts itself as a
  child and is its client. So both have the same behaviour, and the tests of one serve the other.
- `_providers/list`, `_providers/set` and `_providers/remove` (`providers.rs`) are ours, announced as `providers` in the `_meta` of the first answer: a client can show the
  providers itself and hand over a key, which no answer nor error repeats. The `providers/set` of ACP, not final, replaces an address, without a name nor
  the state of a key: ours goes the day it does.
- What a client shows by itself (settings, modes, commands, what is asked) is in `words.rs`, in the language of Windows: ACP does not tell that of the client. A client can ask for
  another one, with `_meta.nunc.language` in `initialize`: the terminal asks for English, as the rest of it is.
  What is said in the conversation stays in English: the journal keeps it, and the model reads it.
- Windows only: a Job Object holds each command with all its children, the vault of Windows holds the keys.
- Commands run in Git Bash, that models know best. Never the `bash.exe` of the path: that of Windows opens WSL, another system.
- Each command begins at the first project folder, as the paths of the file tools do, and what they find is named from there. A `cd` is only for its own command, as in Pi. Before, the
  folder stayed: files were not found or written elsewhere, then models that begin each command with the same `cd` failed at the second one, though its folder was told.

## Models
- The conversation is kept in one language, "chat completions", and translated for the others at each request. The thoughts of a model are only given back to the
  same one, and only if nothing changed before them: the services refuse them otherwise.
- A model does not know its own name, and often takes itself for another one. Its name and its provider are in its instructions, and follow a change of model.
- models.dev is not trusted blindly: an address or a variable that changed is asked to the user, a file that looks wrong is left. The key would go there.
- The key is tried with what the provider gives for free. Some services answer their list to anybody: then Nunc says that it could not check. A gateway can
  refuse a good key there: "Keep it anyway" is for this.
- Sign-in with the account of a subscription: left. It is for the programs of the makers, a key is for all.
- The limits are those of Pi, on purpose. An answer may take all that the model can write, in the room that is left: the thoughts count in it, and at 32,000 tokens a model that thinks for long
  was cut before it did anything. An answer that was cut below that is asked again once, after a summary. A message has no limit of dollars nor of requests, and neither the same action
  again and again nor a long helper is stopped.
- An answer whose connection is lost is asked again as Pi does, but not one that the provider stopped with an error. ACP cannot take back a text: the
  beginning stays shown, with a line that says what happens. The suggestions and the check of a command are not asked again: they have little time.

## Permissions
- The model that looks at a command never gets the reasons of the agent: it would be convinced by them.
- What a project says never widens what is allowed, and the check is set in the settings of the user: else a cloned project could run what it wants.
- Files of keys are filtered in `git diff` too. The list of changed files is read again after the diff: one can change in between.
- `--allow-all` does not cover a key that would go to a new address.

## Conversation
- The journal only grows. Resuming, copying and going back read it again.
- A summary keeps the requests of the user word for word: it is what models lose first.
- Tools never change during a conversation, even the long ones of MCP that are shortened: the cache of the provider would be lost at each change.
- Going back in the terminal leaves the files. Semper has its own history of them, the terminal has Git.

## Terminal
- Lines that are done go to the history of the terminal, as with any command. Only a few rows at the bottom are drawn again, and only those that changed:
  erasing them at each word made them blink.
- A question takes no key before a pause: what was being typed would answer it.
- The images of the README are drawn from what the real program writes, with a false provider: no conversation of anybody is in them.

## Installation
- The C++ library of Microsoft is in the program (`.cargo/config.toml`): without it, `nunc.exe` does not start on a new Windows, which lacks `VCRUNTIME140.dll`.
- `install.ps1` tries the new program before it replaces the old one, and renames the old one: Windows does not replace a program that runs. It reads the path as it is
  written: `[Environment]::GetEnvironmentVariable` gives it with its variables replaced, and writing that back would lose them.
- The sum of the archive comes from the same place as the archive: it finds a damaged download, not a hostile one. Only a signature would.
- The address of the installer follows the latest version of GitHub, which is never a "pre-release".
