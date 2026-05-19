use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use futures::StreamExt;
use serde::Deserialize;
use tokio::task::JoinHandle;

use crate::core::context::ContextEngine;
use crate::core::events::{Event, ToolRequest};
use crate::core::model::{ModelEvent, ModelProvider};
use crate::core::project::ProjectContext;
use crate::core::state::ConversationItem;
use crate::infra::access_store::load_access_settings;
use crate::infra::event_bus::EventBus;
use crate::infra::prompt_store::load_prompt_settings;
use crate::infra::provider_store::save_provider_settings;
use crate::providers::catalog::{ProviderSettings, build_provider};
use crate::tools::file_write::write_file;
use crate::tools::nix_shell::{CommandEnvironment, NixShellRunner};
use crate::tools::patch_apply::apply_patch;

static NEXT_TOOL_ID: AtomicU64 = AtomicU64::new(1);

pub async fn run(bus: EventBus, provider: Arc<dyn ModelProvider>) {
    let mut events = bus.subscribe();
    let mut provider = provider;
    let mut active_stream: Option<JoinHandle<()>> = None;
    let mut active_tool: Option<JoinHandle<()>> = None;
    let mut recent_history: Vec<ConversationItem> = Vec::new();
    let mut compacted_context = String::new();
    let mut current_assistant_response = String::new();
    let mut active_goal: Option<String> = None;
    let mut goal_iterations = 0usize;

    while let Ok(event) = events.recv().await {
        match event {
            Event::UserPromptSubmitted { text } => {
                if active_stream
                    .as_ref()
                    .is_some_and(|task| !task.is_finished())
                {
                    continue;
                }

                let request_history = recent_history.clone();
                let request_compacted_context = compacted_context.clone();
                if is_goal_prompt(&text) {
                    active_goal = Some(text.clone());
                    goal_iterations = 0;
                }
                recent_history.push(ConversationItem {
                    role: crate::core::model::MessageRole::User,
                    content: text.clone(),
                });
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                current_assistant_response.clear();

                let bus = bus.clone();
                let provider = provider.clone();
                active_stream = Some(tokio::spawn(async move {
                    handle_prompt(
                        &bus,
                        provider,
                        text,
                        request_compacted_context,
                        request_history,
                    )
                    .await;
                }));
            }
            Event::ModelTokenReceived { token } => {
                current_assistant_response.push_str(&token);
            }
            Event::ModelStreamFinished => {
                if !current_assistant_response.is_empty() {
                    if goal_is_done(&current_assistant_response) {
                        active_goal = None;
                        goal_iterations = 0;
                    }
                    recent_history.push(ConversationItem {
                        role: crate::core::model::MessageRole::Assistant,
                        content: std::mem::take(&mut current_assistant_response),
                    });
                    compact_history_if_needed(&mut compacted_context, &mut recent_history);
                }
            }
            Event::ModelStreamFailed { error } => {
                recent_history.push(ConversationItem {
                    role: crate::core::model::MessageRole::Assistant,
                    content: format!("Model stream failed: {error}"),
                });
                current_assistant_response.clear();
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
            }
            Event::ModelStreamInterrupted => {
                if !current_assistant_response.is_empty() {
                    recent_history.push(ConversationItem {
                        role: crate::core::model::MessageRole::Assistant,
                        content: std::mem::take(&mut current_assistant_response),
                    });
                    compact_history_if_needed(&mut compacted_context, &mut recent_history);
                }
            }
            Event::ConversationCleared => {
                recent_history.clear();
                compacted_context.clear();
                current_assistant_response.clear();
            }
            Event::ConversationLoaded { items, .. } => {
                recent_history = items.clone();
                compacted_context.clear();
                current_assistant_response.clear();
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
            }
            Event::ConversationCompactRequested => {
                let result = compact_history_now(&mut compacted_context, &mut recent_history);
                bus.send(Event::ConversationCompacted {
                    compacted_turns: result.compacted_turns,
                    remaining_turns: result.remaining_turns,
                });
            }
            Event::StreamInterruptRequested => {
                if let Some(task) = active_stream.take() {
                    task.abort();
                    bus.send(Event::ModelStreamInterrupted);
                }
            }
            Event::ProviderConfigureRequested {
                provider_id,
                api_key,
                model,
            } => {
                let settings = ProviderSettings {
                    provider_id,
                    api_key,
                    model,
                };

                match build_provider(settings.clone()) {
                    Ok(built) => {
                        provider = built.provider;

                        let saved_settings = ProviderSettings {
                            provider_id: built.provider_id.clone(),
                            api_key: settings.api_key,
                            model: built.model.clone(),
                        };

                        if let Err(error) = save_provider_settings(&saved_settings) {
                            bus.send(Event::ProviderConfigurationFailed {
                                error: format!(
                                    "provider configured, but could not save it: {error}"
                                ),
                            });
                        }

                        bus.send(Event::ProviderConfigured {
                            provider_id: built.provider_id,
                            model: built.model,
                        });
                    }
                    Err(error) => {
                        bus.send(Event::ProviderConfigurationFailed {
                            error: error.to_string(),
                        });
                    }
                }
            }
            Event::ToolApproved { request, .. } => {
                if active_tool.as_ref().is_some_and(|task| !task.is_finished()) {
                    bus.send(tool_busy_event(request));
                    continue;
                }

                let environment =
                    command_environment_for_request(&request, &compacted_context, &recent_history);
                let bus = bus.clone();
                active_tool = Some(tokio::spawn(async move {
                    handle_tool_request(&bus, request, environment).await;
                }));
            }
            Event::ToolInterruptRequested => {
                if let Some(task) = active_tool.take() {
                    task.abort();
                    bus.send(Event::ToolRunInterrupted);
                }
            }
            Event::ToolRunFinished {
                command,
                environment: _,
                exit_code,
                stdout,
                stderr,
            } => {
                recent_history.push(system_history_item(format_tool_history(
                    &command, exit_code, &stdout, &stderr,
                )));
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                continue_goal_if_needed(&bus, &active_goal, &mut goal_iterations);
            }
            Event::ToolRunFailed { command, error } => {
                recent_history.push(system_history_item(format!(
                    "Command failed: `{command}`\nerror: {error}"
                )));
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                continue_goal_if_needed(&bus, &active_goal, &mut goal_iterations);
            }
            Event::ToolWriteFinished { path, bytes } => {
                recent_history.push(system_history_item(format!(
                    "File write completed: `{path}` ({bytes} bytes)."
                )));
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                continue_goal_if_needed(&bus, &active_goal, &mut goal_iterations);
            }
            Event::ToolWriteFailed { path, error } => {
                recent_history.push(system_history_item(format!(
                    "File write failed: `{path}`\nerror: {error}"
                )));
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                continue_goal_if_needed(&bus, &active_goal, &mut goal_iterations);
            }
            Event::ToolPatchFinished { changed_files } => {
                recent_history.push(system_history_item(format!(
                    "Patch applied successfully. Changed files: {changed_files}."
                )));
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                continue_goal_if_needed(&bus, &active_goal, &mut goal_iterations);
            }
            Event::ToolPatchFailed { error } => {
                recent_history.push(system_history_item(format!(
                    "Patch application failed.\nerror: {error}"
                )));
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                continue_goal_if_needed(&bus, &active_goal, &mut goal_iterations);
            }
            Event::QuitRequested => {
                if let Some(task) = active_stream.take() {
                    task.abort();
                }
                if let Some(task) = active_tool.take() {
                    task.abort();
                }
                break;
            }
            _ => {}
        }

        if active_stream
            .as_ref()
            .is_some_and(|task| task.is_finished())
        {
            active_stream = None;
        }

        if active_tool.as_ref().is_some_and(|task| task.is_finished()) {
            active_tool = None;
        }
    }
}

