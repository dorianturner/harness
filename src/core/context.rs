use std::{collections::BTreeSet, fs, path::PathBuf, process::Command};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::core::facts::ConversationFacts;
use crate::core::model::{MessageRole, ModelMessage, ModelRequest};
use crate::core::project::ProjectContext;
use crate::core::state::ConversationItem;
use crate::infra::prompt_store::load_prompt_settings;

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
    pub fn with_settings(settings: PromptSettings) -> Self {
        Self {
            skills: SkillLibrary::default(),
            settings,
        }
    }

    #[cfg(test)]
    pub fn build_request(
        &self,
        user_text: String,
        compacted_context: &str,
        recent_history: &[ConversationItem],
    ) -> Result<ModelRequest> {
        self.build_request_with_facts(
            user_text,
            compacted_context,
            recent_history,
            &ConversationFacts::default(),
        )
        .map(|built| built.request)
    }

    pub fn build_request_with_facts(
        &self,
        user_text: String,
        compacted_context: &str,
        recent_history: &[ConversationItem],
        facts: &ConversationFacts,
    ) -> Result<BuiltContext> {
        let is_internal_agent_prompt = is_internal_agent_prompt(&user_text);
        let raw_recent_turns = recent_history.len();
        let included_history = budget_recent_history(recent_history, &user_text, &self.settings);
        let included_recent_turns = included_history.len();
        let (system_content, references, loaded_skills) =
            self.system_prompt(&user_text, compacted_context, facts)?;
        let mut messages = vec![ModelMessage {
            role: MessageRole::System,
            content: system_content,
        }];

        for item in included_history {
            messages.push(ModelMessage {
                role: item.role.clone(),
                content: item.content.clone(),
            });
        }

        messages.push(ModelMessage {
            role: MessageRole::User,
            content: user_text,
        });

        let messages = budget_request_messages(messages, &self.settings, is_internal_agent_prompt);
        let report = ContextReport::from_messages(
            &messages,
            compacted_context,
            facts,
            raw_recent_turns,
            included_recent_turns,
            self.settings.effective_max_context_chars(),
            self.settings.effective_budget_preset(),
            references,
            loaded_skills,
        );

        Ok(BuiltContext {
            request: ModelRequest { messages },
            report,
        })
    }

    pub fn preview_context(
        &self,
        user_text: String,
        compacted_context: &str,
        recent_history: &[ConversationItem],
        facts: &ConversationFacts,
    ) -> Result<ContextReport> {
        self.build_request_with_facts(user_text, compacted_context, recent_history, facts)
            .map(|built| built.report)
    }

    fn system_prompt(
        &self,
        user_text: &str,
        compacted_context: &str,
        facts: &ConversationFacts,
    ) -> Result<(String, Vec<String>, Vec<String>)> {
        let mut references = Vec::new();
        let project_context = ProjectContext::discover();
        let called_skill_names = auto_skill_names(
            user_text,
            compacted_context,
            facts,
            &self.settings,
            &project_context,
        );
        let called_skills = self.skills.load_named_skills(&called_skill_names)?;
        let mut prompt = self.skills.load_prompt_fragment("system")?;
        prompt.push_str("\n\nEnabled prompt skills:\n");
        prompt.push_str(&self.settings.instructions(&self.skills)?);
        prompt.push_str("\n\nDiscovered project context:\n");
        prompt.push_str(&project_context.to_prompt_dsl());

        let facts_dsl = facts.to_prompt_dsl();
        if !facts_dsl.trim().is_empty() {
            prompt.push_str("\n\nConversation facts:\n");
            prompt.push_str(facts_dsl.trim());
        }

        if !compacted_context.trim().is_empty() {
            prompt.push_str("\n\nCompacted conversation history:\n");
            prompt.push_str(compacted_context.trim());
        }

        append_referenced_diff(&mut prompt, user_text, &self.settings, &mut references);

        if called_skills.is_empty() {
            append_referenced_files(&mut prompt, user_text, &self.settings, &mut references);
            return Ok((prompt, references, called_skill_names));
        }

        prompt.push_str("\n\nLoaded Markdown skills:\n");

        for skill in called_skills {
            prompt.push_str(&format!(
                "\n<skill name=\"{}\" description=\"{}\">\n{}\n</skill>\n",
                skill.name, skill.description, skill.content
            ));
        }

        append_referenced_files(&mut prompt, user_text, &self.settings, &mut references);
        Ok((prompt, references, called_skill_names))
    }
}

