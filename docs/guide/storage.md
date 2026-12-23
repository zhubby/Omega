# Storage and Compatibility

`omega-sqlite` stores sessions with revision checks and exclusive single-process access.

## Snapshot versions

SQLite reads snapshot versions 1, 2, and 3. A successful write upgrades that session to v3. Older binaries cannot read v3, so back up the database before upgrading.

Version 3 stores the current command in `sessions` and immutable prior commands in `session_runs`. Appending a command archives the previous head and updates the new head in one transaction. Later phases update only the current record. Missing archive rows, invalid JSON, revision mismatches, and unsupported versions are rejected.

`RunStore::commit` remains available for complete snapshots. Custom stores inherit a full-snapshot fallback for `commit_latest`.

## Long sessions

Run the repeatable workload with:

```sh
cargo run --locked --offline --release -p omega-sqlite --example long_session
```

It executes 1,000 commands, reopens the database, validates recovery, and replays the first command. It reports memory and latency for each 50-command window. The stored history remains available to inspection and export.

ACP events are paged with `cursor` and `limit`, so clients do not need to materialize a complete event vector for each request.
