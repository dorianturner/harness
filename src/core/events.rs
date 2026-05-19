use crate::core::context::PromptSettings;
use crate::core::state::ConversationItem;
use crate::infra::access_store::AccessSettings;

#[derive(Clone, Debug)]
pub enum ToolRequest {
    RunCommand { command: String },
    WriteFile { path: String, content: String },
    ApplyPatch { patch: String },
}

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
    ConversationCompactRequested,
    ConversationCompacted {
        compacted_turns: usize,
        remaining_turns: usize,
    },
    ConversationPersistenceFailed {
        error: String,
    },
    UsageUpdated {
        input_tokens: usize,
        output_tokens: usize,
    },
    RequestEstimated {
        input_tokens: usize,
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
    AccessSettingsUpdated {
        settings: AccessSettings,
    },
    AccessSettingsFailed {
        error: String,
    },
    ToolApprovalRequested {
        id: u64,
        request: ToolRequest,
        reason: String,
    },
    ToolApproved {
        id: u64,
        request: ToolRequest,
    },
    ToolDenied {
        id: u64,
        request: ToolRequest,
    },
    ToolInterruptRequested,
    ToolRunStarted {
        command: String,
    },
    ToolRunFinished {
        command: String,
        environment: String,
        exit_code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    ToolRunFailed {
        command: String,
        error: String,
    },
    ToolRunInterrupted,
    ToolWriteStarted {
        path: String,
    },
    ToolWriteFinished {
        path: String,
        bytes: usize,
    },
    ToolWriteFailed {
        path: String,
        error: String,
    },
    ToolPatchStarted,
    ToolPatchFinished {
        changed_files: usize,
    },
    ToolPatchFailed {
        error: String,
    },
    QuitRequested,
}
