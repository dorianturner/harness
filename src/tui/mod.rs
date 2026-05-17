use std::io;

use anyhow::Result;
use crossterm::{
    event::{DisableMouseCapture, EnableMouseCapture},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::infra::event_bus::EventBus;

mod app;
mod input;

pub async fn run(bus: EventBus, provider_id: String, provider_model: Option<String>) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let result = run_app(&mut terminal, bus, provider_id, provider_model).await;

    execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        LeaveAlternateScreen
    )?;
    disable_raw_mode()?;
    terminal.show_cursor()?;

    result
}

async fn run_app(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    bus: EventBus,
    provider_id: String,
    provider_model: Option<String>,
) -> Result<()> {
    let mut app = app::TuiApp::new(bus.clone(), provider_id, provider_model);
    let mut events = bus.subscribe();
    let mut input = input::spawn_input_reader();
    let mut cursor_tick = tokio::time::interval(std::time::Duration::from_millis(500));

    loop {
        terminal.draw(|frame| app.render(frame))?;

        tokio::select! {
            _ = cursor_tick.tick() => {
                app.tick();
            }
            event = events.recv() => {
                match event {
                    Ok(event) => app.handle_event(&event),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            Some(input) = input.recv() => {
                app.handle_input(input);
            }
        }

        if app.should_quit() {
            break;
        }
    }

    Ok(())
}
