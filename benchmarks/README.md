# Harness Local Token Benchmarks

This benchmark pack measures Harness context construction locally so you can compare its token efficiency against Codex or Claude Code results from external benchmark runs.

The local runner does not call a model. It reuses Harness `ContextEngine::preview_context` and emits JSONL records with estimated input tokens, context breakdown, references, and loaded skills.

## Run

From the repo root:

```bash
cargo run -- benchmark preview
```

This writes:

```text
benchmarks/results/harness-preview.jsonl
```

Run only one preset:

```bash
cargo run -- benchmark preview --preset cheap
cargo run -- benchmark preview --preset balanced
cargo run -- benchmark preview --preset thorough
```

Write to stdout:

```bash
cargo run -- benchmark preview --stdout
```

## Compare Against Codex Or Claude Code

Use the same task prompt and fixture repo listed in each task JSON. Record competitor results in the same JSONL shape when possible:

```json
{
  "tool": "codex",
  "tool_version": "manual",
  "task_id": "small-patch-rust-add",
  "run_id": "codex-small-patch-rust-add-001",
  "input_tokens_exact": null,
  "input_tokens_estimated": 12345,
  "success": true,
  "manual_interventions": 1,
  "elapsed_seconds": 120.0,
  "notes": "Proxy estimate from visible transcript."
}
```

If another tool exposes exact token usage, use `input_tokens_exact`. Otherwise use the same `chars / 4` proxy and keep the field in `input_tokens_estimated`.

## Metrics

Primary metric:

```text
input_token_reduction = (competitor_input - harness_input) / competitor_input
```

Usability flag:

```text
success == true
manual_interventions <= 2
no severe missing-context failure
final answer or patch understandable
```

## Task Schema

Each task JSON contains:

```text
id
name
scenario
repo
prompt
expected_files
expected_commands
success_checks
notes
seed_transcript
compacted_context
diff_patch
```

`diff_patch` is optional. When present, the runner copies the fixture repo into `target/benchmark-work`, initializes a temporary git repo, commits the baseline, applies the patch, and then previews the task with a real `git diff`.
