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
            Event::ConversationPersistenceFailed { error } => {
                self.status_message = Some(format!("conversation persistence error: {error}"));
            }
            Event::UsageUpdated {
                input_tokens,
                output_tokens,
            } => {
                self.input_tokens = *input_tokens;
                self.output_tokens = *output_tokens;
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
                    "options: caveman {}, dsl {}, girlfriend {}",
                    if settings.caveman_mode { "on" } else { "off" },
                    if settings.dsl_mode { "on" } else { "off" },
                    if settings.girlfriend_mode {
                        "on"
                    } else {
                        "off"
                    }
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
                self.status_message = Some(format!("running in nix shell: {command}"));
            }
            Event::ToolInterruptRequested => {}
            Event::ToolRunFinished {
                command,
                exit_code,
                stdout,
                stderr,
            } => {
                self.conversation.push(ConversationItem {
                    role: MessageRole::System,
                    content: format_tool_result(command, *exit_code, stdout, stderr),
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
    }
}

fn format_tool_result(command: &str, exit_code: Option<i32>, stdout: &str, stderr: &str) -> String {
    let exit = exit_code
        .map(|code| code.to_string())
        .unwrap_or_else(|| "unknown".to_owned());

    format!(
        "Command finished in nix develop.\n\nCommand: `{command}`\nExit: `{exit}`\n\nstdout:\n```text\n{stdout}\n```\n\nstderr:\n```text\n{stderr}\n```"
    )
}
