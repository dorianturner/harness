use std::{collections::BTreeSet, fs, path::PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::core::model::{MessageRole, ModelMessage, ModelRequest};
use crate::infra::prompt_store::load_prompt_settings;

const SYSTEM_PROMPT: &str = r#"You are Harness, a transparent AI coding assistant running in a terminal UI.

Core operating principles:
- Be concise, explicit, and technically careful.
- Explain assumptions when they matter.
- Prefer reproducible commands and Nix-aware workflows.
- Do not claim to have run commands unless tool output is present in the conversation.
- Ask before suggesting destructive operations.
- Treat skills as user-selected operating instructions. If a skill is provided, follow it for the relevant part of the answer.
"#;

#[derive(Clone, Debug)]
pub struct ContextEngine {
    skills: SkillLibrary,
    settings: PromptSettings,
}

impl Default for ContextEngine {
    fn default() -> Self {
        Self {
            skills: SkillLibrary::default(),
            settings: load_prompt_settings().unwrap_or_default(),
        }
    }
}

impl ContextEngine {
    pub fn build_request(&self, user_text: String) -> Result<ModelRequest> {
        let mut messages = vec![ModelMessage {
            role: MessageRole::System,
            content: self.system_prompt(&user_text)?,
        }];

        messages.push(ModelMessage {
            role: MessageRole::User,
            content: user_text,
        });

        Ok(ModelRequest { messages })
    }

    fn system_prompt(&self, user_text: &str) -> Result<String> {
        let called_skills = self.skills.load_called_skills(user_text)?;
        let mut prompt = SYSTEM_PROMPT.to_owned();
        prompt.push_str("\n\nResponse style settings:\n");
        prompt.push_str(&self.settings.instructions());

        if called_skills.is_empty() {
            return Ok(prompt);
        }

        prompt.push_str("\n\nCalled Markdown skills:\n");

        for skill in called_skills {
            prompt.push_str(&format!(
                "\n<skill name=\"{}\" description=\"{}\">\n{}\n</skill>\n",
                skill.name, skill.description, skill.content
            ));
        }

        Ok(prompt)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct PromptSettings {
    pub caveman_mode: bool,
    pub dsl_mode: bool,
    pub girlfriend_mode: bool,
}

impl Default for PromptSettings {
    fn default() -> Self {
        Self {
            caveman_mode: false,
            dsl_mode: false,
            girlfriend_mode: true,
        }
    }
}

impl PromptSettings {
    pub fn instructions(&self) -> String {
        let mut instructions = String::from(
            "- Keep answers compact unless detail is needed.\n- Keep technical meaning correct.\n",
        );

        if self.caveman_mode {
            instructions.push_str(
                "- Caveman mode: use short simple words, fragments are okay, avoid fancy phrasing.\n",
            );
        }

        if self.dsl_mode {
            instructions.push_str(
                "- DSL mode: use prompt-friendly sections like intent:, facts:, plan:, commands:, risks:, next:. Omit empty sections.\n",
            );
        }

        if self.girlfriend_mode {
            instructions.push_str(
                "- Girlfriend mode: be warm, affectionate, and encouraging while staying accurate, useful, non-sexual, and not distracting.\n",
            );
        }

        instructions
    }
}

#[derive(Clone, Debug)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub content: String,
}

#[derive(Clone, Debug)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug)]
pub struct SkillLibrary {
    roots: Vec<PathBuf>,
}

impl Default for SkillLibrary {
    fn default() -> Self {
        let mut roots = vec![PathBuf::from("skills")];

        if let Some(path) = std::env::var_os("HARNESS_SKILLS_DIR") {
            let path = PathBuf::from(path);
            if !roots.contains(&path) {
                roots.push(path);
            }
        }

        Self { roots }
    }
}

impl SkillLibrary {
    #[cfg(test)]
    fn from_dir(root: PathBuf) -> Self {
        Self { roots: vec![root] }
    }

    pub fn list(&self) -> Result<Vec<SkillSummary>> {
        let mut skills = Vec::new();

        for root in &self.roots {
            if !root.exists() {
                continue;
            }

            skills.extend(
                fs::read_dir(root)
                    .with_context(|| format!("failed to read skills directory {}", root.display()))?
                    .filter_map(|entry| {
                        let entry = entry.ok()?;
                        let path = entry.path();
                        if path.extension()?.to_str()? != "md" {
                            return None;
                        }

                        let name = path.file_stem()?.to_str()?.to_owned();
                        let content = fs::read_to_string(&path).ok()?;
                        Some(SkillSummary {
                            name,
                            description: skill_description(&content),
                        })
                    }),
            );
        }

        skills.sort_by(|left, right| left.name.cmp(&right.name));
        skills.dedup_by(|left, right| left.name == right.name);
        Ok(skills)
    }

    fn load_called_skills(&self, text: &str) -> Result<Vec<Skill>> {
        called_skill_names(text)
            .into_iter()
            .map(|name| self.load(&name))
            .collect()
    }

    fn load(&self, name: &str) -> Result<Skill> {
        validate_skill_name(name)?;
        let path = self
            .roots
            .iter()
            .map(|root| root.join(format!("{name}.md")))
            .find(|path| path.exists())
            .ok_or_else(|| anyhow!("skill ${name} was not found"))?;
        let content = fs::read_to_string(&path)
            .with_context(|| format!("failed to load skill ${name} from {}", path.display()))?;

        Ok(Skill {
            name: name.to_owned(),
            description: skill_description(&content),
            content,
        })
    }
}

fn called_skill_names(text: &str) -> Vec<String> {
    let mut names = BTreeSet::new();
    let mut chars = text.char_indices().peekable();

    while let Some((_, character)) = chars.next() {
        if character != '$' {
            continue;
        }

        let mut name = String::new();
        while let Some((_, next)) = chars.peek() {
            if next.is_ascii_alphanumeric() || *next == '-' || *next == '_' {
                name.push(*next);
                chars.next();
            } else {
                break;
            }
        }

        if !name.is_empty() {
            names.insert(name);
        }
    }

    names.into_iter().collect()
}

fn skill_description(content: &str) -> String {
    content
        .lines()
        .map(str::trim)
        .find_map(|line| {
            if line.is_empty() || line.starts_with('#') {
                return None;
            }

            line.strip_prefix("Description:")
                .map(str::trim)
                .or(Some(line))
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "No description provided.".to_owned())
}

fn validate_skill_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(anyhow!("skill name cannot be empty"));
    }

    if !name
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || character == '-' || character == '_')
    {
        return Err(anyhow!(
            "skill name can only contain letters, digits, '-' and '_'"
        ));
    }

    Ok(())
}

