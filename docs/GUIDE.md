# The guide

[In a terminal](#in-a-terminal) · [Commands](#commands) · [In a script](#in-a-script) · [Keys](#keys) ·
[Providers and models](#providers-and-models) · [What it does alone](#what-it-does-alone-and-what-it-asks) · [Settings](#settings) ·
[How it works](#how-it-works) · [Another service](#another-service) · [What it keeps](#what-it-keeps)

## In a terminal

`nunc` opens a conversation in the current folder. The history stays in the terminal: you scroll and copy as usual.

| Option | Effect |
|---|---|
| `--model PROVIDER/MODEL` | the model, else the one of `config.toml` |
| `--effort LEVEL` | how much it thinks, if the model has several levels |
| `--mode MODE` | `auto`, `edits` or `ask`: [what is done without a question](#what-it-does-alone-and-what-it-asks) |
| `--cwd FOLDER` | another project |
| `--continue` | goes on with the last conversation of the project |
| `--session ID` | goes on with this one |

| Key | Effect |
|---|---|
| Enter | sends, even during the work: Nunc takes it into account at once |
| Shift+Enter or Ctrl+J | a new line |
| `y`, `a`, `n` | allow, always allow, reject what is asked (`o` is the same as `y`) |
| `/` and `@` | offer a command, a file of the project |
| Tab | takes what is offered, or the next message that is suggested |
| Esc | closes a list, passes a question, else stops the work |
| Shift+Tab | changes the mode |
| Ctrl+O | shows the last result whole |
| Ctrl+C twice | leaves |

A question that comes while you type takes no key before a short pause. `NO_COLOR=1` takes the colours away.

At the first start, `/login` adds a provider. Then the list of models opens and your choice is kept. After that, what you choose is for the conversation;
`nunc config model PROVIDER/MODEL` changes the one it begins with.

## Commands

Written as a message, in the terminal, in Semper or with `nunc run`:

| Command | Effect |
|---|---|
| `/compact [what to keep]` | summarizes the conversation now |
| `/init` | writes `AGENTS.md`: what an agent must know of the project |
| `/review [branch, commit or subject]` | has the changes read by a reviewer that knows nothing of the conversation |
| `/status` | model, size, cost, settings, files of instructions |
| `/mcp` | the servers of tools, and what each one offers |

`/status` and `/mcp` do not ask the model. Without a word, `/review` looks at what is not committed, else at the last commit. The files of keys are not
shown to the reviewer, which reads and searches, and changes nothing.

The terminal has its own as well:

| Command | Effect |
|---|---|
| `/login` | adds a provider, changes or forgets a key |
| `/model`, `/effort`, `/mode`, `/settings` | change the settings of the conversation |
| `/new` or `/clear` | a new conversation, with the same settings |
| `/resume` | goes on with a conversation of the project |
| `/rewind` | goes back before one of your messages, in a copy. The files stay as they are |
| `/rename NAME` | names the conversation, to find it in `/resume` |
| `/diff` | what is not committed; the files of keys are counted, not shown |
| `/copy` | copies the last answer |
| `/cost` | the same as `/status` |
| `/help`, `/exit` or `/quit` | the help, leaving |

## In a script

```powershell
nunc run --model zen/glm-5.3-flash "fix the test that fails"
```

The answer goes to the standard output, the rest to the error output. `nunc --help` gives the options, such as `--json` (one line, to compare models)
and `--session` (to go on). With nobody to answer, what would be asked is refused. `--allow-all` accepts everything: only for a folder where nothing matters.

Exit code: 0 done, 1 error, 2 not finished or the check fails, 130 stopped.

## Keys

`nunc login`, or `/login` in a conversation, shows the providers: those that you use first, then the most common ones, and typing searches them all.
A key is shown as dots, tried without any cost, and kept in the vault of Windows. If the provider has no free way to try it, Nunc says so.
Choosing a provider that has a key lets you change it or forget it. `nunc logout` forgets them all.

- **Ollama** has nothing to set. If it runs on this computer, its models that can use tools are in the list, at the next conversation if it was
  started after Nunc. Give them a context of at least 64,000 tokens in the settings of Ollama.
- **Another service** (LM Studio, vLLM, a gateway) is asked for its address, its models are read, then its key is asked if it needs one. Choosing it
  again in the list lets you remove it. To give a key to one that was added without, remove it and add it again.
- **In Semper**, the page of Nunc in the settings does all of this: the key is pasted there, and Nunc tries it and keeps it the same way.
- **A variable** such as `OPENROUTER_API_KEY` works too. A key given to Nunc comes before it.
- Another folder of settings (`NUNC_HOME`) has its own keys.

## Providers and models

`nunc models --providers` gives the providers and the variable of each. `nunc models mistral` searches the models that your keys open, with their
context and price.

- **OpenCode** gives its own list, read at each start. Only its name comes from models.dev.
- **The others** come from [models.dev](https://models.dev), read once a day. Without a network, or if what comes looks wrong, the last copy is used, then
  the one in the program. `catalog = ""` forbids this reading.
- **A key never goes by itself to a new address.** If models.dev changes the address or the variable of a provider, or adds one, Nunc asks once,
  even with `--allow-all`.
- **Cost:** it is shown, and nothing stops at an amount: a limit of spending is set at the provider. The prices counted are the highest announced. When a
  price is unknown, `/status` says that the cost is without this model.
- Only the models that can use tools are offered. The thoughts of a model are given back to it as they were, as long as the conversation before
  them has not changed. Another model only gets the texts and the calls.
- A variable whose name ends with `KEY` is not given to the commands. A token such as `HF_TOKEN` is, because other tools use it.

## What it does alone, and what it asks

| Action | Auto (usual) | Accept edits | Ask |
|---|---|---|---|
| Read and search in the project | alone | alone | alone |
| Change a file of the project | alone | alone | asks |
| Show its plan, ask you a question with choices | alone | alone | alone |
| Run a command, use an MCP tool, read outside the project | looked at | asks | asks |
| Send helpers, that only read and search | alone | alone | alone |
| Run the check that you set | alone | alone | alone |
| Send a key to an address that the program does not know | asks | asks | asks |
| Read a file of keys (`.env`, `.pem`...), write outside the project, in `.git` or in the settings of Nunc | asks | asks | asks |

In the mode Auto, an action is looked at in two steps:

1. **Fixed rules.** A command that only looks (`ls`, `git status`...) passes. `git push`, a publication, the registry, `ssh`, another computer, a file of
   keys (also through `git diff`) or a deletion outside the project is always asked.
2. **A model, for the rest.** It gets your messages, your refusals, the action and the scripts of the project that it runs, never the reasons of the
   agent. If it doubts, answers badly or takes more than 45 seconds, Nunc asks you, and says why.

`auto_model` chooses that model, else it is the one of the conversation. Its cost counts in the one of the conversation.

This is not a sandbox: the look can be wrong, and a command that is accepted has all your rights.

## Settings

They are in `%USERPROFILE%\.nunc\config.toml`, and all are optional. Nunc writes this file at its first start, with each setting as a comment. A change counts
at the next conversation. A mistake is told with its line.

```toml
model = "go/glm-5.3"      # model of a new conversation
mode = "auto"             # auto, edits or ask
auto_model = "zen/deepseek-v4.1-flash"  # the model that looks at the commands, else the same
language = "français"     # of the answers; without it, that of your messages
compact_at = 70           # summary at this percentage of the context of the model (10 to 95)
context_limit = 400000    # or at this number of tokens, if that comes first
file_tools = true         # false: only the terminal, to compare models
bash = "C:/.../bash.exe"  # if Git is not in its usual place
delegate = true           # false: no helpers
delegate_model = "zen/deepseek-v4.1-flash"  # their model, else the same
suggestions = true        # false: your next message is not guessed
check_seconds = 600       # the longest time of a check

[checks]                  # for a project: the command that must pass
'C:\my\project' = "npm test"

[[mcp]]                   # servers of tools, beside those of Semper
name = "example"
command = "npx"           # or url = "https://..." and headers = { ... }
args = ["-y", "package"]
allow = ["harmless_tool"] # used without a question
```

The simple settings go before the blocks in brackets. `nunc config` shows them, `nunc config compact_at 60` changes one, and `nunc config compact_at --usual` goes
back to its usual value. The rest of the file does not change, and a value that Nunc would refuse is never written.

The page of Nunc in Semper offers some of them too. What is chosen there comes before the file, in Semper only.

**The language.** In a client such as Semper, the settings, the modes, the commands and what you are asked are in the language of Windows, for the eleven
languages of Semper, else in English. The reasons and the messages of Nunc in the conversation, the descriptions of the models and the terminal are in English.

**Your instructions** are in `AGENTS.md` (else `CLAUDE.md`) at the root of the project, and in `%USERPROFILE%\.nunc\AGENTS.md` for all of them.

## How it works

- **The check.** When the model is done and files of the project have changed, the command of `[checks]` is run. If it fails, the model gets what it
  said and corrects, three times at most. It runs without a question the code that the agent has just written: this is why it is set here, and never in the project.
- **The suggestion.** After a work, Nunc guesses your next message, in gray. If there is something to decide, it prepares two to four answers instead.
  Nothing leaves without you. It is one more small request to the same model. There is none after a stop, an error or a command, nor with `nunc run`.
- **A long conversation.** The old results of tools are shortened, then the beginning is replaced by a summary. Your requests stay in it word for word (the
  oldest are cut if they are very long), and the model can read the whole conversation again in `history.md`.
- **Going back** copies the conversation as it was just before a message. The original does not change. Semper puts the files back too, the terminal does not.
- **Resuming** brings back the results, the plan, the cost, the model and its effort. The mode is again the one of the settings.
- **Helpers.** Up to four at once, each in its own context. Their cost counts in the one of the conversation.
- **The folder.** Each command of the model begins at the first folder of the project, as its files do: a `cd` is only for its own command.
- **A long answer.** A model may write as much as it can, thoughts included, in the room that its context leaves. If the context had no more room, the beginning is
  summarized and the answer is asked again, once. Else Nunc says that it was cut.
- **A connection that is lost** in the middle of an answer: Nunc says so and asks again, three times at most, after 2, 4 and 8 seconds. What had come
  stays on the screen, but the model does not get it, and no tool of it is run. It counts in the cost. Stop works during the wait.
- **Nothing stops a work** but its end, an error or you: neither its cost, nor its length, nor a model that repeats itself. One exception: a
  model that writes its calls as text, three times in a message, cannot work and is stopped.
- **Many MCP tools.** Beyond 8,000 characters in all, the longest are presented by their first sentences. Their first call does nothing but give
  the whole text, once for each conversation.
- **Images.** Those that you attach, those of the project and those of MCP tools: PNG, JPEG, GIF or WebP, 5 MB at most. If the model cannot see them,
  Nunc says so. A PDF is kept in the folder of the conversation, and the model gets its path.
- **A model that misuses the tools.** After three bad calls in one message, Nunc tells you and advises to change it. It judges what happens, never the name.

## Another service

`nunc login` can write this block. The same `id` as in the list replaces that provider.

```toml
[[provider]]
id = "local"
name = "LM Studio"
models = "http://localhost:1234/v1/models"
chat = "http://localhost:1234/v1/chat/completions"
# format = "messages"     # Anthropic; "responses": OpenAI; "gemini": Google
# key_env = "NAME_OF_THE_VARIABLE"   # if the service wants a key

[[provider.model]]        # optional: what its list does not say
id = "qwen3-coder"
context = 64000
# input_price = 0.3       # dollars for a million tokens
# output_price = 1.2
# images = true           # if the model sees images
```

## What it keeps

One folder for each conversation, in `%USERPROFILE%\.nunc\sessions`: `journal.jsonl` (messages, requests, costs, tools, what was allowed and refused), `commands` (the whole
output of each one), `images`, `files` and `helpers`. What the agent has read is there in clear, but not your keys. Deleting the conversation in Semper
erases this folder.
