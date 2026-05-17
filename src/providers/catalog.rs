use std::sync::Arc;

use anyhow::{Result, anyhow};

use crate::core::model::ModelProvider;
use crate::providers::mock::MockProvider;
use crate::providers::openai::OpenAiProvider;

pub const OPENAI_DEFAULT_MODEL: &str = "gpt-5.4-nano";

#[derive(Clone, Debug)]
pub struct ProviderDefinition {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub requires_api_key: bool,
    pub default_model: Option<&'static str>,
    pub models: &'static [ProviderModelDefinition],
}

#[derive(Clone, Debug)]
pub struct ProviderModelDefinition {
    pub id: &'static str,
    pub description: &'static str,
}

#[derive(Clone, Debug)]
pub struct ProviderSettings {
    pub provider_id: String,
    pub api_key: Option<String>,
    pub model: Option<String>,
}

pub struct BuiltProvider {
    pub provider: Arc<dyn ModelProvider>,
    pub provider_id: String,
    pub model: Option<String>,
}

pub fn provider_definitions() -> &'static [ProviderDefinition] {
    &[
        ProviderDefinition {
            id: "mock",
            name: "Mock",
            description: "Local fake provider that streams deterministic chunks.",
            requires_api_key: false,
            default_model: Some("mock-standard"),
            models: &[ProviderModelDefinition {
                id: "mock-standard",
                description: "Deterministic local stream for UI and event-flow testing.",
            }],
        },
        ProviderDefinition {
            id: "openai",
            name: "OpenAI",
            description: "Streams text from OpenAI's Responses API.",
            requires_api_key: true,
            default_model: Some(OPENAI_DEFAULT_MODEL),
            models: &[
                ProviderModelDefinition {
                    id: OPENAI_DEFAULT_MODEL,
                    description: "Cheapest OpenAI model configured for quick testing.",
                },
                ProviderModelDefinition {
                    id: "gpt-5.4-mini",
                    description: "Small OpenAI model for a little more capability.",
                },
                ProviderModelDefinition {
                    id: "gpt-5.4",
                    description: "Full OpenAI model for higher-quality responses.",
                },
            ],
        },
    ]
}

pub fn build_provider(settings: ProviderSettings) -> Result<BuiltProvider> {
    match settings.provider_id.as_str() {
        "mock" => Ok(BuiltProvider {
            provider: Arc::new(MockProvider::new()),
            provider_id: "mock".to_owned(),
            model: settings.model.or_else(|| Some("mock-standard".to_owned())),
        }),
        "openai" => {
            let api_key = settings
                .api_key
                .filter(|key| !key.trim().is_empty())
                .ok_or_else(|| anyhow!("OpenAI provider requires an API key"))?;
            let model = settings
                .model
                .filter(|model| !model.trim().is_empty())
                .unwrap_or_else(|| OPENAI_DEFAULT_MODEL.to_owned());
            let provider = OpenAiProvider::new(api_key, model);
            let model = Some(provider.model().to_owned());

            Ok(BuiltProvider {
                provider: Arc::new(provider),
                provider_id: "openai".to_owned(),
                model,
            })
        }
        unknown => Err(anyhow!("unknown provider: {unknown}")),
    }
}
