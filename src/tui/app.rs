use std::{
    collections::VecDeque,
    fs,
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};
use ratatui_markdown::{markdown::MarkdownRenderer, theme::ThemeConfig};

use crate::core::commands::command_definitions;
use crate::core::context::{
    BudgetPreset, ContextEngine, PromptSettings, SkillSummary, default_skill_library,
};
use crate::core::events::{CommandPurpose, Event, ToolRequest};
use crate::core::model::MessageRole;
use crate::core::state::AppState;
use crate::infra::access_store::{AccessSettings, save_access_settings};
use crate::infra::conversation_store::{
    ConversationRecord, delete_conversation, list_conversations,
    load_conversation as load_saved_conversation, save_conversation,
};
use crate::infra::event_bus::EventBus;
use crate::infra::prompt_store::save_prompt_settings;
use crate::providers::catalog::{ProviderDefinition, provider_definitions};
use crate::tui::input::InputEvent;

pub struct TuiApp {
    state: AppState,
    input: String,
    bus: EventBus,
    panel: Option<Panel>,
    pending_tool_approvals: VecDeque<PendingToolApproval>,
    autocomplete_selected: usize,
    cursor_visible: bool,
    conversation_scroll: u16,
    conversation_max_scroll: u16,
    follow_conversation: bool,
    last_ctrl_c: Option<Instant>,
    conversation_name: String,
    prompt_history: Vec<String>,
    prompt_history_index: Option<usize>,
    prompt_history_draft: String,
    next_local_tool_id: u64,
}

#[derive(Clone)]
struct PendingToolApproval {
    id: u64,
    request: ToolRequest,
    reason: String,
}

enum Panel {
    Help,
    ProviderMenu {
        selected: usize,
    },
    ProviderApiKey {
        provider_id: String,
        input: String,
    },
    ProviderModel {
        provider_id: String,
        api_key: String,
        selected: usize,
    },
    LoadMenu {
        names: Vec<String>,
        selected: usize,
    },
    DeleteMenu {
        names: Vec<String>,
        selected: usize,
    },
    Skills {
        skills: Vec<SkillSummary>,
    },
    Options {
        selected: usize,
    },
    OptionNumber {
        input: String,
        kind: NumberOption,
    },
    Access {
        selected: usize,
    },
    Stats,
    Context,
    ConfirmTool {
        id: u64,
        request: ToolRequest,
        reason: String,
    },
}

#[derive(Clone, Copy)]
enum NumberOption {
    Autocompact,
    MaxContext,
}

impl TuiApp {
    pub fn new(bus: EventBus, provider_id: String, provider_model: Option<String>) -> Self {
        Self {
            state: AppState::new(provider_id, provider_model),
            input: String::new(),
            bus,
            panel: None,
            pending_tool_approvals: VecDeque::new(),
            autocomplete_selected: 0,
            cursor_visible: true,
            conversation_scroll: 0,
            conversation_max_scroll: 0,
            follow_conversation: true,
            last_ctrl_c: None,
            conversation_name: default_conversation_name(),
            prompt_history: Vec::new(),
            prompt_history_index: None,
            prompt_history_draft: String::new(),
            next_local_tool_id: 1,
        }
    }

    pub fn tick(&mut self) {
        self.cursor_visible = !self.cursor_visible;
    }

    pub fn handle_event(&mut self, event: &Event) {
        self.state.handle_event(event);

        match event {
            Event::UserPromptSubmitted { .. }
            | Event::ModelStreamStarted
            | Event::ModelTokenReceived { .. }
            | Event::ModelStreamFinished { .. }
            | Event::ModelStreamFailed { .. }
            | Event::ConversationCleared
            | Event::ConversationLoaded { .. }
            | Event::ToolRunFinished { .. }
            | Event::ToolRunFailed { .. }
            | Event::ToolPatchFinished { .. }
            | Event::ToolPatchFailed { .. }
                if self.follow_conversation =>
            {
                self.scroll_conversation_to_bottom();
            }
            _ => {}
        }

        self.handle_conversation_persistence(event);

        match event {
            Event::ConversationLoaded { items, .. } => {
                self.rebuild_prompt_history_from_items(items);
            }
            Event::ConversationCleared => {
                self.prompt_history.clear();
                self.reset_prompt_history_navigation();
            }
            _ => {}
        }

        if let Event::ToolApprovalRequested {
            id,
            request,
            reason,
        } = event
        {
            self.queue_or_show_tool_approval(PendingToolApproval {
                id: *id,
                request: request.clone(),
                reason: reason.clone(),
            });
        }
    }

    pub fn handle_input(&mut self, input: InputEvent) {
        if self.panel.is_some() {
            self.handle_panel_input(input);
            return;
        }

        match input {
            InputEvent::Character(character) => {
                self.input.push(character);
                self.reset_autocomplete();
                self.reset_prompt_history_navigation();
            }
            InputEvent::Backspace => {
                self.input.pop();
                self.reset_autocomplete();
                self.reset_prompt_history_navigation();
            }
            InputEvent::Tab => {
                self.accept_autocomplete();
            }
            InputEvent::Submit => {
                let text = self.input.trim().to_owned();
                if !text.is_empty() && !self.state.is_streaming && !self.state.is_tool_running {
                    if self.should_accept_autocomplete_on_submit() {
                        self.accept_autocomplete();
                        return;
                    }

                    self.push_prompt_history(text.clone());
                    self.input.clear();
                    self.submit_prompt_or_command(text);
                }
            }
            InputEvent::Up => {
                if self.prompt_history_index.is_some() || !self.has_active_autocomplete() {
                    self.recall_previous_prompt();
                } else {
                    self.move_autocomplete_up();
                }
            }
            InputEvent::Down => {
                if self.prompt_history_index.is_some() || !self.has_active_autocomplete() {
                    self.recall_next_prompt();
                } else {
                    self.move_autocomplete_down();
                }
            }
            InputEvent::PageUp => {
                self.scroll_conversation_up(8);
            }
            InputEvent::PageDown => {
                self.scroll_conversation_down(8);
            }
            InputEvent::ScrollUp => {
                self.scroll_conversation_up(3);
            }
            InputEvent::ScrollDown => {
                self.scroll_conversation_down(3);
            }
            InputEvent::Home => {
                self.scroll_conversation_to_top();
            }
            InputEvent::End => {
                self.scroll_conversation_to_bottom();
            }
            InputEvent::Escape => {
                self.bus.send(Event::QuitRequested);
            }
            InputEvent::Quit => {
                self.handle_ctrl_c();
            }
        }
    }

    pub fn should_quit(&self) -> bool {
        self.state.should_quit
    }

