//! Interleave independent short sessions with a long session on one writer.
use omega::{CancellationToken, Frame, Model, ModelRequest, ModelStream, Outcome, Runtime};
use omega_sqlite::SqliteStore;
use std::{sync::Arc, time::Instant};
struct Answer;
impl Model for Answer {
    fn stream(&self, _: ModelRequest, _: CancellationToken) -> ModelStream {
        Box::pin(futures::stream::iter([
            Ok(Frame::Text("OK".into())),
            Ok(Frame::Done),
        ]))
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = Arc::new(SqliteStore::open(dir.path().join("sessions.db"))?);
    let rt = Runtime::builder(Answer)
        .history_window(16)
        .store(store.clone())
        .build()?;
    let mut timings = [vec![], vec![]];
    for batch in 0..100 {
        let requests = (0..5).map(|lane| {
            let runtime = rt.clone();
            async move {
                let key = if lane == 0 {
                    "long".into()
                } else {
                    format!("short-{batch}-{lane}")
                };
                let started = Instant::now();
                let run = runtime
                    .start_async(&key, &"x".repeat(1024), &batch.to_string())
                    .await
                    .unwrap();
                let start = started.elapsed().as_micros();
                assert_eq!(run.wait().await.unwrap(), Outcome::Completed("OK".into()));
                (usize::from(lane != 0), start, started.elapsed().as_micros())
            }
        });
        for (lane, start, total) in futures::future::join_all(requests).await {
            timings[lane].push((start, total));
        }
    }
    assert_eq!(store.verify()?, 401);
    for (label, mut samples) in ["long", "short"].into_iter().zip(timings) {
        let n = samples.len();
        samples.sort_unstable();
        let start_p95 = samples[n * 95 / 100 - 1].0;
        samples.sort_by_key(|x| x.1);
        println!(
            "{}",
            serde_json::json!({"lane":label,"samples":n,"start_p95_us":start_p95,"total_p95_us":samples[n*95/100-1].1})
        );
    }
    Ok(())
}
