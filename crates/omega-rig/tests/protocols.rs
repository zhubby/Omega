use omega::*;
use omega_rig::{Protocol, RigModel};
use serde_json::{Value, json};

fn fixture(protocol: Protocol, second: bool) -> String {
    match protocol {
        Protocol::Chat => {
            let (delta, reason) = if second {
                (json!({"content":"PKG42"}), "stop")
            } else {
                (
                    json!({"tool_calls":[{"index":0,"id":"order_1","type":"function","function":{"name":"order","arguments":"{\"id\":42}"}}]}),
                    "tool_calls",
                )
            };
            let chunk = |data: Value, end: Option<&str>| json!({"id":"chat-1","created":1,"model":"qwen3","object":"chat.completion.chunk","choices":[{"index":0,"delta":data,"finish_reason":end}]});
            format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                chunk(delta, None),
                chunk(json!({}), Some(reason))
            )
        }
        Protocol::Messages => {
            let (block, delta, stop) = if second {
                (
                    json!({"type":"text","text":""}),
                    json!({"type":"text_delta","text":"PKG42"}),
                    "end_turn",
                )
            } else {
                (
                    json!({"type":"tool_use","id":"order_1","name":"order","input":{}}),
                    json!({"type":"input_json_delta","partial_json":"{\"id\":42}"}),
                    "tool_use",
                )
            };
            [json!({"type":"message_start","message":{"type":"message","role":"assistant","id":"msg_1","model":"qwen3","content":[],"usage":{"input_tokens":4,"output_tokens":0}}}),
             json!({"type":"content_block_start","index":0,"content_block":block}),json!({"type":"content_block_delta","index":0,"delta":delta}),json!({"type":"content_block_stop","index":0}),
             json!({"type":"message_delta","delta":{"stop_reason":stop},"usage":{"output_tokens":8}}),json!({"type":"message_stop"})].into_iter().map(|event|format!("event: {}\ndata: {event}\n\n",event["type"].as_str().unwrap())).collect()
        }
    }
}

#[tokio::test]
async fn offline_protocols() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
    for (protocol, endpoint) in [
        (Protocol::Chat, "/v1/chat/completions"),
        (Protocol::Messages, "/v1/messages"),
    ] {
        let server = MockServer::start().await;
        for second in [false, true] {
            Mock::given(path(endpoint))
                .and(move |req: &wiremock::Request| {
                    String::from_utf8_lossy(&req.body).contains("PKG42") == second
                })
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_raw(fixture(protocol, second), "text/event-stream"),
                )
                .expect(1)
                .mount(&server)
                .await;
        }
        order(protocol, &server.uri(), "PKG42".into()).await;
    }
}

struct Lookup(String);
#[async_trait]
impl Executor for Lookup {
    async fn execute(
        &self,
        action: AuthorizedAction,
        _cancel: CancellationToken,
    ) -> Result<Value, String> {
        assert_eq!(action.call().args["id"], 42);
        Ok(json!({"tracking":self.0}))
    }
}
async fn order(protocol: Protocol, url: &str, tracking: String) {
    let model = RigModel::new(protocol, url, "qwen3", "local");
    let spec = ToolSpec::new(
        "order",
        json!({"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]}),
    );
    let runtime = Runtime::builder(model)
        .limits(3, 1)
        .tool(spec, Lookup(tracking.clone()))
        .policy(|call: &Call| call.name == "order" && call.args["id"] == 42)
        .build()
        .unwrap();
    let run=runtime.start("s","Use the order tool with id 42 now. After receiving its result, reply only with the exact tracking code.","cmd").unwrap();
    let outcome = run.wait().await.unwrap();
    println!("{protocol:?} {:?}", run.events().unwrap());
    assert!(matches!(outcome,Outcome::Completed(text) if text.contains(&tracking)));
    let state = State::replay(&run.events().unwrap()).unwrap();
    assert_eq!((state.turns(), state.calls()), (2, 1));
}

#[tokio::test]
#[ignore = "requires a local llama-server on port 18991"]
async fn live_local() {
    for protocol in [Protocol::Chat, Protocol::Messages] {
        let code = format!(
            "PKG{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_millis()
                + 1000
        );
        order(protocol, "http://127.0.0.1:18991", code).await;
    }
}
