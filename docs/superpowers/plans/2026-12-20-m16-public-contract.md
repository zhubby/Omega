# M16 公共契约冻结

## 目标

在进入持久化硬化和协议稳定阶段前，冻结 Omega 1.0.0 基础功能依赖的公共命名、SDK 导出和快照兼容规则。

## 已实施范围

- `RunStatus` 提供稳定的 snake_case `as_str()`、`Display` 和 `FromStr`。
- `Phase::as_str()` 成为 ACP `phase` 字段的运行时命名契约。
- `Subtask`、`SubtaskBudget`、`SubtaskReport` 从 `omega-runtime` 根导出。
- `Record.decisions` 使用默认空表，和既有预算、生命周期、子任务、上下文字段一样兼容缺失字段。
- ACP 主状态接口和恢复接口复用 `Phase::as_str()`，避免协议字符串漂移。

## 不在范围内

- 不改变已有 serde 字段名或 SQLite 表结构。
- 不改变运行、恢复、审批、取消和子任务调度语义。
- 不引入新的业务能力、协议版本或破坏性 API 重命名。

## 验收

- `public_contract.rs` 覆盖稳定状态名、phase 名称、错误消息和旧快照反序列化。
- `cargo fmt --all -- --check` 通过。
- `cargo clippy --offline --workspace --all-targets -- -D warnings` 通过。
- `cargo test --offline --workspace` 通过。
