# Omega

<p align="center">
  <img src="assets/omega-256.png" width="128" height="128" alt="Omega logo">
</p>

<p align="center"><strong>A Rust runtime for AI agents built on Tokio.</strong></p>

Omega runs the loop between a model and your tools. Hosts provide the model, tools, policy, context builder, and storage. The runtime records commands before execution, preserves approval decisions, and keeps uncertain external effects available for reconciliation.

The current source builds a single `omega` executable. Run `omega` to open the terminal or `omega --demo` to try it offline. Use `omega acp` for [editor integration](guide/acp.md) and `omega evals` for offline evaluations.

[Getting Started](guide/getting-started.md) covers building the executable and running a minimal Rust host. For single prompts and saved sessions, see [CLI and MCP](guide/cli-and-mcp.md) and [model login](guide/model-login.md). Read [Recovery and Safety](guide/recovery.md) before enabling tools with external effects.

## v1.14.0 at a glance

See the [integration guide](guide/roadmap-1.14.md) for model profiles, project rules, terminal sessions, MCP discovery and upgrades. The [download and verification instructions](distribution-acceptance.md#verify) cover the signed release packages.

- Runtime handles and child-task caches use weak references for completed work.
- JSONL v3 archives immutable completed commands and updates only the current record.
- Tools can declare capabilities, validate executor output schemas, and limit per-tool concurrency.
- CLI session commands provide offline list, inspection, replay, export, and explicit resume.
- Model and tool deadlines preserve incomplete calls and uncertain effects safely.
- CI runs the offline checks on Linux x86_64.
- Runtime emits opt-in structured tracing events with redacted identifiers and payload sizes.
- JSONL-backed session inspection reads command history in pages, and CLI replay can limit event output.
- Read-only verification can validate a session directory without taking the writer lock or creating a missing file.
- Fault-injection coverage checks archive corruption, lock contention, and long-session recovery.

## Quick verification

```sh
cargo test --offline --locked --workspace
cargo run --locked --offline --release -p omega-jsonl --example long_session
```

The local benchmark uses a simulated model, temporary JSONL storage, fixed 1 KiB inputs, and 1,000 sequential commands. It reports resident memory and p50/p95 latency on Linux.

## Where to go next

For the design behind these checks, see [Runtime Design](runtime-design.md) and [Storage and Compatibility](guide/storage.md). See [Development](guide/development.md) to build the workspace and this book.
