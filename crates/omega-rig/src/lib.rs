//! Streaming Rig adapters for Omega.
//!
//! Use [`RigModel::new`] for the original Chat and Messages APIs or
//! [`RigModel::from_protocol`] for all supported APIs. Supply an endpoint
//! root and pass credentials separately. Gemini uses the v1beta endpoint.
//! Responses requests disable provider-side storage. Host policy and
//! authorization always run in Omega after the entire response validates.
//!
//! ```
//! use omega_rig::{RigModel, RigOptions, RigProtocol};
//!
//! let model = RigModel::from_protocol(
//!     RigProtocol::Responses, "https://api.openai.com", "example", "example-key",
//! ).with_options(RigOptions {
//!     max_tokens: 8192,
//!     temperature: None,
//!     max_retries: 2,
//! })?;
//! # Ok::<(), String>(())
//! ```
//!
//! `Model::stream_observed` reports each attempt independently. Token counts
//! unavailable from the provider are zero. Cache counts are included in input.
//! Retries are opt-in and can incur additional charges. An outer runtime
//! model timeout covers the whole turn, including retry delays.

use futures::StreamExt;
use omega::{
    Call, CancellationToken, ContentHistory, Event, Frame, InputBlock, Model, ModelErrorKind,
    ModelObserver, ModelReport, ModelRequest, ModelStream, Reply, ReplyBlock, ReplyContent,
    TokenUsage,
};
use rig_core::{
    ErrorKind, ProviderError,
    completion::{
        AssistantContent, AssistantMessage, CompletionRequest, CompletionResponse, FinishReason,
        Message, ToolDefinition,
    },
    driver,
    message::{CallId, ImageMediaType, MimeType, Origin, ToolName, UserContent},
    providers::{
        anthropic::wire::AnthropicConfig,
        gemini::{GeminiConfig, completion::GenerateContent},
        openai::{responses_api::wire::Responses, wire::OpenAIConfig},
    },
    streaming::{CompletionStream, Item, StreamEvent},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    str::FromStr,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

/// Public Rust API contract version for the provider adapters.
pub const API_VERSION: u32 = 1;

/// Original two-variant API, retained for callers with exhaustive matches.
#[derive(Debug, Clone, Copy)]
pub enum Protocol {
    Chat,
    Messages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RigProtocol {
    Chat,
    Messages,
    Responses,
    Gemini,
}

impl RigProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Messages => "messages",
            Self::Responses => "responses",
            Self::Gemini => "gemini",
        }
    }
}

impl FromStr for RigProtocol {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "chat" => Ok(Self::Chat),
            "messages" => Ok(Self::Messages),
            "responses" => Ok(Self::Responses),
            "gemini" => Ok(Self::Gemini),
            _ => Err("expected chat, messages, responses, or gemini".into()),
        }
    }
}

/// Portable request controls. Omit temperature for the provider default.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RigOptions {
    pub max_tokens: u64,
    pub temperature: Option<f64>,
    /// Up to five retries for transient failures before any stream content.
    pub max_retries: u8,
}

impl Default for RigOptions {
    fn default() -> Self {
        Self {
            max_tokens: 4096,
            temperature: None,
            max_retries: 0,
        }
    }
}

#[derive(Clone)]
enum Backend {
    Chat(Arc<OpenAIConfig>),
    Messages(Arc<AnthropicConfig>),
    Responses(Arc<OpenAIConfig>),
    Gemini(Arc<GeminiConfig>),
}

#[derive(Clone)]
pub struct RigModel {
    backend: Backend,
    name: String,
    options: RigOptions,
    vision: bool,
    binding: String,
    root: String,
    key_provider: Option<Arc<dyn Fn() -> Result<String, String> + Send + Sync>>,
}

fn tool_name(name: &str) -> Result<ToolName, String> {
    ToolName::new(name.to_owned()).map_err(|_| "invalid tool name".to_string())
}

