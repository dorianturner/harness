use crate::core::context::PromptSettings;
use crate::core::events::{Event, ToolRequest};
use crate::core::model::MessageRole;
use crate::infra::access_store::{AccessSettings, load_access_settings};
use crate::infra::prompt_store::load_prompt_settings;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct ConversationItem {
    pub role: MessageRole,
    pub content: String,
}

#[derive(Clone, Debug, Default)]
pub struct AppState {
    pub conversation: Vec<ConversationItem>,
    pub current_response: String,
    pub is_streaming: bool,
    pub input_tokens: usize,
    pub output_tokens: usize,
    pub total_input_tokens: usize,
    pub total_output_tokens: usize,
    pub estimated_next_input_tokens: usize,
    pub total_cost_usd: f64,
    pub last_request_cost_usd: f64,
    pub estimated_next_input_cost_usd: f64,
    pub provider_id: String,
    pub provider_model: Option<String>,
    pub prompt_settings: PromptSettings,
    pub access_settings: AccessSettings,
    pub status_message: Option<String>,
    pub is_tool_running: bool,
    pub should_quit: bool,
}

impl AppState {
    pub fn new(provider_id: String, provider_model: Option<String>) -> Self {
        Self {
            provider_id,
            provider_model,
            prompt_settings: load_prompt_settings().unwrap_or_default(),
            access_settings: load_access_settings().unwrap_or_default(),
            ..Self::default()
        }
    }

