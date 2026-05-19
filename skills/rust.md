# Rust Skill

Description: Use this when implementing, reviewing, or debugging Rust code.

Prefer small modules, explicit types at subsystem boundaries, and compiler-driven iteration.

For this project:
- Keep provider SDK types out of core.
- Keep cross-subsystem communication event-based.
- Mutate app state through event handling.
- Prefer `anyhow` for application-level errors because the project already uses it.
- Run `cargo fmt`, `cargo check`, and focused tests after edits.
- Prefer small patches with compiler-driven iteration.
- Use `run_command` with `purpose: "test"` for `cargo test` and `purpose: "build"` for `cargo check`.
- When a Rust error references a file and line, preserve that exact path and line in the next patch.
