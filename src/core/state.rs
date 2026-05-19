use crate::core::context::{ContextReport, PromptSettings};
use crate::core::events::{Event, ToolRequest};
use crate::core::facts::ConversationFacts;
use crate::core::model::MessageRole;
use crate::infra::access_store::{AccessSettings, load_access_settings};
use crate::infra::prompt_store::load_prompt_settings;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct ConversationItem {
    pub role: MessageRole,
    pub content: String,
}

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct ConversationUsageStats {
    pub request_count: usize,
    pub input_tokens: usize,
    pub output_tokens: usize,
    pub total_cost_usd: f64,
    pub last_input_tokens: usize,
    pub last_output_tokens: usize,
    pub last_request_cost_usd: f64,
    pub estimated_next_input_tokens: usize,
    pub estimated_next_input_cost_usd: f64,
    pub provider_id: String,
    pub provider_model: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct AppState {
    pub conversation: Vec<ConversationItem>,
    pub conversation_facts: ConversationFacts,
    pub current_response: String,
    pub is_streaming: bool,
    pub input_tokens: usize,
    pub output_tokens: usize,
    pub total_input_tokens: usize,
    pub total_output_tokens: usize,
    pub estimated_next_input_tokens: usize,
    pub estimated_next_input_chars: usize,
    pub max_context_chars: usize,
    pub last_context_report: Option<ContextReport>,
    pub total_cost_usd: f64,
    pub last_request_cost_usd: f64,
    pub estimated_next_input_cost_usd: f64,
    pub request_count: usize,
    pub usage_stats_available: bool,
    pub provider_id: String,
    pub provider_model: Option<String>,
    pub prompt_settings: PromptSettings,
    pub access_settings: AccessSettings,
    pub status_message: Option<String>,
    pub agent_phase: Option<String>,
    pub agent_iterations: usize,
    pub is_tool_running: bool,
    pub should_quit: bool,
}

impl AppState {
    pub fn new(provider_id: String, provider_model: Option<String>) -> Self {
        let prompt_settings = load_prompt_settings().unwrap_or_default();
        let max_context_chars = prompt_settings.effective_max_context_chars();
        Self {
            provider_id,
            provider_model,
            prompt_settings,
            access_settings: load_access_settings().unwrap_or_default(),
            usage_stats_available: true,
            max_context_chars,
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
                self.refresh_conversation_facts();
            }
            Event::InternalPromptSubmitted { .. } => {}
            Event::AgentStatusUpdated { phase, iterations } => {
                self.agent_phase = phase.clone();
                self.agent_iterations = *iterations;
                self.status_message = match phase {
                    Some(phase) => Some(format!("agent: {phase} iteration {iterations}")),
                    None => Some("agent idle".to_owned()),
                };
            }
            Event::ModelStreamStarted => {
                self.current_response.clear();
                self.is_streaming = true;
            }
            Event::ModelTokenReceived { token } => {
                self.current_response.push_str(token);
            }
            Event::ModelStreamFinished { .. } => {
                if !self.current_response.is_empty() {
                    self.conversation.push(ConversationItem {
                        role: MessageRole::Assistant,
                        content: self.current_response.clone(),
                    });
                }
                self.current_response.clear();
                self.is_streaming = false;
                self.refresh_conversation_facts();
            }
            Event::ModelStreamFailed { error } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::Assistant,
                    content: format!("Model stream failed: {error}"),
                });
                self.current_response.clear();
                self.is_streaming = false;
                self.refresh_conversation_facts();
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
                self.refresh_conversation_facts();
            }
            Event::ConversationCleared => {
                self.conversation.clear();
                self.conversation_facts = ConversationFacts::default();
                self.current_response.clear();
                self.reset_usage_stats();
                self.agent_phase = None;
                self.agent_iterations = 0;
                self.is_streaming = false;
                self.is_tool_running = false;
                self.status_message = Some("conversation cleared".to_owned());
            }
            Event::ConversationLoaded {
                items,
                name,
                usage,
                usage_available,
                facts,
            } => {
                self.conversation = items.clone();
                self.conversation_facts = if facts.is_empty() {
                    ConversationFacts::extract(&self.conversation)
                } else {
                    facts.clone()
                };
                self.current_response.clear();
                self.apply_usage_stats(usage.clone(), *usage_available);
                self.agent_phase = None;
                self.agent_iterations = 0;
                self.is_streaming = false;
                self.is_tool_running = false;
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
            Event::RollbackRequested => {
                self.status_message = Some("rollback requested".to_owned());
            }
            Event::RollbackStarted { summary } => {
                self.is_tool_running = true;
                self.status_message = Some(format!("rolling back: {summary}"));
            }
            Event::RollbackFinished { summary } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::System,
                    content: format!("Rollback completed: {summary}."),
                });
                self.is_tool_running = false;
                self.refresh_conversation_facts();
                self.status_message = Some(format!("rollback complete: {summary}"));
            }
            Event::RollbackFailed { error } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::System,
                    content: format!("Rollback failed:\n\n```text\n{error}\n```"),
                });
                self.is_tool_running = false;
                self.refresh_conversation_facts();
                self.status_message = Some(format!("rollback failed: {error}"));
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
                self.request_count += 1;
                self.usage_stats_available = true;
            }
            Event::RequestEstimated {
                input_tokens,
                input_chars,
                max_context_chars,
                report,
            } => {
                let floor_tokens = self.prompt_settings.autocompact_threshold_chars.div_ceil(4);
                self.estimated_next_input_tokens = (*input_tokens).max(floor_tokens);
                self.estimated_next_input_chars = *input_chars;
                self.max_context_chars = *max_context_chars;
                self.last_context_report = Some(report.clone());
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
                self.usage_stats_available = true;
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
                self.max_context_chars = settings.effective_max_context_chars();
                self.status_message = Some(format!(
                    "options: budget {}, caveman {}, dsl {}, girlfriend {}, compact {} chars, max context {} chars",
                    settings.effective_budget_preset().as_str(),
                    if settings.caveman_mode { "on" } else { "off" },
                    if settings.dsl_mode { "on" } else { "off" },
                    if settings.girlfriend_mode {
                        "on"
                    } else {
                        "off"
                    },
                    settings.autocompact_threshold_chars,
                    settings.effective_max_context_chars()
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
                purpose: _,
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
                self.refresh_conversation_facts();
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
                self.refresh_conversation_facts();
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
                self.refresh_conversation_facts();
                self.status_message = Some(format!("wrote file: {path}"));
            }
            Event::ToolWriteFailed { path, error } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::System,
                    content: format!("Failed to write `{path}`:\n\n```text\n{error}\n```"),
                });
                self.is_tool_running = false;
                self.refresh_conversation_facts();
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
                self.refresh_conversation_facts();
                self.status_message = Some(format!("patch applied: {changed_files} files"));
            }
            Event::ToolPatchFailed { error } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::System,
                    content: format!("Failed to apply patch:\n\n```text\n{error}\n```"),
                });
                self.is_tool_running = false;
                self.refresh_conversation_facts();
                self.status_message = Some(format!("patch failed: {error}"));
            }
            Event::QuitRequested => {
                self.should_quit = true;
            }
            Event::StreamInterruptRequested => {}
        }
    }

    pub fn usage_stats(&self) -> ConversationUsageStats {
        ConversationUsageStats {
            request_count: self.request_count,
            input_tokens: self.total_input_tokens,
            output_tokens: self.total_output_tokens,
            total_cost_usd: self.total_cost_usd,
            last_input_tokens: self.input_tokens,
            last_output_tokens: self.output_tokens,
            last_request_cost_usd: self.last_request_cost_usd,
            estimated_next_input_tokens: self.estimated_next_input_tokens,
            estimated_next_input_cost_usd: self.estimated_next_input_cost_usd,
            provider_id: self.provider_id.clone(),
            provider_model: self.provider_model.clone(),
        }
    }

    fn refresh_conversation_facts(&mut self) {
        self.conversation_facts = ConversationFacts::extract(&self.conversation);
    }

    fn apply_usage_stats(&mut self, mut usage: ConversationUsageStats, available: bool) {
        if usage.provider_id.is_empty() {
            usage.provider_id = self.provider_id.clone();
            usage.provider_model = self.provider_model.clone();
        }

        self.request_count = usage.request_count;
        self.total_input_tokens = usage.input_tokens;
        self.total_output_tokens = usage.output_tokens;
        self.total_cost_usd = usage.total_cost_usd;
        self.input_tokens = usage.last_input_tokens;
        self.output_tokens = usage.last_output_tokens;
        self.last_request_cost_usd = usage.last_request_cost_usd;
        self.estimated_next_input_tokens = usage.estimated_next_input_tokens;
        self.estimated_next_input_chars = usage.estimated_next_input_tokens.saturating_mul(4);
        self.max_context_chars = self.prompt_settings.effective_max_context_chars();
        self.estimated_next_input_cost_usd = usage.estimated_next_input_cost_usd;
        self.provider_id = usage.provider_id;
        self.provider_model = usage.provider_model;
        self.usage_stats_available = available;
    }

    fn reset_usage_stats(&mut self) {
        self.input_tokens = 0;
        self.output_tokens = 0;
        self.total_input_tokens = 0;
        self.total_output_tokens = 0;
        self.estimated_next_input_tokens = 0;
        self.estimated_next_input_chars = 0;
        self.max_context_chars = self.prompt_settings.effective_max_context_chars();
        self.last_context_report = None;
        self.total_cost_usd = 0.0;
        self.last_request_cost_usd = 0.0;
        self.estimated_next_input_cost_usd = 0.0;
        self.request_count = 0;
        self.usage_stats_available = true;
    }
}