    pub fn render(&mut self, frame: &mut Frame<'_>) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(3),
                Constraint::Length(1),
            ])
            .split(frame.area());

        let conversation_width = conversation_content_width(chunks[0]);
        let conversation_lines = self.conversation_lines(conversation_width);
        let conversation_scroll = self.effective_conversation_scroll(
            conversation_lines.len(),
            conversation_view_height(chunks[0]),
        );
        self.conversation_max_scroll = max_conversation_scroll(
            conversation_lines.len(),
            conversation_view_height(chunks[0]),
        );
        if self.follow_conversation {
            self.conversation_scroll = self.conversation_max_scroll;
        } else {
            self.conversation_scroll = self.conversation_scroll.min(self.conversation_max_scroll);
        }
        let conversation = Paragraph::new(conversation_lines)
            .block(
                Block::default()
                    .title(self.conversation_title())
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::DarkGray)),
            )
            .scroll((conversation_scroll, 0));

        let input = Paragraph::new(self.input_line()).block(
            Block::default()
                .title("Prompt")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan)),
        );

        let status = Paragraph::new(self.status_line());

        frame.render_widget(conversation, chunks[0]);
        frame.render_widget(input, chunks[1]);
        frame.render_widget(Clear, chunks[2]);
        frame.render_widget(status, chunks[2]);

        self.render_autocomplete(frame, chunks[1]);

        if let Some(panel) = &self.panel {
            self.render_panel(frame, panel);
        }
    }

    fn submit_prompt_or_command(&mut self, text: String) {
        let mut parts = text.split_whitespace();
        let command = parts.next().unwrap_or_default();
        let argument = parts.collect::<Vec<_>>().join(" ");

        match command {
            "/help" => {
                self.panel = Some(Panel::Help);
            }
            "/provider" => {
                self.panel = Some(Panel::ProviderMenu { selected: 0 });
            }
            "/new" => {
                self.conversation_name = default_conversation_name();
                self.bus.send(Event::ConversationCleared);
                self.scroll_conversation_to_bottom();
            }
            "/load" => {
                if argument.is_empty() {
                    self.open_load_menu();
                } else {
                    self.load_named_conversation(argument);
                }
            }
            "/delete" => {
                if argument.is_empty() {
                    self.open_delete_menu();
                } else {
                    self.delete_named_conversation(argument);
                }
            }
            "/btw" => {
                if argument.is_empty() {
                    self.bus.send(Event::CommandFailed {
                        error: "usage: /btw <follow-up prompt>".to_owned(),
                    });
                } else {
                    self.bus.send(Event::UserPromptSubmitted {
                        text: format!("By the way, {argument}"),
                    });
                }
            }
            "/diff" => {
                let prompt = if argument.is_empty() {
                    "@diff\n\nReview the current changes.".to_owned()
                } else {
                    format!("@diff\n\n{argument}")
                };
                self.bus.send(Event::UserPromptSubmitted { text: prompt });
            }
            "/goal" => {
                if argument.is_empty() {
                    self.bus.send(Event::CommandFailed {
                        error: "usage: /goal <goal>".to_owned(),
                    });
                } else {
                    self.bus.send(Event::UserPromptSubmitted {
                        text: format!("GOAL:\n{argument}\n\nUse the goal loop: plan, attempt with tools, evaluate completion, continue until complete."),
                    });
                }
            }
            "/compact" => {
                self.bus.send(Event::ConversationCompactRequested);
            }
            "/rollback" => {
                self.bus.send(Event::RollbackRequested);
            }
            "/run" => {
                if argument.is_empty() {
                    self.bus.send(Event::CommandFailed {
                        error: "usage: /run <shell command>".to_owned(),
                    });
                } else {
                    self.request_tool(ToolRequest::RunCommand {
                        command: argument,
                        purpose: CommandPurpose::Other,
                    });
                }
            }
            "/stats" => {
                self.panel = Some(Panel::Stats);
            }
            "/context" => {
                self.panel = Some(Panel::Context);
            }
            "/skills" => {
                self.open_skills_panel();
            }
            "/skill" => {
                self.submit_skill_prompt(argument);
            }
            "/options" => {
                self.handle_options_command(argument);
            }
            "/access" => {
                self.handle_access_command(argument);
            }
            _ if command.starts_with('/') => {
                self.bus.send(Event::CommandFailed {
                    error: format!("unknown command: {text}"),
                });
            }
            _ => {
                self.bus.send(Event::UserPromptSubmitted { text });
            }
        }
    }

    fn handle_panel_input(&mut self, input: InputEvent) {
        match input {
            InputEvent::Escape => {
                if let Some(Panel::ConfirmTool { id, request, .. }) = self.panel.take() {
                    self.bus.send(Event::ToolDenied { id, request });
                    self.show_next_tool_approval();
                } else {
                    self.panel = None;
                }
            }
            InputEvent::Quit => {
                self.handle_ctrl_c();
            }
            InputEvent::Tab
            | InputEvent::PageUp
            | InputEvent::PageDown
            | InputEvent::ScrollUp
            | InputEvent::ScrollDown
            | InputEvent::Home
            | InputEvent::End => {}
            InputEvent::Up => {
                if let Some(Panel::ProviderMenu { selected }) = &mut self.panel {
                    *selected = selected.saturating_sub(1);
                } else if let Some(Panel::LoadMenu { selected, .. }) = &mut self.panel {
                    *selected = selected.saturating_sub(1);
                } else if let Some(Panel::DeleteMenu { selected, .. }) = &mut self.panel {
                    *selected = selected.saturating_sub(1);
                } else if let Some(Panel::Options { selected }) = &mut self.panel {
                    *selected = selected.saturating_sub(1);
                } else if let Some(Panel::Access { selected }) = &mut self.panel {
                    *selected = selected.saturating_sub(1);
                } else if let Some(Panel::ProviderModel {
                    provider_id,
                    selected,
                    ..
                }) = &mut self.panel
                {
                    let last = provider_models(provider_id).len().saturating_sub(1);
                    *selected = selected.saturating_sub(1).min(last);
                }
            }
            InputEvent::Down => {
                if let Some(Panel::ProviderMenu { selected }) = &mut self.panel {
                    let last = provider_definitions().len().saturating_sub(1);
                    *selected = (*selected + 1).min(last);
                } else if let Some(Panel::LoadMenu { names, selected }) = &mut self.panel {
                    let last = names.len().saturating_sub(1);
                    *selected = (*selected + 1).min(last);
                } else if let Some(Panel::DeleteMenu { names, selected }) = &mut self.panel {
                    let last = names.len().saturating_sub(1);
                    *selected = (*selected + 1).min(last);
                } else if let Some(Panel::Options { selected }) = &mut self.panel {
                    *selected = (*selected + 1).min(option_count().saturating_sub(1));
                } else if let Some(Panel::Access { selected }) = &mut self.panel {
                    *selected = (*selected + 1).min(access_option_count().saturating_sub(1));
                } else if let Some(Panel::ProviderModel {
                    provider_id,
                    selected,
                    ..
                }) = &mut self.panel
                {
                    let last = provider_models(provider_id).len().saturating_sub(1);
                    *selected = (*selected + 1).min(last);
                }
            }
            InputEvent::Backspace => match &mut self.panel {
                Some(Panel::ProviderApiKey { input, .. }) => {
                    input.pop();
                }
                Some(Panel::OptionNumber { input, .. }) => {
                    input.pop();
                }
                _ => {}
            },
            InputEvent::Character(character) => match &mut self.panel {
                Some(Panel::ProviderMenu { selected }) if character.is_ascii_digit() => {
                    if let Some(index) = character.to_digit(10).map(|digit| digit as usize) {
                        if index > 0 && index <= provider_definitions().len() {
                            *selected = index - 1;
                        }
                    }
                }
                Some(Panel::ProviderApiKey { input, .. }) => {
                    input.push(character);
                }
                Some(Panel::OptionNumber { input, .. }) if character.is_ascii_digit() => {
                    input.push(character);
                }
                Some(Panel::LoadMenu { names, selected }) if character.is_ascii_digit() => {
                    if let Some(index) = character.to_digit(10).map(|digit| digit as usize) {
                        if index > 0 && index <= names.len() {
                            *selected = index - 1;
                        }
                    }
                }
                Some(Panel::DeleteMenu { names, selected }) if character.is_ascii_digit() => {
                    if let Some(index) = character.to_digit(10).map(|digit| digit as usize) {
                        if index > 0 && index <= names.len() {
                            *selected = index - 1;
                        }
                    }
                }
                Some(Panel::Options { selected }) if character.is_ascii_digit() => {
                    if let Some(index) = character.to_digit(10).map(|digit| digit as usize) {
                        if index > 0 && index <= option_count() {
                            *selected = index - 1;
                        }
                    }
                }
                Some(Panel::Access { selected }) if character.is_ascii_digit() => {
                    if let Some(index) = character.to_digit(10).map(|digit| digit as usize) {
                        if index > 0 && index <= access_option_count() {
                            *selected = index - 1;
                        }
                    }
                }
                Some(Panel::ProviderModel {
                    provider_id,
                    selected,
                    ..
                }) if character.is_ascii_digit() => {
                    if let Some(index) = character.to_digit(10).map(|digit| digit as usize) {
                        if index > 0 && index <= provider_models(provider_id).len() {
                            *selected = index - 1;
                        }
                    }
                }
                _ => {}
            },
            InputEvent::Submit => match self.panel.take() {
                Some(Panel::Help) => {}
                Some(Panel::Skills { .. }) => {}
                Some(Panel::Stats) => {}
                Some(Panel::Context) => {}
                Some(Panel::Access { selected }) => {
                    self.toggle_access_option(selected);
                    self.panel = Some(Panel::Access { selected });
                }
                Some(Panel::Options { selected }) => {
                    if selected == AUTOCOMPACT_OPTION_INDEX {
                        self.panel = Some(Panel::OptionNumber {
                            input: self
                                .state
                                .prompt_settings
                                .autocompact_threshold_chars
                                .to_string(),
                            kind: NumberOption::Autocompact,
                        });
                    } else if selected == MAX_CONTEXT_OPTION_INDEX {
                        self.panel = Some(Panel::OptionNumber {
                            input: self.state.prompt_settings.max_context_chars.to_string(),
                            kind: NumberOption::MaxContext,
                        });
                    } else {
                        self.toggle_option(selected);
                        self.panel = Some(Panel::Options { selected });
                    }
                }
                Some(Panel::OptionNumber { input, kind }) => {
                    self.save_number_option(input, kind);
                }
                Some(Panel::ConfirmTool { id, request, .. }) => {
                    self.bus.send(Event::ToolApproved { id, request });
                    self.show_next_tool_approval();
                }
                Some(Panel::LoadMenu { names, selected }) => {
                    if let Some(name) = names.get(selected) {
                        self.load_named_conversation(name.clone());
                    }
                }
                Some(Panel::DeleteMenu { names, selected }) => {
                    if let Some(name) = names.get(selected) {
                        self.delete_named_conversation(name.clone());
                    }
                }
                Some(Panel::ProviderMenu { selected }) => {
                    if let Some(provider) = provider_definitions().get(selected) {
                        self.start_provider_configuration(provider);
                    }
                }
                Some(Panel::ProviderApiKey { provider_id, input }) => {
                    let default_model = provider_definitions()
                        .iter()
                        .find(|provider| provider.id == provider_id)
                        .and_then(|provider| provider.default_model)
                        .unwrap_or_default();
                    let selected = provider_models(&provider_id)
                        .iter()
                        .position(|model| model.id == default_model)
                        .unwrap_or_default();

                    self.panel = Some(Panel::ProviderModel {
                        provider_id,
                        api_key: input,
                        selected,
                    });
                }
                Some(Panel::ProviderModel {
                    provider_id,
                    api_key,
                    selected,
                }) => {
                    let model = provider_models(&provider_id)
                        .get(selected)
                        .map(|model| model.id.to_owned());

                    self.bus.send(Event::ProviderConfigureRequested {
                        provider_id,
                        api_key: if api_key.is_empty() {
                            None
                        } else {
                            Some(api_key)
                        },
                        model,
                    });
                }
                None => {}
            },
        }
    }

    fn start_provider_configuration(&mut self, provider: &ProviderDefinition) {
        if provider.requires_api_key {
            self.panel = Some(Panel::ProviderApiKey {
                provider_id: provider.id.to_owned(),
                input: String::new(),
            });
        } else {
            let selected = provider
                .models
                .iter()
                .position(|model| Some(model.id) == provider.default_model)
                .unwrap_or_default();

            self.panel = Some(Panel::ProviderModel {
                provider_id: provider.id.to_owned(),
                api_key: String::new(),
                selected,
            });
        }
    }

    fn render_panel(&self, frame: &mut Frame<'_>, panel: &Panel) {
        let area = centered_rect(76, 70, frame.area());
        let lines = match panel {
            Panel::Help => self.help_lines(),
            Panel::ProviderMenu { selected } => self.provider_menu_lines(*selected),
            Panel::ProviderApiKey { provider_id, input } => {
                let masked_key = "*".repeat(input.len());
                vec![
                    Line::from(format!("Provider: {provider_id}")),
                    Line::from(""),
                    Line::from("Enter API key:"),
                    Line::from(masked_key),
                    Line::from(""),
                    Line::from("Enter continues | Esc cancels | Ctrl-C quits"),
                ]
            }
            Panel::ProviderModel {
                provider_id,
                selected,
                ..
            } => self.provider_model_lines(provider_id, *selected),
            Panel::LoadMenu { names, selected } => self.load_menu_lines(names, *selected),
            Panel::DeleteMenu { names, selected } => self.delete_menu_lines(names, *selected),
            Panel::Skills { skills } => self.skills_lines(skills),
            Panel::Options { selected } => self.options_lines(*selected),
            Panel::OptionNumber { input, kind } => self.option_number_lines(input, *kind),
            Panel::Access { selected } => self.access_lines(*selected),
            Panel::Stats => self.stats_lines(),
            Panel::Context => self.context_lines(),
            Panel::ConfirmTool {
                request, reason, ..
            } => self.confirm_tool_lines(request, reason),
        };

        let paragraph = Paragraph::new(lines)
            .block(
                Block::default()
                    .title("Command")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Magenta)),
            )
            .alignment(Alignment::Left)
            .wrap(Wrap { trim: false });

        frame.render_widget(Clear, area);
        frame.render_widget(paragraph, area);
    }

    fn help_lines(&self) -> Vec<Line<'static>> {
        let mut lines = vec![Line::from(vec![Span::styled(
            "Available options",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )])];

        for command in command_definitions() {
            lines.push(Line::from(vec![
                Span::styled(
                    command.name,
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("  {}", command.description)),
            ]));
        }

        lines.push(Line::from(""));
        lines.push(Line::from("Enter or Esc closes | Ctrl-C quits"));
        lines
    }

    fn provider_menu_lines(&self, selected: usize) -> Vec<Line<'static>> {
        let mut lines = vec![
            Line::from("Choose provider:"),
            Line::from(""),
            Line::from("Use Up/Down or number keys, then Enter."),
            Line::from(""),
        ];

        for (index, provider) in provider_definitions().iter().enumerate() {
            let marker = if index == selected { ">" } else { " " };
            let key_label = if provider.requires_api_key {
                "requires API key"
            } else {
                "no API key"
            };

            lines.push(Line::from(vec![
                Span::styled(
                    format!("{marker} {}. {}", index + 1, provider.name),
                    Style::default()
                        .fg(if index == selected {
                            Color::Yellow
                        } else {
                            Color::Cyan
                        })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(" ({key_label})")),
            ]));
            lines.push(Line::from(format!("   {}", provider.description)));
        }

        lines.push(Line::from(""));
        lines.push(Line::from("Esc cancels | Ctrl-C quits"));
        lines
    }

    fn provider_model_lines(&self, provider_id: &str, selected: usize) -> Vec<Line<'static>> {
        let mut lines = vec![
            Line::from(format!("Provider: {provider_id}")),
            Line::from(""),
            Line::from("Choose model:"),
            Line::from(""),
        ];

        for (index, model) in provider_models(provider_id).iter().enumerate() {
            let marker = if index == selected { ">" } else { " " };
            lines.push(Line::from(vec![Span::styled(
                format!("{marker} {}. {}", index + 1, model.id),
                Style::default()
                    .fg(if index == selected {
                        Color::Yellow
                    } else {
                        Color::Cyan
                    })
                    .add_modifier(Modifier::BOLD),
            )]));
            lines.push(Line::from(format!("   {}", model.description)));
        }

        lines.push(Line::from(""));
        lines.push(Line::from(
            "Use Up/Down or number keys | Enter applies | Esc cancels",
        ));
        lines
    }

    fn load_menu_lines(&self, names: &[String], selected: usize) -> Vec<Line<'static>> {
        let mut lines = vec![
            Line::from("Load conversation:"),
            Line::from(""),
            Line::from("Use Up/Down or number keys, then Enter."),
            Line::from(""),
        ];

        if names.is_empty() {
            lines.push(Line::from("No saved conversations found."));
        } else {
            for (index, name) in names.iter().enumerate() {
                let marker = if index == selected { ">" } else { " " };
                lines.push(Line::from(vec![Span::styled(
                    format!("{marker} {}. {name}", index + 1),
                    Style::default()
                        .fg(if index == selected {
                            Color::Yellow
                        } else {
                            Color::Cyan
                        })
                        .add_modifier(Modifier::BOLD),
                )]));
            }
        }

        lines.push(Line::from(""));
        lines.push(Line::from("Enter loads | Esc cancels | Ctrl-C quits"));
        lines
    }

    fn delete_menu_lines(&self, names: &[String], selected: usize) -> Vec<Line<'static>> {
        let mut lines = vec![
            Line::from("Delete conversation:"),
            Line::from(""),
            Line::from("Use Up/Down or number keys, then Enter."),
            Line::from(""),
        ];

        if names.is_empty() {
            lines.push(Line::from("No saved conversations found."));
        } else {
            for (index, name) in names.iter().enumerate() {
                let marker = if index == selected { ">" } else { " " };
                lines.push(Line::from(vec![Span::styled(
                    format!("{marker} {}. {name}", index + 1),
                    Style::default()
                        .fg(if index == selected {
                            Color::Yellow
                        } else {
                            Color::Red
                        })
                        .add_modifier(Modifier::BOLD),
                )]));
            }
        }

        lines.push(Line::from(""));
        lines.push(Line::from("Enter deletes | Esc cancels | Ctrl-C quits"));
        lines
    }

    fn skills_lines(&self, skills: &[SkillSummary]) -> Vec<Line<'static>> {
        let mut lines = vec![
            Line::from(vec![Span::styled(
                "Callable Markdown skills",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )]),
            Line::from(""),
        ];

        if skills.is_empty() {
            lines.push(Line::from("No skills found in ./skills."));
        } else {
            for skill in skills {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("${}", skill.name),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!("  {}", skill.description)),
                ]));
            }
        }

        lines.push(Line::from(""));
        lines.push(Line::from("Use $name in a prompt, or /skill name prompt"));
        lines.push(Line::from("Enter or Esc closes | Ctrl-C quits"));
        lines
    }

    fn options_lines(&self, selected: usize) -> Vec<Line<'static>> {
        let mut lines = vec![
            Line::from(vec![Span::styled(
                "Options",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )]),
            Line::from(""),
            Line::from(""),
        ];

        for (index, option) in option_rows(&self.state.prompt_settings).iter().enumerate() {
            let marker = if index == selected { ">" } else { " " };
            let indicator = option.value.clone().unwrap_or_else(|| {
                if option.enabled {
                    "●".to_owned()
                } else {
                    "○".to_owned()
                }
            });
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{marker} {indicator} {}", option.label),
                    Style::default()
                        .fg(if index == selected {
                            Color::Yellow
                        } else {
                            Color::Cyan
                        })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("  {}", option.description)),
            ]));
        }

        lines.push(Line::from(""));
        lines.push(Line::from(
            "Use Up/Down or number keys | Enter toggles/edits | Esc closes",
        ));
        lines
    }

    fn option_number_lines(&self, input: &str, kind: NumberOption) -> Vec<Line<'static>> {
        let (title, description, helper) = match kind {
            NumberOption::Autocompact => (
                "Autocompact Threshold",
                "Approximate character count before older conversation turns are folded into prompt DSL.",
                "Use 0 to disable automatic compaction.",
            ),
            NumberOption::MaxContext => (
                "Max Context",
                "Approximate character budget for request messages before recent history is trimmed.",
                "Cheap mode uses 12000 chars regardless of this value.",
            ),
        };

        vec![
            Line::from(vec![Span::styled(
                title,
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )]),
            Line::from(""),
            Line::from(description),
            Line::from(helper),
            Line::from(""),
            Line::from(vec![
                Span::styled("chars: ", Style::default().fg(Color::Cyan)),
                Span::styled(input.to_owned(), Style::default().fg(Color::White)),
            ]),
            Line::from(""),
            Line::from("Enter saves | Esc cancels | Ctrl-C quits"),
        ]
    }

    fn access_lines(&self, selected: usize) -> Vec<Line<'static>> {
        let mut lines = vec![
            Line::from(vec![Span::styled(
                "Access",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )]),
            Line::from(""),
            Line::from(""),
        ];

        for (index, option) in access_rows(&self.state.access_settings).iter().enumerate() {
            let marker = if index == selected { ">" } else { " " };
            let circle = if option.enabled { "●" } else { "○" };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{marker} {circle} {}", option.label),
                    Style::default()
                        .fg(if index == selected {
                            Color::Yellow
                        } else {
                            Color::Cyan
                        })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("  {}", option.description)),
            ]));
        }

        lines.push(Line::from(""));
        lines.push(Line::from(
            "Use Up/Down or number keys | Enter toggles | Esc closes",
        ));
        lines
    }

    fn stats_lines(&self) -> Vec<Line<'static>> {
        let (user_turns, assistant_turns, system_turns) =
            conversation_role_counts(&self.state.conversation);
        let stats_quality = if self.state.usage_stats_available {
            "available for this saved conversation"
        } else {
            "legacy save: prior usage unavailable; new requests will be tracked"
        };
        let provider_model = self
            .state
            .provider_model
            .as_ref()
            .map(|model| format!("{}:{model}", self.state.provider_id))
            .unwrap_or_else(|| self.state.provider_id.clone());
        let agent = self
            .state
            .agent_phase
            .as_ref()
            .map(|phase| format!("{phase} #{}", self.state.agent_iterations))
            .unwrap_or_else(|| "idle".to_owned());
        let budget_percent = if self.state.max_context_chars == 0 {
            0
        } else {
            (self.state.estimated_next_input_chars * 100 / self.state.max_context_chars).min(999)
        };
        let budget_hint = if self.state.estimated_next_input_chars > self.state.max_context_chars
            && self.state.prompt_settings.effective_budget_preset() != BudgetPreset::Cheap
        {
            "cheap mode recommended"
        } else {
            "within configured budget"
        };

        vec![
            Line::from(vec![Span::styled(
                "Conversation Stats",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )]),
            Line::from(""),
            Line::from(vec![
                Span::styled("session: ", Style::default().fg(Color::Cyan)),
                Span::raw(self.conversation_name.clone()),
            ]),
            Line::from(vec![
                Span::styled("provider: ", Style::default().fg(Color::Cyan)),
                Span::raw(provider_model),
            ]),
            Line::from(vec![
                Span::styled("stats: ", Style::default().fg(Color::Cyan)),
                Span::raw(stats_quality),
            ]),
            Line::from(""),
            Line::from(format!("requests: {}", self.state.request_count)),
            Line::from(format!(
                "last request: {} input / {} output tokens | ${:.6}",
                self.state.input_tokens, self.state.output_tokens, self.state.last_request_cost_usd
            )),
            Line::from(format!(
                "conversation total: {} input / {} output tokens | ${:.6}",
                self.state.total_input_tokens,
                self.state.total_output_tokens,
                self.state.total_cost_usd
            )),
            Line::from(format!(
                "estimated next input: {} tokens | ${:.6}",
                self.state.estimated_next_input_tokens, self.state.estimated_next_input_cost_usd
            )),
            Line::from(format!(
                "budget preset: {}",
                self.state
                    .prompt_settings
                    .effective_budget_preset()
                    .as_str()
            )),
            Line::from(format!(
                "budget: {} / {} chars ({budget_percent}%) | {budget_hint}",
                self.state.estimated_next_input_chars, self.state.max_context_chars
            )),
            Line::from(""),
            Line::from(format!(
                "visible turns: {user_turns} user / {assistant_turns} assistant / {system_turns} system"
            )),
            Line::from(format!(
                "runtime: stream {} | tool {} | agent {agent}",
                if self.state.is_streaming {
                    "active"
                } else {
                    "idle"
                },
                if self.state.is_tool_running {
                    "active"
                } else {
                    "idle"
                }
            )),
            Line::from(""),
            Line::from("Enter or Esc closes | Ctrl-C quits"),
        ]
    }

    fn context_lines(&self) -> Vec<Line<'static>> {
        let preview_prompt = if self.input.trim().is_empty() {
            "context preview".to_owned()
        } else {
            self.input.trim().to_owned()
        };
        let report = ContextEngine::default()
            .preview_context(
                preview_prompt,
                "",
                &self.state.conversation,
                &self.state.conversation_facts,
            )
            .unwrap_or_else(|_| self.state.last_context_report.clone().unwrap_or_default());
        let budget_percent = if report.max_context_chars == 0 {
            0
        } else {
            (report.input_chars * 100 / report.max_context_chars).min(999)
        };
        let facts = &self.state.conversation_facts;

        let mut lines = vec![
            Line::from(vec![Span::styled(
                "Context Preview",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )]),
            Line::from(""),
            Line::from(format!("budget preset: {}", report.budget_preset.as_str())),
            Line::from(format!(
                "estimated input: {} chars / {} tokens",
                report.input_chars, report.input_tokens
            )),
            Line::from(format!(
                "budget used: {} / {} chars ({budget_percent}%)",
                report.input_chars, report.max_context_chars
            )),
            Line::from(""),
            Line::from(format!("system prompt: {} chars", report.system_chars)),
            Line::from(format!("conversation facts: {} chars", report.facts_chars)),
            Line::from(format!(
                "compacted context: {} chars",
                report.compacted_context_chars
            )),
            Line::from(format!(
                "recent turns: {} raw / {} included / {} dropped",
                report.raw_recent_turns, report.included_recent_turns, report.dropped_recent_turns
            )),
            Line::from(""),
            Line::from(format!(
                "facts: {} total / {} files / {} commands / {} errors / {} preferences",
                facts.total_items(),
                facts.files.len(),
                facts.commands.len(),
                facts.errors.len(),
                facts.preferences.len()
            )),
            Line::from("references:"),
        ];

        if report.references.is_empty() {
            lines.push(Line::from(
                "  none; @diff and @file are included only when present in the prompt",
            ));
        } else {
            for reference in report.references {
                lines.push(Line::from(format!("  - {reference}")));
            }
        }

        lines.push(Line::from("loaded skills:"));
        if report.loaded_skills.is_empty() {
            lines.push(Line::from("  none"));
        } else {
            lines.push(Line::from(format!("  {}", report.loaded_skills.join(", "))));
        }

        lines.extend([
            Line::from(""),
            Line::from("Enter or Esc closes | Ctrl-C quits"),
        ]);
        lines
    }

    fn confirm_tool_lines(&self, request: &ToolRequest, reason: &str) -> Vec<Line<'static>> {
        let mut lines = vec![
            Line::from(vec![Span::styled(
                "Confirm Tool Access",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )]),
            Line::from(""),
            Line::from(reason.to_owned()),
            Line::from(""),
        ];

        match request {
            ToolRequest::RunCommand { command, purpose } => {
                lines.push(Line::from("Run command:"));
                lines.push(Line::from(command.clone()));
                lines.push(Line::from(format!("Purpose: {}", purpose.as_str())));
            }
            ToolRequest::WriteFile { path, content } => {
                lines.push(Line::from("Write file:"));
                lines.push(Line::from(path.clone()));
                lines.push(Line::from(format!("{} bytes", content.len())));
            }
            ToolRequest::ApplyPatch { patch } => {
                lines.push(Line::from("Apply patch:"));
                lines.push(Line::from(format!("{} bytes", patch.len())));
            }
            ToolRequest::RollbackLastChange { summary } => {
                lines.push(Line::from("Rollback last change:"));
                lines.push(Line::from(summary.clone()));
            }
        }

        lines.push(Line::from(""));
        lines.push(Line::from("Enter approves | Esc denies | Ctrl-C quits"));
        lines
    }

    fn open_load_menu(&mut self) {
        match list_conversations() {
            Ok(names) => {
                self.panel = Some(Panel::LoadMenu { names, selected: 0 });
            }
            Err(error) => {
                self.bus.send(Event::ConversationPersistenceFailed {
                    error: error.to_string(),
                });
            }
        }
    }

    fn open_delete_menu(&mut self) {
        match list_conversations() {
            Ok(names) => {
                self.panel = Some(Panel::DeleteMenu { names, selected: 0 });
            }
            Err(error) => {
                self.bus.send(Event::ConversationPersistenceFailed {
                    error: error.to_string(),
                });
            }
        }
    }

    fn open_skills_panel(&mut self) {
        match default_skill_library().list() {
            Ok(skills) => {
                self.panel = Some(Panel::Skills { skills });
            }
            Err(error) => {
                self.bus.send(Event::CommandFailed {
                    error: error.to_string(),
                });
            }
        }
    }

    fn submit_skill_prompt(&mut self, argument: String) {
        let mut parts = argument.split_whitespace();
        let Some(skill_name) = parts.next() else {
            self.bus.send(Event::CommandFailed {
                error: "usage: /skill <name> <prompt>".to_owned(),
            });
            return;
        };

        let prompt = parts.collect::<Vec<_>>().join(" ");
        if prompt.is_empty() {
            self.bus.send(Event::CommandFailed {
                error: "usage: /skill <name> <prompt>".to_owned(),
            });
            return;
        }

        self.bus.send(Event::UserPromptSubmitted {
            text: format!("${skill_name}\n\n{prompt}"),
        });
    }

    fn handle_options_command(&mut self, argument: String) {
        if argument.is_empty() {
            self.panel = Some(Panel::Options { selected: 0 });
            return;
        }

        let mut settings = self.state.prompt_settings.clone();
        let mut parts = argument.split_whitespace();
        let command = parts.next().unwrap_or_default();

        match command {
            "caveman" => {
                settings.caveman_mode = parse_option_toggle(parts.next(), settings.caveman_mode);
            }
            "dsl" => {
                settings.dsl_mode = parse_option_toggle(parts.next(), settings.dsl_mode);
            }
            "girlfriend" => {
                settings.girlfriend_mode =
                    parse_option_toggle(parts.next(), settings.girlfriend_mode);
            }
            "cheap" => {
                let enabled = parse_option_toggle(parts.next(), settings.cheap_mode);
                settings.cheap_mode = enabled;
                if enabled {
                    settings.budget_preset = BudgetPreset::Cheap;
                    settings.caveman_mode = true;
                    settings.dsl_mode = true;
                    settings.girlfriend_mode = false;
                    settings.max_context_chars = 12_000;
                } else {
                    settings.budget_preset = BudgetPreset::Balanced;
                    settings.max_context_chars = 16_000;
                }
            }
            "budget" => {
                let Some(value) = parts.next() else {
                    self.bus.send(Event::PromptSettingsFailed {
                        error: "usage: /options budget <cheap|balanced|thorough>".to_owned(),
                    });
                    return;
                };

                let Some(preset) = parse_budget_preset(value) else {
                    self.bus.send(Event::PromptSettingsFailed {
                        error: "budget must be cheap, balanced, or thorough".to_owned(),
                    });
                    return;
                };

                apply_budget_preset(&mut settings, preset);
            }
            "compact" | "autocompact" => {
                let Some(value) = parts.next() else {
                    self.bus.send(Event::PromptSettingsFailed {
                        error: "usage: /options compact <chars>".to_owned(),
                    });
                    return;
                };

                let Ok(threshold) = value.parse::<usize>() else {
                    self.bus.send(Event::PromptSettingsFailed {
                        error: "autocompact threshold must be a number".to_owned(),
                    });
                    return;
                };

                settings.autocompact_threshold_chars = threshold;
            }
            "context" | "max-context" | "max_context" => {
                let Some(value) = parts.next() else {
                    self.bus.send(Event::PromptSettingsFailed {
                        error: "usage: /options max-context <chars>".to_owned(),
                    });
                    return;
                };

                let Ok(max_context_chars) = value.parse::<usize>() else {
                    self.bus.send(Event::PromptSettingsFailed {
                        error: "max context must be a number".to_owned(),
                    });
                    return;
                };

                settings.max_context_chars = max_context_chars;
                if max_context_chars != 12_000 {
                    settings.cheap_mode = false;
                }
            }
            "reset" => {
                settings = PromptSettings::default();
            }
            _ => {
                self.bus.send(Event::PromptSettingsFailed {
                    error: "usage: /options or /options budget <cheap|balanced|thorough> or /options <cheap|caveman|dsl|girlfriend> [on|off|toggle] or /options compact <chars> or /options max-context <chars>"
                        .to_owned(),
                });
                return;
            }
        }

        match save_prompt_settings(&settings) {
            Ok(()) => {
                self.bus.send(Event::PromptSettingsUpdated { settings });
            }
            Err(error) => {
                self.bus.send(Event::PromptSettingsFailed {
                    error: error.to_string(),
                });
            }
        }
    }

    fn handle_access_command(&mut self, argument: String) {
        if argument.is_empty() {
            self.panel = Some(Panel::Access { selected: 0 });
            return;
        }

        let mut settings = self.state.access_settings.clone();
        let mut parts = argument.split_whitespace();
        match (parts.next(), parts.next(), parts.next()) {
            (Some("run" | "command" | "commands"), Some(value), None) => {
                settings.require_command_confirmation =
                    parse_option_toggle(Some(value), settings.require_command_confirmation);
                self.save_access_settings(settings);
            }
            (Some("write" | "file" | "files"), Some(value), None) => {
                settings.require_file_write_confirmation =
                    parse_option_toggle(Some(value), settings.require_file_write_confirmation);
                self.save_access_settings(settings);
            }
            (Some("all" | "confirm"), Some(value), None) => {
                let all_enabled = settings.require_command_confirmation
                    && settings.require_file_write_confirmation;
                let enabled = parse_option_toggle(Some(value), all_enabled);
                settings.require_command_confirmation = enabled;
                settings.require_file_write_confirmation = enabled;
                self.save_access_settings(settings);
            }
            _ => {
                self.bus.send(Event::AccessSettingsFailed {
                    error: "usage: /access or /access <run|write|all> <on|off|toggle>".to_owned(),
                });
            }
        }
    }

    fn save_access_settings(&mut self, settings: AccessSettings) {
        match save_access_settings(&settings) {
            Ok(()) => self.bus.send(Event::AccessSettingsUpdated { settings }),
            Err(error) => self.bus.send(Event::AccessSettingsFailed {
                error: error.to_string(),
            }),
        }
    }

    fn request_tool(&mut self, request: ToolRequest) {
        let id = self.next_local_tool_id;
        self.next_local_tool_id += 1;

        if self
            .state
            .access_settings
            .requires_confirmation_for(&request)
        {
            self.queue_or_show_tool_approval(PendingToolApproval {
                id,
                request,
                reason: "tool access requires confirmation".to_owned(),
            });
        } else {
            self.bus.send(Event::ToolApproved { id, request });
        }
    }

    fn queue_or_show_tool_approval(&mut self, approval: PendingToolApproval) {
        if self.panel.is_some() {
            self.pending_tool_approvals.push_back(approval);
            return;
        }

        self.panel = Some(Panel::ConfirmTool {
            id: approval.id,
            request: approval.request,
            reason: approval.reason,
        });
    }

    fn show_next_tool_approval(&mut self) {
        if let Some(approval) = self.pending_tool_approvals.pop_front() {
            self.panel = Some(Panel::ConfirmTool {
                id: approval.id,
                request: approval.request,
                reason: approval.reason,
            });
        }
    }

    fn toggle_option(&mut self, selected: usize) {
        let mut settings = self.state.prompt_settings.clone();

        match selected {
            0 => {
                let next = match settings.effective_budget_preset() {
                    BudgetPreset::Cheap => BudgetPreset::Balanced,
                    BudgetPreset::Balanced => BudgetPreset::Thorough,
                    BudgetPreset::Thorough => BudgetPreset::Cheap,
                };
                apply_budget_preset(&mut settings, next);
            }
            1 => settings.caveman_mode = !settings.caveman_mode,
            2 => settings.dsl_mode = !settings.dsl_mode,
            3 => settings.girlfriend_mode = !settings.girlfriend_mode,
            _ => return,
        }

        match save_prompt_settings(&settings) {
            Ok(()) => {
                self.bus.send(Event::PromptSettingsUpdated { settings });
            }
            Err(error) => {
                self.bus.send(Event::PromptSettingsFailed {
                    error: error.to_string(),
                });
            }
        }
    }

    fn save_number_option(&mut self, input: String, kind: NumberOption) {
        let value = match input.trim().parse::<usize>() {
            Ok(value) => value,
            Err(_) => {
                self.bus.send(Event::PromptSettingsFailed {
                    error: "option value must be a number".to_owned(),
                });
                self.panel = Some(Panel::Options {
                    selected: match kind {
                        NumberOption::Autocompact => AUTOCOMPACT_OPTION_INDEX,
                        NumberOption::MaxContext => MAX_CONTEXT_OPTION_INDEX,
                    },
                });
                return;
            }
        };

        let mut settings = self.state.prompt_settings.clone();
        match kind {
            NumberOption::Autocompact => settings.autocompact_threshold_chars = value,
            NumberOption::MaxContext => {
                settings.max_context_chars = value;
                if value != 12_000 {
                    settings.cheap_mode = false;
                }
            }
        }
        match save_prompt_settings(&settings) {
            Ok(()) => {
                self.bus.send(Event::PromptSettingsUpdated { settings });
            }
            Err(error) => {
                self.bus.send(Event::PromptSettingsFailed {
                    error: error.to_string(),
                });
            }
        }
    }

    fn toggle_access_option(&mut self, selected: usize) {
        let mut settings = self.state.access_settings.clone();

        match selected {
            0 => {
                settings.require_command_confirmation = !settings.require_command_confirmation;
            }
            1 => {
                settings.require_file_write_confirmation =
                    !settings.require_file_write_confirmation;
            }
            _ => return,
        }

        self.save_access_settings(settings);
    }

    fn load_named_conversation(&mut self, name: String) {
        match load_saved_conversation(&name) {
            Ok(record) => {
                self.bus.send(Event::ConversationLoaded {
                    name,
                    items: record.items,
                    usage: record.usage,
                    usage_available: record.usage_available,
                    facts: record.facts,
                });
                self.scroll_conversation_to_bottom();
            }
            Err(error) => {
                self.bus.send(Event::ConversationPersistenceFailed {
                    error: error.to_string(),
                });
            }
        }
    }

    fn delete_named_conversation(&mut self, name: String) {
        match delete_conversation(&name) {
            Ok(()) => {
                let deleted_current = name == self.conversation_name;
                self.bus.send(Event::ConversationDeleted { name });
                if deleted_current {
                    self.conversation_name = default_conversation_name();
                    self.bus.send(Event::ConversationCleared);
                }
            }
            Err(error) => {
                self.bus.send(Event::ConversationPersistenceFailed {
                    error: error.to_string(),
                });
            }
        }
    }

    fn autosave_current_conversation(&mut self) {
        if self.state.conversation.is_empty() && self.state.current_response.is_empty() {
            return;
        }

        let record = ConversationRecord {
            items: self.state.conversation.clone(),
            usage: self.state.usage_stats(),
            usage_available: true,
            facts: self.state.conversation_facts.clone(),
        };

        match save_conversation(&self.conversation_name, &record) {
            Ok(()) => {
                self.bus.send(Event::ConversationSaved {
                    name: self.conversation_name.clone(),
                });
            }
            Err(error) => {
                self.bus.send(Event::ConversationPersistenceFailed {
                    error: error.to_string(),
                });
            }
        }
    }

    fn handle_conversation_persistence(&mut self, event: &Event) {
        match event {
            Event::ConversationLoaded { name, .. } => {
                self.conversation_name = name.clone();
            }
            Event::UserPromptSubmitted { .. }
            | Event::ModelStreamFinished { .. }
            | Event::ModelStreamFailed { .. }
            | Event::ModelStreamInterrupted
            | Event::ConversationCleared
            | Event::RollbackFinished { .. }
            | Event::RollbackFailed { .. }
            | Event::ToolRunFinished { .. }
            | Event::ToolRunFailed { .. }
            | Event::ToolPatchFinished { .. }
            | Event::ToolPatchFailed { .. } => {
                self.autosave_current_conversation();
            }
            _ => {}
        }
    }

    fn rebuild_prompt_history_from_items(
        &mut self,
        items: &[crate::core::state::ConversationItem],
    ) {
        self.prompt_history = items
            .iter()
            .filter(|item| matches!(item.role, MessageRole::User))
            .map(|item| item.content.clone())
            .collect();
        self.reset_prompt_history_navigation();
    }

    fn conversation_lines(&self, width: u16) -> Vec<Line<'static>> {
        let mut lines = Vec::new();

        for item in &self.state.conversation {
            let label = match item.role {
                MessageRole::System => "system",
                MessageRole::User => "you",
                MessageRole::Assistant => "assistant",
            };

            lines.push(Line::from(vec![Span::styled(
                format!("{label}:"),
                role_style(&item.role).add_modifier(Modifier::BOLD),
            )]));

            if matches!(item.role, MessageRole::Assistant) {
                lines.extend(markdown_lines(&item.content, width));
            } else {
                lines.extend(
                    item.content
                        .lines()
                        .flat_map(|line| wrap_plain_line(line, width, role_style(&item.role))),
                );
            }
            lines.push(Line::from(""));
        }

        if self.state.is_streaming || !self.state.current_response.is_empty() {
            lines.push(Line::from(vec![Span::styled(
                "assistant:",
                role_style(&MessageRole::Assistant).add_modifier(Modifier::BOLD),
            )]));
            lines.extend(markdown_lines(&self.state.current_response, width));
        }

        lines
    }

    fn status_line(&self) -> Line<'static> {
        let stream_status = if self.state.is_tool_running {
            "tool"
        } else if self.state.is_streaming {
            "streaming"
        } else {
            "idle"
        };

        let mut spans = vec![
            Span::styled(stream_status, Style::default().fg(Color::Green)),
            Span::raw(" | provider: "),
            Span::styled(
                self.state.provider_id.clone(),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                self.state
                    .provider_model
                    .as_ref()
                    .map(|model| format!(":{model}"))
                    .unwrap_or_default(),
                Style::default().fg(Color::Cyan),
            ),
            Span::raw(format!(
                " | session: {} | last: {}/{} tok ${:.4} | total: {}/{} tok ${:.4} | next in: {} tok ${:.4} | ",
                self.conversation_name,
                self.state.input_tokens,
                self.state.output_tokens,
                self.state.last_request_cost_usd,
                self.state.total_input_tokens,
                self.state.total_output_tokens,
                self.state.total_cost_usd,
                self.state.estimated_next_input_tokens,
                self.state.estimated_next_input_cost_usd
            )),
            Span::styled("/help", Style::default().fg(Color::Yellow)),
        ];

        if let Some(phase) = &self.state.agent_phase {
            spans.push(Span::raw(" | agent: "));
            spans.push(Span::styled(
                format!("{phase} #{}", self.state.agent_iterations),
                Style::default().fg(Color::Magenta),
            ));
        }

        if let Some(message) = &self.state.status_message {
            spans.push(Span::raw(" | "));
            spans.push(Span::styled(
                message.clone(),
                Style::default().fg(Color::LightBlue),
            ));
        }

        Line::from(spans)
    }

    fn input_line(&self) -> Line<'static> {
        let cursor_style = if self.cursor_visible {
            Style::default().bg(Color::Cyan).fg(Color::Black)
        } else {
            Style::default()
        };

        Line::from(vec![
            Span::styled(self.input.clone(), Style::default().fg(Color::White)),
            Span::styled(" ", cursor_style),
        ])
    }

    fn render_autocomplete(&self, frame: &mut Frame<'_>, input_area: Rect) {
        let suggestions = self.autocomplete_suggestions();

        if suggestions.is_empty() || self.panel.is_some() {
            return;
        }

        let height = (suggestions.len() as u16 + 2).min(8);
        let y = input_area.y.saturating_sub(height);
        let area = Rect {
            x: input_area.x,
            y,
            width: input_area.width,
            height,
        };
        let lines = suggestions
            .iter()
            .enumerate()
            .map(|(index, suggestion)| {
                let marker = if index == self.autocomplete_selected {
                    ">"
                } else {
                    " "
                };
                Line::from(vec![
                    Span::styled(
                        format!("{marker} {}", suggestion.insert_text),
                        Style::default()
                            .fg(if index == self.autocomplete_selected {
                                Color::Yellow
                            } else {
                                Color::Cyan
                            })
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!("  {}", suggestion.description)),
                ])
            })
            .collect::<Vec<_>>();

        let popup = Paragraph::new(lines).block(
            Block::default()
                .title("Complete")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan)),
        );

        frame.render_widget(Clear, area);
        frame.render_widget(popup, area);
    }

    fn command_suggestions(&self) -> Vec<&'static crate::core::commands::CommandDefinition> {
        if !self.input.starts_with('/') {
            return Vec::new();
        }

        command_definitions()
            .iter()
            .filter(|command| command.name.starts_with(self.input.as_str()))
            .collect()
    }

    fn autocomplete_suggestions(&self) -> Vec<AutocompleteSuggestion> {
        if self.current_file_reference().is_some() {
            return self.file_suggestions();
        }

        self.command_suggestions()
            .into_iter()
            .map(|command| AutocompleteSuggestion {
                insert_text: command.name.to_owned(),
                description: command.description.to_owned(),
            })
            .collect()
    }

    fn has_active_autocomplete(&self) -> bool {
        self.input.starts_with('/') || self.current_file_reference().is_some()
    }

    fn reset_autocomplete(&mut self) {
        let len = self.autocomplete_suggestions().len();
        if len == 0 {
            self.autocomplete_selected = 0;
        } else {
            self.autocomplete_selected = self.autocomplete_selected.min(len - 1);
        }
    }

    fn move_autocomplete_up(&mut self) {
        if self.autocomplete_suggestions().is_empty() {
            return;
        }

        self.autocomplete_selected = self.autocomplete_selected.saturating_sub(1);
    }

    fn move_autocomplete_down(&mut self) {
        let len = self.autocomplete_suggestions().len();
        if len == 0 {
            return;
        }

        self.autocomplete_selected = (self.autocomplete_selected + 1).min(len - 1);
    }

    fn accept_autocomplete(&mut self) {
        let suggestions = self.autocomplete_suggestions();
        if let Some(suggestion) = suggestions.get(self.autocomplete_selected) {
            self.replace_current_completion(&suggestion.insert_text);
            self.autocomplete_selected = 0;
            self.reset_prompt_history_navigation();
        }
    }

    fn should_accept_autocomplete_on_submit(&self) -> bool {
        self.autocomplete_suggestions()
            .get(self.autocomplete_selected)
            .is_some_and(|suggestion| {
                self.current_completion_text()
                    .is_some_and(|current| current != suggestion.insert_text)
            })
    }

    fn push_prompt_history(&mut self, text: String) {
        if self.prompt_history.last() != Some(&text) {
            self.prompt_history.push(text);
        }

        const MAX_PROMPT_HISTORY: usize = 100;
        if self.prompt_history.len() > MAX_PROMPT_HISTORY {
            let overflow = self.prompt_history.len() - MAX_PROMPT_HISTORY;
            self.prompt_history.drain(0..overflow);
        }

        self.reset_prompt_history_navigation();
    }

    fn recall_previous_prompt(&mut self) {
        if self.prompt_history.is_empty() {
            return;
        }

        let index = match self.prompt_history_index {
            Some(index) => index.saturating_sub(1),
            None => {
                self.prompt_history_draft = self.input.clone();
                self.prompt_history.len() - 1
            }
        };

        self.prompt_history_index = Some(index);
        self.input = self.prompt_history[index].clone();
        self.reset_autocomplete();
    }

    fn recall_next_prompt(&mut self) {
        let Some(index) = self.prompt_history_index else {
            return;
        };

        if index + 1 < self.prompt_history.len() {
            let next_index = index + 1;
            self.prompt_history_index = Some(next_index);
            self.input = self.prompt_history[next_index].clone();
        } else {
            self.prompt_history_index = None;
            self.input = std::mem::take(&mut self.prompt_history_draft);
        }

        self.reset_autocomplete();
    }

    fn reset_prompt_history_navigation(&mut self) {
        self.prompt_history_index = None;
        self.prompt_history_draft.clear();
    }

    fn scroll_conversation_up(&mut self, amount: u16) {
        if self.follow_conversation {
            self.conversation_scroll = self.conversation_max_scroll;
        }

        self.conversation_scroll = self.conversation_scroll.saturating_sub(amount);
        self.follow_conversation = false;
    }

    fn scroll_conversation_down(&mut self, amount: u16) {
        self.conversation_scroll = self
            .conversation_scroll
            .saturating_add(amount)
            .min(self.conversation_max_scroll);
        self.follow_conversation = false;

        if self.conversation_scroll >= self.conversation_max_scroll {
            self.follow_conversation = true;
        }
    }

    fn scroll_conversation_to_top(&mut self) {
        self.conversation_scroll = 0;
        self.follow_conversation = false;
    }

    fn scroll_conversation_to_bottom(&mut self) {
        self.conversation_scroll = self.conversation_max_scroll;
        self.follow_conversation = true;
    }

    fn effective_conversation_scroll(&self, line_count: usize, view_height: u16) -> u16 {
        let max_scroll = max_conversation_scroll(line_count, view_height);

        if self.follow_conversation {
            max_scroll
        } else {
            self.conversation_scroll.min(max_scroll)
        }
    }

    fn conversation_title(&self) -> String {
        if self.follow_conversation {
            "Conversation - following | wheel/PgUp/PgDn scroll | End follow".to_owned()
        } else {
            "Conversation - scrolled | wheel/PgUp/PgDn scroll | End follow".to_owned()
        }
    }

    fn handle_ctrl_c(&mut self) {
        let now = Instant::now();
        let should_quit = self
            .last_ctrl_c
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(2));

        self.last_ctrl_c = Some(now);

        if should_quit || (!self.state.is_streaming && !self.state.is_tool_running) {
            self.bus.send(Event::QuitRequested);
        } else if self.state.is_streaming {
            self.bus.send(Event::StreamInterruptRequested);
        } else {
            self.bus.send(Event::ToolInterruptRequested);
        }
    }
}

