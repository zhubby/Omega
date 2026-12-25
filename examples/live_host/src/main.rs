use omega::*;
use omega_rig::{RigModel, RigProtocol};
use omega_sqlite::SqliteStore;
use serde_json::{Value, json};
use std::{
    io::Write,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Counted {
    model: RigModel,
    requests: Arc<AtomicUsize>,
}

impl Model for Counted {
    fn stream(&self, request: ModelRequest, cancel: CancellationToken) -> ModelStream {
        self.stream_observed(request, cancel, ModelObserver::default())
    }

    fn supports_images(&self) -> bool {
        self.model.supports_images()
    }

    fn stream_observed(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
        observer: ModelObserver,
    ) -> ModelStream {
        self.stream_content(request, ContentHistory::default(), cancel, observer)
    }

    fn stream_content(
        &self,
        request: ModelRequest,
        content: ContentHistory,
        cancel: CancellationToken,
        observer: ModelObserver,
    ) -> ModelStream {
        self.requests.fetch_add(1, Ordering::SeqCst);
        self.model
            .stream_content(request, content, cancel, observer)
    }
}

struct Lookup {
    attempts: Arc<AtomicUsize>,
    log: PathBuf,
    receipt: String,
}

fn provider_key(endpoint: &str, configured: Option<String>) -> Result<String, &'static str> {
    if endpoint.starts_with("https://") {
        configured
            .filter(|value| !value.trim().is_empty())
            .ok_or("OMEGA_API_KEY is required for HTTPS live acceptance")
    } else {
        Ok("local".into())
    }
}

#[async_trait]
impl Executor for Lookup {
    async fn execute(
        &self,
        action: AuthorizedAction,
        _cancel: CancellationToken,
    ) -> Result<Value, String> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if action.call().name != "lookup" || action.call().args != json!({"id": 42}) {
            return Err("unexpected lookup".into());
        }
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&self.log)
            .map_err(|error| error.to_string())?;
        writeln!(file, "lookup").map_err(|error| error.to_string())?;
        Ok(json!({"tracking": self.receipt}))
    }
}

