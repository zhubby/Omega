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

// Rig's process-wide client can retain a keep-alive connection owned by
// another test's Tokio runtime. Use a fresh address for each mock server.
async fn mock_server() -> wiremock::MockServer {
    wiremock::MockServer::builder().start().await
}

#[tokio::test]
async fn offline_protocols() {
    use wiremock::{Mock, ResponseTemplate, matchers::path};
    for (protocol, endpoint) in [
        (Protocol::Chat, "/v1/chat/completions"),
        (Protocol::Messages, "/v1/messages"),
    ] {
        let server = mock_server().await;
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

mod observed {
    use super::{Lookup, fixture, mock_server};
    use futures::StreamExt;
    use omega::{
        Call, CancellationToken, Event, Frame, Model, ModelErrorKind, ModelObserver, ModelRequest,
        Outcome, Runtime, ToolSpec,
    };
    use omega_rig::{Protocol, RigModel, RigOptions, RigProtocol};
    use serde_json::{Value, json};
    use std::time::Duration;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

    fn query() -> ModelRequest {
        ModelRequest {
            history: vec![Event::Started("find the order".into())],
            tools: vec![ToolSpec::new(
                "order",
                json!({"type":"object","description":"Find a tracking code by order ID",
                      "properties":{"id":{"type":"integer"}},"required":["id"]}),
            )],
        }
    }

    fn configured_chat(server: &MockServer, retries: u8) -> RigModel {
        RigModel::new(Protocol::Chat, &server.uri(), "qwen3", "fixture-key")
            .with_options(RigOptions {
                max_tokens: 8192,
                temperature: Some(0.25),
                max_retries: retries,
            })
            .unwrap()
    }

    async fn collect(model: &RigModel) -> (Vec<Result<Frame, String>>, ModelObserver) {
        let observer = ModelObserver::default();
        let frames = model
            .stream_observed(query(), CancellationToken::new(), observer.clone())
            .collect()
            .await;
        (frames, observer)
    }

    #[test]
    fn validate_model_controls_before_calling_a_provider() {
        for options in [
            RigOptions {
                max_tokens: 0,
                ..Default::default()
            },
            RigOptions {
                max_retries: 6,
                ..Default::default()
            },
            RigOptions {
                temperature: Some(f64::NAN),
                ..Default::default()
            },
            RigOptions {
                temperature: Some(1.1),
                ..Default::default()
            },
        ] {
            let model = RigModel::new(Protocol::Messages, "https://example.org", "model", "");
            assert!(model.with_options(options).is_err());
        }
        for name in ["chat", "messages", "responses", "gemini"] {
            assert_eq!(name.parse::<RigProtocol>().unwrap().as_str(), name);
        }
        assert!("unknown".parse::<RigProtocol>().is_err());
    }

    #[tokio::test]
    async fn chat_options_descriptions_and_usage_are_preserved() {
        let server = mock_server().await;
        let text = "package ".repeat(1024);
        let usage = json!({"id":"chat-1","created":1,"model":"qwen3","object":"chat.completion.chunk",
            "choices":[],"usage":{"prompt_tokens":12,"completion_tokens":1024,"total_tokens":1036,
            "prompt_tokens_details":{"cached_tokens":8}}});
        let stream = fixture(Protocol::Chat, true)
            .replace("PKG42", &text)
            .replace("data: [DONE]", &format!("data: {usage}\n\ndata: [DONE]"));
        Mock::given(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream"))
            .expect(1)
            .mount(&server)
            .await;
        let (frames, observer) = collect(&configured_chat(&server, 0)).await;
        assert!(
            matches!(frames.as_slice(), [Ok(Frame::Text(s)), Ok(Frame::Done)] if s==&text),
            "{frames:?}"
        );
        let request: Value = server.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        assert_eq!(request["max_tokens"], 8192);
        assert_eq!(request["temperature"], 0.25);
        assert_eq!(
            request["tools"][0]["function"]["description"],
            "Find a tracking code by order ID"
        );
        let reports = observer.take();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].response_id.as_deref(), Some("chat-1"));
        assert_eq!(reports[0].stop_reason, "stop");
        assert_eq!(reports[0].usage.output, 1024);
        assert_eq!(reports[0].usage.input, 12);
        assert_eq!(reports[0].usage.cache_read, 8);
        assert!(reports[0].first_token_ms.is_some());
        assert!(reports[0].error.is_none());
    }

    #[tokio::test]
    async fn messages_include_cache_usage_in_total_input() {
        let server = mock_server().await;
        let stream = fixture(Protocol::Messages, true).replace(
            "\"input_tokens\":4",
            "\"input_tokens\":4,\"cache_read_input_tokens\":3,\"cache_creation_input_tokens\":2",
        );
        Mock::given(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream"))
            .expect(1)
            .mount(&server)
            .await;
        let model = RigModel::new(Protocol::Messages, &server.uri(), "qwen3", "key");
        let (frames, observer) = collect(&model).await;
        assert!(matches!(frames.last(), Some(Ok(Frame::Done))), "{frames:?}");
        let reports = observer.take();
        assert_eq!(reports[0].usage.input, 9);
        assert_eq!(reports[0].usage.cache_read, 3);
        assert_eq!(reports[0].usage.cache_write, 2);
        assert_eq!(reports[0].usage.output, 8);
        assert_eq!(reports[0].response_id.as_deref(), Some("msg_1"));
        let request: Value = server.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        assert_eq!(request["max_tokens"], 4096);
        assert!(request.get("temperature").is_none());
    }

    #[tokio::test]
    async fn transient_failure_retries_once_and_reports_both_attempts() {
        let server = mock_server().await;
        Mock::given(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("retry-after", "0")
                    .set_body_json(json!({"error":{"message":"rate limit"}})),
            )
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(fixture(Protocol::Chat, true), "text/event-stream"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let (frames, observer) = collect(&configured_chat(&server, 1)).await;
        assert!(matches!(frames.last(), Some(Ok(Frame::Done))), "{frames:?}");
        let reports = observer.take();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].error, Some(ModelErrorKind::RateLimit));
        assert!(reports[1].error.is_none());
    }

    #[tokio::test]
    async fn context_overflow_rebuilds_a_smaller_request_once() {
        let server = mock_server().await;
        let route = "/v1/chat/completions";
        let success = ResponseTemplate::new(200)
            .set_body_raw(fixture(Protocol::Chat, true), "text/event-stream");
        Mock::given(path(route))
            .respond_with(success.clone())
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path(route))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error":{"code":"context_length_exceeded","message":"private-echo"}
            })))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path(route))
            .respond_with(success)
            .expect(1)
            .mount(&server)
            .await;
        let rt = Runtime::builder(configured_chat(&server, 2))
            .token_budget(omega::TokenBudget::new(16384, 8192))
            .build()
            .unwrap();
        let prior = rt.start("history", &"old ".repeat(1024), "first").unwrap();
        assert_eq!(
            prior.wait().await.unwrap(),
            Outcome::Completed("PKG42".into())
        );
        let run = rt.start("history", "current question", "second").unwrap();
        assert_eq!(
            run.wait().await.unwrap(),
            Outcome::Completed("PKG42".into())
        );
        let reports = run.model_reports().unwrap();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].error, Some(ModelErrorKind::ContextOverflow));
        assert_eq!(reports[1].error, None);
        let token_report = run.token_report().unwrap().unwrap();
        assert!(token_report.overflow_retry);
        assert!(token_report.compacted_events > 0);
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[2].body.len() < requests[1].body.len());
        assert!(String::from_utf8_lossy(&requests[2].body).contains("current question"));
    }

    #[tokio::test]
    async fn retry_budget_and_error_privacy() {
        for (status, code, kind, requests) in [
            (401, "invalid_api_key", ModelErrorKind::Authentication, 1),
            (
                400,
                "context_length_exceeded",
                ModelErrorKind::ContextOverflow,
                1,
            ),
            (422, "invalid_request", ModelErrorKind::InvalidRequest, 1),
            (503, "unavailable", ModelErrorKind::Transport, 2),
        ] {
            let server = mock_server().await;
            Mock::given(path("/v1/chat/completions"))
                .respond_with(
                    ResponseTemplate::new(status)
                        .insert_header("retry-after", "0")
                        .set_body_json(json!({"error":{"message":"private-echo","code":code}})),
                )
                .expect(requests)
                .mount(&server)
                .await;
            let (frames, observer) = collect(&configured_chat(&server, 1)).await;
            assert!(
                matches!(frames.as_slice(), [Err(error)] if !error.contains("private-echo") && !error.contains("fixture-key"))
            );
            let reports = observer.take();
            assert_eq!(reports.len(), requests as usize, "{status} {reports:?}");
            assert!(reports.iter().all(|r| r.error == Some(kind)), "{reports:?}");
        }
    }

    #[tokio::test]
    async fn a_length_cutoff_or_dropped_stream_never_dispatches_an_unfinished_call() {
        let length = fixture(Protocol::Chat, false).replace(
            "\"finish_reason\":\"tool_calls\"",
            "\"finish_reason\":\"length\"",
        );
        let dropped = fixture(Protocol::Chat, false)
            .split_once("\n\n")
            .unwrap()
            .0
            .to_owned()
            + "\n\n";
        for stream in [length, dropped] {
            let server = mock_server().await;
            Mock::given(path("/v1/chat/completions"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream"))
                .expect(1)
                .mount(&server)
                .await;
            let (frames, observer) = collect(&configured_chat(&server, 1)).await;
            assert!(matches!(frames.as_slice(), [Err(_)]), "{frames:?}");
            assert_eq!(observer.take()[0].error, Some(ModelErrorKind::Truncated));
        }
    }

    #[tokio::test]
    async fn a_bad_second_call_rejects_the_whole_batch() {
        for (id, args) in [
            ("order_1", "{}"),
            ("", "{}"),
            ("order_2", "{"),
            ("order_2", "[]"),
        ] {
            let server = mock_server().await;
            let fixture = fixture(Protocol::Chat, false);
            let (first, rest) = fixture.split_once("\n\n").unwrap();
            let mut chunk: Value =
                serde_json::from_str(first.strip_prefix("data: ").unwrap()).unwrap();
            let calls = chunk["choices"][0]["delta"]["tool_calls"]
                .as_array_mut()
                .unwrap();
            calls.push(json!({"index":1,"id":id,"type":"function",
                "function":{"name":"order","arguments":args}}));
            let stream = format!("data: {chunk}\n\n{rest}");
            Mock::given(path("/v1/chat/completions"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream"))
                .expect(1)
                .mount(&server)
                .await;
            let (frames, observer) = collect(&configured_chat(&server, 1)).await;
            assert!(
                matches!(frames.as_slice(), [Err(_)]),
                "{id} {args} {frames:?}"
            );
            assert!(observer.take()[0].error.is_some());
        }
    }

    #[tokio::test]
    async fn disabled_retries_and_long_retry_after_do_not_resubmit() {
        for (retries, seconds) in [(0, "0"), (2, "45")] {
            let server = mock_server().await;
            Mock::given(path("/v1/chat/completions"))
                .respond_with(ResponseTemplate::new(429).insert_header("retry-after", seconds))
                .expect(1)
                .mount(&server)
                .await;
            let (frames, observer) = tokio::time::timeout(
                Duration::from_secs(5),
                collect(&configured_chat(&server, retries)),
            )
            .await
            .unwrap();
            assert!(matches!(frames.as_slice(), [Err(_)]), "{frames:?}");
            assert_eq!(observer.take()[0].error, Some(ModelErrorKind::RateLimit));
        }
    }

    #[tokio::test]
    async fn cancellation_interrupts_retry_backoff() {
        let server = mock_server().await;
        Mock::given(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "20"))
            .expect(1)
            .mount(&server)
            .await;
        let observer = ModelObserver::default();
        let token = CancellationToken::new();
        let mut stream =
            configured_chat(&server, 2).stream_observed(query(), token.clone(), observer.clone());
        tokio::time::timeout(Duration::from_secs(5),async {
            tokio::select! {
                _ = async {while observer.reports().is_empty() {tokio::task::yield_now().await;}} => token.cancel(),
                next=stream.next()=>panic!("stream ended before cancellation {next:?}"),
            }
            assert!(stream.next().await.is_none());
        }).await.unwrap();
        assert_eq!(observer.take()[0].error, Some(ModelErrorKind::RateLimit));
    }

    #[tokio::test]
    async fn responses_stream_failure_after_text_is_never_retried() {
        let server = mock_server().await;
        let stream = [
            json!({"type":"response.output_text.delta","item_id":"msg_1","output_index":0,
                "content_index":0,"sequence_number":1,"delta":"partial"}),
            json!({"type":"response.failed","sequence_number":2,"response":{
                "id":"resp_1","object":"response","status":"failed","model":"model",
                "created_at":1, "output":[],"tools":[],
                "error":{"code":"rate_limit_exceeded","message":"private-echo"}}}),
        ]
        .into_iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect::<String>();
        Mock::given(path("/v1/responses"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream"))
            .expect(1)
            .mount(&server)
            .await;
        let model = RigModel::from_protocol(RigProtocol::Responses, &server.uri(), "model", "key")
            .with_options(RigOptions {
                max_retries: 1,
                ..Default::default()
            })
            .unwrap();
        let (frames, observer) = collect(&model).await;
        assert!(
            matches!(frames.as_slice(), [Ok(Frame::Text(text)),Err(message)] if text=="partial" && !message.contains("private-echo")),
            "{frames:?}"
        );
        let reports = observer.take();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].error, Some(ModelErrorKind::RateLimit));
    }

    fn responses(second: bool) -> String {
        let item = if second {
            json!({"type":"message","id":"msg_1","role":"assistant","status":"completed",
                   "content":[{"type":"output_text","text":"PKG42","annotations":[]}]})
        } else {
            json!({"type":"function_call","id":"fc_order","call_id":"call_order","name":"order",
                   "arguments":"{\"id\":42}","status":"completed"})
        };
        let done = json!({"type":"response.output_item.done","output_index":0,"sequence_number":1,"item":item});
        let finish = json!({"type":"response.completed","sequence_number":2,
            "response":{"id":"resp_1","object":"response","created_at":1,"status":"completed",
                "model":"model","output":[item],"tools":[],"usage":{"input_tokens":4,"output_tokens":9,"total_tokens":13}}});
        format!("data: {done}\n\ndata: {finish}\n\n")
    }

    fn gemini(second: bool) -> String {
        // Gemini can omit function call ids.
        let part = if second {
            json!({"text":"PKG42"})
        } else {
            json!({"functionCall":{"name":"order","args":{"id":42}}})
        };
        let finish = json!({"responseId":"response_1","modelVersion":"gemini-2.5-flash",
            "candidates":[{"content":{"role":"model","parts":[part]},"finishReason":"STOP","index":0}],
            "usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":9,"totalTokenCount":13}});
        format!("data: {finish}\n\n")
    }

    #[tokio::test]
    async fn responses_and_gemini_replay_tool_results_to_the_correct_wire() {
        for (protocol, name, endpoint, api_root) in [
            (RigProtocol::Responses, "model", "/v1/responses", "/v1/"),
            (
                RigProtocol::Gemini,
                "gemini-2.5-flash",
                "/v1beta/models/gemini-2.5-flash:streamGenerateContent",
                "/v1beta/",
            ),
        ] {
            let server = mock_server().await;
            for second in [false, true] {
                let data = if protocol == RigProtocol::Responses {
                    responses(second)
                } else {
                    gemini(second)
                };
                Mock::given(path(endpoint))
                    .and(move |req: &wiremock::Request| {
                        String::from_utf8_lossy(&req.body).contains("PKG42") == second
                    })
                    .respond_with(
                        ResponseTemplate::new(200).set_body_raw(data, "text/event-stream"),
                    )
                    .expect(1)
                    .mount(&server)
                    .await;
            }
            let model = RigModel::from_protocol(
                protocol,
                &format!("{}{api_root}", server.uri()),
                name,
                "fixture-key",
            );
            let rt = Runtime::builder(model)
                .tool(query().tools.remove(0), Lookup("PKG42".into()))
                .policy(|_: &Call| true)
                .limits(2, 1)
                .build()
                .unwrap();
            let run = rt.start("test", "find Order 42", "cmd").unwrap();
            assert_eq!(
                run.wait().await.unwrap(),
                Outcome::Completed("PKG42".into()),
                "{protocol:?}"
            );
            let reports = run.model_reports().unwrap();
            assert_eq!(reports.len(), 2);
            assert_eq!(reports[0].stop_reason, "tool_calls");
            assert_eq!(reports[1].stop_reason, "stop");
            assert_eq!(reports[1].provider, protocol.as_str());
            assert_eq!(run.token_usage().unwrap().input, 8);
            assert_eq!(run.token_usage().unwrap().output, 18);
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 2);
            let followup = &requests[1];
            let body: Value = followup.body_json().unwrap();
            assert!(!followup.url.as_str().contains("fixture-key"));
            if protocol == RigProtocol::Responses {
                assert_eq!(body["store"], false);
                assert_eq!(body["max_output_tokens"], 4096);
                let results = body["input"].as_array().unwrap();
                assert!(
                    results.iter().any(
                        |v| v["type"] == "function_call_output" && v["call_id"] == "call_order"
                    ),
                    "{body}"
                );
            } else {
                assert_eq!(followup.headers["x-goog-api-key"], "fixture-key");
                assert_eq!(body["generationConfig"]["maxOutputTokens"], 4096);
                assert_eq!(
                    body["contents"][2]["parts"][0]["functionResponse"]["name"], "order",
                    "{body}"
                );
            }
        }
    }
}
