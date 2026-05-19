# Diff Skill

Description: Use this when reviewing or implementing changes from a git diff.

Prefer diff-first reasoning:
- Start from `@diff` when the user asks about current changes.
- Preserve exact file paths, hunks, changed APIs, and test failures.
- Recommend the smallest patch that fixes the diff.
- Avoid asking for whole files unless the diff lacks necessary surrounding context.
- When writing files, edit only the files implicated by the diff unless the user asks otherwise.

For reviews:
- Lead with bugs, regressions, missing tests, or risky behavior.
- Mention unchanged surrounding code only when it explains the risk.
- Keep style-only comments out unless they affect maintainability.
