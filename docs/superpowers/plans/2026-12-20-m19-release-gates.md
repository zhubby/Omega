# M19 Release Gates Implementation Plan

**Goal:** 建立面向 1.0.0 RC 的离线契约回归、兼容样本和单命令发布门禁。

**Architecture:** 复用 Rust 集成测试、Python stdio 夹具和临时 SQLite 数据库；独立 POSIX shell 脚本聚合现有 Cargo 检查。

**Tech Stack:** Rust、Cargo、POSIX sh、Python 3、现有 serde_json/rusqlite/tempfile。

**Spec:** `docs/superpowers/specs/2026-12-20-m19-release-gates-design.md`

## Global Constraints

- 不修改运行语义、不提升版本、不提交或暂存文件、不新增运行时依赖；测试复用已锁定的 tempfile。
- 固定样本标明构造来源；离线测试只使用临时目录和本地进程/loopback 夹具。
- 用户已批准设计与实施；在当前工作区串行执行，不委派。

## Task 1: 发布门禁

- [x] 在 `crates/omega/tests/release_gate.rs` 编写假 Cargo/Python 的成功、失败即停止、前置条件失败、任意目录与离线锁文件测试。
- [x] 运行测试，确认因缺少门禁脚本失败。
- [x] 新建 `scripts/release-check.sh`，实现最小聚合入口，再运行测试。

## Task 2: 兼容矩阵

- [x] 在 `crates/omega-sqlite/tests/fixtures/release-snapshots.json` 保存固定版本/恢复样本。
- [x] 新增 SQLite 集成测试验证读取、分类、默认字段、拒绝及逻辑行不变；复用现有崩溃恢复测试验证无副作用重放。
- [x] 为 ACP 初始化响应和全部错误码添加固定 JSON 断言及真实 stdio 初始化/错误测试。
- [x] 扩展 CLI fixture 和黑盒测试，逐行解析事件，验证退出码 20/21、审批重启、人工核对与零重复工具调用。
- [x] 固定 ContextReport/SubtaskReport 公共 JSON 序列化样本。

## Task 3: RC 文档与验收

- [x] 新建 `docs/release-readiness.md` 与 `CHANGELOG.md`，解释稳定性矩阵、兼容承诺、退出码限制和 RC 清单。
- [x] 更新 README 与演进计划，移除仅以 M1–M3 为首版依据的过时描述。
- [x] 执行 `sh scripts/release-check.sh`，记录实际结果与 ignored 测试；全部通过后再勾选本计划。

## 本机验收记录（2026-12-20）

- 环境：Darwin arm64；rustc 1.98.1 (48a229cea 2026-09-01)、cargo 1.98.1 (797e8a9bc 2026-08-05)、Python 3.15.2。
- `sh scripts/release-check.sh` 返回 0：格式、Clippy（warnings denied）、工作区测试及 doctest 通过。
- 门禁测试先因脚本缺失失败，新增脚本后成功；CLI 调用计数先因 fixture 无计数记录失败，加入可选日志后成功。
- 1 个 `omega-rig::protocols::live_local` 测试按现有规则 ignored，未调用真实模型。
- 未验证 Linux/Windows、真实云服务或实际 RC 发布；这些条件保留在 `docs/release-readiness.md` 后续清单，不作为本次完成项。
- 没有版本提升、发布、git 提交或暂存操作。
