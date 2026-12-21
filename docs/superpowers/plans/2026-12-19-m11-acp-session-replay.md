# M11 ACP Session Replay Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task.

**Goal:** Add read-only ACP session status and cursor-based event replay without rerunning model or tools.

**Architecture:** Keep the existing JSON-RPC ACP loop and SQLite session store. Add two ACP methods: `session/status` returns persisted state, and `session/events` returns persisted session events after a bounded cursor. Event cursors are event indexes, with an explicit `hasMore`/`nextCursor`; no live stream ownership or multi-process takeover is added.

**Tech Stack:** Rust, Tokio, clap, serde_json, existing omega runtime and SQLite store.

**Spec:** M11 design approved in conversation.

## Global Constraints

- No implicit model calls, tool calls, writes, cancellation, or session mutation for status/replay.
- Preserve existing ACP methods and error codes.
- Reject invalid session IDs, invalid cursors, and oversized page limits deterministically.
- Keep unresolved write sessions inspectable but not loadable until M10 reconciliation.

### Task 1: Define ACP status and event page contracts

**Files:**
- Modify: `apps/acp/src/main.rs`
- Test: `apps/acp/tests/client.py`

- [ ] Add failing protocol assertions for status and events.
- [ ] Run the ACP stdio test and observe the missing-method failure.
- [ ] Define bounded JSON responses and validation helpers.
- [ ] Run the focused test.

### Task 2: Implement persisted event replay

**Files:**
- Modify: `apps/acp/src/main.rs`
- Test: `apps/acp/tests/client.py`

- [ ] Add `session/events` using the stored session and event index cursor.
- [ ] Return `events`, `nextCursor`, and `hasMore` without creating a runtime.
- [ ] Reject cursors beyond the persisted event count and page sizes over the limit.
- [ ] Verify repeated pages are stable and model request count is unchanged.

### Task 3: Implement read-only status query

**Files:**
- Modify: `apps/acp/src/main.rs`
- Test: `apps/acp/tests/client.py`

- [ ] Add `session/status` for loaded and unloaded sessions.
- [ ] Report revision, last event cursor, phase, terminal status, and unresolved-write flag.
- [ ] Ensure `Reconcile` status works while `session/load` remains rejected.

### Task 4: Document and verify

**Files:**
- Modify: `README.md`
- Modify: `docs/runtime-design.md`

- [ ] Document method shapes, cursor semantics, limits, and no-side-effect guarantee.
- [ ] Run format check, strict Clippy, and full workspace tests.