    pub fn handle_event(&mut self, event: &Event) {
        match event {
            Event::UserPromptSubmitted { text } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::User,
                    content: text.clone(),
                });
            }
            Event::ModelStreamStarted => {
                self.current_response.clear();
                self.is_streaming = true;
            }
            Event::ModelTokenReceived { token } => {
                self.current_response.push_str(token);
            }
            Event::ModelStreamFinished => {
                if !self.current_response.is_empty() {
                    self.conversation.push(ConversationItem {
                        role: MessageRole::Assistant,
                        content: self.current_response.clone(),
                    });
                }
                self.current_response.clear();
                self.is_streaming = false;
            }
            Event::ModelStreamFailed { error } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::Assistant,
                    content: format!("Model stream failed: {error}"),
                });
                self.current_response.clear();
                self.is_streaming = false;
            }
            Event::ModelStreamInterrupted => {
                if !self.current_response.is_empty() {
                    self.conversation.push(ConversationItem {
                        role: MessageRole::Assistant,
                        content: self.current_response.clone(),
                    });
                }
                self.current_response.clear();
                self.is_streaming = false;
                self.status_message = Some("stream interrupted".to_owned());
            }
            Event::ConversationCleared => {
                self.conversation.clear();
                self.current_response.clear();
                self.input_tokens = 0;
                self.output_tokens = 0;
                self.status_message = Some("conversation cleared".to_owned());
            }
            Event::ConversationLoaded { items, name } => {
                self.conversation = items.clone();
                self.current_response.clear();
                self.input_tokens = 0;
                self.output_tokens = 0;
                self.status_message = Some(format!("loaded conversation: {name}"));
            }
            Event::ConversationSaved { name } => {
                self.status_message = Some(format!("saved conversation: {name}"));
            }
            Event::ConversationDeleted { name } => {
                self.status_message = Some(format!("deleted conversation: {name}"));
            }
            Event::ConversationCompactRequested => {
                self.status_message = Some("compacting conversation context".to_owned());
            }
            Event::ConversationCompacted {
                compacted_turns,
                remaining_turns,
            } => {
                self.status_message = Some(format!(
                    "compacted conversation: {compacted_turns} turns folded, {remaining_turns} recent turns kept"
                ));
            }
            Event::ConversationPersistenceFailed { error } => {
                self.status_message = Some(format!("conversation persistence error: {error}"));
            }
            Event::UsageUpdated {
                input_tokens,
                output_tokens,
            } => {
                self.input_tokens = *input_tokens;
                self.output_tokens = *output_tokens;
                self.total_input_tokens += *input_tokens;
                self.total_output_tokens += *output_tokens;
                self.last_request_cost_usd = estimate_cost_usd(
                    &self.provider_id,
                    self.provider_model.as_deref(),
                    *input_tokens,
                    *output_tokens,
                );
                self.total_cost_usd += self.last_request_cost_usd;
            }
            Event::RequestEstimated { input_tokens } => {
                let floor_tokens = self.prompt_settings.autocompact_threshold_chars.div_ceil(4);
                self.estimated_next_input_tokens = (*input_tokens).max(floor_tokens);
                self.estimated_next_input_cost_usd = estimate_cost_usd(
                    &self.provider_id,
                    self.provider_model.as_deref(),
                    self.estimated_next_input_tokens,
                    0,
                );
            }
            Event::ProviderConfigureRequested { provider_id, .. } => {
                self.status_message = Some(format!("configuring provider: {provider_id}"));
            }
            Event::ProviderConfigured { provider_id, model } => {
                self.provider_id = provider_id.clone();
                self.provider_model = model.clone();
                self.status_message = Some(match model {
                    Some(model) => format!("provider set to {provider_id} ({model})"),
                    None => format!("provider set to {provider_id}"),
                });
            }
            Event::ProviderConfigurationFailed { error } => {
                self.status_message = Some(format!("provider error: {error}"));
            }
            Event::CommandFailed { error } => {
                self.status_message = Some(format!("command error: {error}"));
            }
            Event::PromptSettingsUpdated { settings } => {
                self.prompt_settings = settings.clone();
                self.status_message = Some(format!(
                    "options: caveman {}, dsl {}, girlfriend {}, compact {} chars",
                    if settings.caveman_mode { "on" } else { "off" },
                    if settings.dsl_mode { "on" } else { "off" },
                    if settings.girlfriend_mode {
                        "on"
                    } else {
                        "off"
                    },
                    settings.autocompact_threshold_chars
                ));
            }
            Event::PromptSettingsFailed { error } => {
                self.status_message = Some(format!("prompt settings error: {error}"));
            }
            Event::AccessSettingsUpdated { settings } => {
                self.access_settings = settings.clone();
                self.status_message = Some(format!(
                    "access: run {}, write {}",
                    if settings.require_command_confirmation {
                        "required"
                    } else {
                        "disabled"
                    },
                    if settings.require_file_write_confirmation {
                        "required"
                    } else {
                        "disabled"
                    }
                ));
            }
            Event::AccessSettingsFailed { error } => {
                self.status_message = Some(format!("access settings error: {error}"));
            }
            Event::ToolApprovalRequested { id, request, .. } => {
                self.status_message = Some(format!(
                    "approval #{id} needed: {}",
                    tool_request_label(request)
                ));
            }
            Event::ToolDenied { id, request } => {
                self.status_message =
                    Some(format!("denied #{id}: {}", tool_request_label(request)));
            }
            Event::ToolApproved { id, request } => {
                self.status_message =
                    Some(format!("approved #{id}: {}", tool_request_label(request)));
            }
            Event::ToolRunStarted { command } => {
                self.is_tool_running = true;
                self.status_message = Some(format!("running command: {command}"));
            }
            Event::ToolInterruptRequested => {}
            Event::ToolRunFinished {
                command,
                environment,
                exit_code,
                stdout,
                stderr,
            } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::System,
                    content: format_tool_result(command, environment, *exit_code, stdout, stderr),
                });
                self.is_tool_running = false;
                self.status_message = Some(format!(
                    "tool finished with exit {}",
                    exit_code
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "unknown".to_owned())
                ));
            }
            Event::ToolRunFailed { command, error } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::System,
                    content: format!(
                        "Tool failed while running `{command}`:\n\n```text\n{error}\n```"
                    ),
                });
                self.is_tool_running = false;
                self.status_message = Some(format!("tool failed: {error}"));
            }
            Event::ToolRunInterrupted => {
                self.is_tool_running = false;
                self.status_message = Some("tool interrupted".to_owned());
            }
            Event::ToolWriteStarted { path } => {
                self.is_tool_running = true;
                self.status_message = Some(format!("writing file: {path}"));
            }
            Event::ToolWriteFinished { path, bytes } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::System,
                    content: format!("Wrote `{path}` ({bytes} bytes)."),
                });
                self.is_tool_running = false;
                self.status_message = Some(format!("wrote file: {path}"));
            }
            Event::ToolWriteFailed { path, error } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::System,
                    content: format!("Failed to write `{path}`:\n\n```text\n{error}\n```"),
                });
                self.is_tool_running = false;
                self.status_message = Some(format!("write failed: {error}"));
            }
            Event::ToolPatchStarted => {
                self.is_tool_running = true;
                self.status_message = Some("applying patch".to_owned());
            }
            Event::ToolPatchFinished { changed_files } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::System,
                    content: format!("Applied patch ({changed_files} changed files)."),
                });
                self.is_tool_running = false;
                self.status_message = Some(format!("patch applied: {changed_files} files"));
            }
            Event::ToolPatchFailed { error } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::System,
                    content: format!("Failed to apply patch:\n\n```text\n{error}\n```"),
                });
                self.is_tool_running = false;
                self.status_message = Some(format!("patch failed: {error}"));
            }
            Event::QuitRequested => {
                self.should_quit = true;
            }
            Event::StreamInterruptRequested => {}
        }
    }
}

