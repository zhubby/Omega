use futures::StreamExt;
use omega::{Call, CancellationToken, Event, Frame, Model, ModelRequest, ModelStream};
use rig_core::{
    completion::{
        AssistantContent, AssistantMessage, CompletionRequest, FinishReason, Message,
        ToolDefinition,
    },
    driver,
    message::{CallId, ToolName},
    providers::{anthropic::wire::AnthropicConfig, openai::wire::OpenAIConfig},
    streaming::{Item, StreamEvent},
};
use std::{collections::HashMap, sync::Arc, time::Instant};

/// Public Rust API contract version for the provider adapters.
pub const API_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy)]
pub enum Protocol {
    Chat,
    Messages,
}
#[derive(Clone)]
enum Backend {
    Chat(Arc<OpenAIConfig>),
    Messages(Arc<AnthropicConfig>),
}
#[derive(Clone)]
pub struct RigModel {
    backend: Backend,
    name: String,
}

fn tool_name(name: &str) -> Result<ToolName, String> {
    ToolName::new(name.to_owned()).map_err(|error| error.to_string())
}
fn request(input: ModelRequest) -> Result<CompletionRequest, String> {
    let mut request = CompletionRequest::new("query");
    request.chat_history.clear();
    request.max_tokens = Some(512);
    request.temperature = Some(0.0);
    let mut names = HashMap::new();
    for event in input.history {
        let message = match event {
            Event::Started(text) => Message::user(text),
            Event::Assistant(reply) => {
                let mut blocks = Vec::new();
                if !reply.text.is_empty() {
                    blocks.push(AssistantContent::text(reply.text));
                }
                for call in reply.calls {
                    let name = tool_name(&call.name)?;
                    names.insert(call.id.clone(), name.clone());
                    blocks.push(AssistantContent::tool_call(call.id, name, call.args));
                }
                Message::Assistant(AssistantMessage::new(blocks))
            }
            Event::ToolResult { id, output } => Message::tool_result(
                CallId::from_wire(&id),
                names.remove(&id).ok_or("orphan tool result")?,
                output
                    .unwrap_or_else(|error| serde_json::json!({"error":error}))
                    .to_string(),
            ),
            Event::Ended(_) => continue,
        };
        request.chat_history.push(Arc::new(message));
    }
    for spec in input.tools {
        request.tools.push(Arc::new(ToolDefinition::new(
            tool_name(&spec.name)?,
            spec.name,
            spec.schema,
        )));
    }
    Ok(request)
}
impl RigModel {
    pub fn new(protocol: Protocol, root: &str, name: &str, key: &str) -> Self {
        let root = root.trim_end_matches('/').trim_end_matches("/v1");
        let backend = match protocol {
            Protocol::Chat => Backend::Chat(Arc::new(
                OpenAIConfig::new(key.to_owned()).with_base_url(format!("{root}/v1")),
            )),
            Protocol::Messages => Backend::Messages(Arc::new(
                AnthropicConfig::new(key.to_owned()).with_base_url(root),
            )),
        };
        Self {
            backend,
            name: name.into(),
        }
    }
    fn generate(self, input: ModelRequest) -> ModelStream {
        Box::pin(async_stream::try_stream! {
            let started = Instant::now();
            tracing::debug!(target: "omega::model", protocol = ?self.protocol(), "provider_request_started");
            let request = request(input)?;
            let client = rig_reqwest::shared();
            let mut response = match self.backend {
                Backend::Chat(config) => {
                    driver::Model::new(config.chat(self.name), client).stream(request)
                }
                Backend::Messages(config) => {
                    driver::Model::new(config.completion(self.name), client).stream(request)
                }
            }
            .map_err(|error| error.to_string())?;
            let mut streamed = String::new();
            while let Some(item) = response.next().await {
                if let Item::Event(StreamEvent::Text { text, .. }) = item.map_err(|error| error.to_string())? {
                    streamed.push_str(&text);
                    yield Frame::Text(text);
                }
            }
            let response = response.finish().await.map_err(|error| error.to_string())?;
            if response.error.is_some()
                || response.aborted.is_some()
                || !matches!(
                    response.finish_reason(),
                    Some(FinishReason::Stop | FinishReason::ToolCalls)
                )
            {
                Err("incomplete model response".to_string())?;
            }
            let text = response.text();
            let suffix = text.strip_prefix(&streamed).ok_or("inconsistent streamed response")?;
            if !suffix.is_empty() { yield Frame::Text(suffix.to_owned()); }
            for call in response.tool_calls() {
                if call.function.invalid_arguments.is_some() {
                    Err("invalid tool arguments".to_string())?;
                }
                yield Frame::Call(Call {
                    id: call.id.provider().ok_or("missing tool id")?.as_str().into(),
                    name: call.function.name.as_str().into(),
                    args: call.function.arguments.clone().into(),
                });
            }
            tracing::debug!(target: "omega::model", elapsed_ms = started.elapsed().as_millis() as u64, "provider_request_finished");
            yield Frame::Done;
        })
    }

    fn protocol(&self) -> Protocol {
        match &self.backend {
            Backend::Chat(_) => Protocol::Chat,
            Backend::Messages(_) => Protocol::Messages,
        }
    }
}
impl Model for RigModel {
    fn stream(&self, input: ModelRequest, cancel: CancellationToken) -> ModelStream {
        Box::pin(
            self.clone()
                .generate(input)
                .take_until(cancel.cancelled_owned()),
        )
    }
}
