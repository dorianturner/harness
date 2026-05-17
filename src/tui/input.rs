use std::time::Duration;

use crossterm::event::{
    self, Event as CrosstermEvent, KeyCode, KeyEvent, KeyModifiers, MouseEventKind,
};
use tokio::sync::mpsc;

#[derive(Debug)]
pub enum InputEvent {
    Character(char),
    Backspace,
    Submit,
    Tab,
    Up,
    Down,
    PageUp,
    PageDown,
    ScrollUp,
    ScrollDown,
    Home,
    End,
    Escape,
    Quit,
}

pub fn spawn_input_reader() -> mpsc::UnboundedReceiver<InputEvent> {
    let (sender, receiver) = mpsc::unbounded_channel();

    tokio::task::spawn_blocking(move || {
        loop {
            match event::poll(Duration::from_millis(100)) {
                Ok(true) => match event::read() {
                    Ok(CrosstermEvent::Key(key)) => {
                        if let Some(input) = map_key(key) {
                            if sender.send(input).is_err() {
                                break;
                            }
                        }
                    }
                    Ok(CrosstermEvent::Mouse(mouse)) => {
                        if let Some(input) = map_mouse(mouse.kind) {
                            if sender.send(input).is_err() {
                                break;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                },
                Ok(false) => {}
                Err(_) => break,
            }
        }
    });

    receiver
}

fn map_mouse(kind: MouseEventKind) -> Option<InputEvent> {
    match kind {
        MouseEventKind::ScrollUp => Some(InputEvent::ScrollUp),
        MouseEventKind::ScrollDown => Some(InputEvent::ScrollDown),
        _ => None,
    }
}

fn map_key(key: KeyEvent) -> Option<InputEvent> {
    match key.code {
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            Some(InputEvent::Quit)
        }
        KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            Some(InputEvent::Quit)
        }
        KeyCode::Esc => Some(InputEvent::Escape),
        KeyCode::Enter => Some(InputEvent::Submit),
        KeyCode::Tab => Some(InputEvent::Tab),
        KeyCode::Backspace => Some(InputEvent::Backspace),
        KeyCode::Up if key.modifiers.contains(KeyModifiers::CONTROL) => Some(InputEvent::PageUp),
        KeyCode::Down if key.modifiers.contains(KeyModifiers::CONTROL) => {
            Some(InputEvent::PageDown)
        }
        KeyCode::Up => Some(InputEvent::Up),
        KeyCode::Down => Some(InputEvent::Down),
        KeyCode::PageUp => Some(InputEvent::PageUp),
        KeyCode::PageDown => Some(InputEvent::PageDown),
        KeyCode::Home => Some(InputEvent::Home),
        KeyCode::End => Some(InputEvent::End),
        KeyCode::Char(character)
            if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
        {
            Some(InputEvent::Character(character))
        }
        _ => None,
    }
}
