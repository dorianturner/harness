use std::{env, fs, path::PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct AccessSettings {
    pub require_command_confirmation: bool,
    pub require_file_write_confirmation: bool,
    #[serde(skip_serializing)]
    pub require_confirmation: Option<bool>,
}

impl Default for AccessSettings {
    fn default() -> Self {
        Self {
            require_command_confirmation: true,
            require_file_write_confirmation: true,
            require_confirmation: None,
        }
    }
}

impl AccessSettings {
    pub fn normalized(mut self) -> Self {
        if let Some(require_confirmation) = self.require_confirmation {
            self.require_command_confirmation = require_confirmation;
            self.require_file_write_confirmation = require_confirmation;
            self.require_confirmation = None;
        }

        self
    }

    pub fn requires_confirmation_for(&self, request: &crate::core::events::ToolRequest) -> bool {
        match request {
            crate::core::events::ToolRequest::RunCommand { .. } => {
                self.require_command_confirmation
            }
            crate::core::events::ToolRequest::WriteFile { .. }
            | crate::core::events::ToolRequest::ApplyPatch { .. }
            | crate::core::events::ToolRequest::RollbackLastChange { .. } => {
                self.require_file_write_confirmation
            }
        }
    }
}

pub fn load_access_settings() -> Result<AccessSettings> {
    let path = access_settings_path()?;

    if !path.exists() {
        return Ok(AccessSettings::default());
    }

    let contents = fs::read_to_string(&path)
        .with_context(|| format!("failed to read access settings from {}", path.display()))?;
    serde_json::from_str::<AccessSettings>(&contents)
        .map(AccessSettings::normalized)
        .context("failed to parse access settings")
}

pub fn save_access_settings(settings: &AccessSettings) -> Result<()> {
    let path = access_settings_path()?;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("access settings path has no parent directory"))?;

    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create config directory {}", parent.display()))?;

    let contents =
        serde_json::to_string_pretty(settings).context("failed to serialize access settings")?;

    fs::write(&path, contents)
        .with_context(|| format!("failed to write access settings to {}", path.display()))
}

fn access_settings_path() -> Result<PathBuf> {
    let config_home = match env::var_os("XDG_CONFIG_HOME") {
        Some(path) => PathBuf::from(path),
        None => home_dir()?.join(".config"),
    };

    Ok(config_home.join("harness").join("access.json"))
}

fn home_dir() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("HOME is not set"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::events::ToolRequest;

    #[test]
    fn rollback_uses_file_write_confirmation_setting() {
        let settings = AccessSettings {
            require_command_confirmation: false,
            require_file_write_confirmation: true,
            require_confirmation: None,
        };

        assert!(
            settings.requires_confirmation_for(&ToolRequest::RollbackLastChange {
                summary: "restore file".to_owned(),
            })
        );
    }
}
