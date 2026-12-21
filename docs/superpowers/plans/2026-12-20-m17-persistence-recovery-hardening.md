# M17 持久化与恢复硬化

## 已实施范围

- SQLite 新提交使用快照 schema version `2`，兼容读取 version `1`。
- 未知快照版本返回 `UnsupportedSnapshotVersion`，不执行降级读取或覆盖。
- `Session::recovery_state()` 校验每条运行事件可由 `omega_core::State::replay` 重放。
- 恢复状态区分 `Empty`、`Resume`、`WaitingApproval`、`NeedsReconciliation` 和 `Completed`。
- `RunHandle::begin` 在恢复入口执行一致性校验，损坏历史直接返回存储错误。
- 保持 revision 乐观并发控制、单宿主 SQLite 和现有外部副作用核对语义。

## 验收测试

- 新提交写入当前 snapshot version。
- 旧 version `1` 仍可读取。
- 未知未来版本明确拒绝。
- 空历史、可继续运行、已完成、等待审批和需要核对状态均有测试。
- 既有 SQLite 崩溃边界测试继续覆盖提交后重启、非幂等执行和 reconciliation。