// Retain only the canonical ordered text/calls and Gemini signatures. Provider
// documents can contain arbitrary extra fields and must not be persisted.
fn layout(response: &CompletionResponse, protocol: RigProtocol, binding: &str) -> ReplyContent {
    let mut blocks = Vec::new();
    let mut signatures = BTreeMap::new();
    let (mut offset, mut calls) = (0, 0);
    for block in &response.choice {
        let part = match block {
            AssistantContent::Text(text) => {
                offset += text.text.len();
                ReplyBlock::TextEnd(offset)
            }
            AssistantContent::ToolCall(_) => {
                calls += 1;
                ReplyBlock::Call(calls - 1)
            }
            _ => continue,
        };
        if protocol == RigProtocol::Gemini
            && let Some(signature) = block
                .native_item()
                .and_then(|item| item.get("thoughtSignature"))
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
        {
            signatures.insert(blocks.len(), signature.to_string());
        }
        blocks.push(part);
    }
    let layout = ReplyContent::new(blocks);
    if signatures.is_empty() {
        layout
    } else {
        layout.with_signatures(binding.into(), signatures)
    }
}

fn assistant(
    reply: Reply,
    order: Option<&ReplyContent>,
    model: &RigModel,
    names: &mut HashMap<String, ToolName>,
) -> Result<Message, String> {
    let canonical;
    let order = match order {
        Some(o) => o,
        None => {
            let mut parts = Vec::new();
            if !reply.text.is_empty() {
                parts.push(ReplyBlock::TextEnd(reply.text.len()));
            }
            parts.extend((0..reply.calls.len()).map(ReplyBlock::Call));
            canonical = ReplyContent::new(parts);
            &canonical
        }
    };
    let mut blocks = Vec::new();
    let mut offset = 0;
    let mut origin = None;
    for (index, part) in order.blocks.iter().enumerate() {
        let mut block = match part {
            ReplyBlock::TextEnd(end) => {
                let text = reply.text.get(offset..*end).ok_or("invalid text offset")?;
                offset = *end;
                AssistantContent::text(text)
            }
            ReplyBlock::Call(i) => {
                let call = reply.calls.get(*i).ok_or("invalid tool offset")?;
                let name = tool_name(&call.name)?;
                names.insert(call.id.clone(), name.clone());
                AssistantContent::tool_call(call.id.clone(), name, call.args.clone())
            }
        };
        if model.protocol() == RigProtocol::Gemini
            && let Some(signature) = order.signature(&model.binding, index)
        {
            origin = Some(Origin::new(
                "gemini.generate_content",
                rig_core::providers::gemini::PROVIDER_NAME,
                &model.name,
            ));
            let native = match &block {
                AssistantContent::Text(t) => {
                    serde_json::json!({"text": t.text,"thoughtSignature": signature})
                }
                AssistantContent::ToolCall(c) => {
                    serde_json::json!({"functionCall":{"name": c.function.name, "args":c.function.arguments,"id":c.id.to_string()},"thoughtSignature": signature})
                }
                _ => unreachable!(),
            };
            block = block.with_native(native);
        }
        blocks.push(block);
    }
    Ok(Message::Assistant(
        AssistantMessage::new(blocks).with_origin(origin),
    ))
}