fn conversation_view_height(area: Rect) -> u16 {
    area.height.saturating_sub(2)
}

fn conversation_content_width(area: Rect) -> u16 {
    area.width.saturating_sub(2).max(1)
}

fn max_conversation_scroll(line_count: usize, view_height: u16) -> u16 {
    let line_count = line_count.min(u16::MAX as usize) as u16;
    line_count.saturating_sub(view_height)
}

fn provider_models(
    provider_id: &str,
) -> &'static [crate::providers::catalog::ProviderModelDefinition] {
    provider_definitions()
        .iter()
        .find(|provider| provider.id == provider_id)
        .map(|provider| provider.models)
        .unwrap_or_default()
}

struct AutocompleteSuggestion {
    insert_text: String,
    description: String,
}

impl TuiApp {
    fn current_file_reference(&self) -> Option<(usize, String)> {
        let start = self
            .input
            .char_indices()
            .rev()
            .find(|(_, character)| character.is_whitespace())
            .map(|(index, character)| index + character.len_utf8())
            .unwrap_or(0);
        let token = &self.input[start..];

        token
            .strip_prefix('@')
            .map(|query| (start, query.to_owned()))
    }

    fn current_completion_text(&self) -> Option<String> {
        if let Some((_, query)) = self.current_file_reference() {
            return Some(query);
        }

        if self.input.starts_with('/') {
            return Some(self.input.clone());
        }

        None
    }

