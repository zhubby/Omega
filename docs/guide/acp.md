# ACP Integration

The `omega acp` subcommand serves the Agent Client Protocol over JSON Lines. ACP keeps the session session directory in JSONL and emits committed events through `session/events`.

```sh
cargo build --locked --offline -p omega-cli --bin omega
./target/debug/omega acp --session-dir omega.db --model-timeout 90 --tool-timeout 15
```

In your editor, set the command to the absolute path of `omega` and put `acp` first in the arguments. If you used the separate adapter in 1.14.0, keep your original session directory and workspace options after `acp`.

```json
{
  "command": "/absolute/path/to/omega",
  "args": ["acp", "--session-dir", "/absolute/path/to/omega.db"]
}
```

Add `--trace-file target/acp.jsonl` to capture [structured diagnostics](storage.md#observability) in a new file. Standard output stays reserved for ACP messages.

`session/events` accepts an absolute, zero-based `cursor` across all commands and a `limit` of 1 to 128 events. Defaults are 0 and 64. Pass the returned `nextCursor` to the next request while `hasMore` is true. The end cursor returns an empty page. A cursor beyond the end is invalid. On v3 snapshots, the server reads the matching archive range and the current record. `session/status` reports the total event count and `session/subtasks` reads the latest command.

ACP supports offline recovery commands and reports pending approvals or reconciliation requests using stable error codes. A model timeout is `MODEL_TIMEOUT` with numeric code `-32009`.

When loading a session, ACP validates the stored configuration and refuses to execute a non-replay-safe pending operation automatically. Stop the adapter and run `omega acp recovery --help` to review the offline commands. Pass the original session directory and workspace options before `recovery`. Reconcile the operation with evidence from the external system first.
