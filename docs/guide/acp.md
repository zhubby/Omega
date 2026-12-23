# ACP Integration

The `omega-acp` binary exposes the Agent Client Protocol over JSON Lines. ACP keeps the session database in SQLite and emits committed events through `session/events`.

```sh
cargo build --locked --offline -p omega-acp
./target/debug/omega-acp --db omega-acp.db --model-timeout 90 --tool-timeout 15
```

ACP supports offline recovery commands and reports pending approvals or reconciliation requests using stable error codes. A model timeout is `MODEL_TIMEOUT` with numeric code `-32009`.

When loading a session, ACP validates the stored configuration and refuses to execute a non-replay-safe pending operation automatically. Reconcile it with evidence from the external system first.