fn is_goal_prompt(text: &str) -> bool {
    text.trim_start().starts_with("GOAL:")
}

fn goal_is_done(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("goal_status: complete") || text.contains("goal_status: blocked")
}

fn continue_goal_if_needed(bus: &EventBus, active_goal: &Option<String>, iterations: &mut usize) {
    let Some(goal) = active_goal else {
        return;
    };

    const MAX_GOAL_ITERATIONS: usize = 8;
    if *iterations >= MAX_GOAL_ITERATIONS {
        bus.send(Event::CommandFailed {
            error: "goal loop stopped after 8 tool iterations".to_owned(),
        });
        return;
    }

    *iterations += 1;
    bus.send(Event::UserPromptSubmitted {
        text: format!(
            "{goal}\n\nTool output is now available in the conversation. Continue the plan -> attempt -> evaluate loop. If complete, say `goal_status: complete`."
        ),
    });
}

async fn handle_prompt(
    bus: &EventBus,
    provider: Arc<dyn ModelProvider>,
    text: String,
    compacted_context: String,
    recent_history: Vec<ConversationItem>,
) {
    let request =
        match ContextEngine::default().build_request(text, &compacted_context, &recent_history) {
            Ok(request) => request,
            Err(error) => {
                bus.send(Event::ModelStreamFailed {
                    error: error.to_string(),
                });
                return;
            }
        };

    bus.send(Event::RequestEstimated {
        input_tokens: estimate_request_tokens(&request),
    });
    bus.send(Event::ModelStreamStarted);

    let mut stream = provider.stream(request);
    let mut assistant_response = String::new();

    while let Some(event) = stream.next().await {
        match event {
            Ok(ModelEvent::Token(token)) => {
                assistant_response.push_str(&token);
                bus.send(Event::ModelTokenReceived { token });
            }
            Ok(ModelEvent::Usage {
                input_tokens,
                output_tokens,
            }) => {
                bus.send(Event::UsageUpdated {
                    input_tokens,
                    output_tokens,
                });
            }
            Ok(ModelEvent::Finished) => {
                bus.send(Event::ModelStreamFinished);
                request_tools_from_response(bus, &assistant_response);
                return;
            }
            Err(error) => {
                bus.send(Event::ModelStreamFailed {
                    error: error.to_string(),
                });
                return;
            }
        }
    }

    bus.send(Event::ModelStreamFinished);
    request_tools_from_response(bus, &assistant_response);
}