fn request(
    input: ModelRequest,
    content: &ContentHistory,
    model: &RigModel,
) -> Result<CompletionRequest, String> {
    if content.has_images() && !model.vision {
        return Err("model does not support image input".into());
    }
    let options = model.options;
    let mut request = CompletionRequest::new("query");
    request.chat_history.clear();
    request.max_tokens = Some(options.max_tokens);
    request.temperature = options.temperature;
    let mut names = HashMap::new();
    for (index, event) in input.history.into_iter().enumerate() {
        let message = match event {
            Event::Started(text) => match content.input(index) {
                Some(blocks) => {
                    let mut parts = Vec::with_capacity(blocks.len());
                    for block in blocks {
                        parts.push(match block {
                            InputBlock::Text(t) => UserContent::text(t.to_owned()),
                            InputBlock::Image(img) => UserContent::image_base64(
                                img.base64(),
                                ImageMediaType::from_mime_type(img.mime()),
                                None,
                            ),
                        });
                    }
                    Message::User { content: parts }
                }
                None => Message::user(text),
            },
            Event::Assistant(reply) => assistant(reply, content.reply(index), model, &mut names)?,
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
        let description = spec.schema["description"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&spec.name)
            .to_owned();
        request.tools.push(Arc::new(ToolDefinition::new(
            tool_name(&spec.name)?,
            description,
            spec.schema,
        )));
    }
    Ok(request)
}

impl RigModel {
    pub fn new(protocol: Protocol, root: &str, name: &str, key: &str) -> Self {
        let protocol = match protocol {
            Protocol::Chat => RigProtocol::Chat,
            Protocol::Messages => RigProtocol::Messages,
        };
        Self::from_protocol(protocol, root, name, key)
    }

    pub fn from_protocol(protocol: RigProtocol, root: &str, name: &str, key: &str) -> Self {
        let root = root.trim_end_matches('/').trim_end_matches("/v1");
        let openai =
            || Arc::new(OpenAIConfig::new(key.to_owned()).with_base_url(format!("{root}/v1")));
        let backend = match protocol {
            RigProtocol::Chat => Backend::Chat(openai()),
            RigProtocol::Messages => Backend::Messages(Arc::new(
                AnthropicConfig::new(key.to_owned()).with_base_url(root),
            )),
            RigProtocol::Responses => Backend::Responses(openai()),
            RigProtocol::Gemini => Backend::Gemini(Arc::new(
                GeminiConfig::new(key.to_owned()).with_base_url(root.trim_end_matches("/v1beta")),
            )),
        };
        Self {
            backend,
            root: root.into(),
            key_provider: None,
            name: name.into(),
            options: RigOptions::default(),
            vision: false,
            binding: format!(
                "{:02x?}",
                Sha256::digest(serde_json::json!([protocol.as_str(), root, name]).to_string())
                    .as_slice()
            ),
        }
    }

    /// Reload a credential before each attempt, keeping the endpoint and model fixed.
    pub fn with_key_provider(
        mut self,
        load: impl Fn() -> Result<String, String> + Send + Sync + 'static,
    ) -> Self {
        self.key_provider = Some(Arc::new(load));
        self
    }

    /// Enable inline image input only for a selected vision-capable model.
    pub fn with_vision(mut self, enabled: bool) -> Self {
        self.vision = enabled;
        self
    }

    pub fn with_options(mut self, options: RigOptions) -> Result<Self, String> {
        if options.max_tokens == 0 {
            return Err("max_tokens must be positive".into());
        }
        let max_temperature = if self.protocol() == RigProtocol::Messages {
            1.0
        } else {
            2.0
        };
        if options
            .temperature
            .is_some_and(|t| !(0.0..=max_temperature).contains(&t))
        {
            return Err(format!(
                "temperature must be between 0 and {max_temperature}"
            ));
        }
        if options.max_retries > 5 {
            return Err("max_retries must be 0–5".into());
        }
        self.options = options;
        Ok(self)
    }

    pub fn protocol(&self) -> RigProtocol {
        match self.backend {
            Backend::Chat(_) => RigProtocol::Chat,
            Backend::Messages(_) => RigProtocol::Messages,
            Backend::Responses(_) => RigProtocol::Responses,
            Backend::Gemini(_) => RigProtocol::Gemini,
        }
    }

    fn open(&self, request: CompletionRequest) -> Result<CompletionStream, Box<ProviderError>> {
        let client = rig_reqwest::shared();
        let model = self.name.clone();
        match &self.backend {
            Backend::Chat(config) => driver::Model::new(config.chat(model), client).stream(request),
            Backend::Messages(config) => {
                driver::Model::new(config.completion(model), client).stream(request)
            }
            Backend::Responses(config) => {
                let wire = Responses::new((**config).clone(), model).with_store(false);
                driver::Model::new(wire, client).stream(request)
            }
            Backend::Gemini(config) => {
                let wire = GenerateContent::new((**config).clone(), model);
                driver::Model::new(wire, client).stream(request)
            }
        }
        .map_err(Box::new)
    }

    fn generate(
        self,
        input: ModelRequest,
        content: ContentHistory,
        cancel: CancellationToken,
        observer: ModelObserver,
    ) -> ModelStream {
        Box::pin(async_stream::stream! {
            let protocol = self.protocol();
            let base = ModelReport {
                provider: protocol.as_str().into(),
                model: self.name.clone(),
                ..Default::default()
            };
            let request = match request(input, &content, &self) {
                Ok(request) => request,
                Err(message) => {
                    observer.report(ModelReport {
                        error: Some(ModelErrorKind::InvalidRequest),
                        stop_reason: "invalid_request".into(),
                        ..base
                    });
                    yield Err(message);
                    return;
                }
            };
            for attempt in 0..=self.options.max_retries {
                if cancel.is_cancelled() { return; }
                let started = Instant::now();
                let mut report = base.clone();
                tracing::debug!(target: "omega::model", ?protocol, attempt, "provider_request_started");
                let mut streamed = String::new();
                let renewed;
                let active = if let Some(load) = &self.key_provider {
                    let Ok(key) = load() else {
                        report.error = Some(ModelErrorKind::Authentication);
                        report.stop_reason = "login_required".into();
                        observer.report(report);
                        yield Err("model login required".into());
                        return;
                    };
                    renewed = RigModel::from_protocol(protocol, &self.root, &self.name, &key);
                    &renewed
                } else {
                    &self
                };
                let result = match active.open(request.clone()) {
                    Err(error) => Err(*error),
                    Ok(mut stream) => loop {
                        let item = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                                report.error = Some(ModelErrorKind::Cancelled);
                                report.stop_reason = "cancelled".into();
                                report.duration_ms = millis(started);
                                observer.report(report);
                                return;
                            }
                            next = stream.next() => next,
                        };
                        match item {
                            Some(Ok(Item::Event(event))) => {
                                report.first_token_ms.get_or_insert_with(|| millis(started));
                                if let StreamEvent::Text { text, .. } = event {
                                    streamed.push_str(&text);
                                    yield Ok(Frame::Text(text));
                                }
                            }
                            Some(Ok(Item::Unknown(_))) => {}
                            Some(Err(error)) => break Err(error),
                            None => break stream.finish().await,
                        }
                    },
                };
                report.duration_ms = millis(started);
                match result {
                    Err(error) => {
                        let (kind, delay) = classify(&error, attempt);
                        report.error = Some(kind);
                        report.stop_reason = "error".into();
                        let retry = attempt < self.options.max_retries && report.first_token_ms.is_none();
                        observer.report(report);
                        if let Some(delay) = delay.filter(|_| retry) {
                            tracing::debug!(target: "omega::model", ?protocol, attempt, ?kind, ?delay, "provider_request_retry");
                            tokio::select! {
                                biased;
                                _ = cancel.cancelled() => return,
                                _ = tokio::time::sleep(delay) => continue,
                            }
                        }
                        yield Err(format!("provider request failed ({kind:?})"));
                        return;
                    }
                    Ok(response) => {
                        let frames = validated_frames(&response, &streamed, protocol, &mut report).and_then(|frames|{
                            content.set_reply(layout(&response,protocol,&self.binding)).map_err(|_|"duplicate reply layout")?;
                            Ok(frames)
                        });
                        tracing::debug!(target: "omega::model", elapsed_ms = report.duration_ms, ok = frames.is_ok(), "provider_request_finished");
                        observer.report(report);
                        match frames {
                            Ok(frames) => for frame in frames {
                                if cancel.is_cancelled() { return; }
                                yield Ok(frame);
                            },
                            Err(error) => yield Err(error.into()),
                        }
                        return;
                    }
                }
            }
        })
    }
}

