use anyhow::{Context, anyhow};
use futures::{StreamExt, stream};
use reqwest::header::{ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::core::model::{
    MessageRole, ModelEvent, ModelProvider, ModelRequest, ModelResult, ModelStream,
};

pub struct OpenAiProvider {
    client: reqwest::Client,
    api_key: String,
    model: String,
}

impl OpenAiProvider {
    pub fn new(api_key: String, model: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            api_key,
            model,
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }
}

impl ModelProvider for OpenAiProvider {
    fn stream(&self, request: ModelRequest) -> ModelStream {
        let (sender, receiver) = mpsc::unbounded_channel();
        let client = self.client.clone();
        let api_key = self.api_key.clone();
        let model = self.model.clone();

        tokio::spawn(async move {
            if let Err(error) =
                stream_response(client, api_key, model, request, sender.clone()).await
            {
                let _ = sender.send(Err(error));
            }
        });

        Box::pin(stream::unfold(receiver, |mut receiver| async {
            receiver.recv().await.map(|event| (event, receiver))
        }))
    }
}

async fn stream_response(
    client: reqwest::Client,
    api_key: String,
    model: String,
    request: ModelRequest,
    sender: mpsc::UnboundedSender<ModelResult<ModelEvent>>,
) -> ModelResult<()> {
    let response = client
        .post("https://api.openai.com/v1/responses")
        .header(AUTHORIZATION, format!("Bearer {api_key}"))
        .header(ACCEPT, "text/event-stream")
        .header(CACHE_CONTROL, "no-cache")
        .header(CONTENT_TYPE, "application/json")
        .json(&json!({
            "model": model,
            "input": to_openai_input(request),
            "stream": true,
            "store": false,
        }))
        .send()
        .await
        .context("failed to send OpenAI request")?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(anyhow!("OpenAI request failed with {status}: {body}"));
    }

    let mut bytes = response.bytes_stream();
    let mut parser = SseParser::default();
    let mut state = OpenAiStreamState::default();

    while let Some(chunk) = bytes.next().await {
        if sender.is_closed() {
            return Ok(());
        }

        let chunk = chunk.context("failed to read OpenAI stream chunk")?;
        let chunk = std::str::from_utf8(&chunk).context("OpenAI stream contained invalid UTF-8")?;

        for event in parser.push(chunk) {
            if sender.is_closed() {
                return Ok(());
            }

            handle_sse_event(&event, &sender, &mut state)?;
        }
    }

    if let Some(event) = parser.finish() {
        handle_sse_event(&event, &sender, &mut state)?;
    }

    if !state.finished {
        let _ = sender.send(Ok(ModelEvent::Finished));
    }

    Ok(())
}

fn to_openai_input(request: ModelRequest) -> Vec<Value> {
    request
        .messages
        .into_iter()
        .map(|message| {
            let role = match message.role {
                MessageRole::System => "system",
                MessageRole::User => "user",
                MessageRole::Assistant => "assistant",
            };

            json!({
                "role": role,
                "content": message.content,
            })
        })
        .collect()
}

#[derive(Default)]
struct SseParser {
    buffer: String,
    event_type: Option<String>,
    data_lines: Vec<String>,
}

struct SseEvent {
    event_type: Option<String>,
    data: String,
}

impl SseParser {
    fn push(&mut self, chunk: &str) -> Vec<SseEvent> {
        self.buffer.push_str(chunk);
        let mut events = Vec::new();

        while let Some(line_end) = self.buffer.find('\n') {
            let line = self.buffer[..line_end].trim_end_matches('\r').to_owned();
            self.buffer.replace_range(..=line_end, "");

            if let Some(event) = self.handle_line(&line) {
                events.push(event);
            }
        }

        events
    }

    fn finish(&mut self) -> Option<SseEvent> {
        if !self.buffer.is_empty() {
            let line = std::mem::take(&mut self.buffer);
            if let Some(event) = self.handle_line(line.trim_end_matches('\r')) {
                return Some(event);
            }
        }

        self.dispatch()
    }