fn estimate_request_tokens(request: &crate::core::model::ModelRequest) -> usize {
    request
        .messages
        .iter()
        .map(|message| estimate_tokens(&message.content) + 4)
        .sum()
}

fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4).max(1)
}

fn compact_history_if_needed(
    compacted_context: &mut String,
    recent_history: &mut Vec<ConversationItem>,
) {
    let threshold = load_prompt_settings()
        .map(|settings| settings.autocompact_threshold_chars)
        .unwrap_or_else(|_| {
            crate::core::context::PromptSettings::default().autocompact_threshold_chars
        });

    if threshold == 0 {
        return;
    }

    while estimated_context_chars(compacted_context, recent_history) > threshold
        && recent_history.len() > 6
    {
        compact_history_now(compacted_context, recent_history);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CompactResult {
    compacted_turns: usize,
    remaining_turns: usize,
}

fn compact_history_now(
    compacted_context: &mut String,
    recent_history: &mut Vec<ConversationItem>,
) -> CompactResult {
    const RECENT_TAIL_TURNS: usize = 4;

    if recent_history.len() <= RECENT_TAIL_TURNS {
        return CompactResult {
            compacted_turns: 0,
            remaining_turns: recent_history.len(),
        };
    }

    let compact_count = recent_history.len() - RECENT_TAIL_TURNS;
    let older = recent_history.drain(..compact_count).collect::<Vec<_>>();
    let folded = compact_items_to_prompt_dsl(compacted_context, &older);
    *compacted_context = folded;

    CompactResult {
        compacted_turns: compact_count,
        remaining_turns: recent_history.len(),
    }
}

fn estimated_context_chars(compacted_context: &str, recent_history: &[ConversationItem]) -> usize {
    compacted_context.len()
        + recent_history
            .iter()
            .map(|item| item.content.len() + 16)
            .sum::<usize>()
}

fn compact_items_to_prompt_dsl(previous: &str, items: &[ConversationItem]) -> String {
    let mut dsl = String::from("conversation_context:\n");

    if !previous.trim().is_empty() {
        dsl.push_str("  previous_summary: |\n");
        append_indented_block(&mut dsl, previous.trim(), 4, 4_000);
    }

    dsl.push_str("  compacted_turns:\n");
    for item in items {
        dsl.push_str("    - role: ");
        dsl.push_str(match item.role {
            crate::core::model::MessageRole::System => "system",
            crate::core::model::MessageRole::User => "user",
            crate::core::model::MessageRole::Assistant => "assistant",
        });
        dsl.push_str("\n      content: |\n");
        append_indented_block(&mut dsl, item.content.trim(), 8, 1_200);
    }

    dsl.push_str("  instruction: preserve facts, decisions, file paths, commands, tool results, and open tasks from this summary.\n");
    dsl
}

fn append_indented_block(output: &mut String, text: &str, spaces: usize, max_chars: usize) {
    let indent = " ".repeat(spaces);
    let mut remaining = max_chars;

    for line in text.lines() {
        if remaining == 0 {
            output.push_str(&indent);
            output.push_str("[truncated]\n");
            return;
        }

        let line = if line.len() > remaining {
            truncate_for_history(line, remaining)
        } else {
            line.to_owned()
        };
        output.push_str(&indent);
        output.push_str(&line);
        output.push('\n');
        remaining = remaining.saturating_sub(line.len() + 1);
    }
}

fn system_history_item(content: String) -> ConversationItem {
    ConversationItem {
        role: crate::core::model::MessageRole::System,
        content,
    }
}

fn format_tool_history(
    command: &str,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> String {
    format!(
        "Command completed: `{command}`\nexit: {}\nstdout:\n{}\nstderr:\n{}",
        exit_code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "unknown".to_owned()),
        truncate_for_history(stdout, 2_000),
        truncate_for_history(stderr, 2_000)
    )
}

fn truncate_for_history(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }

    let truncated = text.chars().take(max_chars).collect::<String>();
    format!("{truncated}...\n[truncated]")
}

async fn handle_tool_request(
    bus: &EventBus,
    request: ToolRequest,
    environment: CommandEnvironment,
) {
    match request {
        ToolRequest::RunCommand { command } => {
            bus.send(Event::ToolRunStarted {
                command: command.clone(),
            });

            match NixShellRunner::default().run(&command, environment).await {
                Ok(output) => {
                    bus.send(Event::ToolRunFinished {
                        command,
                        environment: output.environment.label().to_owned(),
                        exit_code: output.exit_code,
                        stdout: output.stdout,
                        stderr: output.stderr,
                    });
                }
                Err(error) => {
                    bus.send(Event::ToolRunFailed {
                        command,
                        error: error.to_string(),
                    });
                }
            }
        }
        ToolRequest::WriteFile { path, content } => {
            bus.send(Event::ToolWriteStarted { path: path.clone() });

            match write_file(&path, &content) {
                Ok(bytes) => {
                    bus.send(Event::ToolWriteFinished { path, bytes });
                }
                Err(error) => {
                    bus.send(Event::ToolWriteFailed {
                        path,
                        error: error.to_string(),
                    });
                }
            }
        }
        ToolRequest::ApplyPatch { patch } => {
            bus.send(Event::ToolPatchStarted);

            match apply_patch(&patch) {
                Ok(changed_files) => {
                    bus.send(Event::ToolPatchFinished { changed_files });
                }
                Err(error) => {
                    bus.send(Event::ToolPatchFailed {
                        error: error.to_string(),
                    });
                }
            }
        }
    }
}

fn command_environment_for_request(
    request: &ToolRequest,
    compacted_context: &str,
    recent_history: &[ConversationItem],
) -> CommandEnvironment {
    choose_command_environment(
        request,
        ProjectContext::discover().has_flake,
        compacted_context,
        recent_history,
    )
}

fn choose_command_environment(
    request: &ToolRequest,
    project_has_flake: bool,
    compacted_context: &str,
    recent_history: &[ConversationItem],
) -> CommandEnvironment {
    match request {
        ToolRequest::RunCommand { .. }
            if project_has_flake || history_mentions_flake(compacted_context, recent_history) =>
        {
            CommandEnvironment::NixDevelop
        }
        _ => CommandEnvironment::PlainShell,
    }
}

fn history_mentions_flake(compacted_context: &str, recent_history: &[ConversationItem]) -> bool {
    compacted_context.contains("flake.nix")
        || recent_history
            .iter()
            .any(|item| item.content.contains("flake.nix"))
}

fn request_tool_approval(bus: &EventBus, request: ToolRequest) {
    let requires_confirmation = load_access_settings()
        .map(|settings| settings.requires_confirmation_for(&request))
        .unwrap_or(true);
    let id = NEXT_TOOL_ID.fetch_add(1, Ordering::Relaxed);

    if requires_confirmation {
        bus.send(Event::ToolApprovalRequested {
            id,
            reason: "tool access requires confirmation".to_owned(),
            request,
        });
    } else {
        bus.send(Event::ToolApproved { id, request });
    }
}

fn tool_busy_event(request: ToolRequest) -> Event {
    match request {
        ToolRequest::RunCommand { command } => Event::ToolRunFailed {
            command,
            error: "another tool command is already running".to_owned(),
        },
        ToolRequest::WriteFile { path, .. } => Event::ToolWriteFailed {
            path,
            error: "another tool command is already running".to_owned(),
        },
        ToolRequest::ApplyPatch { .. } => Event::ToolPatchFailed {
            error: "another tool command is already running".to_owned(),
        },
    }
}

fn request_tools_from_response(bus: &EventBus, response: &str) {
    for request in parse_tool_requests(response) {
        request_tool_approval(bus, request);
    }
}

fn parse_tool_requests(response: &str) -> Vec<ToolRequest> {
    response
        .split("```harness-tool")
        .skip(1)
        .filter_map(|block| block.split_once("```").map(|(json, _)| json.trim()))
        .filter_map(|json| serde_json::from_str::<ModelToolCall>(json).ok())
        .filter_map(ModelToolCall::into_request)
        .collect()
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ModelToolCall {
    RunCommand { command: String },
    WriteFile { path: String, content: String },
    ApplyPatch { patch: String },
}

impl ModelToolCall {
    fn into_request(self) -> Option<ToolRequest> {
        match self {
            Self::RunCommand { command } if !command.trim().is_empty() => {
                Some(ToolRequest::RunCommand { command })
            }
            Self::WriteFile { path, content } if !path.trim().is_empty() => {
                Some(ToolRequest::WriteFile { path, content })
            }
            Self::ApplyPatch { patch } if !patch.trim().is_empty() => {
                Some(ToolRequest::ApplyPatch { patch })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::MessageRole;

    fn user_item(content: &str) -> ConversationItem {
        ConversationItem {
            role: MessageRole::User,
            content: content.to_owned(),
        }
    }

    #[test]
    fn command_uses_plain_shell_without_flake_in_history() {
        let environment = choose_command_environment(
            &ToolRequest::RunCommand {
                command: "cargo test".to_owned(),
            },
            false,
            "",
            &[ConversationItem {
                role: MessageRole::User,
                content: "run the tests".to_owned(),
            }],
        );

        assert_eq!(environment, CommandEnvironment::PlainShell);
    }

    #[test]
    fn command_uses_nix_develop_when_flake_is_in_history() {
        let environment = choose_command_environment(
            &ToolRequest::RunCommand {
                command: "cargo test".to_owned(),
            },
            false,
            "",
            &[ConversationItem {
                role: MessageRole::System,
                content: "Referenced file: flake.nix".to_owned(),
            }],
        );

        assert_eq!(environment, CommandEnvironment::NixDevelop);
    }

    #[test]
    fn command_uses_nix_develop_when_project_context_has_flake() {
        let environment = choose_command_environment(
            &ToolRequest::RunCommand {
                command: "cargo test".to_owned(),
            },
            true,
            "",
            &[],
        );

        assert_eq!(environment, CommandEnvironment::NixDevelop);
    }

    #[test]
    fn parses_run_write_and_patch_tool_requests() {
        let response = r#"
```harness-tool
{"type":"run_command","command":"cargo test"}
```
```harness-tool
{"type":"write_file","path":"README.md","content":"hello"}
```
```harness-tool
{"type":"apply_patch","patch":"diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n"}
```
"#;

        let requests = parse_tool_requests(response);

        assert_eq!(requests.len(), 3);
        assert!(matches!(requests[0], ToolRequest::RunCommand { .. }));
        assert!(matches!(requests[1], ToolRequest::WriteFile { .. }));
        assert!(matches!(requests[2], ToolRequest::ApplyPatch { .. }));
    }

    #[test]
    fn goal_status_detection_handles_complete_and_blocked() {
        assert!(is_goal_prompt("GOAL:\nfix tests"));
        assert!(goal_is_done("goal_status: complete"));
        assert!(goal_is_done("goal_status: blocked"));
        assert!(!goal_is_done("evaluate: not done yet"));
    }

    #[test]
    fn compact_history_now_keeps_recent_tail() {
        let mut compacted_context = String::new();
        let mut history = (0..7)
            .map(|index| user_item(&format!("turn {index}")))
            .collect::<Vec<_>>();

        let result = compact_history_now(&mut compacted_context, &mut history);

        assert_eq!(
            result,
            CompactResult {
                compacted_turns: 3,
                remaining_turns: 4,
            }
        );
        assert!(compacted_context.contains("turn 0"));
        assert_eq!(history[0].content, "turn 3");
        assert_eq!(history[3].content, "turn 6");
    }

    #[test]
    fn compact_history_now_preserves_previous_summary() {
        let mut compacted_context = "conversation_context:\n  fact: old summary\n".to_owned();
        let mut history = (0..5)
            .map(|index| user_item(&format!("new turn {index}")))
            .collect::<Vec<_>>();

        let result = compact_history_now(&mut compacted_context, &mut history);

        assert_eq!(result.compacted_turns, 1);
        assert_eq!(result.remaining_turns, 4);
        assert!(compacted_context.contains("previous_summary"));
        assert!(compacted_context.contains("old summary"));
        assert!(compacted_context.contains("new turn 0"));
    }

    #[test]
    fn compact_history_now_noops_for_short_history() {
        let mut compacted_context = String::new();
        let mut history = vec![user_item("one"), user_item("two")];

        let result = compact_history_now(&mut compacted_context, &mut history);

        assert_eq!(
            result,
            CompactResult {
                compacted_turns: 0,
                remaining_turns: 2,
            }
        );
        assert!(compacted_context.is_empty());
        assert_eq!(history.len(), 2);
    }
}