    fn replace_current_completion(&mut self, value: &str) {
        if let Some((start, _)) = self.current_file_reference() {
            self.input.replace_range(start.., &format!("@{value}"));
        } else {
            self.input = value.to_owned();
        }
    }

    fn file_suggestions(&self) -> Vec<AutocompleteSuggestion> {
        let Some((_, query)) = self.current_file_reference() else {
            return Vec::new();
        };

        let mut suggestions = Vec::new();

        if fuzzy_match("diff", &query) {
            suggestions.push(AutocompleteSuggestion {
                insert_text: "diff".to_owned(),
                description: "current git diff".to_owned(),
            });
        }

        suggestions.extend(
            project_files()
                .into_iter()
                .filter(|path| fuzzy_match(path, &query))
                .take(8)
                .map(|path| AutocompleteSuggestion {
                    insert_text: path,
                    description: "file reference".to_owned(),
                }),
        );

        suggestions.truncate(8);
        suggestions
    }
}

struct OptionRow {
    label: &'static str,
    description: &'static str,
    enabled: bool,
    value: Option<String>,
}

struct AccessRow {
    label: &'static str,
    description: &'static str,
    enabled: bool,
}

const AUTOCOMPACT_OPTION_INDEX: usize = 4;
const MAX_CONTEXT_OPTION_INDEX: usize = 5;

