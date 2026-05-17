use std::{env, fs, path::PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::core::state::ConversationItem;

#[derive(Clone, Debug, Deserialize, Serialize)]
struct StoredConversation {
    items: Vec<ConversationItem>,
}

pub fn save_conversation(name: &str, items: &[ConversationItem]) -> Result<()> {
    let path = conversation_path(name)?;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("conversation path has no parent directory"))?;

    fs::create_dir_all(parent).with_context(|| {
        format!(
            "failed to create conversations directory {}",
            parent.display()
        )
    })?;

    let stored = StoredConversation {
        items: items.to_vec(),
    };
    let contents =
        serde_json::to_string_pretty(&stored).context("failed to serialize conversation")?;

    fs::write(&path, contents)
        .with_context(|| format!("failed to write conversation to {}", path.display()))
}

pub fn load_conversation(name: &str) -> Result<Vec<ConversationItem>> {
    let path = conversation_path(name)?;
    let contents = fs::read_to_string(&path)
        .with_context(|| format!("failed to read conversation from {}", path.display()))?;
    let stored: StoredConversation =
        serde_json::from_str(&contents).context("failed to parse conversation")?;

    Ok(stored.items)
}

pub fn delete_conversation(name: &str) -> Result<()> {
    let path = conversation_path(name)?;
    fs::remove_file(&path)
        .with_context(|| format!("failed to delete conversation {}", path.display()))
}

pub fn list_conversations() -> Result<Vec<String>> {
    let dir = conversations_dir()?;

    if !dir.exists() {
        return Ok(Vec::new());
    }

    let mut conversations = fs::read_dir(&dir)
        .with_context(|| format!("failed to list conversations in {}", dir.display()))?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            let extension = path.extension()?.to_str()?;
            if extension != "json" {
                return None;
            }
            let name = path.file_stem()?.to_str()?.to_owned();
            let modified = entry.metadata().ok()?.modified().ok();
            Some((name, modified))
        })
        .collect::<Vec<_>>();

    conversations.sort_by(|(left_name, left_modified), (right_name, right_modified)| {
        right_modified
            .cmp(left_modified)
            .then_with(|| left_name.cmp(right_name))
    });

    Ok(conversations.into_iter().map(|(name, _)| name).collect())
}

fn conversation_path(name: &str) -> Result<PathBuf> {
    let safe_name = sanitize_name(name)?;
    Ok(conversations_dir()?.join(format!("{safe_name}.json")))
}

fn sanitize_name(name: &str) -> Result<String> {
    let sanitized = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned();

    if sanitized.is_empty() {
        Err(anyhow!("conversation name cannot be empty"))
    } else {
        Ok(sanitized)
    }
}

fn conversations_dir() -> Result<PathBuf> {
    Ok(config_dir()?.join("conversations"))
}

fn config_dir() -> Result<PathBuf> {
    let config_home = match env::var_os("XDG_CONFIG_HOME") {
        Some(path) => PathBuf::from(path),
        None => home_dir()?.join(".config"),
    };

    Ok(config_home.join("harness"))
}

fn home_dir() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("HOME is not set"))
}