#[derive(Clone, Debug)]
pub struct BuiltContext {
    pub request: ModelRequest,
    pub report: ContextReport,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetPreset {
    Cheap,
    #[default]
    Balanced,
    Thorough,
}

impl BudgetPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cheap => "cheap",
            Self::Balanced => "balanced",
            Self::Thorough => "thorough",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ContextReport {
    pub system_chars: usize,
    pub facts_chars: usize,
    pub compacted_context_chars: usize,
    pub raw_recent_turns: usize,
    pub included_recent_turns: usize,
    pub dropped_recent_turns: usize,
    pub input_chars: usize,
    pub input_tokens: usize,
    pub max_context_chars: usize,
    pub budget_preset: BudgetPreset,
    pub references: Vec<String>,
    pub loaded_skills: Vec<String>,
}

impl ContextReport {
    fn from_messages(
        messages: &[ModelMessage],
        compacted_context: &str,
        facts: &ConversationFacts,
        raw_recent_turns: usize,
        included_recent_turns: usize,
        max_context_chars: usize,
        budget_preset: BudgetPreset,
        references: Vec<String>,
        loaded_skills: Vec<String>,
    ) -> Self {
        let input_chars = messages.iter().map(message_chars).sum::<usize>();
        Self {
            system_chars: messages.first().map(message_chars).unwrap_or_default(),
            facts_chars: facts.to_prompt_dsl().chars().count(),
            compacted_context_chars: compacted_context.chars().count(),
            raw_recent_turns,
            included_recent_turns,
            dropped_recent_turns: raw_recent_turns.saturating_sub(included_recent_turns),
            input_chars,
            input_tokens: input_chars.div_ceil(4).max(1),
            max_context_chars,
            budget_preset,
            references,
            loaded_skills,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct PromptSettings {
    pub caveman_mode: bool,
    pub dsl_mode: bool,
    pub girlfriend_mode: bool,
    pub cheap_mode: bool,
    pub budget_preset: BudgetPreset,
    pub autocompact_threshold_chars: usize,
    pub max_context_chars: usize,
}

impl Default for PromptSettings {
    fn default() -> Self {
        Self {
            caveman_mode: false,
            dsl_mode: false,
            girlfriend_mode: true,
            cheap_mode: false,
            budget_preset: BudgetPreset::Balanced,
            autocompact_threshold_chars: 24_000,
            max_context_chars: 16_000,
        }
    }
}

impl PromptSettings {
    pub fn instructions(&self, prompts: &SkillLibrary) -> Result<String> {
        let mut instructions = String::new();
        for name in self.enabled_prompt_fragments() {
            let content = prompts.load_prompt_fragment(name)?;
            instructions.push_str(&format!(
                "\n<prompt-skill name=\"{name}\">\n{content}\n</prompt-skill>\n"
            ));
        }

        Ok(instructions)
    }

    fn enabled_prompt_fragments(&self) -> Vec<&'static str> {
        let mut names = vec!["default-response"];

        if self.caveman_mode || self.cheap_mode {
            names.push("caveman-mode");
        }

        if self.dsl_mode || self.cheap_mode {
            names.push("dsl-mode");
        }

        if self.girlfriend_mode && !self.cheap_mode {
            names.push("girlfriend-mode");
        }

        names
    }

    pub fn effective_max_context_chars(&self) -> usize {
        let preset_value = match self.effective_budget_preset() {
            BudgetPreset::Cheap => 12_000,
            BudgetPreset::Balanced => 16_000,
            BudgetPreset::Thorough => 32_000,
        };

        if self.max_context_chars == PromptSettings::default().max_context_chars {
            preset_value
        } else {
            self.max_context_chars.max(4_000)
        }
    }

    fn recent_tail_turns(&self, is_internal_agent_prompt: bool) -> usize {
        if is_internal_agent_prompt {
            return 2;
        }

        match self.effective_budget_preset() {
            BudgetPreset::Cheap => 2,
            BudgetPreset::Balanced => 4,
            BudgetPreset::Thorough => 6,
        }
    }

    pub fn effective_budget_preset(&self) -> BudgetPreset {
        if self.cheap_mode {
            BudgetPreset::Cheap
        } else {
            self.budget_preset
        }
    }

    fn diff_limit_chars(&self) -> usize {
        match self.effective_budget_preset() {
            BudgetPreset::Cheap => 16 * 1024,
            BudgetPreset::Balanced => 24 * 1024,
            BudgetPreset::Thorough => 48 * 1024,
        }
    }

    fn file_limit_bytes(&self) -> u64 {
        match self.effective_budget_preset() {
            BudgetPreset::Cheap | BudgetPreset::Balanced => 32 * 1024,
            BudgetPreset::Thorough => 64 * 1024,
        }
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

        let source_skills = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("skills");
        if !roots.contains(&source_skills) {
            roots.push(source_skills);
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

    fn load_named_skills(&self, names: &[String]) -> Result<Vec<Skill>> {
        names.into_iter().map(|name| self.load(name)).collect()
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

    fn load_prompt_fragment(&self, name: &str) -> Result<String> {
        validate_skill_name(name)?;
        let path = self
            .roots
            .iter()
            .map(|root| root.join("prompts").join(format!("{name}.md")))
            .find(|path| path.exists())
            .ok_or_else(|| anyhow!("prompt fragment {name} was not found"))?;

        fs::read_to_string(&path)
            .map(|content| content.trim().to_owned())
            .with_context(|| {
                format!(
                    "failed to load prompt fragment {name} from {}",
                    path.display()
                )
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

fn called_file_paths(text: &str) -> Vec<String> {
    let mut paths = BTreeSet::new();
    let mut chars = text.char_indices().peekable();

    while let Some((_, character)) = chars.next() {
        if character != '@' {
            continue;
        }

        let mut path = String::new();
        while let Some((_, next)) = chars.peek() {
            if next.is_whitespace() {
                break;
            }
            path.push(*next);
            chars.next();
        }

        let path = path.trim_end_matches(|character: char| {
            matches!(character, '.' | ',' | ';' | ':' | ')' | ']' | '}')
        });

        if !path.is_empty() && path != "diff" && path != "gitdiff" {
            paths.insert(path.to_owned());
        }
    }

    paths.into_iter().collect()
}

fn references_diff(text: &str) -> bool {
    text.split_whitespace()
        .any(|token| matches!(token, "@diff" | "@gitdiff"))
}

fn auto_skill_names(
    user_text: &str,
    compacted_context: &str,
    facts: &ConversationFacts,
    settings: &PromptSettings,
    project_context: &ProjectContext,
) -> Vec<String> {
    let mut names = BTreeSet::new();
    for name in called_skill_names(user_text) {
        names.insert(name);
    }

    let lower = user_text.to_ascii_lowercase();
    let context_blob = format!(
        "{user_text}\n{compacted_context}\n{}\n{}",
        facts.to_prompt_dsl(),
        project_context.to_prompt_dsl()
    )
    .to_ascii_lowercase();

    if is_internal_agent_prompt(user_text) || lower.contains("goal:") {
        names.insert("agent".to_owned());
    }

    if ["edit", "fix", "refactor", "update", "patch", "change"]
        .iter()
        .any(|word| contains_word(&lower, word))
    {
        names.insert("patch".to_owned());
    }

    if references_diff(user_text) || user_text.trim_start().starts_with("/diff") {
        names.insert("diff".to_owned());
    }

    if context_blob.contains("cargo.toml")
        || context_blob.contains(".rs")
        || context_blob.contains("cargo test")
        || context_blob.contains("cargo check")
    {
        names.insert("rust".to_owned());
    }

    if project_context.has_flake
        || context_blob.contains("flake.nix")
        || context_blob.contains(".nix")
        || context_blob.contains("nix develop")
    {
        names.insert("nix".to_owned());
    }

    if settings.effective_budget_preset() == BudgetPreset::Cheap
        || context_blob.chars().count()
            > settings.effective_max_context_chars().saturating_mul(3) / 4
    {
        names.insert("token".to_owned());
    }

    names.into_iter().collect()
}

fn contains_word(text: &str, word: &str) -> bool {
    text.split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .any(|part| part == word)
}

fn append_referenced_diff(
    prompt: &mut String,
    user_text: &str,
    settings: &PromptSettings,
    references: &mut Vec<String>,
) {
    if !references_diff(user_text) {
        return;
    }

    prompt.push_str("\n\nReferenced git diff:\n");
    match repository_diff() {
        Ok(diff) if diff.trim().is_empty() => {
            prompt.push_str("\n<git-diff empty=\"true\" />\n");
            references.push("diff: empty".to_owned());
        }
        Ok(diff) => {
            let diff_chars = diff.chars().count();
            let limit = settings.diff_limit_chars();
            prompt.push_str("\n<git-diff>\n");
            let summary = diff_summary(&diff);
            if !summary.is_empty() {
                prompt.push_str("<summary>\n");
                prompt.push_str(&summary);
                prompt.push_str("</summary>\n");
            }
            prompt.push_str(&truncate_context_block("git-diff", &diff, limit));
            prompt.push_str("\n</git-diff>\n");
            references.push(reference_report("diff", diff_chars, limit));
        }
        Err(error) => {
            prompt.push_str(&format!("\n<git-diff error=\"{}\" />\n", error));
            references.push(format!("diff: error {error}"));
        }
    }
}

fn repository_diff() -> Result<String> {
    let unstaged = git_output(["diff", "--", "."])?;
    let staged = git_output(["diff", "--staged", "--", "."])?;

    let mut diff = String::new();
    if !staged.trim().is_empty() {
        diff.push_str("# staged diff\n");
        diff.push_str(&staged);
        diff.push('\n');
    }

    if !unstaged.trim().is_empty() {
        diff.push_str("# unstaged diff\n");
        diff.push_str(&unstaged);
    }

    Ok(diff)
}

fn git_output<const N: usize>(args: [&str; N]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .output()
        .context("failed to run git")?;

    if !output.status.success() {
        return Err(anyhow!(
            "git exited with status {}: {}",
            output
                .status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "unknown".to_owned()),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn append_referenced_files(
    prompt: &mut String,
    user_text: &str,
    settings: &PromptSettings,
    references: &mut Vec<String>,
) {
    let files = called_file_paths(user_text);
    if files.is_empty() {
        return;
    }

    prompt.push_str("\n\nReferenced files:\n");
    for path in files {
        match read_referenced_file(&path, settings.file_limit_bytes()) {
            Ok(ReferencedFile::Content(content)) => {
                let content_chars = content.chars().count();
                let limit = settings.effective_max_context_chars() / 2;
                prompt.push_str(&format!(
                    "\n<file path=\"{}\">\n{}\n</file>\n",
                    path,
                    truncate_context_block("file", &content, limit)
                ));
                references.push(reference_report(&path, content_chars, limit));
            }
            Ok(ReferencedFile::TooLarge { bytes }) => {
                prompt.push_str(&format!(
                    "\n<file path=\"{}\" omitted=\"too-large\" bytes=\"{}\">Request narrower context for this file before editing it.</file>\n",
                    path, bytes
                ));
                references.push(format!(
                    "{path}: omitted too-large {bytes} bytes (limit {} bytes)",
                    settings.file_limit_bytes()
                ));
            }
            Err(error) => {
                prompt.push_str(&format!(
                    "\n<file path=\"{}\" error=\"{}\" />\n",
                    path, error
                ));
                references.push(format!("{path}: error {error}"));
            }
        }
    }
}

fn reference_report(label: &str, chars: usize, limit: usize) -> String {
    if chars > limit {
        format!("{label}: truncated {limit} of {chars} chars")
    } else {
        format!("{label}: included {chars} chars")
    }
}

enum ReferencedFile {
    Content(String),
    TooLarge { bytes: u64 },
}

fn read_referenced_file(path: &str, max_bytes: u64) -> Result<ReferencedFile> {
    if path.trim().is_empty() || path.contains("..") || path.starts_with('/') {
        return Err(anyhow!("invalid file reference"));
    }

    let metadata = fs::metadata(path).with_context(|| format!("failed to stat @{path}"))?;
    if !metadata.is_file() {
        return Err(anyhow!("not a file"));
    }
    if metadata.len() > max_bytes {
        return Ok(ReferencedFile::TooLarge {
            bytes: metadata.len(),
        });
    }

    fs::read_to_string(path)
        .map(ReferencedFile::Content)
        .with_context(|| format!("failed to read @{path}"))
}

fn diff_summary(diff: &str) -> String {
    let mut files = BTreeSet::new();
    for line in diff.lines() {
        if let Some(path) = line.strip_prefix("diff --git a/") {
            if let Some((_, right)) = path.split_once(" b/") {
                files.insert(right.to_owned());
            }
        }
    }

    if files.is_empty() {
        return String::new();
    }

    let mut summary = String::from("changed_files:\n");
    for file in files.into_iter().take(80) {
        summary.push_str("  - ");
        summary.push_str(&file);
        summary.push('\n');
    }
    summary
}

pub fn truncate_context_block(label: &str, text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }

    let mut truncated = text.chars().take(max_chars).collect::<String>();
    truncated.push_str(&format!("\n[{label} truncated]"));
    truncated
}

fn is_internal_agent_prompt(text: &str) -> bool {
    text.contains("agent_phase:") || (text.contains("phase:") && text.contains("iteration:"))
}

fn budget_recent_history<'a>(
    recent_history: &'a [ConversationItem],
    user_text: &str,
    settings: &PromptSettings,
) -> Vec<&'a ConversationItem> {
    let tail = settings.recent_tail_turns(is_internal_agent_prompt(user_text));
    let start = recent_history.len().saturating_sub(tail);

    recent_history
        .iter()
        .enumerate()
        .filter(|(index, item)| *index >= start || should_keep_history_item(item))
        .map(|(_, item)| item)
        .collect()
}

fn should_keep_history_item(item: &ConversationItem) -> bool {
    if !matches!(item.role, MessageRole::System) {
        return false;
    }

    let content = item.content.to_ascii_lowercase();
    [
        "error", "failed", "exit:", ".rs", ".toml", ".nix", ".sh", "test",
    ]
    .iter()
    .any(|needle| content.contains(needle))
}

pub fn budget_request_messages(
    messages: Vec<ModelMessage>,
    settings: &PromptSettings,
    is_internal_agent_prompt: bool,
) -> Vec<ModelMessage> {
    if messages.len() <= 2 {
        return messages;
    }

    let max_chars = settings.effective_max_context_chars();
    let system = messages.first().cloned();
    let user = messages.last().cloned();
    let mut kept_middle = Vec::new();
    let mut used = system.as_ref().map(message_chars).unwrap_or_default()
        + user.as_ref().map(message_chars).unwrap_or_default();
    let tail = settings.recent_tail_turns(is_internal_agent_prompt);
    let middle = &messages[1..messages.len() - 1];

    for (reverse_index, message) in middle.iter().rev().enumerate() {
        let is_tail = reverse_index < tail;
        let cost = message_chars(message);
        if is_tail || used + cost <= max_chars || important_history_message(message) {
            used = used.saturating_add(cost);
            kept_middle.push(message.clone());
        }
        if used >= max_chars && !is_tail {
            break;
        }
    }

    kept_middle.reverse();
    let mut budgeted = Vec::new();
    if let Some(system) = system {
        budgeted.push(system);
    }
    budgeted.extend(kept_middle);
    if let Some(user) = user {
        budgeted.push(user);
    }
    budgeted
}

fn important_history_message(message: &ModelMessage) -> bool {
    matches!(message.role, MessageRole::System) && {
        let content = message.content.to_ascii_lowercase();
        content.contains("failed")
            || content.contains("error")
            || content.contains("exit:")
            || content.contains("test")
    }
}

fn message_chars(message: &ModelMessage) -> usize {
    message.content.chars().count() + 16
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
        let prompts = SkillLibrary::default();
        assert!(!settings.caveman_mode);
        assert!(!settings.dsl_mode);
        assert!(settings.girlfriend_mode);
        let instructions = settings.instructions(&prompts).unwrap();
        assert!(instructions.contains("prompt-skill name=\"default-response\""));
        assert!(instructions.contains("prompt-skill name=\"girlfriend-mode\""));
        assert!(instructions.contains("Girlfriend mode"));
        assert!(!instructions.contains("prompt-skill name=\"caveman-mode\""));
    }

    #[test]
    fn dsl_settings_request_prompt_friendly_shape() {
        let settings = PromptSettings {
            dsl_mode: true,
            girlfriend_mode: false,
            ..PromptSettings::default()
        };

        let prompts = SkillLibrary::default();
        let instructions = settings.instructions(&prompts).unwrap();
        assert!(instructions.contains("prompt-skill name=\"dsl-mode\""));
        assert!(instructions.contains("intent:"));
        assert!(instructions.contains("next:"));
    }

    #[test]
    fn caveman_mode_is_included_in_provider_system_prompt_when_enabled() {
        let engine = ContextEngine::with_settings(PromptSettings {
            caveman_mode: true,
            dsl_mode: false,
            girlfriend_mode: false,
            ..PromptSettings::default()
        });

        let request = engine
            .build_request("answer simply".to_owned(), "", &[])
            .unwrap();

        assert!(
            request.messages[0]
                .content
                .contains("prompt-skill name=\"caveman-mode\"")
        );
        assert!(request.messages[0].content.contains("short simple words"));
        assert!(
            !request.messages[0]
                .content
                .contains("prompt-skill name=\"girlfriend-mode\"")
        );
    }

    #[test]
    fn prompt_skill_combination_reflects_enabled_options() {
        let engine = ContextEngine::with_settings(PromptSettings {
            caveman_mode: true,
            dsl_mode: true,
            girlfriend_mode: true,
            ..PromptSettings::default()
        });

        let request = engine
            .build_request("shape this".to_owned(), "", &[])
            .unwrap();
        let system = &request.messages[0].content;

        assert!(system.contains("prompt-skill name=\"default-response\""));
        assert!(system.contains("prompt-skill name=\"caveman-mode\""));
        assert!(system.contains("prompt-skill name=\"dsl-mode\""));
        assert!(system.contains("prompt-skill name=\"girlfriend-mode\""));
    }

    #[test]
    fn cheap_mode_forces_terse_prompt_fragments() {
        let engine = ContextEngine::with_settings(PromptSettings {
            cheap_mode: true,
            caveman_mode: false,
            dsl_mode: false,
            girlfriend_mode: true,
            ..PromptSettings::default()
        });

        let request = engine
            .build_request("save tokens".to_owned(), "", &[])
            .unwrap();
        let system = &request.messages[0].content;

        assert!(system.contains("prompt-skill name=\"caveman-mode\""));
        assert!(system.contains("prompt-skill name=\"dsl-mode\""));
        assert!(!system.contains("prompt-skill name=\"girlfriend-mode\""));
    }

    #[test]
    fn budget_presets_drive_effective_limits() {
        let cheap = PromptSettings {
            budget_preset: BudgetPreset::Cheap,
            max_context_chars: 16_000,
            ..PromptSettings::default()
        };
        let balanced = PromptSettings::default();
        let thorough = PromptSettings {
            budget_preset: BudgetPreset::Thorough,
            max_context_chars: 16_000,
            ..PromptSettings::default()
        };

        assert_eq!(cheap.effective_max_context_chars(), 12_000);
        assert_eq!(cheap.diff_limit_chars(), 16 * 1024);
        assert_eq!(balanced.effective_max_context_chars(), 16_000);
        assert_eq!(balanced.diff_limit_chars(), 24 * 1024);
        assert_eq!(thorough.effective_max_context_chars(), 32_000);
        assert_eq!(thorough.diff_limit_chars(), 48 * 1024);
        assert_eq!(thorough.file_limit_bytes(), 64 * 1024);
    }

    #[test]
    fn budget_request_keeps_current_prompt_and_trims_old_history() {
        let settings = PromptSettings {
            max_context_chars: 500,
            ..PromptSettings::default()
        };
        let mut messages = vec![ModelMessage {
            role: MessageRole::System,
            content: "system".to_owned(),
        }];
        for index in 0..12 {
            messages.push(ModelMessage {
                role: MessageRole::Assistant,
                content: format!("old {index} {}", "x".repeat(900)),
            });
        }
        messages.push(ModelMessage {
            role: MessageRole::User,
            content: "current prompt".to_owned(),
        });

        let budgeted = budget_request_messages(messages, &settings, false);

        assert_eq!(budgeted.first().unwrap().content, "system");
        assert_eq!(budgeted.last().unwrap().content, "current prompt");
        assert!(budgeted.len() < 14);
    }

    #[test]
    fn internal_agent_history_tail_is_smaller() {
        let settings = PromptSettings::default();
        let history = (0..5)
            .map(|index| ConversationItem {
                role: MessageRole::User,
                content: format!("turn {index}"),
            })
            .collect::<Vec<_>>();

        let kept = budget_recent_history(&history, "agent_phase: iterate", &settings);

        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].content, "turn 3");
        assert_eq!(kept[1].content, "turn 4");
    }

    #[test]
    fn request_includes_conversation_facts_before_compacted_context() {
        let engine = ContextEngine::default();
        let facts = ConversationFacts {
            files: vec!["src/main.rs".to_owned()],
            commands: vec!["cargo test".to_owned()],
            ..ConversationFacts::default()
        };

        let built = engine
            .build_request_with_facts(
                "continue".to_owned(),
                "conversation_context:\n  fact: prior decision",
                &[],
                &facts,
            )
            .unwrap();
        let system = &built.request.messages[0].content;
        let facts_index = system.find("conversation_facts:").unwrap();
        let compacted_index = system.find("conversation_context:").unwrap();

        assert!(system.contains("src/main.rs"));
        assert!(system.contains("cargo test"));
        assert!(facts_index < compacted_index);
        assert!(built.report.facts_chars > 0);
    }

    #[test]
    fn auto_loads_agent_and_patch_skills_for_goal_edits() {
        let engine = ContextEngine::default();
        let built = engine
            .build_request_with_facts(
                "goal: |\n  fix src/main.rs\nphase: iterate\niteration: 1".to_owned(),
                "",
                &[],
                &ConversationFacts::default(),
            )
            .unwrap();

        assert!(built.report.loaded_skills.contains(&"agent".to_owned()));
        assert!(built.report.loaded_skills.contains(&"patch".to_owned()));
        assert!(built.request.messages[0].content.contains("Agent Skill"));
        assert!(built.request.messages[0].content.contains("Patch Skill"));
    }

    #[test]
    fn auto_loads_diff_rust_nix_and_token_skills_when_triggered() {
        let engine = ContextEngine::with_settings(PromptSettings {
            budget_preset: BudgetPreset::Cheap,
            max_context_chars: 16_000,
            ..PromptSettings::default()
        });
        let facts = ConversationFacts {
            files: vec!["flake.nix".to_owned(), "src/main.rs".to_owned()],
            commands: vec!["cargo test".to_owned()],
            ..ConversationFacts::default()
        };

        let built = engine
            .build_request_with_facts("@diff fix the Rust build".to_owned(), "", &[], &facts)
            .unwrap();

        for skill in ["diff", "nix", "rust", "token"] {
            assert!(built.report.loaded_skills.contains(&skill.to_owned()));
        }
    }

    #[test]
    fn context_preview_reports_included_and_dropped_recent_turns() {
        let engine = ContextEngine::with_settings(PromptSettings {
            budget_preset: BudgetPreset::Cheap,
            max_context_chars: 16_000,
            ..PromptSettings::default()
        });
        let history = (0..5)
            .map(|index| ConversationItem {
                role: MessageRole::User,
                content: format!("turn {index}"),
            })
            .collect::<Vec<_>>();

        let report = engine
            .preview_context(
                "next".to_owned(),
                "",
                &history,
                &ConversationFacts::default(),
            )
            .unwrap();

        assert_eq!(report.budget_preset, BudgetPreset::Cheap);
        assert_eq!(report.raw_recent_turns, 5);
        assert_eq!(report.included_recent_turns, 2);
        assert_eq!(report.dropped_recent_turns, 3);
    }

    #[test]
    fn context_preview_reports_file_references() {
        let path = PathBuf::from(format!(
            "target/harness-context-ref-{}.txt",
            std::process::id()
        ));
        fs::create_dir_all("target").unwrap();
        fs::write(&path, "small referenced file").unwrap();

        let report = ContextEngine::with_settings(PromptSettings::default())
            .preview_context(
                format!("explain @{}", path.display()),
                "",
                &[],
                &ConversationFacts::default(),
            )
            .unwrap();

        assert!(
            report
                .references
                .iter()
                .any(|reference| reference.contains("included"))
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn diff_summary_lists_changed_files() {
        let summary = diff_summary(
            "diff --git a/src/a.rs b/src/a.rs\n@@\n+one\ndiff --git a/README.md b/README.md\n@@\n+two",
        );

        assert!(summary.contains("src/a.rs"));
        assert!(summary.contains("README.md"));
    }

    #[test]
    fn large_file_reference_returns_metadata_instead_of_contents() {
        let path = PathBuf::from(format!(
            "target/harness-large-ref-{}.txt",
            std::process::id()
        ));
        fs::create_dir_all("target").unwrap();
        fs::write(&path, "x".repeat(64 * 1024)).unwrap();

        let result = read_referenced_file(path.to_str().unwrap(), 32 * 1024).unwrap();

        assert!(matches!(result, ReferencedFile::TooLarge { .. }));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn request_includes_compacted_context_and_recent_history() {
        let engine = ContextEngine::default();
        let request = engine
            .build_request(
                "continue".to_owned(),
                "conversation_context:\n  fact: prior decision",
                &[ConversationItem {
                    role: MessageRole::Assistant,
                    content: "recent answer".to_owned(),
                }],
            )
            .unwrap();

        assert!(request.messages[0].content.contains("prior decision"));
        assert_eq!(request.messages[1].content, "recent answer");
        assert_eq!(request.messages[2].content, "continue");
    }

    #[test]
    fn diff_reference_is_not_treated_as_file_reference() {
        assert!(called_file_paths("@diff review").is_empty());
        assert_eq!(called_file_paths("@src/main.rs @diff"), vec!["src/main.rs"]);
    }

    #[test]
    fn invalid_skill_names_are_rejected() {
        assert!(validate_skill_name("../secret").is_err());
        assert!(validate_skill_name("safe-name_1").is_ok());
    }
}