fn option_rows(settings: &PromptSettings) -> [OptionRow; 6] {
    [
        OptionRow {
            label: "Budget",
            description: "cycle cheap/balanced/thorough context presets",
            enabled: true,
            value: Some(settings.effective_budget_preset().as_str().to_owned()),
        },
        OptionRow {
            label: "Caveman",
            description: "short simple English for token thrift",
            enabled: settings.caveman_mode || settings.cheap_mode,
            value: None,
        },
        OptionRow {
            label: "DSL",
            description: "prompt-friendly sections like intent:, plan:, next:",
            enabled: settings.dsl_mode || settings.cheap_mode,
            value: None,
        },
        OptionRow {
            label: "Girlfriend",
            description: "warm affectionate support, still technical",
            enabled: settings.girlfriend_mode && !settings.cheap_mode,
            value: None,
        },
        OptionRow {
            label: "Autocompact",
            description: "fold older turns into prompt DSL after this approximate context size",
            enabled: true,
            value: Some(format!("{} chars", settings.autocompact_threshold_chars)),
        },
        OptionRow {
            label: "Max Context",
            description: "trim request history after this approximate character budget",
            enabled: true,
            value: Some(format!("{} chars", settings.effective_max_context_chars())),
        },
    ]
}

fn option_count() -> usize {
    6
}

