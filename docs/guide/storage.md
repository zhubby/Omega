# Storage and Compatibility

Omega persists sessions as append-only JSONL journals. The format follows Pi's
session convention. Each file starts with a `type: "session"` header and then
contains entries linked by `id` and `parentId`. Runtime checkpoints use
`type: "custom"` with `customType: "omega.run"`. Ordinary conversation entries
are projected as Pi-compatible `type: "message"` records.

## File location

By default Omega uses a Pi-compatible directory scoped to the current working
directory.

```text
~/.pi/agent/sessions/--<sanitized-cwd>--/
```

Each session is stored in a file named `<timestamp>_<session-id>.jsonl`. Set
`OMEGA_SESSION_DIR` or pass `--session-dir DIR` to select another directory.
The directory contains plaintext prompts, model output, tool arguments, tool
results, approval tickets, and prepared file contents. Keep it private.

## API

`omega_jsonl::JsonlStore` implements `RunStore` and supports loading, append-only
commits, revision conflict checks, suffix commits for history windows, paging,
read-only verification, recovery, and branch creation. `open_read_only` never
creates a missing directory and refuses all writes.

```rust
use omega_jsonl::JsonlStore;
use std::sync::Arc;

let store = Arc::new(JsonlStore::open("/var/lib/omega/sessions")?);
let runtime = omega::Runtime::builder(model)
    .store(store)
    .build()?;
```

Writes append complete JSON lines and call `sync_all`. A torn final line is
ignored during recovery. A complete malformed line, broken parent link, skipped
revision, invalid record, or unsupported future version fails closed. The last
valid checkpoint remains available for a retry after an interrupted append.

## Inspect and verify

The CLI reads sessions offline without starting a model.

```sh
omega --session-dir /var/lib/omega/sessions sessions list
omega --session-dir /var/lib/omega/sessions sessions verify --session local
omega --session-dir /var/lib/omega/sessions sessions inspect --offset 0 --limit 50
omega --session-dir /var/lib/omega/sessions sessions replay --id command-42 --offset 0 --limit 20
```

`verify` validates the complete event history, duplicate command IDs, recovery
state, checkpoint chain, and JSONL framing. `page` and `event_page` expose
bounded command and event reads with explicit cursors.

## Observability

Pass `--trace-file PATH` to the CLI or ACP to record tool calls, approvals and
timings in a new JSON Lines file. Choose a different path for each process.
The trace omits prompts, model output, tool arguments, results and approval
keys. Keep traces private because predictable identifiers can be guessed
from their hashes.

## Compatibility

Current files use snapshot version 3. Versions 1 through 3 are accepted for
JSON-compatible checkpoints. Unknown future versions are rejected. The storage
format is append-only and intentionally has no database migration layer.

Pi's richer entry types remain readable as ordinary JSONL entries. Omega uses
its `omega.run` custom entries as the authoritative runtime state and keeps the
Pi message projection for inspection and tooling interoperability.
