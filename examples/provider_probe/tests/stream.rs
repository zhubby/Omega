use futures::StreamExt;
use rig_core::{
    completion::{CompletionRequest, CompletionResponse, FinishReason},
    driver::Model,
    message::CallId,
    providers::openai::wire::OpenAIConfig,
    test_utils::MockStreamingClient,
};
use serde_json::{Value, json};

fn frame(delta: Value, reason: Option<&str>) -> String {
    let body = json!({"id":"fixture-1","object":"chat.completion.chunk","created":1,"model":"test-model","x_vendor":"opaque-marker","choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
    format!("data: {body}\n\n")
}

fn fragments() -> String {
    [
        (0, Some("first"), "{\"id\":"),
        (1, Some("second"), "{\"id\":"),
        (0, None, "1}"),
        (1, None, "2}"),
    ]
    .into_iter()
    .map(|(index, id, args)| {
        let function = json!({"name":id.map(|_|"lookup"),"arguments":args});
        let call = json!({"index":index,"id":id,"type":"function","function":function});
        frame(json!({"tool_calls":[call]}), None)
    })
    .collect()
}

fn complete() -> String {
    let usage = json!({"id":"fixture-1","object":"chat.completion.chunk","model":"test-model","created":1,"choices":[],"usage":{"prompt_tokens":8,"completion_tokens":4,"total_tokens":12}});
    fragments()
        + &frame(json!({}), Some("tool_calls"))
        + &format!("data: {usage}\n\ndata: [DONE]\n\n")
}

fn model(data: String) -> Model<rig_core::providers::openai::wire::Chat, MockStreamingClient> {
    Model::new(
        OpenAIConfig::new("fixture").chat("test-model"),
        MockStreamingClient {
            sse_bytes: data.into(),
        },
    )
}

async fn probe(data: String) -> Result<CompletionResponse, String> {
    let stream = model(data)
        .stream(CompletionRequest::new("lookup"))
        .map_err(|error| error.to_string())?;
    stream.finish().await.map_err(|error| error.to_string())
}

#[tokio::test]
async fn interleaved_calls_are_data_only() {
    let response = probe(complete()).await.unwrap();
    let calls: Vec<_> = response.tool_calls().collect();
    assert_eq!(calls.len(), 2);
    assert!(matches!(&calls[0].id,CallId::Provider(id) if id.as_str()=="first"));
    assert!(matches!(&calls[1].id,CallId::Provider(id) if id.as_str()=="second"));
    assert_eq!(calls[0].function.arguments["id"], 1);
    assert_eq!(calls[1].function.arguments["id"], 2);
    assert_eq!(response.finish_reason(), Some(FinishReason::ToolCalls));
    assert_eq!(response.origin.response_id.as_deref(), Some("fixture-1"));
    assert_eq!(response.raw["x_vendor"], "opaque-marker");
    assert_eq!(response.usage.input_tokens, Some(8));
    assert_eq!(response.usage.output_tokens, Some(4));
    assert_eq!(response.usage.total_tokens, Some(12));
}

#[tokio::test]
async fn missing_finish_frame() {
    assert!(
        probe(fragments())
            .await
            .unwrap_err()
            .contains("ended before")
    );
}

#[tokio::test]
async fn cancel_after_first_event() {
    let bytes = bytes::Bytes::from(complete());
    let mut stream = Model::new(
        OpenAIConfig::new("fixture").chat("test-model"),
        MockStreamingClient {
            sse_bytes: bytes.clone(),
        },
    )
    .stream(CompletionRequest::new("lookup"))
    .unwrap();
    stream.next().await.unwrap().unwrap();
    assert!(!bytes.is_unique());
    drop(stream);
    assert!(bytes.is_unique());
}
