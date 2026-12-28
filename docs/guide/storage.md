# Storage and Compatibility

`omega-sqlite` stores sessions with revision checks in a SQLite database that can
be shared by the CLI, TUI, ACP, and SDK hosts running in separate processes.
The adapter enables SQLite WAL mode. Readers continue while another process
commits, and write transactions wait briefly for a concurrent writer before
returning a storage error. Revision checks still reject stale snapshots, so
concurrent writers cannot silently overwrite one another.

For offline inspection and backup verification, use `SqliteStore::open_read_only(path)`.
It opens an existing database with SQLite's read-only and `query_only` flags, so it does
not create a missing file or block WAL writers. `SqliteStore::verify()`
loads and recovery-checks every session and returns the number of valid sessions. A
read-only store cannot commit changes.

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

For a longer offline test, run the release build with a simulated model and temporary database.

```sh
cargo test --release --offline --locked -p omega-sqlite --test fault_injection \
  ten_thousand_commands_survive_reopen_and_replay -- --ignored --nocapture
```

It runs 10,000 commands in one session, reopens the database, checks every command in pages of 127, reads the final events, and replays the first command without calling the model. The default tests cover archive corruption, process lock contention, failed commits before dispatch and after a write, and cancellation at a tool deadline.

## Integrity verification

The CLI command `sessions verify` loads and validates the complete session, including replay ordering and duplicate command IDs, then prints a redacted JSON summary. It does not start a model or modify SQLite.

```sh
omega --db omega.db sessions verify --session local
```

A successful result contains `revision`, command and event counts, terminal `status`, recovery classification, and `valid: true`. A damaged or inconsistent session exits with an error and produces no success summary.

## Command and event pages

`RunStore::page(session, offset, limit)` returns a `SessionPage` with `revision`, `offset`, `total`, `runs`, and `has_more`. Offsets count commands from zero. A zero limit returns `Error::Cursor`. An offset at or beyond the end returns an empty page. Compare revisions across reads if you need a consistent view while work continues.

```sh
omega --db omega.db sessions inspect --offset 0 --limit 50
omega --db omega.db sessions replay --id command-42 --offset 0 --limit 20
```

`inspect` counts commands. `replay` counts events inside one command. Omitting both flags preserves the original full output. A partial replay returns the original exit code and any pending ticket even when the displayed window excludes the last event.

SQLite v3 reads the current record and selects archived commands by ordinal range. `SqliteStore::command` locates one command by ID or selects the latest. `SqliteStore::event_page` uses an absolute event cursor across commands. SQLite scans event counts up to the requested range and decodes the matching archive records. An event cursor at the end returns an empty page. A cursor beyond the end returns `Error::Cursor`. A single large command still has to be decoded in full. ID lookups and event counts can scan the archive.

Page validation checks the returned records and requested ordinals. Use `load` followed by `Session::recovery_state()` to check the entire history, including duplicate IDs across pages. Starting or resuming a command still validates the full session. The in-memory store clones only the requested records. Older v1/v2 snapshots and custom stores using the default `page` implementation load the full snapshot.

## Observability

The CLI and ACP leave diagnostics off by default. Use `--trace-file PATH` to write JSON Lines to a new file. Existing files are refused. On Unix the file is created with owner-only permissions. Use a separate path for each process and keep logs private. The protocol streams and approval tickets retain their normal formats.

SDK hosts can install a `tracing` subscriber for `omega::runtime`, `omega::model`, and `omega::mcp`. The `run_opened` event associates a session and command with a run ID. Asynchronous events carry that ID in the `omega_run` span. The runtime records timings, byte counts, status, retries, approvals, timeouts, and reconciliation without including prompts, model output, tool arguments, results, or ticket keys.

Identifiers use the first eight bytes of SHA-256 so the same ID can be correlated across restarts. These labels are unsalted. Short or predictable identifiers can be guessed. Diagnostics are best effort and never replace the committed event history.
