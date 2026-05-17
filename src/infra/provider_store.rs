use std::{env, fs, path::PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::providers::catalog::ProviderSettings;

#[derive(Clone, Debug, Deserialize, Serialize)]
struct StoredProviderSettings {
    provider_id: String,
    api_key: Option<String>,
    model: Option<String>,
}

pub fn load_provider_settings() -> Result<Option<ProviderSettings>> {
    let path = provider_settings_path()?;

    if !path.exists() {
        return Ok(None);
    }

    let contents = fs::read_to_string(&path)
        .with_context(|| format!("failed to read provider settings from {}", path.display()))?;
    let stored: StoredProviderSettings =
        serde_json::from_str(&contents).context("failed to parse provider settings")?;

    Ok(Some(ProviderSettings {
        provider_id: stored.provider_id,
        api_key: stored.api_key,
        model: stored.model,
    }))
}

pub fn save_provider_settings(settings: &ProviderSettings) -> Result<()> {
    let path = provider_settings_path()?;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("provider settings path has no parent directory"))?;

    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create config directory {}", parent.display()))?;

    let stored = StoredProviderSettings {
        provider_id: settings.provider_id.clone(),
        api_key: settings.api_key.clone(),
        model: settings.model.clone(),
    };
    let contents =
        serde_json::to_string_pretty(&stored).context("failed to serialize provider settings")?;

    write_private_file(path, contents)
}

fn provider_settings_path() -> Result<PathBuf> {
    let config_home = match env::var_os("XDG_CONFIG_HOME") {
        Some(path) => PathBuf::from(path),
        None => home_dir()?.join(".config"),
    };

    Ok(config_home.join("harness").join("provider.json"))
}

fn home_dir() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("HOME is not set"))
}

#[cfg(unix)]
fn write_private_file(path: PathBuf, contents: String) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mut options = fs::OpenOptions::new();
    options.create(true).truncate(true).write(true).mode(0o600);

    let mut file = options
        .open(&path)
        .with_context(|| format!("failed to write provider settings to {}", path.display()))?;
    file.write_all(contents.as_bytes())
        .with_context(|| format!("failed to write provider settings to {}", path.display()))?;

    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to restrict permissions on {}", path.display()))?;

    Ok(())
}

#[cfg(not(unix))]
fn write_private_file(path: PathBuf, contents: String) -> Result<()> {
    fs::write(&path, contents)
        .with_context(|| format!("failed to write provider settings to {}", path.display()))
}