    fn handle_line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            return self.dispatch();
        }

        if line.starts_with(':') {
            return None;
        }

        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);

        match field {
            "event" => self.event_type = Some(value.to_owned()),
            "data" => self.data_lines.push(value.to_owned()),
            _ => {}
        }

        None
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        if self.data_lines.is_empty() {
            self.event_type = None;
            return None;
        }

        Some(SseEvent {
            event_type: self.event_type.take(),
            data: std::mem::take(&mut self.data_lines).join("\n"),
        })
    }
}

#[derive(Default)]
struct OpenAiStreamState {
    emitted_text_delta: bool,
    finished: bool,
}

fn handle_sse_event(
    event: &SseEvent,
    sender: &mpsc::UnboundedSender<ModelResult<ModelEvent>>,
    state: &mut OpenAiStreamState,
) -> ModelResult<()> {
    if event.data == "[DONE]" {
        let _ = sender.send(Ok(ModelEvent::Finished));
        state.finished = true;
        return Ok(());
    }

    let value: Value =
        serde_json::from_str(&event.data).context("failed to parse OpenAI stream event")?;
    let event_type = value["type"]
        .as_str()
        .or(event.event_type.as_deref())
        .unwrap_or_default();

    match event_type {
        "response.output_text.delta" => {
            if let Some(delta) = value["delta"].as_str() {
                let _ = sender.send(Ok(ModelEvent::Token(delta.to_owned())));
                state.emitted_text_delta = true;
            }
        }
        "response.output_text.done" => {
            if !state.emitted_text_delta {
                if let Some(text) = value["text"].as_str() {
                    let _ = sender.send(Ok(ModelEvent::Token(text.to_owned())));
                }
            }
        }
        "response.completed" => {
            if let Some(usage) = value["response"]["usage"].as_object() {
                let input_tokens = usage
                    .get("input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or_default() as usize;
                let output_tokens = usage
                    .get("output_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or_default() as usize;

                let _ = sender.send(Ok(ModelEvent::Usage {
                    input_tokens,
                    output_tokens,
                }));
            }

            let _ = sender.send(Ok(ModelEvent::Finished));
            state.finished = true;
        }
        "response.failed" | "error" => {
            let message = value["error"]["message"]
                .as_str()
                .or_else(|| value["message"].as_str())
                .unwrap_or("OpenAI stream failed");
            let _ = sender.send(Err(anyhow!(message.to_owned())));
            state.finished = true;
        }
        _ => {}
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_complete_sse_frames_across_chunks() {
        let mut parser = SseParser::default();
        let mut events =
            parser.push("event: response.output_text.delta\ndata: {\"type\":\"response.output");

        assert!(events.is_empty());

        events.extend(parser.push("_text.delta\",\"delta\":\"hel\"}\n\n"));

        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].event_type.as_deref(),
            Some("response.output_text.delta")
        );
        assert_eq!(
            events[0].data,
            "{\"type\":\"response.output_text.delta\",\"delta\":\"hel\"}"
        );
    }

    #[test]
    fn joins_multiline_data_fields() {
        let mut parser = SseParser::default();
        let events = parser.push("data: first\ndata: second\n\n");

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "first\nsecond");
    }

    #[test]
    fn streams_delta_events_without_waiting_for_done() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut state = OpenAiStreamState::default();
        let event = SseEvent {
            event_type: None,
            data: r#"{"type":"response.output_text.delta","delta":"hello"}"#.to_owned(),
        };

        handle_sse_event(&event, &sender, &mut state).unwrap();

        match receiver.try_recv().unwrap().unwrap() {
            ModelEvent::Token(token) => assert_eq!(token, "hello"),
            other => panic!("expected token, got {other:?}"),
        }
        assert!(state.emitted_text_delta);
    }

    #[test]
    fn ignores_done_text_after_deltas_to_avoid_duplicate_full_response() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut state = OpenAiStreamState {
            emitted_text_delta: true,
            finished: false,
        };
        let event = SseEvent {
            event_type: None,
            data: r#"{"type":"response.output_text.done","text":"hello"}"#.to_owned(),
        };

        handle_sse_event(&event, &sender, &mut state).unwrap();

        assert!(receiver.try_recv().is_err());
    }
}
