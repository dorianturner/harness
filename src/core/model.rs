use futures::stream::BoxStream;

pub type ModelResult<T> = anyhow::Result<T>;
pub type ModelStream = BoxStream<'static, ModelResult<ModelEvent>>;

#[derive(Clone, Debug)]
pub struct ModelRequest {
    pub messages: Vec<ModelMessage>,
}

#[derive(Clone, Debug)]
pub struct ModelMessage {
    pub role: MessageRole,
    pub content: String,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum MessageRole {
    System,
    User,
    Assistant,
}

#[derive(Clone, Debug)]
pub enum ModelEvent {
    Token(String),
    Usage {
        input_tokens: usize,
        output_tokens: usize,
    },
    Finished,
}

pub trait ModelProvider: Send + Sync {
    fn stream(&self, request: ModelRequest) -> ModelStream;
}
