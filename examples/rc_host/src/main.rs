use omega::*;
use omega_sqlite::SqliteStore;
use serde_json::{Value, json};
use std::{io::Write, path::PathBuf, sync::Arc};

struct Orders(PathBuf);

#[async_trait]
impl Executor for Orders {
    async fn execute(
        &self,
        action: AuthorizedAction,
        _cancel: CancellationToken,
    ) -> Result<Value, String> {
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)
            .map_err(|error| error.to_string())?;
        writeln!(log, "lookup").map_err(|error| error.to_string())?;
        Ok(json!({"id": action.call().args["id"], "status": "shipped"}))
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("workspace path required")?,
    );
    std::fs::create_dir_all(&directory)?;
    let log = directory.join("calls.txt");
    let replay = log.exists();
    let model = ScriptedModel::new([
        vec![
            Frame::Call(Call {
                id: "lookup-1".into(),
                name: "lookup".into(),
                args: json!({"id": 42}),
            }),
            Frame::Done,
        ],
        vec![Frame::Text("order shipped".into()), Frame::Done],
    ]);
    let runtime = Runtime::builder(model.clone())
        .store(Arc::new(SqliteStore::open(directory.join("runs.db"))?))
        .tool(
            ToolSpec::new("lookup", json!({"type": "object"})),
            Orders(log.clone()),
        )
        .policy(|call: &Call| call.name == "lookup" && call.args["id"] == 42)
        .build()?;
    let run = runtime.start("customer", "query order 42", "request-1")?;
    assert_eq!(
        run.wait().await?,
        Outcome::Completed("order shipped".into())
    );
    assert_eq!(model.requests().len(), if replay { 0 } else { 2 });
    assert_eq!(std::fs::read_to_string(log)?, "lookup\n");
    assert!(run.events()?.iter().any(|event| matches!(
        event, Event::ToolResult { output: Ok(value), .. } if value["status"] == "shipped"
    )));
    println!(
        "{}",
        json!({
            "replay": replay, "model_requests": model.requests().len(),
            "tool_calls": 1, "outcome": "completed", "events": run.events()?,
        })
    );
    Ok(())
}
