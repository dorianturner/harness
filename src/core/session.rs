use std::sync::Arc;

use futures::StreamExt;
use tokio::task::JoinHandle;

use crate::core::events::Event;
use crate::core::model::{MessageRole, ModelEvent, ModelMessage, ModelProvider, ModelRequest};
use crate::infra::event_bus::EventBus;
use crate::infra::provider_store::save_provider_settings;
use crate::providers::catalog::{ProviderSettings, build_provider};

pub async fn run(bus: EventBus, provider: Arc<dyn ModelProvider>) {
    let mut events = bus.subscribe();
    let mut provider = provider;
    let mut active_stream: Option<JoinHandle<()>> = None;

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
            Event::QuitRequested => {
                if let Some(task) = active_stream.take() {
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
    }
}

async fn handle_prompt(bus: &EventBus, provider: Arc<dyn ModelProvider>, text: String) {
    let request = ModelRequest {
        messages: vec![
            ModelMessage {
                role: MessageRole::System,
                content: "You are a transparent coding assistant.".to_owned(),
            },
            ModelMessage {
                role: MessageRole::User,
                content: text,
            },
        ],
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
