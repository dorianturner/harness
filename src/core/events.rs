use crate::core::context::PromptSettings;
use crate::core::state::ConversationItem;

#[derive(Clone)]
pub enum Event {
    UserPromptSubmitted {
        text: String,
    },
    ModelStreamStarted,
    ModelTokenReceived {
        token: String,
    },
    ModelStreamFinished,
    ModelStreamFailed {
        error: String,
    },
    ModelStreamInterrupted,
    StreamInterruptRequested,
    ConversationCleared,
    ConversationLoaded {
        name: String,
        items: Vec<ConversationItem>,
    },
    ConversationSaved {
        name: String,
    },
    ConversationDeleted {
        name: String,
    },
    ConversationPersistenceFailed {
        error: String,
    },
    UsageUpdated {
        input_tokens: usize,
        output_tokens: usize,
    },
    ProviderConfigureRequested {
        provider_id: String,
        api_key: Option<String>,
        model: Option<String>,
    },
    ProviderConfigured {
        provider_id: String,
        model: Option<String>,
    },
    ProviderConfigurationFailed {
        error: String,
    },
    CommandFailed {
        error: String,
    },
    PromptSettingsUpdated {
        settings: PromptSettings,
    },
    PromptSettingsFailed {
        error: String,
    },
    ToolRunRequested {
        command: String,
    },
    ToolInterruptRequested,
    ToolRunStarted {
        command: String,
    },
    ToolRunFinished {
        command: String,
        exit_code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    ToolRunFailed {
        command: String,
        error: String,
    },
    ToolRunInterrupted,
    QuitRequested,
}
