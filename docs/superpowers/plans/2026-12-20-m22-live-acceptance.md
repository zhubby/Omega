# M22 Live Acceptance Implementation Plan

**Goal:** 验证分发产物的真实模型使用，并诚实记录真实客户端与发布决策阻塞。

**Architecture:** 复用 M21 安全解包及 M20 进程组/报告；标准库 Python 负责证据校验、CLI 审批和编排，独立 Rust 宿主仅依赖包内公开 SDK/模型适配器。

**Constraints:** 当前未跟踪工作区原地串行实施，不新建分支、不提交、不提升版本、不发布、不改冻结契约、不自动选择许可证/外部客户端。缓存本地模型可显式运行，不下载、不访问云模型。

## Task 1: 输入与证据

Files: `scripts/live_support.py`, `scripts/tests/test_live_check.py`。

- [x] 先写测试：非 loopback/含凭证 endpoint 拒绝、未通过/矛盾 M21 报告拒绝、包/源码身份绑定、ACP 证据缺失/错绑定/空证据拒绝。
- [x] 实现分发输入验证、安全解包、环境清理及 ACP 人工证据校验；所有缺证据保持 blocked。

## Task 2: 独立 SDK 与 CLI

Files: `examples/live_host/{Cargo.toml,Cargo.lock,src/main.rs}`, `scripts/live_mcp.py`, `scripts/live_cli.py`。

- [x] SDK 先写确定性测试，证明遗漏工具调用、额外副作用、重开模型请求不会误判成功；再实现带预算的真实模型宿主。
- [x] MCP/CLI 先写子进程行为测试，再实现固定目录工具与真实 CLI 审批/拒绝/重开验证；不使用 demo。

## Task 3: 编排与真实验收

Files: `scripts/live_check.py`, `scripts/live-check.sh`, `scripts/rc-source-files.txt`。

- [x] 测试显式启用、超时/失败传播、报告原子保存、人工证据与自动测试区分。
- [x] 新 M20/M21 快照验收，再运行缓存模型的两种 SDK/CLI 协议；模型进程退出清理。没有客户端就生成 blocked 配置/检查表，不伪造真实 ACP 通过。

## Task 4: 文档与回归

Files: `docs/live-acceptance.md`, README、CHANGELOG、发布清单、演进计划。

- [x] 记录工具用法、手动 ACP 验收、日志隐私/信任边界、精确执行证据和剩余决策。
- [x] 全部 Python 测试、独立 SDK 格式/测试/Clippy、M19 门禁；核对未修改生产契约。

最终回归：Python 51 项通过；工作区 96 项通过、0 失败、1 项真实模型测试默认 ignored；独立 SDK 2 项通过且格式/Clippy 通过。与既有 M21 对照的 61 个 Rust 源文件及 Cargo 清单/锁文件未变。最终包快照的 113 个文件中，仅四份验收/路线图/计划文档有导出后的结果回写。

外部条件仍待完成：真实 ACP 客户端六场景、许可证/渠道、干净 Git 基线、最终支持范围以及候选/正式版本批准；不把实施计划完成等同于 M22 全条件通过。

## Review

- 只读审查发现 CLI 拒绝断言过宽和内层超时丢失分类/部分输出。分别补回归，观察失败后修复：仅接受 Runtime 既有 rejected，内层 timeout 保存输出并传播 124/timed_out。
- 首轮 M20 为纳入修复而中止，不复用其 target/快照作为最终验收；重新生成独立 M20/M21。
