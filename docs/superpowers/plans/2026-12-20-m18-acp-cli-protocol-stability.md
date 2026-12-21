# M18 ACP/CLI 协议稳定

## 已实施范围

- 新增 `omega-protocol` 共享 crate。
- 集中定义 ACP 协议版本、初始化响应、能力字段和稳定错误码。
- ACP 保留现有 JSON-RPC 数字错误码，在 `error.data.code` 提供稳定字符串错误码。
- 初始化拒绝不支持的主协议版本。
- CLI 新增 `--json`，技能列表以单个 JSON 数组输出。
- 审批和外部核对退出码固定为 `20` 和 `21`。

## 兼容边界

- 保留 `agentInfo`、`agentCapabilities`、`protocolVersion` 等既有 ACP 字段。
- 不改变 `session/status`、`session/events`、`session/subtasks` 的字段语义。
- 不改变 Runtime、SQLite、审批和 reconciliation 语义。

## 验收

- 共享协议初始化响应和错误码契约测试通过。
- CLI JSON 模式契约测试通过。
- 既有 ACP stdio、CLI host、Runtime 和 SQLite 测试继续通过。