fn access_rows(settings: &AccessSettings) -> [AccessRow; 2] {
    [
        AccessRow {
            label: "Confirm command runs",
            description: "ask before running shell commands",
            enabled: settings.require_command_confirmation,
        },
        AccessRow {
            label: "Confirm file writes",
            description: "ask before creating or editing project files",
            enabled: settings.require_file_write_confirmation,
        },
    ]
}

fn access_option_count() -> usize {
    2
}

fn conversation_role_counts(
    items: &[crate::core::state::ConversationItem],
) -> (usize, usize, usize) {
    let user = items
        .iter()
        .filter(|item| matches!(item.role, MessageRole::User))
        .count();
    let assistant = items
        .iter()
        .filter(|item| matches!(item.role, MessageRole::Assistant))
        .count();
    let system = items
        .iter()
        .filter(|item| matches!(item.role, MessageRole::System))
        .count();

    (user, assistant, system)
}

fn parse_option_toggle(value: Option<&str>, current: bool) -> bool {
    match value {
        Some("on") => true,
        Some("off") => false,
        Some("toggle") | None => !current,
        Some(_) => current,
    }
}

fn parse_budget_preset(value: &str) -> Option<BudgetPreset> {
    match value {
        "cheap" => Some(BudgetPreset::Cheap),
        "balanced" => Some(BudgetPreset::Balanced),
        "thorough" => Some(BudgetPreset::Thorough),
        _ => None,
    }
}

