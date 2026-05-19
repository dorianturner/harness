use std::sync::Arc;

use anyhow::Result;

use crate::infra::event_bus::EventBus;
use crate::infra::provider_store::load_provider_settings;
use crate::providers::catalog::{ProviderSettings, build_provider};

mod benchmark;
mod core;
mod infra;
mod providers;
mod tools;
mod tui;

#[tokio::main]
async fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.first().is_some_and(|arg| arg == "benchmark") {
        return benchmark::run(&args[1..]);
    }

    let bus = EventBus::new(256);
    let default_settings = ProviderSettings {
        provider_id: "mock".to_owned(),
        api_key: None,
        model: None,
    };
    let saved_settings = load_provider_settings()?;
    let built_provider = match saved_settings.clone() {
        Some(settings) => build_provider(settings).or_else(|_| build_provider(default_settings))?,
        None => build_provider(default_settings)?,
    };
    let provider = Arc::clone(&built_provider.provider);

    let provider_id = built_provider.provider_id.clone();
    let provider_model = built_provider.model.clone();
    let session = tokio::spawn(core::session::run(bus.clone(), provider));
    bus.send(core::events::Event::ProviderConfigured {
        provider_id: built_provider.provider_id,
        model: built_provider.model,
    });

    let tui_result = tui::run(bus.clone(), provider_id, provider_model).await;

    bus.send(core::events::Event::QuitRequested);
    session.abort();

    tui_result
}
