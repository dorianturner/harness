use std::sync::Arc;

use futures::StreamExt;
use tokio::task::JoinHandle;

use crate::core::context::ContextEngine;
use crate::core::events::Event;
use crate::core::model::{ModelEvent, ModelProvider};
use crate::infra::event_bus::EventBus;
use crate::infra::provider_store::save_provider_settings;
use crate::providers::catalog::{ProviderSettings, build_provider};
use crate::tools::nix_shell::NixShellRunner;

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
            Event::ToolRunRequested { command } => {
                if active_tool.as_ref().is_some_and(|task| !task.is_finished()) {
                    bus.send(Event::ToolRunFailed {
                        command,
                        error: "another tool command is already running".to_owned(),
                    });
                    continue;
                }

                let bus = bus.clone();
                active_tool = Some(tokio::spawn(async move {
                    handle_tool_run(&bus, command).await;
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

    while let Some(event) = stream.next().await {
        match event {
            Ok(ModelEvent::Token(token)) => {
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
}

async fn handle_tool_run(bus: &EventBus, command: String) {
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
