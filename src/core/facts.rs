use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::core::model::MessageRole;
use crate::core::state::ConversationItem;

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct ConversationFacts {
    pub goals: Vec<String>,
    pub files: Vec<String>,
    pub commands: Vec<String>,
    pub errors: Vec<String>,
    pub decisions: Vec<String>,
    pub preferences: Vec<String>,
    pub open_tasks: Vec<String>,
}

impl ConversationFacts {
    pub fn extract(items: &[ConversationItem]) -> Self {
        let mut facts = Self::default();

        for item in items {
            facts.observe_item(item);
        }

        facts.cap();
        facts
    }

    pub fn observe_item(&mut self, item: &ConversationItem) {
        for line in item
            .content
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            self.observe_line(item.role.clone(), line);
        }
        self.cap();
    }

    pub fn to_prompt_dsl(&self) -> String {
        if self.is_empty() {
            return String::new();
        }

        let mut dsl = String::from("conversation_facts:\n");
        append_list(&mut dsl, "goals", &self.goals);
        append_list(&mut dsl, "files", &self.files);
        append_list(&mut dsl, "commands", &self.commands);
        append_list(&mut dsl, "errors", &self.errors);
        append_list(&mut dsl, "decisions", &self.decisions);
        append_list(&mut dsl, "preferences", &self.preferences);
        append_list(&mut dsl, "open_tasks", &self.open_tasks);
        dsl
    }

    pub fn is_empty(&self) -> bool {
        self.goals.is_empty()
            && self.files.is_empty()
            && self.commands.is_empty()
            && self.errors.is_empty()
            && self.decisions.is_empty()
            && self.preferences.is_empty()
            && self.open_tasks.is_empty()
    }

    pub fn total_items(&self) -> usize {
        self.goals.len()
            + self.files.len()
            + self.commands.len()
            + self.errors.len()
            + self.decisions.len()
            + self.preferences.len()
            + self.open_tasks.len()
    }

    fn observe_line(&mut self, role: MessageRole, line: &str) {
        let lower = line.to_ascii_lowercase();

        if line.starts_with("GOAL:") || line.starts_with("goal:") {
            push_unique(&mut self.goals, clean_fact(line), 8);
        }

        if matches!(role, MessageRole::User)
            && (lower.contains("prefer")
                || lower.contains("always")
                || lower.contains("never")
                || lower.contains("don't")
                || lower.contains("dont"))
        {
            push_unique(&mut self.preferences, clean_fact(line), 12);
        }

        if lower.contains("decision:")
            || lower.contains("decided")
            || lower.contains("we will")
            || lower.contains("we should")
        {
            push_unique(&mut self.decisions, clean_fact(line), 12);
        }

        if lower.contains("todo")
            || lower.contains("next:")
            || lower.contains("open task")
            || lower.contains("remaining")
        {
            push_unique(&mut self.open_tasks, clean_fact(line), 12);
        }

        if lower.contains("error")
            || lower.contains("failed")
            || lower.contains("panic")
            || lower.contains("assert")
            || lower.contains("exit:")
            || lower.contains("exit: `")
        {
            push_unique(&mut self.errors, clean_fact(line), 16);
        }

        if let Some(command) = extract_command(line) {
            push_unique(&mut self.commands, command, 16);
        }

        for path in extract_paths(line) {
            push_unique(&mut self.files, path, 32);
        }
    }

    fn cap(&mut self) {
        self.goals.truncate(8);
        self.files.truncate(32);
        self.commands.truncate(16);
        self.errors.truncate(16);
        self.decisions.truncate(12);
        self.preferences.truncate(12);
        self.open_tasks.truncate(12);
    }
}

fn append_list(output: &mut String, name: &str, values: &[String]) {
    if values.is_empty() {
        return;
    }

    output.push_str("  ");
    output.push_str(name);
    output.push_str(":\n");
    for value in values {
        output.push_str("    - ");
        output.push_str(value);
        output.push('\n');
    }
}

fn push_unique(values: &mut Vec<String>, value: String, cap: usize) {
    if value.is_empty() || values.iter().any(|existing| existing == &value) {
        return;
    }

    values.push(value);
    values.truncate(cap);
}

fn clean_fact(line: &str) -> String {
    let mut value = line.trim().replace('`', "");
    if value.len() > 220 {
        value.truncate(220);
        value.push_str("...");
    }
    value
}

fn extract_command(line: &str) -> Option<String> {
    let trimmed = line.trim();
    for prefix in ["command:", "Command:", "command: `", "Command: `"] {
        if let Some(command) = trimmed.strip_prefix(prefix) {
            return Some(clean_fact(command.trim_matches('`')));
        }
    }

    if trimmed.starts_with("/run ") {
        return Some(clean_fact(trimmed.trim_start_matches("/run ")));
    }

    None
}

fn extract_paths(line: &str) -> Vec<String> {
    let mut paths = BTreeSet::new();
    for raw in line.split_whitespace() {
        let token = raw
            .trim_matches(|character: char| {
                matches!(
                    character,
                    '`' | '"' | '\'' | ',' | ')' | '(' | '[' | ']' | '{' | '}'
                )
            })
            .trim_end_matches(':');

        let path = token
            .split_once(':')
            .map(|(path, rest)| {
                if rest.chars().all(|character| character.is_ascii_digit()) {
                    path
                } else {
                    token
                }
            })
            .unwrap_or(token);

        if looks_like_path(path) {
            paths.insert(path.to_owned());
        }
    }

    paths.into_iter().collect()
}

fn looks_like_path(value: &str) -> bool {
    let Some((_, extension)) = value.rsplit_once('.') else {
        return false;
    };

    value.contains('/')
        || matches!(
            extension,
            "rs" | "toml"
                | "lock"
                | "nix"
                | "md"
                | "json"
                | "yaml"
                | "yml"
                | "sh"
                | "scala"
                | "sbt"
                | "js"
                | "ts"
                | "tsx"
                | "jsx"
                | "py"
                | "go"
                | "java"
                | "txt"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(role: MessageRole, content: &str) -> ConversationItem {
        ConversationItem {
            role,
            content: content.to_owned(),
        }
    }

    #[test]
    fn extracts_files_commands_errors_and_preferences() {
        let facts = ConversationFacts::extract(&[
            item(
                MessageRole::User,
                "I prefer concise output and always use nix",
            ),
            item(
                MessageRole::System,
                "Command: `cargo test`\nExit: `101`\nerror: failed at src/lib.rs:42",
            ),
        ]);

        assert!(facts.preferences.iter().any(|item| item.contains("prefer")));
        assert!(
            facts
                .commands
                .iter()
                .any(|item| item.contains("cargo test"))
        );
        assert!(facts.errors.iter().any(|item| item.contains("failed")));
        assert!(facts.files.iter().any(|item| item == "src/lib.rs"));
    }

    #[test]
    fn deduplicates_and_caps_facts() {
        let items = (0..40)
            .map(|_| item(MessageRole::System, "error: failed at src/lib.rs:42"))
            .collect::<Vec<_>>();

        let facts = ConversationFacts::extract(&items);

        assert_eq!(facts.errors.len(), 1);
        assert_eq!(facts.files.len(), 1);
    }

    #[test]
    fn renders_stable_prompt_dsl() {
        let facts = ConversationFacts {
            files: vec!["src/main.rs".to_owned()],
            commands: vec!["cargo test".to_owned()],
            ..Default::default()
        };

        let dsl = facts.to_prompt_dsl();

        assert!(dsl.contains("conversation_facts:"));
        assert!(dsl.contains("files:"));
        assert!(dsl.contains("src/main.rs"));
    }
}
