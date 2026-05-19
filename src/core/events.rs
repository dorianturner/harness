use crate::core::context::{ContextReport, PromptSettings};
use crate::core::facts::ConversationFacts;
use crate::core::state::{ConversationItem, ConversationUsageStats};
use crate::infra::access_store::AccessSettings;

#[derive(Clone, Debug)]
pub enum ToolRequest {
    RunCommand {
        command: String,
        purpose: CommandPurpose,
    },
    WriteFile {
        path: String,
        content: String,
    },
    ApplyPatch {
        patch: String,
    },
    RollbackLastChange {
        summary: String,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandPurpose {
    Test,
    Evaluate,
    Build,
    Inspect,
    #[default]
    Other,
}

impl CommandPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Test => "test",
            Self::Evaluate => "evaluate",
            Self::Build => "build",
            Self::Inspect => "inspect",
            Self::Other => "other",
        }
    }

    pub fn is_evaluation(self) -> bool {
        matches!(self, Self::Test | Self::Evaluate)
    }
}

#[derive(Clone)]
pub enum Event {
    UserPromptSubmitted {
        text: String,
    },
    InternalPromptSubmitted {
        text: String,
    },
    AgentStatusUpdated {
        phase: Option<String>,
        iterations: usize,
    },
    ModelStreamStarted,
    ModelTokenReceived {
        token: String,
    },
    ModelStreamFinished {
        tool_request_count: usize,
    },
    ModelStreamFailed {
        error: String,
    },
    ModelStreamInterrupted,
    StreamInterruptRequested,
    ConversationCleared,
    ConversationLoaded {
        name: String,
        items: Vec<ConversationItem>,
        usage: ConversationUsageStats,
        usage_available: bool,
        facts: ConversationFacts,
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
    RollbackRequested,
    RollbackStarted {
        summary: String,
    },
    RollbackFinished {
        summary: String,
    },
    RollbackFailed {
        error: String,
    },
    UsageUpdated {
        input_tokens: usize,
        output_tokens: usize,
    },
    RequestEstimated {
        input_tokens: usize,
        input_chars: usize,
        max_context_chars: usize,
        report: ContextReport,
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
        purpose: CommandPurpose,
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