fn apply_budget_preset(settings: &mut PromptSettings, preset: BudgetPreset) {
    settings.budget_preset = preset;
    settings.cheap_mode = preset == BudgetPreset::Cheap;
    match preset {
        BudgetPreset::Cheap => {
            settings.caveman_mode = true;
            settings.dsl_mode = true;
            settings.girlfriend_mode = false;
            settings.max_context_chars = 12_000;
        }
        BudgetPreset::Balanced => {
            settings.max_context_chars = 16_000;
        }
        BudgetPreset::Thorough => {
            settings.max_context_chars = 32_000;
        }
    }
}

fn project_files() -> Vec<String> {
    let mut files = Vec::new();
    collect_project_files(PathBuf::from("."), &mut files, 0);
    files.sort();
    files
}

fn collect_project_files(path: PathBuf, files: &mut Vec<String>, depth: usize) {
    if depth > 5 || files.len() >= 500 {
        return;
    }

    let Ok(entries) = fs::read_dir(&path) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();

        if name.starts_with('.') || matches!(name.as_ref(), "target" | "result" | "node_modules") {
            continue;
        }

        if path.is_dir() {
            collect_project_files(path, files, depth + 1);
        } else if path.is_file() {
            if let Ok(relative) = path.strip_prefix(".") {
                files.push(relative.display().to_string());
            }
        }
    }
}

fn fuzzy_match(value: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }

    let mut chars = query
        .chars()
        .map(|character| character.to_ascii_lowercase());
    let mut current = chars.next();

    for character in value
        .chars()
        .map(|character| character.to_ascii_lowercase())
    {
        if Some(character) == current {
            current = chars.next();
            if current.is_none() {
                return true;
            }
        }
    }

    false
}

fn default_conversation_name() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();

    format!("started-{seconds}")
}

fn role_style(role: &MessageRole) -> Style {
    match role {
        MessageRole::System => Style::default().fg(Color::DarkGray),
        MessageRole::User => Style::default().fg(Color::LightBlue),
        MessageRole::Assistant => Style::default().fg(Color::LightGreen),
    }
}

fn wrap_plain_line(line: &str, width: u16, style: Style) -> Vec<Line<'static>> {
    wrap_lines(
        vec![Line::from(Span::styled(line.to_owned(), style))],
        width,
    )
}

