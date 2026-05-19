use std::{
    io::Write,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, anyhow};

pub fn apply_patch(patch: &str) -> Result<usize> {
    validate_patch(patch)?;

    let changed_files = patch
        .lines()
        .filter(|line| line.starts_with("diff --git "))
        .count()
        .max(1);

    let mut child = Command::new("git")
        .args(["apply", "--whitespace=nowarn", "-"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to start git apply")?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("failed to open git apply stdin"))?;
    stdin
        .write_all(patch.as_bytes())
        .context("failed to send patch to git apply")?;
    drop(stdin);

    let output = child
        .wait_with_output()
        .context("failed to run git apply")?;
    if !output.status.success() {
        return Err(anyhow!(
            "git apply failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(changed_files)
}

pub fn validate_patch(patch: &str) -> Result<()> {
    if patch.trim().is_empty() {
        return Err(anyhow!("patch cannot be empty"));
    }

    if patch.as_bytes().contains(&0) {
        return Err(anyhow!("patch cannot contain NUL bytes"));
    }

    if !patch.contains("diff --git ") && !patch.contains("@@") {
        return Err(anyhow!("patch must look like a unified diff"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_patch() {
        assert!(validate_patch("").is_err());
    }

    #[test]
    fn rejects_non_diff_text() {
        assert!(validate_patch("just write a file").is_err());
    }

    #[test]
    fn accepts_unified_diff_shape() {
        let patch =
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n";
        assert!(validate_patch(patch).is_ok());
    }
}
