use std::{fs, path::Path};

use anyhow::{Context, Result, anyhow};

pub fn write_file(path: &str, content: &str) -> Result<usize> {
    validate_path(path)?;

    let path = Path::new(path);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }

    fs::write(path, content).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(content.len())
}

fn validate_path(path: &str) -> Result<()> {
    if path.trim().is_empty() {
        return Err(anyhow!("path cannot be empty"));
    }

    let path = Path::new(path);
    if path.is_absolute() {
        return Err(anyhow!("absolute paths are not allowed"));
    }

    if path.components().any(|component| {
        matches!(
            component,
            std::path::Component::ParentDir | std::path::Component::RootDir
        )
    }) {
        return Err(anyhow!("path cannot escape the project directory"));
    }

    Ok(())
}
