# Omega

<p align="center">
  <img src="../assets/omega-256.png" width="128" height="128" alt="Omega logo">
</p>

<p align="center"><strong>A Rust runtime for AI agents built on Tokio.</strong></p>

Omega runs the loop between a model and your tools. Hosts provide the model, tools, policy, context builder, and storage. The runtime records commands before execution, preserves approval decisions, and keeps uncertain external effects available for reconciliation.

This book is the maintained entry point for using and operating Omega. The repository [README](https://github.com/zhubby/Omega/blob/main/README.md) remains the concise project overview. Chinese milestone records and design history remain linked from the reference chapters.

## v1.14.0 at a glance

See the [integration guide](roadmap-1.14.md) for model profiles, project rules, terminal sessions, MCP discovery, upgrades and verification.

- Runtime handles and child-task caches use weak references for completed work.
- SQLite v3 archives immutable completed commands and updates only the current record.
- Tools can declare capabilities, validate executor output schemas, and limit per-tool concurrency.
- CLI session commands provide offline list, inspection, replay, export, and explicit resume.
- Model and tool deadlines preserve incomplete calls and uncertain effects safely.
- Linux x86_64 and macOS arm64 run the offline CI checks.
- Runtime emits opt-in structured tracing events with redacted identifiers and payload sizes.
- SQLite-backed session inspection reads command history in pages, and CLI replay can limit event output.
- Read-only verification can validate a database without taking the writer lock or creating a missing file.
- Fault-injection coverage checks archive corruption, lock contention, and long-session recovery.

## Quick verification

```sh
cargo test --offline --locked --workspace
cargo run --locked --offline --release -p omega-sqlite --example long_session
```

The local benchmark uses a simulated model, temporary SQLite storage, fixed 1 KiB inputs, and 1,000 sequential commands. It reports resident memory and p50/p95 latency on Linux.

## Where to go next

Start with [Getting Started](getting-started.md) for a minimal Rust host. Use the [CLI and MCP](cli-and-mcp.md) chapter for terminal workflows. Read [Recovery and Safety](recovery.md) before enabling tools with external effects.
