# M20 RC Acceptance Implementation Plan

**Goal:** 从独立源码构建并验收 SDK/CLI/ACP，生成可追溯 RC 演练报告。

**Architecture:** Python 标准库编排显式源码导出、离线锁定 Cargo 检查及产物测试；复用现有宿主契约，独立 SDK 示例验证公开接口消费。

**Tech Stack:** Rust、Cargo、Python 3、POSIX sh、现有 SQLite/serde/Tokio。

**Spec:** `docs/superpowers/specs/2026-12-20-m20-rc-acceptance-design.md`

## Constraints

- 当前工作区串行实施；不创建分支、不暂存、不提交、不发布、不提高版本。
- 无新增生产依赖；源码导出显式包含未跟踪文件，不依赖旧 target。
- 线上服务、其他平台、MSRV、许可证及 registry 决策不能自动记为通过。

## Task 1: 导出与编排

- [x] 新建 `scripts/tests/test_rc_check.py` 与 Rust 测试桥，先观察缺少模块的失败。
- [x] 实现 `rc_support.py`：明确清单、拒绝敏感/越界/符号链接、校验值、进程组超时/清理、原子报告。
- [x] 实现 `rc_check.py`、`rc-check.sh` 与显式源码清单；测试阶段失败保留报告、后续保持未验证。

## Task 2: 产物级宿主

- [x] CLI/ACP 集成测试增加绝对产物路径覆盖，默认测试行为保持不变。
- [x] 独立 `examples/rc_host` 使用公开 SDK、脚本模型及 SQLite，两次进程验证模型与工具不重复调用。
- [x] 编排器构建 release 产物，复制到 artifacts 后用于宿主验收，保留命令与日志。

## Task 3: 独立验收与文档

- [x] 运行 M19 门禁，验证新增脚本测试及既有功能。
- [x] 执行真实 RC 独立构建，核对 JSON 报告和产物路径。
- [x] 更新发布清单、README、CHANGELOG、演进计划与验收记录；区分本机演练和公开发布阻塞项。