fn tool_request_label(request: &ToolRequest) -> String {
    match request {
        ToolRequest::RunCommand { command } => format!("run `{command}`"),
        ToolRequest::WriteFile { path, .. } => format!("write `{path}`"),
        ToolRequest::ApplyPatch { .. } => "apply patch".to_owned(),
    }
}

fn estimate_cost_usd(
    provider_id: &str,
    model: Option<&str>,
    input_tokens: usize,
    output_tokens: usize,
) -> f64 {
    let Some((input_per_million, output_per_million)) = token_prices_usd(provider_id, model) else {
        return 0.0;
    };

    (input_tokens as f64 / 1_000_000.0 * input_per_million)
        + (output_tokens as f64 / 1_000_000.0 * output_per_million)
}

fn token_prices_usd(provider_id: &str, model: Option<&str>) -> Option<(f64, f64)> {
    if provider_id != "openai" {
        return None;
    }

    let model = model.unwrap_or_default();
    if model.contains("nano") {
        Some((0.05, 0.40))
    } else if model.contains("mini") {
        Some((0.25, 2.00))
    } else if model.contains("gpt-5") {
        Some((1.25, 10.00))
    } else {
        None
    }
}

fn format_tool_result(
    command: &str,
    environment: &str,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> String {
    let exit = exit_code
        .map(|code| code.to_string())
        .unwrap_or_else(|| "unknown".to_owned());

    format!(
        "Command finished in {environment}.\n\nCommand: `{command}`\nExit: `{exit}`\n\nstdout:\n```text\n{stdout}\n```\n\nstderr:\n```text\n{stderr}\n```"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_updates_total_tokens_and_cost() {
        let mut state = AppState::new("openai".to_owned(), Some("gpt-5.4-nano".to_owned()));
        state.handle_event(&Event::UsageUpdated {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
        });

        assert_eq!(state.input_tokens, 1_000_000);
        assert_eq!(state.output_tokens, 1_000_000);
        assert_eq!(state.total_input_tokens, 1_000_000);
        assert_eq!(state.total_output_tokens, 1_000_000);
        assert!((state.last_request_cost_usd - 0.45).abs() < f64::EPSILON);
    }

    #[test]
    fn request_estimate_is_floored_by_autocompact_threshold() {
        let mut state = AppState::new("openai".to_owned(), Some("gpt-5.4-nano".to_owned()));
        state.prompt_settings.autocompact_threshold_chars = 24_000;
        state.handle_event(&Event::RequestEstimated { input_tokens: 10 });

        assert_eq!(state.estimated_next_input_tokens, 6_000);
        assert!(state.estimated_next_input_cost_usd > 0.0);
    }

    #[test]
    fn conversation_compacted_updates_status_message() {
        let mut state = AppState::new("mock".to_owned(), Some("mock-standard".to_owned()));
        state.handle_event(&Event::ConversationCompacted {
            compacted_turns: 12,
            remaining_turns: 4,
        });

        assert_eq!(
            state.status_message.as_deref(),
            Some("compacted conversation: 12 turns folded, 4 recent turns kept")
        );
    }
}
