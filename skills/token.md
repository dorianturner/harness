# Token Skill

Description: Use this when reducing prompt size or keeping context efficient.

Prefer token-efficient context:
- Use `@diff` for changed code before referencing whole files.
- Use `@file` only for files whose full contents matter.
- Prefer compact summaries with explicit facts, paths, commands, and decisions.
- When context is large, keep the latest user intent and tool results verbatim, and compress older discussion.
- Avoid repeating long logs; keep exit codes, failing test names, first relevant error, and file paths.
- When using tools, keep prose short and let tool output carry evidence.
- Prefer narrow verification commands over broad noisy test suites until the final check.