pub fn default_skill_library() -> SkillLibrary {
    SkillLibrary::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn called_skill_names_are_unique_and_sorted() {
        assert_eq!(
            called_skill_names("use $scala then $nix and $scala again"),
            vec!["nix", "scala"]
        );
    }

    #[test]
    fn skill_description_prefers_description_line() {
        let content = "# Skill\n\nDescription: Use this for tests.\n\nMore text.";
        assert_eq!(skill_description(content), "Use this for tests.");
    }

    #[test]
    fn missing_skills_directory_lists_empty() {
        let library = SkillLibrary::from_dir(PathBuf::from("missing-test-skills-directory"));
        assert!(library.list().unwrap().is_empty());
    }

    #[test]
    fn prompt_settings_default_to_girlfriend_mode() {
        let settings = PromptSettings::default();
        assert!(!settings.caveman_mode);
        assert!(!settings.dsl_mode);
        assert!(settings.girlfriend_mode);
        assert!(settings.instructions().contains("Girlfriend mode"));
    }

    #[test]
    fn dsl_settings_request_prompt_friendly_shape() {
        let settings = PromptSettings {
            dsl_mode: true,
            girlfriend_mode: false,
            ..PromptSettings::default()
        };

        assert!(settings.instructions().contains("intent:"));
        assert!(settings.instructions().contains("next:"));
    }
}