fn tool_request_label(request: &ToolRequest) -> String {
    match request {
        ToolRequest::RunCommand { command, purpose } => {
            format!("run `{command}` ({})", purpose.as_str())
        }
        ToolRequest::WriteFile { path, .. } => format!("write `{path}`"),
        ToolRequest::ApplyPatch { .. } => "apply patch".to_owned(),
        ToolRequest::RollbackLastChange { summary } => format!("rollback `{summary}`"),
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
        assert_eq!(state.request_count, 1);
        assert!((state.last_request_cost_usd - 0.45).abs() < f64::EPSILON);
    }

    #[test]
    fn conversation_clear_resets_usage_stats() {
        let mut state = AppState::new("openai".to_owned(), Some("gpt-5.4-nano".to_owned()));
        state.handle_event(&Event::UsageUpdated {
            input_tokens: 1_000,
            output_tokens: 2_000,
        });
        state.handle_event(&Event::RequestEstimated {
            input_tokens: 500,
            input_chars: 2_000,
            max_context_chars: 16_000,
            report: Default::default(),
        });

        state.handle_event(&Event::ConversationCleared);

        assert_eq!(state.input_tokens, 0);
        assert_eq!(state.output_tokens, 0);
        assert_eq!(state.total_input_tokens, 0);
        assert_eq!(state.total_output_tokens, 0);
        assert_eq!(state.request_count, 0);
        assert_eq!(state.total_cost_usd, 0.0);
        assert_eq!(state.estimated_next_input_tokens, 0);
    }

    #[test]
    fn conversation_loaded_restores_usage_stats() {
        let mut state = AppState::new("mock".to_owned(), Some("mock-standard".to_owned()));
        let usage = ConversationUsageStats {
            request_count: 3,
            input_tokens: 100,
            output_tokens: 200,
            total_cost_usd: 0.42,
            last_input_tokens: 10,
            last_output_tokens: 20,
            last_request_cost_usd: 0.04,
            estimated_next_input_tokens: 300,
            estimated_next_input_cost_usd: 0.01,
            provider_id: "openai".to_owned(),
            provider_model: Some("gpt-5.4-nano".to_owned()),
        };

        state.handle_event(&Event::ConversationLoaded {
            name: "saved".to_owned(),
            items: Vec::new(),
            usage,
            usage_available: true,
            facts: Default::default(),
        });

        assert_eq!(state.request_count, 3);
        assert_eq!(state.total_input_tokens, 100);
        assert_eq!(state.total_output_tokens, 200);
        assert_eq!(state.input_tokens, 10);
        assert_eq!(state.output_tokens, 20);
        assert_eq!(state.provider_id, "openai");
        assert!(state.usage_stats_available);
    }

    #[test]
    fn request_estimate_is_floored_by_autocompact_threshold() {
        let mut state = AppState::new("openai".to_owned(), Some("gpt-5.4-nano".to_owned()));
        state.prompt_settings.autocompact_threshold_chars = 24_000;
        state.handle_event(&Event::RequestEstimated {
            input_tokens: 10,
            input_chars: 40,
            max_context_chars: 16_000,
            report: Default::default(),
        });

        assert_eq!(state.estimated_next_input_tokens, 6_000);
        assert_eq!(state.estimated_next_input_chars, 40);
        assert_eq!(state.max_context_chars, 16_000);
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

    #[test]
    fn agent_status_updates_phase_and_status_message() {
        let mut state = AppState::new("mock".to_owned(), Some("mock-standard".to_owned()));
        state.handle_event(&Event::AgentStatusUpdated {
            phase: Some("test/evaluate".to_owned()),
            iterations: 2,
        });

        assert_eq!(state.agent_phase.as_deref(), Some("test/evaluate"));
        assert_eq!(state.agent_iterations, 2);
        assert_eq!(
            state.status_message.as_deref(),
            Some("agent: test/evaluate iteration 2")
        );
    }
}
