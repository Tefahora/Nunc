# Security

Nunc runs commands, changes files and holds keys: a flaw in it matters.

**Do not open a public issue for one.** Use [Report a vulnerability](https://github.com/Tefahora/Nunc/security/advisories/new), which only the
maintainer can read. Say which version, what someone can do with the flaw, and how to see it. The project is small: an answer may take a few
days. Only the latest version is corrected.

## What Nunc promises

- Your keys are kept in the vault of Windows. They are not in the settings, the journal or the messages, nor in the variables of the commands.
- A key only goes to the address of its provider, as the program or you gave it. A new address is asked.
- What is on the list of [what is always asked](docs/GUIDE.md#what-it-does-alone-and-what-it-asks) is asked in every mode, except with `--allow-all`.
- Nothing in a project can give the agent more rights.
- Stopping a command stops all that it started.

## What it does not

- Nunc is not a sandbox. A command that is accepted has all your rights, and the mode Auto can be wrong.
- A program that runs under your Windows account can read your vault: so could a command that you accept.
- The conversations are kept in clear on your computer, with what the agent has read.
