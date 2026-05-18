use std::{env, fs, path::PathBuf};

use anyhow::{Context, Result, anyhow};

use crate::core::context::PromptSettings;

pub fn load_prompt_settings() -> Result<PromptSettings> {
    let path = prompt_settings_path()?;

    if !path.exists() {
        return Ok(PromptSettings::default());
    }

    let contents = fs::read_to_string(&path)
        .with_context(|| format!("failed to read prompt settings from {}", path.display()))?;
    serde_json::from_str(&contents).context("failed to parse prompt settings")
}

pub fn save_prompt_settings(settings: &PromptSettings) -> Result<()> {
    let path = prompt_settings_path()?;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("prompt settings path has no parent directory"))?;

    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create config directory {}", parent.display()))?;

    let contents =
        serde_json::to_string_pretty(settings).context("failed to serialize prompt settings")?;

    fs::write(&path, contents)
        .with_context(|| format!("failed to write prompt settings to {}", path.display()))
}

fn prompt_settings_path() -> Result<PathBuf> {
    let config_home = match env::var_os("XDG_CONFIG_HOME") {
        Some(path) => PathBuf::from(path),
        None => home_dir()?.join(".config"),
    };

    Ok(config_home.join("harness").join("prompt.json"))
}

fn home_dir() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("HOME is not set"))
}
