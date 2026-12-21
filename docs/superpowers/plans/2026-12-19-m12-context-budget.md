# M12 Context Budget Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task.

**Goal:** Make context trimming bounded, atomic, and explainable to SDK and ACP clients.

**Architecture:** Reuse the existing `ContextManager` and `ContextReport`; extend the persisted report with the configured budget, retained event ranges, and whether a local summary was included. Expose the report through the existing ACP status response without adding model-backed summarization or retrieval.

**Tech Stack:** Rust, serde, existing Omega runtime, ACP JSON-RPC.

**Spec:** M12 design approved in conversation.

## Global Constraints

- Preserve complete tool-call/result batches.
- Never silently truncate the current input or active tool batch.
- Summary generation remains optional and shares the same character budget.
- Old persisted reports remain readable through serde defaults.

### Tasks

- [x] Add failing context-report assertions.
- [x] Add budget and retained-range metadata.
- [x] Expose reports through ACP status.
- [x] Add regression tests and documentation.
- [x] Run format, Clippy, and workspace tests.
