# Patch Skill

Description: Use this when editing existing files with minimal unified diffs.

Patch rules:
- Prefer `apply_patch` for existing files.
- Keep hunks small and anchored to stable surrounding lines.
- Include only files needed for the task.
- Do not rewrite a whole file when a small hunk is enough.
- Use `write_file` for new files or when a full rewrite is clearly simpler than a patch.

Unified diff shape:
```diff
diff --git a/path b/path
--- a/path
+++ b/path
@@ -1,1 +1,1 @@
-old
+new
```

After patching:
- Run a narrow verification command when available.
- If the patch fails, inspect the error and emit a corrected patch.
