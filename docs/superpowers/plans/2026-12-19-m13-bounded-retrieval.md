# M13 Bounded Retrieval Implementation Plan

> **For agentic workers:** use the existing `ContextBuilder` path; do not add network retrieval or implicit side effects.

**Goal:** Add an explainable, deterministic, read-only context source that shares M12's character budget.

**Architecture:** `ContextSource` returns host-owned `ContextDocument` values for a query. `LiteralContextSource` performs case-insensitive literal matching and stable ID ordering. `ContextManager` injects fitting matches into the current `Started` input, records per-source counts in `ContextReport`, and includes source configuration in the runtime identity.

**Constraints:** No network, tool calls, session mutation, event variants, vector session directory, embeddings, cross-session memory, or automatic retries.

## Tasks

- [x] Add failing tests for deterministic matches, shared budget, and empty queries.
- [x] Implement `ContextSource`, `ContextDocument`, and `LiteralContextSource`.
- [x] Add per-source retrieval reporting and configuration identity.
- [x] Update README and runtime design roadmap.
- [x] Run format, Clippy, and workspace tests.
