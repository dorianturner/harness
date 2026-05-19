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
use crate::infra::access_store::load_access_settings;
use crate::infra::event_bus::EventBus;
use crate::infra::provider_store::save_provider_settings;
use crate::providers::catalog::{ProviderSettings, build_provider};
use crate::tools::file_write::write_file;
use crate::tools::nix_shell::NixShellRunner;

static NEXT_TOOL_ID: AtomicU64 = AtomicU64::new(1);

pub async fn run(bus: EventBus, provider: Arc<dyn ModelProvider>) {
    let mut events = bus.subscribe();
    let mut provider = provider;
    let mut active_stream: Option<JoinHandle<()>> = None;
    let mut active_tool: Option<JoinHandle<()>> = None;

    while let Ok(event) = events.recv().await {
        match event {
            Event::UserPromptSubmitted { text } => {
                if active_stream
                    .as_ref()
                    .is_some_and(|task| !task.is_finished())
                {
                    continue;
                }

                let bus = bus.clone();
                let provider = provider.clone();
                active_stream = Some(tokio::spawn(async move {
                    handle_prompt(&bus, provider, text).await;
                }));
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

                let bus = bus.clone();
                active_tool = Some(tokio::spawn(async move {
                    handle_tool_request(&bus, request).await;
                }));
            }
            Event::ToolInterruptRequested => {
                if let Some(task) = active_tool.take() {
                    task.abort();
                    bus.send(Event::ToolRunInterrupted);
                }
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

async fn handle_prompt(bus: &EventBus, provider: Arc<dyn ModelProvider>, text: String) {
    let request = match ContextEngine::default().build_request(text) {
        Ok(request) => request,
        Err(error) => {
            bus.send(Event::ModelStreamFailed {
                error: error.to_string(),
            });
            return;
        }
    };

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

async fn handle_tool_request(bus: &EventBus, request: ToolRequest) {
    match request {
        ToolRequest::RunCommand { command } => {
            bus.send(Event::ToolRunStarted {
                command: command.clone(),
            });

            match NixShellRunner::default().run(&command).await {
                Ok(output) => {
                    bus.send(Event::ToolRunFinished {
                        command,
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
    }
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
            _ => None,
        }
    }
}
