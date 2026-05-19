use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::Context;
use futures::StreamExt;
use serde::Deserialize;
use tokio::task::JoinHandle;

use crate::core::context::ContextEngine;
use crate::core::events::{CommandPurpose, Event, ToolRequest};
use crate::core::facts::ConversationFacts;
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
use crate::tools::patch_apply::{apply_patch, reverse_patch};

static NEXT_TOOL_ID: AtomicU64 = AtomicU64::new(1);

pub async fn run(bus: EventBus, provider: Arc<dyn ModelProvider>) {
    let mut events = bus.subscribe();
    let mut provider = provider;
    let mut active_stream: Option<JoinHandle<()>> = None;
    let mut active_tool: Option<JoinHandle<()>> = None;
    let mut recent_history: Vec<ConversationItem> = Vec::new();
    let mut compacted_context = String::new();
    let mut current_assistant_response = String::new();
    let mut agent_loop: Option<AgentLoop> = None;
    let mut conversation_facts = ConversationFacts::default();
    let mut last_file_change: Option<LastFileChange> = None;

    while let Ok(event) = events.recv().await {
        match event {
            Event::UserPromptSubmitted { text } => {
                if active_stream
                    .as_ref()
                    .is_some_and(|task| !task.is_finished())
                {
                    continue;
                }

                let model_text = prepare_user_model_text(&bus, &mut agent_loop, &text);
                compact_history_to_request_budget(&mut compacted_context, &mut recent_history);
                let request_history = recent_history.clone();
                let request_compacted_context = compacted_context.clone();
                let request_facts = conversation_facts.clone();
                recent_history.push(ConversationItem {
                    role: crate::core::model::MessageRole::User,
                    content: text.clone(),
                });
                conversation_facts = ConversationFacts::extract(&recent_history);
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                current_assistant_response.clear();

                let bus = bus.clone();
                let provider = provider.clone();
                active_stream = Some(tokio::spawn(async move {
                    handle_prompt(
                        &bus,
                        provider,
                        model_text,
                        request_compacted_context,
                        request_history,
                        request_facts,
                    )
                    .await;
                }));
            }
            Event::InternalPromptSubmitted { text } => {
                if active_stream
                    .as_ref()
                    .is_some_and(|task| !task.is_finished())
                {
                    continue;
                }

                compact_history_to_request_budget(&mut compacted_context, &mut recent_history);
                let request_history = recent_history.clone();
                let request_compacted_context = compacted_context.clone();
                let request_facts = conversation_facts.clone();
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
                        request_facts,
                    )
                    .await;
                }));
            }
            Event::ModelTokenReceived { token } => {
                current_assistant_response.push_str(&token);
            }
            Event::ModelStreamFinished { tool_request_count } => {
                if !current_assistant_response.is_empty() {
                    let agent_status_handled = handle_agent_response_status(
                        &bus,
                        &mut agent_loop,
                        &current_assistant_response,
                    );
                    if !agent_status_handled {
                        handle_agent_tool_request_count(&bus, &mut agent_loop, tool_request_count);
                    }
                    recent_history.push(ConversationItem {
                        role: crate::core::model::MessageRole::Assistant,
                        content: std::mem::take(&mut current_assistant_response),
                    });
                    conversation_facts = ConversationFacts::extract(&recent_history);
                    compact_history_if_needed(&mut compacted_context, &mut recent_history);
                }
            }
            Event::ModelStreamFailed { error } => {
                recent_history.push(ConversationItem {
                    role: crate::core::model::MessageRole::Assistant,
                    content: format!("Model stream failed: {error}"),
                });
                conversation_facts = ConversationFacts::extract(&recent_history);
                current_assistant_response.clear();
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
            }
            Event::ModelStreamInterrupted => {
                if !current_assistant_response.is_empty() {
                    recent_history.push(ConversationItem {
                        role: crate::core::model::MessageRole::Assistant,
                        content: std::mem::take(&mut current_assistant_response),
                    });
                    conversation_facts = ConversationFacts::extract(&recent_history);
                    compact_history_if_needed(&mut compacted_context, &mut recent_history);
                }
            }
            Event::ConversationCleared => {
                recent_history.clear();
                compacted_context.clear();
                current_assistant_response.clear();
                conversation_facts = ConversationFacts::default();
                agent_loop = None;
                last_file_change = None;
                bus.send(Event::AgentStatusUpdated {
                    phase: None,
                    iterations: 0,
                });
            }
            Event::ConversationLoaded { items, facts, .. } => {
                recent_history = items.clone();
                compacted_context.clear();
                current_assistant_response.clear();
                conversation_facts = if facts.is_empty() {
                    ConversationFacts::extract(&recent_history)
                } else {
                    facts.clone()
                };
                agent_loop = None;
                last_file_change = None;
                bus.send(Event::AgentStatusUpdated {
                    phase: None,
                    iterations: 0,
                });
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
            Event::RollbackRequested => match last_file_change.as_ref() {
                Some(change) => request_tool_approval(
                    &bus,
                    ToolRequest::RollbackLastChange {
                        summary: change.summary(),
                    },
                ),
                None => bus.send(Event::RollbackFailed {
                    error: "nothing to rollback in this session".to_owned(),
                }),
            },
            Event::ToolApproved { request, .. } => {
                if active_tool.as_ref().is_some_and(|task| !task.is_finished()) {
                    bus.send(tool_busy_event(request));
                    continue;
                }

                match request {
                    ToolRequest::RunCommand { .. } => {
                        let environment = command_environment_for_request(
                            &request,
                            &compacted_context,
                            &recent_history,
                        );
                        let bus = bus.clone();
                        active_tool = Some(tokio::spawn(async move {
                            handle_tool_request(&bus, request, environment).await;
                        }));
                    }
                    ToolRequest::WriteFile { path, content } => {
                        match handle_write_file_request(&bus, path, content) {
                            Some(change) => last_file_change = Some(change),
                            None => handle_agent_tool_failure(&bus, &mut agent_loop),
                        }
                    }
                    ToolRequest::ApplyPatch { patch } => {
                        match handle_apply_patch_request(&bus, patch) {
                            Some(change) => last_file_change = Some(change),
                            None => handle_agent_tool_failure(&bus, &mut agent_loop),
                        }
                    }
                    ToolRequest::RollbackLastChange { .. } => match last_file_change.take() {
                        Some(change) => {
                            if let Err(error) = handle_rollback_request(&bus, change) {
                                bus.send(Event::RollbackFailed {
                                    error: error.to_string(),
                                });
                            }
                        }
                        None => bus.send(Event::RollbackFailed {
                            error: "nothing to rollback in this session".to_owned(),
                        }),
                    },
                }
            }
            Event::ToolInterruptRequested => {
                if let Some(task) = active_tool.take() {
                    task.abort();
                    bus.send(Event::ToolRunInterrupted);
                }
            }
            Event::ToolRunFinished {
                command,
                environment,
                purpose,
                exit_code,
                stdout,
                stderr,
            } => {
                recent_history.push(system_history_item(format_tool_history(
                    &command,
                    purpose,
                    &environment,
                    exit_code,
                    &stdout,
                    &stderr,
                )));
                conversation_facts = ConversationFacts::extract(&recent_history);
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                handle_agent_tool_run_result(&bus, &mut agent_loop, &command, purpose, exit_code);
            }
            Event::ToolRunFailed { command, error } => {
                recent_history.push(system_history_item(format!(
                    "Command failed: `{command}`\nerror: {error}"
                )));
                conversation_facts = ConversationFacts::extract(&recent_history);
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                handle_agent_tool_failure(&bus, &mut agent_loop);
            }
            Event::ToolWriteFinished { path, bytes } => {
                recent_history.push(system_history_item(format!(
                    "File write completed: `{path}` ({bytes} bytes)."
                )));
                conversation_facts = ConversationFacts::extract(&recent_history);
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                handle_agent_file_change_success(&bus, &mut agent_loop);
            }
            Event::ToolWriteFailed { path, error } => {
                recent_history.push(system_history_item(format!(
                    "File write failed: `{path}`\nerror: {error}"
                )));
                conversation_facts = ConversationFacts::extract(&recent_history);
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                handle_agent_tool_failure(&bus, &mut agent_loop);
            }
            Event::ToolPatchFinished { changed_files } => {
                recent_history.push(system_history_item(format!(
                    "Patch applied successfully. Changed files: {changed_files}."
                )));
                conversation_facts = ConversationFacts::extract(&recent_history);
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                handle_agent_file_change_success(&bus, &mut agent_loop);
            }
            Event::RollbackFinished { summary } => {
                recent_history.push(system_history_item(format!(
                    "Rollback completed: {summary}."
                )));
                conversation_facts = ConversationFacts::extract(&recent_history);
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
            }
            Event::RollbackFailed { error } => {
                recent_history.push(system_history_item(format!(
                    "Rollback failed.\nerror: {error}"
                )));
                conversation_facts = ConversationFacts::extract(&recent_history);
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
            }
            Event::ToolPatchFailed { error } => {
                recent_history.push(system_history_item(format!(
                    "Patch application failed.\nerror: {error}"
                )));
                conversation_facts = ConversationFacts::extract(&recent_history);
                compact_history_if_needed(&mut compacted_context, &mut recent_history);
                handle_agent_tool_failure(&bus, &mut agent_loop);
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

#[derive(Clone, Debug, Eq, PartialEq)]
struct AgentLoop {
    goal: String,
    phase: AgentPhase,
    iterations: usize,
    last_test_command: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum LastFileChange {
    WriteFileBackup {
        path: String,
        previous: Option<String>,
    },
    PatchReverse {
        patch: String,
        changed_files: usize,
    },
}

impl LastFileChange {
    fn summary(&self) -> String {
        match self {
            Self::WriteFileBackup { path, previous } => {
                if previous.is_some() {
                    format!("restore previous contents of {path}")
                } else {
                    format!("delete newly created {path}")
                }
            }
            Self::PatchReverse { changed_files, .. } => {
                format!("reverse last patch ({changed_files} files)")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AgentPhase {
    Plan,
    Iterate,
    TestEvaluate,
    Refactor,
    FinalEvaluate,
    Complete,
    Blocked,
}

impl AgentPhase {
    fn label(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Iterate => "iterate",
            Self::TestEvaluate => "test/evaluate",
            Self::Refactor => "refactor",
            Self::FinalEvaluate => "final evaluate",
            Self::Complete => "complete",
            Self::Blocked => "blocked",
        }
    }
}

const MAX_GOAL_ITERATIONS: usize = 8;

fn is_goal_prompt(text: &str) -> bool {
    text.trim_start().starts_with("GOAL:")
}

fn goal_status(text: &str) -> Option<AgentPhase> {
    let text = text.to_ascii_lowercase();
    if text.contains("goal_status: complete") {
        Some(AgentPhase::Complete)
    } else if text.contains("goal_status: blocked") {
        Some(AgentPhase::Blocked)
    } else {
        None
    }
}

fn prepare_user_model_text(
    bus: &EventBus,
    agent_loop: &mut Option<AgentLoop>,
    text: &str,
) -> String {
    if is_goal_prompt(text) {
        let goal = extract_goal_text(text);
        *agent_loop = Some(AgentLoop {
            goal: goal.clone(),
            phase: AgentPhase::Plan,
            iterations: 0,
            last_test_command: None,
        });
        emit_agent_status(bus, agent_loop);
        return agent_phase_prompt(&goal, AgentPhase::Plan, 0);
    }

    if classify_prompt(text) == PromptKind::Task {
        *agent_loop = Some(AgentLoop {
            goal: text.trim().to_owned(),
            phase: AgentPhase::Plan,
            iterations: 0,
            last_test_command: None,
        });
        emit_agent_status(bus, agent_loop);
        return agent_phase_prompt(text.trim(), AgentPhase::Plan, 0);
    }

    text.to_owned()
}

fn extract_goal_text(text: &str) -> String {
    text.trim_start()
        .strip_prefix("GOAL:")
        .unwrap_or(text)
        .trim()
        .to_owned()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PromptKind {
    Chat,
    Task,
}

fn classify_prompt(text: &str) -> PromptKind {
    let trimmed = text.trim_start();
    if trimmed.starts_with('/') {
        return PromptKind::Chat;
    }

    let lower = trimmed.to_ascii_lowercase();
    let action_like = [
        "create",
        "write",
        "edit",
        "fix",
        "add",
        "update",
        "refactor",
        "test",
        "build",
        "run",
        "generate",
        "implement",
    ]
    .iter()
    .any(|verb| contains_word(&lower, verb));

    if action_like {
        return PromptKind::Task;
    }

    PromptKind::Chat
}

fn contains_word(text: &str, word: &str) -> bool {
    text.split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .any(|part| part == word)
}

fn handle_agent_response_status(
    bus: &EventBus,
    agent_loop: &mut Option<AgentLoop>,
    response: &str,
) -> bool {
    let Some(loop_state) = agent_loop else {
        return false;
    };

    match goal_status(response) {
        Some(AgentPhase::Blocked) => {
            loop_state.phase = AgentPhase::Blocked;
            emit_agent_status(bus, agent_loop);
            *agent_loop = None;
            bus.send(Event::AgentStatusUpdated {
                phase: None,
                iterations: 0,
            });
            true
        }
        Some(AgentPhase::Complete) if loop_state.phase == AgentPhase::Complete => {
            loop_state.phase = AgentPhase::Complete;
            emit_agent_status(bus, agent_loop);
            *agent_loop = None;
            bus.send(Event::AgentStatusUpdated {
                phase: None,
                iterations: 0,
            });
            true
        }
        Some(AgentPhase::Complete) => {
            let prompt = format!(
                "{}\n\nYou reported `goal_status: complete` before final evaluation passed. Continue the loop: use tools if needed, run a narrow `run_command` with purpose `test` or `evaluate`, then refactor minimally and final-evaluate before completion.",
                agent_phase_prompt(&loop_state.goal, loop_state.phase, loop_state.iterations)
            );
            continue_agent_with_prompt(bus, loop_state, prompt);
            true
        }
        _ => false,
    }
}

fn handle_agent_tool_request_count(
    bus: &EventBus,
    agent_loop: &mut Option<AgentLoop>,
    tool_request_count: usize,
) {
    if tool_request_count > 0 {
        return;
    }

    let Some(loop_state) = agent_loop else {
        return;
    };

    match loop_state.phase {
        AgentPhase::Plan => {
            loop_state.phase = AgentPhase::Iterate;
            continue_agent_phase(bus, loop_state);
        }
        AgentPhase::Iterate
        | AgentPhase::TestEvaluate
        | AgentPhase::Refactor
        | AgentPhase::FinalEvaluate => {
            let prompt = no_tool_correction_prompt(loop_state);
            continue_agent_with_prompt(bus, loop_state, prompt);
        }
        AgentPhase::Complete | AgentPhase::Blocked => {}
    }
}

fn handle_agent_file_change_success(bus: &EventBus, agent_loop: &mut Option<AgentLoop>) {
    let Some(loop_state) = agent_loop else {
        return;
    };

    loop_state.phase = if loop_state.phase == AgentPhase::Refactor {
        AgentPhase::FinalEvaluate
    } else {
        AgentPhase::TestEvaluate
    };
    continue_agent_phase(bus, loop_state);
}

fn handle_agent_tool_run_result(
    bus: &EventBus,
    agent_loop: &mut Option<AgentLoop>,
    command: &str,
    purpose: CommandPurpose,
    exit_code: Option<i32>,
) {
    let Some(loop_state) = agent_loop else {
        return;
    };

    let passed = exit_code == Some(0) && purpose.is_evaluation();
    if purpose.is_evaluation() {
        loop_state.last_test_command = Some(command.to_owned());
    }
    if passed {
        if loop_state.phase == AgentPhase::FinalEvaluate {
            loop_state.phase = AgentPhase::Complete;
            emit_agent_status_for_loop(bus, loop_state);
            continue_agent_phase(bus, loop_state);
            return;
        }

        loop_state.phase = AgentPhase::Refactor;
    } else if matches!(
        loop_state.phase,
        AgentPhase::TestEvaluate | AgentPhase::FinalEvaluate
    ) {
        loop_state.phase = AgentPhase::Iterate;
    }

    continue_agent_phase(bus, loop_state);
}

fn handle_agent_tool_failure(bus: &EventBus, agent_loop: &mut Option<AgentLoop>) {
    let Some(loop_state) = agent_loop else {
        return;
    };

    if matches!(
        loop_state.phase,
        AgentPhase::TestEvaluate | AgentPhase::FinalEvaluate
    ) {
        loop_state.phase = AgentPhase::Iterate;
    }
    continue_agent_phase(bus, loop_state);
}

fn continue_agent_phase(bus: &EventBus, loop_state: &mut AgentLoop) {
    let prompt = agent_phase_prompt(&loop_state.goal, loop_state.phase, loop_state.iterations);
    continue_agent_with_prompt(bus, loop_state, prompt);
}

fn continue_agent_with_prompt(bus: &EventBus, loop_state: &mut AgentLoop, prompt: String) {
    if loop_state.iterations >= MAX_GOAL_ITERATIONS {
        bus.send(Event::CommandFailed {
            error: "goal loop stopped after 8 tool iterations".to_owned(),
        });
        return;
    }

    loop_state.iterations += 1;
    emit_agent_status_for_loop(bus, loop_state);
    bus.send(Event::InternalPromptSubmitted { text: prompt });
}

fn emit_agent_status(bus: &EventBus, agent_loop: &Option<AgentLoop>) {
    if let Some(loop_state) = agent_loop {
        emit_agent_status_for_loop(bus, loop_state);
    } else {
        bus.send(Event::AgentStatusUpdated {
            phase: None,
            iterations: 0,
        });
    }
}

fn emit_agent_status_for_loop(bus: &EventBus, loop_state: &AgentLoop) {
    bus.send(Event::AgentStatusUpdated {
        phase: Some(loop_state.phase.label().to_owned()),
        iterations: loop_state.iterations,
    });
}

fn agent_phase_prompt(goal: &str, phase: AgentPhase, iteration: usize) -> String {
    if phase == AgentPhase::Complete {
        return format!(
            "goal: |\n  {goal}\nphase: complete\niteration: {iteration}\nrules: final evaluation passed; summarize briefly; include goal_status: complete"
        );
    }

    format!(
        "goal: |\n  {goal}\nphase: {}\niteration: {iteration}\nrules: use tools when needed; choose project-relative paths; verify with run_command purpose test/evaluate; complete only after final eval",
        phase.label()
    )
}

fn no_tool_correction_prompt(loop_state: &AgentLoop) -> String {
    format!(
        "goal: |\n  {}\nphase: {}\niteration: {}\nissue: no_tool_request\nrequired: emit harness-tool JSON for apply_patch/write_file/run_command, or goal_status: blocked with the smallest missing fact",
        loop_state.goal,
        loop_state.phase.label(),
        loop_state.iterations
    )
}

async fn handle_prompt(
    bus: &EventBus,
    provider: Arc<dyn ModelProvider>,
    text: String,
    compacted_context: String,
    recent_history: Vec<ConversationItem>,
    facts: ConversationFacts,
) {
    let built = match ContextEngine::default().build_request_with_facts(
        text,
        &compacted_context,
        &recent_history,
        &facts,
    ) {
        Ok(built) => built,
        Err(error) => {
            bus.send(Event::ModelStreamFailed {
                error: error.to_string(),
            });
            return;
        }
    };
    let request = built.request;

    bus.send(Event::RequestEstimated {
        input_tokens: estimate_request_tokens(&request),
        input_chars: estimate_request_chars(&request),
        max_context_chars: load_prompt_settings()
            .map(|settings| settings.effective_max_context_chars())
            .unwrap_or_else(|_| {
                crate::core::context::PromptSettings::default().effective_max_context_chars()
            }),
        report: built.report,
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
                let parsed = parse_tool_requests(&assistant_response);
                bus.send(Event::ModelStreamFinished {
                    tool_request_count: parsed.requests.len(),
                });
                request_tools(bus, parsed);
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

    let parsed = parse_tool_requests(&assistant_response);
    bus.send(Event::ModelStreamFinished {
        tool_request_count: parsed.requests.len(),
    });
    request_tools(bus, parsed);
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

fn estimate_request_chars(request: &crate::core::model::ModelRequest) -> usize {
    request
        .messages
        .iter()
        .map(|message| message.content.chars().count() + 16)
        .sum()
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

fn compact_history_to_request_budget(
    compacted_context: &mut String,
    recent_history: &mut Vec<ConversationItem>,
) {
    let threshold = load_prompt_settings()
        .map(|settings| settings.effective_max_context_chars())
        .unwrap_or_else(|_| {
            crate::core::context::PromptSettings::default().effective_max_context_chars()
        });

    while estimated_context_chars(compacted_context, recent_history) > threshold
        && recent_history.len() > 4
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
    purpose: crate::core::events::CommandPurpose,
    environment: &str,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> String {
    compress_tool_history(command, purpose, environment, exit_code, stdout, stderr)
}

fn compress_tool_history(
    command: &str,
    purpose: crate::core::events::CommandPurpose,
    environment: &str,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> String {
    let exit = exit_code
        .map(|code| code.to_string())
        .unwrap_or_else(|| "unknown".to_owned());
    let mut output = format!(
        "command_result:\n  command: `{command}`\n  purpose: {}\n  environment: {environment}\n  exit: {exit}\n",
        purpose.as_str()
    );

    let success = exit_code == Some(0);
    if success && stderr.trim().is_empty() {
        output.push_str("  status: ok\n");
        if !stdout.trim().is_empty() {
            output.push_str("  stdout_summary: |\n");
            append_indented_block(&mut output, &first_last_lines(stdout, 8), 4, 800);
        }
    } else {
        output.push_str("  important_lines: |\n");
        append_indented_block(&mut output, &important_tool_lines(stdout, stderr), 4, 1_200);
        if !stdout.trim().is_empty() {
            output.push_str("  stdout: |\n");
            append_indented_block(&mut output, &first_last_lines(stdout, 10), 4, 800);
        }
        if !stderr.trim().is_empty() {
            output.push_str("  stderr: |\n");
            append_indented_block(&mut output, &first_last_lines(stderr, 14), 4, 1_200);
        }
    }

    truncate_for_history(&output, 2_000)
}

fn important_tool_lines(stdout: &str, stderr: &str) -> String {
    let mut lines = Vec::new();
    for line in stdout.lines().chain(stderr.lines()) {
        let lower = line.to_ascii_lowercase();
        if lower.contains("error")
            || lower.contains("failed")
            || lower.contains("failure")
            || lower.contains("panicked")
            || lower.contains("assert")
            || lower.contains("test ")
            || lower.contains(".rs:")
            || lower.contains(".toml")
            || lower.contains(".nix")
            || lower.contains(".sh")
        {
            lines.push(line.trim().to_owned());
        }
    }

    if lines.is_empty() {
        first_last_lines(&format!("{stdout}\n{stderr}"), 12)
    } else {
        lines.join("\n")
    }
}

fn first_last_lines(text: &str, max_lines: usize) -> String {
    let lines = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>();
    if lines.len() <= max_lines {
        return lines.join("\n");
    }

    let head = max_lines / 2;
    let tail = max_lines.saturating_sub(head);
    let mut output = lines[..head].join("\n");
    output.push_str("\n[...omitted...]\n");
    output.push_str(&lines[lines.len() - tail..].join("\n"));
    output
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
        ToolRequest::RunCommand { command, purpose } => {
            bus.send(Event::ToolRunStarted {
                command: command.clone(),
            });

            match NixShellRunner::default().run(&command, environment).await {
                Ok(output) => {
                    bus.send(Event::ToolRunFinished {
                        command,
                        purpose,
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
        ToolRequest::RollbackLastChange { summary } => {
            bus.send(Event::RollbackFailed {
                error: format!("rollback `{summary}` cannot run in command tool worker"),
            });
        }
    }
}

fn handle_write_file_request(
    bus: &EventBus,
    path: String,
    content: String,
) -> Option<LastFileChange> {
    bus.send(Event::ToolWriteStarted { path: path.clone() });

    let previous = match backup_file_contents(&path) {
        Ok(previous) => previous,
        Err(error) => {
            bus.send(Event::ToolWriteFailed {
                path,
                error: error.to_string(),
            });
            return None;
        }
    };

    match write_file(&path, &content) {
        Ok(bytes) => {
            bus.send(Event::ToolWriteFinished {
                path: path.clone(),
                bytes,
            });
            Some(LastFileChange::WriteFileBackup { path, previous })
        }
        Err(error) => {
            bus.send(Event::ToolWriteFailed {
                path,
                error: error.to_string(),
            });
            None
        }
    }
}

fn handle_apply_patch_request(bus: &EventBus, patch: String) -> Option<LastFileChange> {
    bus.send(Event::ToolPatchStarted);

    match apply_patch(&patch) {
        Ok(changed_files) => {
            bus.send(Event::ToolPatchFinished { changed_files });
            Some(LastFileChange::PatchReverse {
                patch,
                changed_files,
            })
        }
        Err(error) => {
            bus.send(Event::ToolPatchFailed {
                error: error.to_string(),
            });
            None
        }
    }
}

fn handle_rollback_request(bus: &EventBus, change: LastFileChange) -> anyhow::Result<()> {
    let summary = change.summary();
    bus.send(Event::RollbackStarted {
        summary: summary.clone(),
    });

    match change {
        LastFileChange::WriteFileBackup { path, previous } => {
            rollback_write_file(&path, previous)?;
        }
        LastFileChange::PatchReverse { patch, .. } => {
            reverse_patch(&patch)?;
        }
    }

    bus.send(Event::RollbackFinished { summary });
    Ok(())
}

fn backup_file_contents(path: &str) -> anyhow::Result<Option<String>> {
    let path = validate_project_path(path)?;
    if !path.exists() {
        return Ok(None);
    }
    if !path.is_file() {
        return Err(anyhow::anyhow!("path is not a file"));
    }

    fs::read_to_string(&path)
        .map(Some)
        .with_context(|| format!("failed to read backup for {}", path.display()))
}

fn rollback_write_file(path: &str, previous: Option<String>) -> anyhow::Result<()> {
    let path = validate_project_path(path)?;
    match previous {
        Some(contents) => {
            if let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                fs::create_dir_all(parent).with_context(|| {
                    format!("failed to recreate directory {}", parent.display())
                })?;
            }
            fs::write(&path, contents)
                .with_context(|| format!("failed to restore {}", path.display()))?;
        }
        None => {
            if path.exists() {
                fs::remove_file(&path)
                    .with_context(|| format!("failed to remove {}", path.display()))?;
            }
        }
    }

    Ok(())
}

fn validate_project_path(path: &str) -> anyhow::Result<PathBuf> {
    if path.trim().is_empty() {
        return Err(anyhow::anyhow!("path cannot be empty"));
    }

    let path = Path::new(path);
    if path.is_absolute() {
        return Err(anyhow::anyhow!("absolute paths are not allowed"));
    }
    if path.components().any(|component| {
        matches!(
            component,
            std::path::Component::ParentDir | std::path::Component::RootDir
        )
    }) {
        return Err(anyhow::anyhow!("path cannot escape the project directory"));
    }

    Ok(path.to_path_buf())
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
        ToolRequest::RunCommand { command, .. } => Event::ToolRunFailed {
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
        ToolRequest::RollbackLastChange { .. } => Event::RollbackFailed {
            error: "another tool command is already running".to_owned(),
        },
    }
}

#[derive(Clone, Debug, Default)]
struct ParsedToolRequests {
    requests: Vec<ToolRequest>,
}

fn request_tools(bus: &EventBus, parsed: ParsedToolRequests) {
    for request in parsed.requests {
        request_tool_approval(bus, request);
    }
}

fn parse_tool_requests(response: &str) -> ParsedToolRequests {
    let requests = response
        .split("```harness-tool")
        .skip(1)
        .filter_map(|block| block.split_once("```").map(|(json, _)| json.trim()))
        .filter_map(|json| serde_json::from_str::<ModelToolCall>(json).ok())
        .filter_map(ModelToolCall::into_request)
        .collect();

    ParsedToolRequests { requests }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ModelToolCall {
    RunCommand {
        command: String,
        #[serde(default)]
        purpose: CommandPurpose,
    },
    WriteFile {
        path: String,
        content: String,
    },
    ApplyPatch {
        patch: String,
    },
}

impl ModelToolCall {
    fn into_request(self) -> Option<ToolRequest> {
        match self {
            Self::RunCommand { command, purpose } if !command.trim().is_empty() => {
                Some(ToolRequest::RunCommand { command, purpose })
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
                purpose: CommandPurpose::Test,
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
                purpose: CommandPurpose::Test,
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
                purpose: CommandPurpose::Test,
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

        let requests = parse_tool_requests(response).requests;

        assert_eq!(requests.len(), 3);
        assert!(matches!(requests[0], ToolRequest::RunCommand { .. }));
        assert!(matches!(requests[1], ToolRequest::WriteFile { .. }));
        assert!(matches!(requests[2], ToolRequest::ApplyPatch { .. }));
    }

    #[test]
    fn goal_status_detection_handles_complete_and_blocked() {
        assert!(is_goal_prompt("GOAL:\nfix tests"));
        assert_eq!(
            goal_status("goal_status: complete"),
            Some(AgentPhase::Complete)
        );
        assert_eq!(
            goal_status("goal_status: blocked"),
            Some(AgentPhase::Blocked)
        );
        assert_eq!(goal_status("evaluate: not done yet"), None);
    }

    #[test]
    fn task_classifier_separates_actions_from_questions() {
        assert_eq!(
            classify_prompt("write me a bash script to print hello world"),
            PromptKind::Task
        );
        assert_eq!(classify_prompt("explain bash scripts"), PromptKind::Chat);
        assert_eq!(classify_prompt("/compact"), PromptKind::Chat);
    }

    #[test]
    fn parses_run_command_purpose_and_defaults_old_json() {
        let response = r#"
```harness-tool
{"type":"run_command","command":"bash -n hello.sh","purpose":"test"}
```
```harness-tool
{"type":"run_command","command":"pwd"}
```
"#;

        let requests = parse_tool_requests(response).requests;

        assert!(matches!(
            &requests[0],
            ToolRequest::RunCommand {
                purpose: CommandPurpose::Test,
                ..
            }
        ));
        assert!(matches!(
            &requests[1],
            ToolRequest::RunCommand {
                purpose: CommandPurpose::Other,
                ..
            }
        ));
    }

    #[test]
    fn tool_history_compression_preserves_failures_and_paths() {
        let history = compress_tool_history(
            "cargo test",
            CommandPurpose::Test,
            "plain shell",
            Some(101),
            &format!("{}\ntest result: FAILED", "noise\n".repeat(100)),
            "error: failed at src/lib.rs:42\nassertion failed",
        );

        assert!(history.contains("command_result:"));
        assert!(history.contains("purpose: test"));
        assert!(history.contains("exit: 101"));
        assert!(history.contains("src/lib.rs:42"));
        assert!(history.len() <= 2_100);
    }

    #[test]
    fn agent_phase_prompt_is_compact_dsl() {
        let prompt = agent_phase_prompt("write hello.sh", AgentPhase::Iterate, 2);

        assert!(prompt.contains("goal: |"));
        assert!(prompt.contains("phase: iterate"));
        assert!(prompt.contains("iteration: 2"));
        assert!(!prompt.contains("Work autonomously"));
    }

    #[test]
    fn agent_phase_machine_moves_through_evaluation_and_refactor() {
        let bus = EventBus::new(16);
        let mut agent_loop = Some(AgentLoop {
            goal: "write hello script".to_owned(),
            phase: AgentPhase::Iterate,
            iterations: 0,
            last_test_command: None,
        });

        handle_agent_file_change_success(&bus, &mut agent_loop);
        assert_eq!(agent_loop.as_ref().unwrap().phase, AgentPhase::TestEvaluate);

        handle_agent_tool_run_result(
            &bus,
            &mut agent_loop,
            "bash -n hello.sh",
            CommandPurpose::Test,
            Some(0),
        );
        assert_eq!(agent_loop.as_ref().unwrap().phase, AgentPhase::Refactor);

        handle_agent_file_change_success(&bus, &mut agent_loop);
        assert_eq!(
            agent_loop.as_ref().unwrap().phase,
            AgentPhase::FinalEvaluate
        );

        handle_agent_tool_run_result(
            &bus,
            &mut agent_loop,
            "bash -n hello.sh",
            CommandPurpose::Evaluate,
            Some(0),
        );
        assert_eq!(agent_loop.as_ref().unwrap().phase, AgentPhase::Complete);
    }

    #[test]
    fn premature_complete_keeps_agent_loop_active() {
        let bus = EventBus::new(16);
        let mut agent_loop = Some(AgentLoop {
            goal: "write hello script".to_owned(),
            phase: AgentPhase::Iterate,
            iterations: 0,
            last_test_command: None,
        });

        assert!(handle_agent_response_status(
            &bus,
            &mut agent_loop,
            "goal_status: complete"
        ));

        let loop_state = agent_loop.as_ref().unwrap();
        assert_eq!(loop_state.phase, AgentPhase::Iterate);
        assert_eq!(loop_state.iterations, 1);
    }

    #[test]
    fn no_tool_plan_response_advances_to_iterate() {
        let bus = EventBus::new(16);
        let mut receiver = bus.subscribe();
        let mut agent_loop = Some(AgentLoop {
            goal: "write hello script".to_owned(),
            phase: AgentPhase::Plan,
            iterations: 0,
            last_test_command: None,
        });

        handle_agent_tool_request_count(&bus, &mut agent_loop, 0);

        let loop_state = agent_loop.as_ref().unwrap();
        assert_eq!(loop_state.phase, AgentPhase::Iterate);
        assert_eq!(loop_state.iterations, 1);
        assert!(matches!(
            receiver.try_recv(),
            Ok(Event::AgentStatusUpdated {
                phase: Some(_),
                iterations: 1
            })
        ));
        assert!(matches!(
            receiver.try_recv(),
            Ok(Event::InternalPromptSubmitted { text }) if text.contains("phase: iterate")
        ));
    }

    #[test]
    fn no_tool_iterate_response_emits_correction_prompt() {
        let bus = EventBus::new(16);
        let mut receiver = bus.subscribe();
        let mut agent_loop = Some(AgentLoop {
            goal: "fix src/main.rs".to_owned(),
            phase: AgentPhase::Iterate,
            iterations: 2,
            last_test_command: None,
        });

        handle_agent_tool_request_count(&bus, &mut agent_loop, 0);

        assert!(matches!(
            receiver.try_recv(),
            Ok(Event::AgentStatusUpdated { iterations: 3, .. })
        ));
        assert!(matches!(
            receiver.try_recv(),
            Ok(Event::InternalPromptSubmitted { text })
                if text.contains("issue: no_tool_request")
                    && text.contains("required: emit harness-tool JSON")
        ));
    }

    #[test]
    fn rollback_write_restores_existing_file() {
        let path = format!(
            "target/harness-rollback-existing-{}.txt",
            std::process::id()
        );
        fs::create_dir_all("target").unwrap();
        fs::write(&path, "before").unwrap();
        let bus = EventBus::new(16);

        let change = handle_write_file_request(&bus, path.clone(), "after".to_owned()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "after");

        handle_rollback_request(&bus, change).unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "before");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rollback_write_deletes_new_file() {
        let path = format!("target/harness-rollback-new-{}.txt", std::process::id());
        let _ = fs::remove_file(&path);
        let bus = EventBus::new(16);

        let change = handle_write_file_request(&bus, path.clone(), "new".to_owned()).unwrap();
        assert!(Path::new(&path).exists());

        handle_rollback_request(&bus, change).unwrap();

        assert!(!Path::new(&path).exists());
    }

    #[test]
    fn rollback_patch_reverses_applied_patch() {
        let path = format!("target/harness-rollback-patch-{}.txt", std::process::id());
        fs::create_dir_all("target").unwrap();
        fs::write(&path, "before\n").unwrap();
        let patch = format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-before\n+after\n"
        );
        let bus = EventBus::new(16);

        let change = handle_apply_patch_request(&bus, patch).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "after\n");

        handle_rollback_request(&bus, change).unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "before\n");
        let _ = fs::remove_file(path);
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
