//! Offline SQLite workload. Run with --release for meaningful timing.
use omega::{
    CancellationToken, ContextBudget, ContextManager, Frame, Model, ModelRequest, ModelStream,
    Outcome, RecoveryState, RunStore, Runtime,
};
use omega_sqlite::SqliteStore;
use std::{sync::Arc, time::Instant};

// Avoid retaining a copy of every model request in the measurement.
struct Answer;

impl Model for Answer {
    fn stream(&self, _: ModelRequest, _: CancellationToken) -> ModelStream {
        Box::pin(futures::stream::iter([
            Ok(Frame::Text("OK".into())),
            Ok(Frame::Done),
        ]))
    }
}

fn rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|s| s.starts_with("VmRSS:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sessions.db");
    let store = Arc::new(SqliteStore::open(&path)?);
    let runtime = Runtime::builder(Answer)
        .history_window(16)
        .context(ContextManager::new(ContextBudget::characters(8_000)))
        .store(store.clone())
        .build()?;
    let input = "x".repeat(1024);
    let mut window = Vec::with_capacity(50);
    let mut first = None;
    println!("commands,rss_kib,p50_us,p95_us");
    for i in 1..=1_000 {
        let started = Instant::now();
        let run = runtime.start("single-session", &input, &format!("cmd-{i}"))?;
        assert_eq!(run.wait().await?, Outcome::Completed("OK".into()));
        if i == 1 {
            first = Some(run.run_id().clone());
        }
        drop(run);
        window.push(started.elapsed().as_micros());
        if window.len() == 50 {
            window.sort_unstable();
            let rss = rss_kib().map(|n| n.to_string()).unwrap_or_default();
            println!("{i},{rss},{},{}", window[24], window[47]);
            window.clear();
        }
    }
    drop(runtime);
    drop(store);
    let store = Arc::new(SqliteStore::open_existing(&path)?);
    let session = store.load("single-session")?;
    assert_eq!(session.runs.len(), 1_000);
    assert_eq!(session.recovery_state()?, RecoveryState::Completed);
    let runtime = Runtime::builder(omega::ScriptedModel::new([]))
        .store(store)
        .build()?;
    let replay = runtime.start("single-session", &input, "cmd-1")?;
    assert_eq!(Some(replay.run_id()), first.as_ref());
    assert_eq!(replay.wait().await?, Outcome::Completed("OK".into()));
    Ok(())
}
