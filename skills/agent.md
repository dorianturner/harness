# Agent Skill

Description: Use this for autonomous goal work, tool loops, and completion checks.

Loop rules:
- Plan one narrow next step, then use tools.
- Prefer inspecting only the minimum context needed.
- After writes or patches, run the narrowest useful verification.
- If verification fails, repair and verify again.
- Do one minimal refactor pass after the first passing verification.
- Complete only after final verification passes.

Blocked rules:
- Block only for missing facts, missing context, impossible constraints, denied access, or unsafe destructive requests.
- State the smallest unblocker.

Tool choice:
- Existing file edit: `apply_patch`.
- New file: `write_file`.
- Local evidence: `run_command` with `purpose`.