fn millis(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

// Never forward raw provider bodies or transport error strings to persisted events.
fn classify(error: &ProviderError, attempt: u8) -> (ModelErrorKind, Option<Duration>) {
    let detail = error.report();
    let kind = match detail.http_status {
        Some(401 | 403) => ModelErrorKind::Authentication,
        Some(429) => ModelErrorKind::RateLimit,
        Some(408 | 504) => ModelErrorKind::Timeout,
        Some(500..=599) => ModelErrorKind::Transport,
        // Some endpoints send a provider error in an otherwise successful SSE stream.
        _ if matches!(
            detail.code.as_deref(),
            Some("invalid_api_key" | "authentication_error" | "UNAUTHENTICATED")
        ) =>
        {
            ModelErrorKind::Authentication
        }
        _ if matches!(
            detail.code.as_deref(),
            Some("rate_limit_exceeded" | "rate_limit_error" | "RESOURCE_EXHAUSTED")
        ) =>
        {
            ModelErrorKind::RateLimit
        }
        _ if detail.is_context_overflow() => ModelErrorKind::ContextOverflow,
        Some(400..=499) => ModelErrorKind::InvalidRequest,
        _ if matches!(error, ProviderError::Truncated) => ModelErrorKind::Truncated,
        _ => match detail.kind {
            ErrorKind::Http => ModelErrorKind::Transport,
            ErrorKind::Request | ErrorKind::Url => ModelErrorKind::InvalidRequest,
            ErrorKind::Cancelled => ModelErrorKind::Cancelled,
            ErrorKind::Timeout => ModelErrorKind::Timeout,
            ErrorKind::ProviderResponse if detail.is_retryable() => ModelErrorKind::Transport,
            _ => ModelErrorKind::Other,
        },
    };
    let delay = (detail.is_retryable()
        && matches!(
            kind,
            ModelErrorKind::Transport | ModelErrorKind::RateLimit | ModelErrorKind::Timeout
        ))
    .then(|| {
        detail
            .retry_after(SystemTime::now())
            .unwrap_or(Duration::from_millis(250 << attempt))
    })
    .filter(|wait| *wait <= Duration::from_secs(30));
    (kind, delay)
}

/// Validate every tool call before exposing any of the batch to an SDK consumer.
fn validated_frames(
    response: &CompletionResponse,
    streamed: &str,
    protocol: RigProtocol,
    report: &mut ModelReport,
) -> Result<Vec<Frame>, &'static str> {
    report.response_id = response.response_id().map(str::to_owned);
    if let Some(model) = response.model() {
        report.model = model.to_owned();
    }
    report.usage = TokenUsage {
        input: response.usage.input_tokens.unwrap_or_default(),
        output: response.usage.output_tokens.unwrap_or_default(),
        cache_read: response.usage.cached_input_tokens.unwrap_or_default(),
        cache_write: response
            .usage
            .cache_creation_input_tokens
            .unwrap_or_default(),
    };
    let (reason, error) = if response.aborted.is_some() {
        ("cancelled", Some(ModelErrorKind::Cancelled))
    } else if response.error.is_some() {
        ("error", Some(ModelErrorKind::Other))
    } else {
        match response.finish_reason() {
            Some(FinishReason::Stop) => ("stop", None),
            Some(FinishReason::ToolCalls) => ("tool_calls", None),
            Some(FinishReason::Length) => ("length", Some(ModelErrorKind::Truncated)),
            Some(FinishReason::ContentFilter) => ("content_filter", Some(ModelErrorKind::Other)),
            None => ("incomplete", Some(ModelErrorKind::Truncated)),
            _ => ("other", Some(ModelErrorKind::Other)),
        }
    };
    report.stop_reason = reason.into();
    report.error = error;
    if error.is_some() {
        return Err("incomplete model response");
    }
    if response.unfinished_calls().next().is_some() {
        report.error = Some(ModelErrorKind::Truncated);
        return Err("incomplete tool call");
    }
    let text = response.text();
    let Some(suffix) = text.strip_prefix(streamed) else {
        report.error = Some(ModelErrorKind::Other);
        return Err("inconsistent streamed response");
    };
    let mut frames = Vec::new();
    if !suffix.is_empty() {
        frames.push(Frame::Text(suffix.to_owned()));
    }
    let mut ids = HashSet::new();
    for call in response.tool_calls() {
        // Gemini permits id-less function calls. Rig assigns a local UUID
        // which stays paired with the tool result throughout Omega replay.
        if call.function.invalid_arguments.is_some()
            || (call.id.is_local() && protocol != RigProtocol::Gemini)
            || !ids.insert(&call.id)
        {
            report.error = Some(ModelErrorKind::Other);
            return Err("invalid tool call");
        }
        frames.push(Frame::Call(Call {
            id: call.id.to_string(),
            name: call.function.name.as_str().into(),
            args: call.function.arguments.clone().into(),
        }));
    }
    frames.push(Frame::Done);
    Ok(frames)
}

impl Model for RigModel {
    fn stream(&self, input: ModelRequest, cancel: CancellationToken) -> ModelStream {
        self.stream_observed(input, cancel, ModelObserver::default())
    }

    fn stream_observed(
        &self,
        input: ModelRequest,
        cancel: CancellationToken,
        observer: ModelObserver,
    ) -> ModelStream {
        self.clone()
            .generate(input, ContentHistory::default(), cancel, observer)
    }

    fn supports_images(&self) -> bool {
        self.vision
    }

    fn stream_content(
        &self,
        input: ModelRequest,
        content: ContentHistory,
        cancel: CancellationToken,
        observer: ModelObserver,
    ) -> ModelStream {
        self.clone().generate(input, content, cancel, observer)
    }
}
