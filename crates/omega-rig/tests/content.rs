use omega::*;
use omega_jsonl::JsonlStore;
use omega_rig::{RigModel, RigProtocol};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

const IMG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
const SIGNATURE: &str = "dmFsaWQtc2lnbmF0dXJl";
const MODEL: &str = "gemini-2.5-flash";

fn blocks() -> Vec<InputBlock> {
    vec![
        InputBlock::Text("检查".into()),
        InputBlock::image("image/png", IMG).unwrap(),
        InputBlock::Text("截图".into()),
    ]
}

fn gemini(parts: Value) -> String {
    let chunk = json!({"responseId":"reply_1","modelVersion":MODEL,"candidates":[{"content":{"role":"model","parts":parts},"finishReason":"STOP","index":0}]});
    format!("data: {chunk}\n\n")
}

async fn response(server: &MockServer, parts: Value, on_second: bool) {
    Mock::given(path(format!(
        "/v1beta/models/{MODEL}:streamGenerateContent"
    )))
    .and(move |req: &wiremock::Request| {
        String::from_utf8_lossy(&req.body).contains("functionResponse") == on_second
    })
    .respond_with(ResponseTemplate::new(200).set_body_raw(gemini(parts), "text/event-stream"))
    .expect(1)
    .mount(server)
    .await;
}
struct Lookup(Arc<AtomicUsize>);
#[async_trait]
impl Executor for Lookup {
    async fn execute(
        &self,
        action: AuthorizedAction,
        _: CancellationToken,
    ) -> Result<Value, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(action.call().args.clone())
    }
}
fn runtime(server: &MockServer, store: Arc<JsonlStore>, count: Arc<AtomicUsize>) -> Runtime {
    Runtime::builder(
        RigModel::from_protocol(
            RigProtocol::Gemini,
            &server.uri(),
            MODEL,
            "fixture-secret-content-never-persist",
        )
        .with_vision(true),
    )
    .store(store)
    .tool(
        ToolSpec::new("lookup", json!({"type":"object"})),
        Lookup(count),
    )
    .policy(|_: &Call| true)
    .token_budget(TokenBudget::new(8192, 1024))
    .build()
    .unwrap()
}
#[tokio::test]
async fn signed_interleaved_calls_survive_reopen_and_never_cross_endpoints() {
    let server = MockServer::builder().start().await;
    response(
        &server,
        json!([
            {"text":"在"},
            {"functionCall":{"name":"lookup","args":{"n":1}},"thoughtSignature":SIGNATURE},
            {"text":"中"},
            {"functionCall":{"name":"lookup","args":{"n":2}}},
            {"text":"后"}
        ]),
        false,
    )
    .await;
    response(&server, json!([{"text":"ok"}]), true).await;
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join("sessions");
    let count = Arc::new(AtomicUsize::default());
    {
        let store = Arc::new(JsonlStore::open(&session_dir).unwrap());
        let rt = runtime(&server, store.clone(), count.clone());
        let run = rt.start_content("session", blocks(), "first").unwrap();
        assert_eq!(run.wait().await.unwrap(), Outcome::Completed("ok".into()));
        assert_eq!(run.input_blocks().unwrap(), blocks());
        let order = run.reply_content(1).unwrap().unwrap();
        assert_eq!(
            order.blocks,
            [
                ReplyBlock::TextEnd(3),
                ReplyBlock::Call(0),
                ReplyBlock::TextEnd(6),
                ReplyBlock::Call(1),
                ReplyBlock::TextEnd(9)
            ]
        );
        assert_eq!(count.load(Ordering::SeqCst), 2);
        let requests = server.received_requests().await.unwrap();
        let body: Value = requests[1].body_json().unwrap();
        let parts = &body["contents"][1]["parts"];
        assert_eq!(parts[1]["thoughtSignature"], SIGNATURE, "{body}");
        assert_eq!(parts[1]["functionCall"]["args"]["n"], 1);
        assert_eq!(parts[2]["text"], "中");
        assert_eq!(parts[3]["functionCall"]["args"]["n"], 2);
        let prompt = &body["contents"][0]["parts"];
        assert_eq!(prompt[0]["text"], "检查");
        assert_eq!(prompt[1]["inlineData"]["data"], IMG, "{body}");
        assert_eq!(prompt[2]["text"], "截图");
        store.fork("session", "first", "branch").unwrap();
        assert!(matches!(
            rt.start("session", "检查截图", "first"),
            Err(Error::CommandConflict)
        ));
    }
    let other = MockServer::builder().start().await;
    response(&other, json!([{"text":"continued"}]), true).await;
    let store = Arc::new(JsonlStore::open_existing(&session_dir).unwrap());
    let rt = runtime(&other, store.clone(), count.clone());
    let replay = rt.resume("session", "first").unwrap();
    assert_eq!(
        replay.wait().await.unwrap(),
        Outcome::Completed("ok".into())
    );
    assert_eq!(replay.input_blocks().unwrap(), blocks());
    assert_eq!(replay.reply_content(1).unwrap().unwrap().blocks.len(), 5);
    assert!(matches!(
        rt.start("session", "检查截图", "first"),
        Err(Error::CommandConflict)
    ));
    assert_eq!(
        rt.start("branch", "next", "second")
            .unwrap()
            .wait()
            .await
            .unwrap(),
        Outcome::Completed("continued".into())
    );
    let body: Value = other.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    assert!(!body.to_string().contains(SIGNATURE));
    assert_eq!(body["contents"][1]["parts"][2]["text"], "中");
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert!(
        !serde_json::to_string(&store.load("session").unwrap())
            .unwrap()
            .contains("fixture-secret-content-never-persist")
    );
}

