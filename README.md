# Harness (Entirely vibe prompted)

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

For reproducible command execution, tell Harness about a top-level `flake.nix` before asking it to run commands. When `flake.nix` is present in conversation context, command tools run through `nix develop`; otherwise they run through a plain shell. For example, in a Scala project:

```text
/btw this project has a flake.nix
/run sbt test
```

internally runs:

```bash
nix develop -c sh -lc "sbt test"
```

If the conversation has not established `flake.nix`, Harness runs the command as:

```bash
sh -lc "sbt test"
```

So `sbt`, the JDK, and other tools should either be available in your shell or provided by the project’s Nix dev shell once `flake.nix` is known.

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
/diff       ask using the current git diff as compact context
/goal       run a bounded plan/attempt/evaluate loop
/compact    immediately compact internal conversation context
/context    preview the exact context budget for the next request
/rollback   undo the most recent successful file-changing tool
/run        run a command; uses nix develop only when flake.nix is known
/stats      show usage and cost stats for the active conversation
/access     require or disable confirmation for tools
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

The status bar shows last request tokens/cost, cumulative tokens/cost, and an estimated next input cost. OpenAI estimates use the published per-million-token prices for the selected model family; mock/local providers are treated as zero-cost.

## Goal Mode

Action-oriented prompts such as `write`, `fix`, `add`, `update`, `refactor`, `test`, `build`, `run`, `generate`, and `implement` enter goal mode automatically. Question-style prompts such as `explain bash scripts` remain normal chat unless they also ask for an action.

Use:

```text
/goal fix the failing tests
```

Harness asks the model to iterate:

```text
plan -> iterate -> test/evaluate -> refactor -> final evaluate
```

Tool results are fed back into the goal loop with a bounded iteration guard. A model completion is accepted only after a successful verification command marked with `purpose: test` or `purpose: evaluate`; premature completion is sent back into the loop.

## Prompt Options

Use:

```text
/options
```

This opens a toggle menu. Filled circles are enabled, hollow circles are disabled.

Current modes:

```text
Budget       cheap, balanced, or thorough context preset
Caveman      short simple English
DSL          structured prompt-friendly sections
Girlfriend   warm supportive tone, still technical and non-sexual
Autocompact  context size where older turns fold into prompt DSL
Max Context  request character budget before recent history is trimmed
```

Budget presets control the default request budget and how much raw recent history is kept:

```text
cheap      12000 chars, terse modes, 2 recent turns
balanced   16000 chars, default behavior, 4 recent turns
thorough   32000 chars, larger context, 6 recent turns
```

Autocompact defaults to `24000` approximate characters and max context defaults to the active preset. Set them from the menu, or directly:

```text
/options budget cheap
/options budget balanced
/options budget thorough
/options cheap on
/options compact 32000
/options max-context 16000
```

Use `0` to disable automatic compaction.

Options are stored under:

```text
~/.config/harness/prompt.json
```

## Skills

Harness ships with built-in Markdown skills for:

```text
agent
patch
nix
rust
diff
token
```

Use a skill by mentioning it in a prompt:

```text
$diff review the current changes
```

To add project-local skills, create a `skills/` directory in the project where you run Harness:

```text
my-project/
├── flake.nix
└── skills/
    └── backend.md
```

Skill files are plain Markdown. The first `Description:` line is shown in `/skills`.

Harness also loads internal prompt fragments from `skills/prompts/`. These files hold the base system prompt and `/options` mode instructions. They are not shown in `/skills`, but project-local files with the same names can override them.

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

## File References

Type `@` in the prompt to fuzzy-find project files. Accept a suggestion with `Tab` or `Enter`.

Example:

```text
explain @src/main.rs
```

Harness expands the reference into model context by reading the file from the project where you launched the TUI.

Use `@diff` to include the current staged and unstaged git diff as compact context:

```text
@diff review these changes for bugs
```

You can also use:

```text
/diff review these changes for bugs
```

Use:

```text
/context
```

to inspect what the next request will include before sending it. The preview shows system prompt size, extracted conversation facts, compacted context, recent turns kept or dropped, referenced files/diffs, loaded skills, estimated input tokens/cost, and the active budget preset.

## Tool Access

Harness can run commands, write files, and apply unified diffs through typed tool requests. By default, it asks for confirmation before doing either command execution or file-changing work.

Use:

```text
/access
```

The menu has separate toggles for command runs and file writes. You can also set them directly:

```text
/access run on
/access run off
/access write on
/access write off
/access all on
/access all off
```

When confirmation is enabled, tool requests show a confirmation panel:

```text
Enter approves | Esc denies
```

Model-initiated file writes use Harness tool blocks internally and are confirmed before execution unless confirmation is disabled.

Use:

```text
/rollback
```

to undo the most recent successful file write or patch from the current session. Rollback is session-local, only tracks the last file-changing tool, and uses the same file-write confirmation setting as edits.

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

## Local Token Benchmarks

Harness ships with a local benchmark pack for measuring its own context/token efficiency without calling a model:

```bash
cargo run -- benchmark preview
```

This writes JSONL records to:

```text
benchmarks/results/harness-preview.jsonl
```

The benchmark pack has 15 tasks across diff review, small patch, multi-turn repair, long-history continuation, and file-reference scenarios. Each task is measured in `cheap`, `balanced`, and `thorough` budget presets. Use the generated Harness records as the local baseline when comparing against Codex or Claude Code results from external benchmark runs.

More details are in:

```text
benchmarks/README.md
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

Harness runs `/run` commands from the current project directory. It uses `nix develop` only when the conversation context shows that `flake.nix` exists; otherwise it uses `sh -lc`. A Nix dev shell is not a security sandbox. Treat commands as running on your machine.
