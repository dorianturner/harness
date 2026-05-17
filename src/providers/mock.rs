use std::time::Duration;

use futures::stream::{self, BoxStream};

use crate::core::model::{
    MessageRole, ModelEvent, ModelProvider, ModelRequest, ModelResult, ModelStream,
};

pub struct MockProvider;

impl MockProvider {
    pub fn new() -> Self {
        Self
    }
}

impl ModelProvider for MockProvider {
    fn stream(&self, request: ModelRequest) -> ModelStream {
        let prompt = request
            .messages
            .iter()
            .rev()
            .find(|message| matches!(message.role, MessageRole::User))
            .map(|message| message.content.as_str())
            .unwrap_or("");

        let response = format!(
            "Mock response: I received your prompt, \"{prompt}\". Streaming is wired through typed events.\n"
        );

        let input_tokens = prompt.split_whitespace().count();
        let chunks = response
            .split_inclusive(' ')
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>();
        let output_tokens = chunks.len();

        mock_stream(chunks, input_tokens, output_tokens)
    }
}

fn mock_stream(
    chunks: Vec<String>,
    input_tokens: usize,
    output_tokens: usize,
) -> BoxStream<'static, ModelResult<ModelEvent>> {
    let total_steps = chunks.len() + 2;

    Box::pin(stream::unfold(0, move |index| {
        let chunks = chunks.clone();

        async move {
            if index >= total_steps {
                return None;
            }

            tokio::time::sleep(Duration::from_millis(55)).await;

            let event = if index < chunks.len() {
                ModelEvent::Token(chunks[index].clone())
            } else if index == chunks.len() {
                ModelEvent::Usage {
                    input_tokens,
                    output_tokens,
                }
            } else {
                ModelEvent::Finished
            };

            Some((Ok(event), index + 1))
        }
    }))
}