fn wrap_lines(lines: Vec<Line<'static>>, width: u16) -> Vec<Line<'static>> {
    let width = width.max(1) as usize;
    let mut wrapped = Vec::new();

    for line in lines {
        let mut current = Vec::new();
        let mut current_width = 0;
        let mut emitted = false;

        for span in line.spans {
            let style = span.style;
            let mut remaining = span.content.to_string();

            while !remaining.is_empty() {
                let available = width.saturating_sub(current_width).max(1);
                let (piece, rest) = split_at_char_width(&remaining, available);

                current_width += piece.chars().count();
                current.push(Span::styled(piece, style));
                remaining = rest;

                if current_width >= width {
                    wrapped.push(Line::from(std::mem::take(&mut current)));
                    current_width = 0;
                    emitted = true;
                }
            }
        }

        if !current.is_empty() || !emitted {
            wrapped.push(Line::from(current));
        }
    }

    wrapped
}

fn split_at_char_width(value: &str, max_chars: usize) -> (String, String) {
    let split_byte = value
        .char_indices()
        .nth(max_chars)
        .map(|(index, _)| index)
        .unwrap_or(value.len());

    (
        value[..split_byte].to_owned(),
        value[split_byte..].to_owned(),
    )
}

fn markdown_lines(content: &str, width: u16) -> Vec<Line<'static>> {
    let width = width.max(16) as usize;
    let renderer = MarkdownRenderer::new(width);
    let normalized = unwrap_outer_markdown_fence(content);
    let blocks = renderer.parse(normalized.as_ref());
    renderer.render(&blocks, &markdown_theme())
}

fn unwrap_outer_markdown_fence(content: &str) -> String {
    let trimmed = content.trim();
    let mut lines = trimmed.lines();
    let Some(first_line) = lines.next() else {
        return String::new();
    };

    if !is_markdown_fence_open(first_line) {
        return content.to_owned();
    }

    let rest = lines.collect::<Vec<_>>();
    let closing_index = rest
        .iter()
        .rposition(|line| line.trim() == "```" || line.trim() == "~~~");

    match closing_index {
        Some(index) => rest[..index].join("\n"),
        None => rest.join("\n"),
    }
}

fn is_markdown_fence_open(line: &str) -> bool {
    let trimmed = line.trim();
    let info = trimmed
        .strip_prefix("```")
        .or_else(|| trimmed.strip_prefix("~~~"))
        .map(str::trim);

    matches!(
        info,
        Some("") | Some("markdown") | Some("md") | Some("commonmark")
    )
}

fn markdown_theme() -> ThemeConfig {
    ThemeConfig::new()
        .with_text_color(Color::LightGreen)
        .with_muted_text_color(Color::DarkGray)
        .with_primary_color(Color::Cyan)
        .with_secondary_color(Color::LightBlue)
        .with_accent_yellow(Color::Yellow)
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_renderer_strips_control_markers() {
        let lines = markdown_lines(
            "# Heading\n- **bold** and `code`\n```rust\nlet x = 1;\n```",
            80,
        );
        let rendered = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();

        assert_eq!(rendered[0], "Heading");
        assert_eq!(rendered[1], "• bold and code");
        assert!(rendered.iter().any(|line| line.contains("let x = 1;")));
        assert!(!rendered.iter().any(|line| line.contains("```")));
    }

    #[test]
    fn markdown_renderer_renders_tables_as_terminal_tables() {
        let lines = markdown_lines(
            "| Feature | Status |\n| --- | --- |\n| Tables | Fixed |",
            80,
        );
        let rendered = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();

        assert!(rendered.iter().any(|line| line.contains("Feature")));
        assert!(rendered.iter().any(|line| line.contains("Tables")));
        assert!(!rendered.iter().any(|line| line.contains("| --- |")));
    }

    #[test]
    fn markdown_renderer_unwraps_outer_markdown_fence() {
        let lines = markdown_lines(
            "```markdown\n# Wrapped\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n```",
            80,
        );
        let rendered = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();

        assert_eq!(rendered[0], "Wrapped");
        assert!(rendered.iter().any(|line| line.contains("A")));
        assert!(!rendered.iter().any(|line| line.contains("markdown")));
        assert!(!rendered.iter().any(|line| line.contains("```")));
    }

    #[test]
    fn wrap_lines_counts_visual_rows() {
        let lines = vec![Line::from(Span::raw("abcdefghijkl"))];
        let wrapped = wrap_lines(lines, 5);
        let rendered = wrapped
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();

        assert_eq!(rendered, vec!["abcde", "fghij", "kl"]);
    }

    #[test]
    fn tool_approval_requests_are_queued_in_order() {
        let bus = EventBus::new(16);
        let mut receiver = bus.subscribe();
        let mut app = TuiApp::new(
            bus.clone(),
            "mock".to_owned(),
            Some("mock-standard".to_owned()),
        );

        app.handle_event(&Event::ToolApprovalRequested {
            id: 1,
            request: ToolRequest::RunCommand {
                command: "echo first".to_owned(),
                purpose: CommandPurpose::Other,
            },
            reason: "confirm first".to_owned(),
        });
        app.handle_event(&Event::ToolApprovalRequested {
            id: 2,
            request: ToolRequest::RunCommand {
                command: "echo second".to_owned(),
                purpose: CommandPurpose::Other,
            },
            reason: "confirm second".to_owned(),
        });

        assert!(matches!(app.panel, Some(Panel::ConfirmTool { id: 1, .. })));
        assert_eq!(app.pending_tool_approvals.len(), 1);

        app.handle_input(InputEvent::Submit);

        assert!(matches!(
            receiver.try_recv(),
            Ok(Event::ToolApproved { id: 1, .. })
        ));
        assert!(matches!(app.panel, Some(Panel::ConfirmTool { id: 2, .. })));
        assert!(app.pending_tool_approvals.is_empty());
    }

    #[test]
    fn loaded_conversation_rebuilds_prompt_history_from_user_turns() {
        let bus = EventBus::new(16);
        let mut app = TuiApp::new(bus, "mock".to_owned(), Some("mock-standard".to_owned()));
        app.prompt_history = vec!["old prompt".to_owned()];

        app.handle_event(&Event::ConversationLoaded {
            name: "saved".to_owned(),
            items: vec![
                crate::core::state::ConversationItem {
                    role: MessageRole::User,
                    content: "first".to_owned(),
                },
                crate::core::state::ConversationItem {
                    role: MessageRole::Assistant,
                    content: "answer".to_owned(),
                },
                crate::core::state::ConversationItem {
                    role: MessageRole::User,
                    content: "second".to_owned(),
                },
            ],
            usage: Default::default(),
            usage_available: false,
            facts: Default::default(),
        });

        assert_eq!(app.prompt_history, vec!["first", "second"]);
    }

    #[test]
    fn stats_command_opens_stats_panel() {
        let bus = EventBus::new(16);
        let mut app = TuiApp::new(bus, "mock".to_owned(), Some("mock-standard".to_owned()));

        app.submit_prompt_or_command("/stats".to_owned());

        assert!(matches!(app.panel, Some(Panel::Stats)));
    }

    #[test]
    fn context_command_opens_context_panel() {
        let bus = EventBus::new(16);
        let mut app = TuiApp::new(bus, "mock".to_owned(), Some("mock-standard".to_owned()));

        app.submit_prompt_or_command("/context".to_owned());

        assert!(matches!(app.panel, Some(Panel::Context)));
    }

    #[test]
    fn rollback_command_emits_rollback_request() {
        let bus = EventBus::new(16);
        let mut receiver = bus.subscribe();
        let mut app = TuiApp::new(bus, "mock".to_owned(), Some("mock-standard".to_owned()));

        app.submit_prompt_or_command("/rollback".to_owned());

        assert!(matches!(receiver.try_recv(), Ok(Event::RollbackRequested)));
    }

    #[test]
    fn context_panel_includes_budget_and_fact_details() {
        let bus = EventBus::new(16);
        let mut app = TuiApp::new(bus, "mock".to_owned(), Some("mock-standard".to_owned()));
        app.state.conversation = vec![
            crate::core::state::ConversationItem {
                role: MessageRole::User,
                content: "always use small patches in src/main.rs".to_owned(),
            },
            crate::core::state::ConversationItem {
                role: MessageRole::System,
                content: "command: `cargo test`\nexit: 0".to_owned(),
            },
        ];
        app.state.conversation_facts =
            crate::core::facts::ConversationFacts::extract(&app.state.conversation);

        let rendered = app
            .context_lines()
            .into_iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(rendered.contains("budget preset: balanced"));
        assert!(rendered.contains("estimated input:"));
        assert!(rendered.contains("recent turns: 2 raw"));
        assert!(rendered.contains("facts:"));
        assert!(rendered.contains("files"));
        assert!(rendered.contains("commands"));
        assert!(rendered.contains("loaded skills:"));
    }

    #[test]
    fn stats_panel_includes_usage_details() {
        let bus = EventBus::new(16);
        let mut app = TuiApp::new(bus, "openai".to_owned(), Some("gpt-5.4-nano".to_owned()));
        app.state.request_count = 2;
        app.state.input_tokens = 10;
        app.state.output_tokens = 20;
        app.state.total_input_tokens = 100;
        app.state.total_output_tokens = 200;
        app.state.total_cost_usd = 0.12;
        app.state.estimated_next_input_tokens = 300;
        app.state.estimated_next_input_chars = 1_200;
        app.state.max_context_chars = 16_000;
        app.state.estimated_next_input_cost_usd = 0.01;

        let rendered = app
            .stats_lines()
            .into_iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(rendered.contains("openai:gpt-5.4-nano"));
        assert!(rendered.contains("requests: 2"));
        assert!(rendered.contains("100 input / 200 output tokens"));
        assert!(rendered.contains("estimated next input: 300 tokens"));
        assert!(rendered.contains("budget: 1200 / 16000 chars"));
    }
}
