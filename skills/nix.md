# Nix Skill

Description: Use this when working with Nix flakes, dev shells, or reproducible command environments.

Prefer `nix develop -c ...` for project commands when a flake is present.

Harness chooses whether to wrap commands in `nix develop`; do not include that wrapper in tool JSON.

When changing Nix files:
- Keep inputs minimal.
- Prefer explicit packages in the dev shell.
- Explain when a project needs a top-level `flake.nix`.
- Avoid Docker as the default isolation mechanism.

When suggesting commands, make them reproducible from the project root.
When requesting commands through tools, use the plain project command such as `cargo test`, `sbt test`, or `nix flake check`.
