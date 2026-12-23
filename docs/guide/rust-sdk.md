# Rust SDK

Add the `omega` crate as a local path dependency.

```toml
[dependencies]
omega = { path = "../Omega/crates/omega" }
tokio = { version = "1", features = ["macros", "rt"] }
```

A minimal host looks like this:

```rust
use omega::{Error, Frame, Outcome, Runtime, ScriptedModel};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let model = ScriptedModel::new([vec![Frame::Text("Ready".into()), Frame::Done]]);
    let runtime = Runtime::builder(model).build()?;
    let run = runtime.start("session-1", "Are you ready?", "request-1")?;
    assert_eq!(run.wait().await?, Outcome::Completed("Ready".into()));
    Ok(())
}
```

The host supplies implementations of `Model`, `Executor`, `Policy`, and `ContextBuilder`. Register tools with `ToolSpec` and a JSON Schema. Tool execution stays denied unless the policy allows it.

## Timeouts

```rust
use std::time::Duration;

let runtime = Runtime::builder(model)
    .model_timeout(Duration::from_secs(90))
    .tool_timeout(Duration::from_secs(15))
    .build()?;
```

A model timeout fails the run and discards partial tool calls. A replay-safe tool timeout becomes a tool error. A tool that may have produced an external effect keeps its ticket in `Reconcile`. Deadlines use cooperative cancellation and cannot interrupt blocking synchronous code.

See the [runtime design](../runtime-design.md) and [storage chapter](storage.md) for recovery semantics.