#[tokio::test]
async fn invalid_or_over_budget_images_are_rejected_before_network() {
    assert!(InputBlock::image("image/jpeg", IMG).is_err());
    assert!(InputBlock::image("image/png", "not base64!").is_err());
    assert!(InputBlock::image_bytes("image/webp", &vec![0; 4 * 1024 * 1024 + 1]).is_err());
    let server = MockServer::builder().start().await;
    let m = RigModel::from_protocol(RigProtocol::Gemini, &server.uri(), MODEL, "key");
    let store = Arc::new(MemoryStore::default());
    let rt = Runtime::builder(m.clone())
        .store(store.clone())
        .build()
        .unwrap();
    assert!(matches!(
        rt.start_content("s", blocks(), "a"),
        Err(Error::Configuration)
    ));
    assert!(store.load("s").unwrap().runs.is_empty());
    let rt = Runtime::builder(m.with_vision(true))
        .token_budget(TokenBudget::new(1024, 128))
        .build()
        .unwrap();
    let run = rt.start_content("s", blocks(), "b").unwrap();
    assert!(matches!(run.wait().await.unwrap(),Outcome::Failed(e) if e.contains("budget")));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn vision_payloads_for_chat_messages_and_responses_preserve_order() {
    for (protocol, route, name, location) in [
        (
            RigProtocol::Chat,
            "/v1/chat/completions",
            "gpt-4o",
            "messages",
        ),
        (
            RigProtocol::Messages,
            "/v1/messages",
            "claude-sonnet-4-5",
            "messages",
        ),
        (RigProtocol::Responses, "/v1/responses", "gpt-4o", "input"),
    ] {
        let server = MockServer::builder().start().await;
        // The request body is our assertion. No provider output is needed.
        Mock::given(path(route))
            .respond_with(ResponseTemplate::new(400))
            .expect(1)
            .mount(&server)
            .await;
        let rt = Runtime::builder(
            RigModel::from_protocol(protocol, &server.uri(), name, "fixture").with_vision(true),
        )
        .build()
        .unwrap();
        let run = rt.start_content("s", blocks(), "a").unwrap();
        assert!(matches!(run.wait().await.unwrap(), Outcome::Failed(_)));
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1, "{protocol:?}");
        let body: Value = requests[0].body_json().unwrap();
        let parts: Vec<_> = body[location]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0]["text"], "检查", "{protocol:?} {body}");
        assert!(parts[1].to_string().contains(IMG), "{protocol:?} {body}");
        assert!(parts[1].to_string().contains("image/png"));
        assert_eq!(parts[2]["text"], "截图");
    }
}

#[tokio::test]
async fn legacy_stream_order_is_captured_and_invalid_layouts_fail_verification() {
    let script = ScriptedModel::new([
        vec![
            Frame::Text("甲".into()),
            Frame::Call(Call {
                id: "one".into(),
                name: "lookup".into(),
                args: json!({}),
            }),
            Frame::Text("乙".into()),
            Frame::Done,
        ],
        vec![Frame::Text("end".into()), Frame::Done],
    ]);
    let store = Arc::new(MemoryStore::default());
    let rt = Runtime::builder(script)
        .store(store.clone())
        .build()
        .unwrap();
    let run = rt.start("a", "start", "one").unwrap();
    assert_eq!(run.wait().await.unwrap(), Outcome::Completed("end".into()));
    assert_eq!(
        run.reply_content(1).unwrap().unwrap().blocks,
        [
            ReplyBlock::TextEnd(3),
            ReplyBlock::Call(0),
            ReplyBlock::TextEnd(6)
        ]
    );
    let mut snapshot = serde_json::to_value(store.load("a").unwrap()).unwrap();
    let parts = &mut snapshot["runs"][0]["content"]["replies"]["1"]["blocks"];
    assert_eq!(parts[1]["call"], 0);
    parts[0]["text_end"] = json!(1);
    let corrupt: Session = serde_json::from_value(snapshot).unwrap();
    assert_eq!(corrupt.validate(), Err(Error::Storage));
}

#[tokio::test]
async fn refreshing_a_credential_never_reuses_the_previous_key_after_logout() {
    use futures::StreamExt;
    let server = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let model = RigModel::from_protocol(RigProtocol::Chat, &server.uri(), "m", "unused")
        .with_key_provider({
            let calls = calls.clone();
            move || match calls.fetch_add(1, Ordering::SeqCst) {
                0 => Ok("first".into()),
                1 => Ok("renewed".into()),
                _ => Err("sensitive marker".into()),
            }
        });
    for i in 0..3 {
        let mut stream = model.stream(
            ModelRequest {
                history: vec![Event::Started("hello".into())],
                tools: vec![],
            },
            CancellationToken::new(),
        );
        let result = stream.next().await.unwrap();
        assert!(result.is_err());
        if i == 2 {
            assert_eq!(result.err().unwrap(), "model login required");
        }
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].headers["authorization"], "Bearer first");
    assert_eq!(requests[1].headers["authorization"], "Bearer renewed");
}
