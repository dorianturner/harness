# Scala Skill

Description: Use this when working in Scala projects, especially sbt, Mill, scala-cli, or JVM test flows.

Prefer project-native commands:
- `sbt test`
- `sbt compile`
- `mill __.test`
- `scala-cli test .`

When a Nix shell is available, run these through `nix develop -c ...` so JDK and build tools come from the reproducible environment.

When debugging failures, distinguish compiler errors, test failures, dependency resolution problems, and JVM/toolchain issues.
