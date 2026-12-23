# ACP Integration

The `omega-acp` binary exposes the Agent Client Protocol over JSON Lines. ACP keeps the session database in SQLite and emits committed events through `session/events`.

```sh
cargo build --locked --offline -p omega-acp
./target/debug/omega-acp --db omega-acp.db --model-timeout 90 --tool-timeout 15
```

Add `--trace-file target/acp.jsonl` to capture [structured diagnostics](storage.md#observability) in a new file. Standard output stays reserved for ACP messages.

`session/events` accepts an absolute, zero-based `cursor` across all commands and a `limit` of 1 to 128 events. Defaults are 0 and 64. Pass the returned `nextCursor` to the next request while `hasMore` is true. The end cursor returns an empty page. A cursor beyond the end is invalid. On v3 snapshots, the server reads the matching archive range and the current record. `session/status` reports the total event count and `session/subtasks` reads the latest command.

ACP supports offline recovery commands and reports pending approvals or reconciliation requests using stable error codes. A model timeout is `MODEL_TIMEOUT` with numeric code `-32009`.

When loading a session, ACP validates the stored configuration and refuses to execute a non-replay-safe pending operation automatically. Reconcile it with evidence from the external system first.