fn verify(
    events: &[Event],
    requests: usize,
    attempts: usize,
    log: &str,
    replay: bool,
    receipt: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let state = State::replay(events)?;
    let completed =
        matches!(state.outcome(), Some(Outcome::Completed(text)) if text.contains(receipt));
    let results = events.iter().filter(|event| {
        matches!(event, Event::ToolResult { output: Ok(value), .. } if value["tracking"] == receipt)
    }).count();
    if !completed || results != 1 || state.calls() != 1 || log != "lookup\n" {
        return Err("live lookup did not complete with exactly one verified tool result".into());
    }
    if attempts != usize::from(!replay) {
        return Err("unexpected tool attempts during live lookup or replay".into());
    }
    if (replay && requests != 0) || (!replay && !(2..=4).contains(&requests)) {
        return Err("unexpected model requests; completed replay must be offline".into());
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [directory, endpoint, model, protocol, receipt] = arguments.as_slice() else {
        return Err(
            "usage: omega-live-host NEW_WORK ENDPOINT MODEL chat|messages|responses|gemini RECEIPT"
                .into(),
        );
    };
    let selected: RigProtocol = protocol.parse()?;
    let key = provider_key(endpoint, std::env::var("OMEGA_API_KEY").ok())?;
    let directory = PathBuf::from(directory);
    std::fs::create_dir_all(&directory)?;
    let marker = directory.join("accepted.json");
    let configuration = json!([endpoint, model, protocol, receipt]);
    let replay = marker.exists();
    if replay && serde_json::from_slice::<Value>(&std::fs::read(&marker)?)? != configuration {
        return Err("live replay configuration changed".into());
    }
    let requests = Arc::new(AtomicUsize::new(0));
    let attempts = Arc::new(AtomicUsize::new(0));
    let runtime = Runtime::builder(Counted {
        model: RigModel::from_protocol(selected, endpoint, model, &key),
        requests: requests.clone(),
    })
    .store(Arc::new(SqliteStore::open(directory.join("runs.db"))?))
    .version(configuration.to_string())
    .limits(4, 2)
    .tool(
        ToolSpec::new("lookup", json!({"type":"object","properties":{"id":{"type":"integer"}},"required":["id"],"additionalProperties":false})),
        Lookup { attempts: attempts.clone(), log: directory.join("calls.txt"), receipt: receipt.clone() },
    )
    .policy(|call: &Call| call.name == "lookup" && call.args == json!({"id": 42}))
    .build()?;
    let run = runtime.start("live", "Use lookup with id 42. After receiving the tool result, include its tracking code in your final answer. Never guess the tracking code.", "lookup-42")?;
    match tokio::time::timeout(std::time::Duration::from_secs(90), run.wait()).await {
        Ok(outcome) => {
            outcome?;
        }
        Err(_) => {
            run.cancel();
            return Err("live SDK acceptance timed out".into());
        }
    }
    let requests = requests.load(Ordering::SeqCst);
    verify(
        &run.events()?,
        requests,
        attempts.load(Ordering::SeqCst),
        &std::fs::read_to_string(directory.join("calls.txt"))?,
        replay,
        receipt,
    )?;
    std::fs::write(marker, serde_json::to_vec(&configuration)?)?;
    println!(
        "{}",
        json!({"protocol":protocol,"replay":replay,"model_requests":requests,"tool_calls":1,"status":"passed"})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_one_logical_request_for_each_content_stream() {
        for protocol in ["chat", "messages", "responses", "gemini"] {
            let model = Counted {
                model: RigModel::from_protocol(
                    protocol.parse().unwrap(),
                    "http://127.0.0.1:1",
                    "test",
                    "local",
                )
                .with_vision(true),
                requests: Arc::new(AtomicUsize::new(0)),
            };
            assert!(model.supports_images());
            let request = ModelRequest {
                history: vec![Event::Started("query".into())],
                tools: vec![],
            };
            // Dropping the lazy streams before polling avoids any HTTP requests.
            drop(model.stream_content(
                request.clone(),
                ContentHistory::default(),
                CancellationToken::new(),
                ModelObserver::default(),
            ));
            assert_eq!(model.requests.load(Ordering::SeqCst), 1);
            drop(model.stream(request, CancellationToken::new()));
            assert_eq!(model.requests.load(Ordering::SeqCst), 2);
        }
    }

    #[test]
    fn https_live_acceptance_requires_a_configured_key() {
        assert_eq!(
            provider_key("https://provider.example/v1", None),
            Err("OMEGA_API_KEY is required for HTTPS live acceptance")
        );
        assert_eq!(
            provider_key("https://provider.example/v1", Some("secret".into())),
            Ok("secret".into())
        );
        assert_eq!(
            provider_key("http://127.0.0.1:18991", None),
            Ok("local".into())
        );
    }

    fn completed() -> Vec<Event> {
        vec![
            Event::Started("query".into()),
            Event::Assistant(Reply {
                text: String::new(),
                calls: vec![Call {
                    id: "one".into(),
                    name: "lookup".into(),
                    args: json!({"id": 42}),
                }],
            }),
            Event::ToolResult {
                id: "one".into(),
                output: Ok(json!({"tracking": "receipt-42"})),
            },
            Event::Assistant(Reply {
                text: "The tracking code is receipt-42.".into(),
                calls: vec![],
            }),
            Event::Ended(Outcome::Completed(
                "The tracking code is receipt-42.".into(),
            )),
        ]
    }

    #[test]
    fn verification_requires_actual_tool_result_and_completed_semantic_output() {
        assert!(verify(&completed(), 2, 1, "lookup\n", false, "receipt-42").is_ok());
        let mut events = completed();
        events.retain(|event| !matches!(event, Event::ToolResult { .. }));
        assert!(verify(&events, 2, 1, "lookup\n", false, "receipt-42").is_err());
        assert!(verify(&completed(), 2, 1, "", false, "receipt-42").is_err());
        assert!(verify(&completed(), 2, 1, "lookup\nlookup\n", false, "receipt-42").is_err());
        assert!(verify(&completed(), 2, 1, "lookup\n", false, "another-token").is_err());
    }

    #[tokio::test]
    async fn verification_counts_attempts_even_when_the_log_refuses_a_second_write() {
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("calls.txt");
        let attempts = Arc::new(AtomicUsize::new(0));
        let request = |id: &str| {
            Frame::Call(Call {
                id: id.into(),
                name: "lookup".into(),
                args: json!({"id": 42}),
            })
        };
        let runtime = Runtime::builder(ScriptedModel::new([
            vec![request("first"), request("duplicate"), Frame::Done],
            vec![Frame::Done],
        ]))
        .tool(
            ToolSpec::new("lookup", json!({"type": "object"})),
            Lookup {
                attempts: attempts.clone(),
                log: log.clone(),
                receipt: "receipt-42".into(),
            },
        )
        .policy(|_: &Call| true)
        .build()
        .unwrap();
        let run = runtime.start("session", "query", "cmd").unwrap();
        run.wait().await.unwrap();
        let count = attempts.load(Ordering::SeqCst);
        let log = std::fs::read_to_string(log).unwrap();
        assert_eq!(count, 2);
        assert_eq!(log, "lookup\n");
        assert!(verify(&completed(), 2, count, &log, false, "receipt-42").is_err());
        assert!(verify(&completed(), 0, 1, &log, true, "receipt-42").is_err());
    }

    #[test]
    fn completed_replay_must_not_contact_the_model() {
        assert!(verify(&completed(), 0, 0, "lookup\n", true, "receipt-42").is_ok());
        assert!(verify(&completed(), 1, 0, "lookup\n", true, "receipt-42").is_err());
        assert!(verify(&completed(), 0, 1, "lookup\n", false, "receipt-42").is_err());
    }
}
