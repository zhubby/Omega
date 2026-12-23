# Recovery and Safety

Omega records the execution ticket before invoking a tool. A restart therefore knows whether an external action might have occurred.

| State | Meaning | Host action |
| --- | --- | --- |
| `Waiting` | Approval is pending | Verify the ticket and call `resolve` |
| `Executing` | Execution was interrupted | Retry only when replay-safe |
| `Reconcile` | An external effect is uncertain | Inspect the external system and call `reconcile` |
| `Ended` | The command is terminal | Replay the committed history |

`try_cancel` returns `ReconciliationRequired` when a non-replay-safe tool or child may have produced an effect. The convenience `cancel` method discards that error, so hosts that protect external systems should use `try_cancel`.

Never treat matching output text as proof of authorship or durable synchronization. For file tools, compare the before and after state, the prepared operation, and independent records of the write.

The [coding recovery tests](https://github.com/zhubby/Omega/blob/main/crates/omega-sqlite/tests/coding_recovery.rs) cover approval, crash recovery, and reconciliation without duplicate tool calls.
