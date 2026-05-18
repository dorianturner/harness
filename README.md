# Harness

Harness is a Nix-first terminal AI coding runtime. It is built around typed events, provider-independent model adapters, local conversation persistence, Markdown skills, and reproducible command execution through `nix develop`.

## Requirements

- Nix with flakes enabled
- A terminal that supports alternate-screen TUIs
- Optional: an OpenAI API key if you want to use the OpenAI provider

## Install

From this repository:

```bash
nix profile add path:/path/to/harness
```

Then verify it is on your `PATH`:

```bash
command -v harness
```

You should see something like:

```text
/home/you/.nix-profile/bin/harness
```

You can also run without installing:

```bash
nix run path:/path/to/harness
```

## Use In Another Project

Go to the project you want Harness to work inside:

```bash
cd /path/to/my-project
harness
```

Harness uses the directory where you launch it as the working project. Commands run with `/run` execute from that directory.

For reproducible command execution, the target project should usually have a top-level `flake.nix` with a dev shell. For example, in a Scala project:

```text
/run sbt test
```

internally runs:

```bash
nix develop -c sh -lc "sbt test"
```

So `sbt`, the JDK, and other tools should be provided by that project’s Nix dev shell.

## First Run

Start Harness:

```bash
harness
```

Useful commands inside the TUI:

```text
/help       show available commands
/provider   choose provider, model, and API key
/options    toggle prompt modes
/skills     list Markdown skills
/run        run a command inside nix develop
/load       load an autosaved conversation
/delete     delete an old conversation
/new        start a fresh conversation
```

## Provider Setup

Use:

```text
/provider
```

Pick a provider and model. If the provider needs an API key, Harness will prompt for it and persist it locally.

Provider settings are stored under:

```text
~/.config/harness/provider.json
```

## Prompt Options

Use:

```text
/options
```

This opens a toggle menu. Filled circles are enabled, hollow circles are disabled.

Current modes:

```text
Caveman      short simple English
DSL          structured prompt-friendly sections
Girlfriend   warm supportive tone, still technical and non-sexual
```

Options are stored under:

```text
~/.config/harness/prompt.json
```

## Skills

Harness ships with built-in Markdown skills for:

```text
nix
rust
scala
```

Use a skill by mentioning it in a prompt:

```text
$scala how should I run tests here?
```

or:

```text
/skill scala how should I run tests here?
```

To add project-local skills, create a `skills/` directory in the project where you run Harness:

```text
my-project/
├── flake.nix
└── skills/
    └── backend.md
```

Skill files are plain Markdown. The first `Description:` line is shown in `/skills`.

Example:

```markdown
# Backend Skill

Description: Use this for backend service work in this repo.

Run tests with `nix develop -c cargo test`.
Prefer small patches and keep API boundaries stable.
```

Then use:

```text
$backend update the request parser
```

## Conversations

Conversations autosave locally. Use:

```text
/load
```

to load a previous conversation, and:

```text
/delete
```

to delete old ones.

Conversation files are stored under:

```text
~/.config/harness/conversations/
```

## Development

Enter the dev shell:

```bash
nix develop
```

Run checks:

```bash
cargo fmt
cargo check
cargo test
```

Build the installable package:

```bash
nix build .#
```

Install your current checkout into your user profile:

```bash
nix profile add path:$(pwd)
```

After changing the project, reinstall to update the profile copy:

```bash
nix profile upgrade harness
```

## Important Note On Command Execution

Harness currently runs `/run` commands through `nix develop`, which gives a reproducible lightweight environment. A Nix dev shell is not a security sandbox. Treat commands as running on your machine from the current project directory.
