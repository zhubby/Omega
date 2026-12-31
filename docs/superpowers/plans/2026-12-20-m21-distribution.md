# M21 Distribution Implementation Plan

**Goal:** 将已验收 M20 快照转换成可搬迁的源码/二进制演练包，并在解包后重新验收。

**Architecture:** Python 标准库负责报告/清单边界、tar.gz 和编排；复用 rc_support 的进程组管理与原子报告，复用现有 SDK/CLI/ACP 验收，不修改生产 Rust。

**Tech Stack:** Python 3.9+、POSIX sh、Cargo、既有 Rust 宿主测试。

**Spec:** `docs/superpowers/specs/2026-12-20-m21-distribution-design.md`

## Global Constraints

- 现有工作区串行实施，不新建分支、不暂存、不提交，不提升 `0.1.0` 或发布。
- 仅演练 Darwin arm64；不选择许可证，不宣称 MSRV/跨平台/真实供应商或 registry 验收。
- 新目录写入、清单式打包，不复制旧 target、会话目录或原始报告日志。

## Task 1: 输入与归档边界

Files: `scripts/release-policy.json`、`scripts/dist_support.py`、`scripts/tests/test_dist_check.py`。

- [x] 编写小型 RC 夹具与输入拒绝、包内容、解包拒绝测试；运行 unittest，确认缺少 dist_support 的失败。
- [x] 实现 `load_policy(path)`、`validate_rc(root, policy)`，核对冻结阶段、身份、版本、平台和源文件/产物。
- [x] 实现 `create_packages(validated, destination)` 与 `unpack_bundle(package, destination)`；真实 roundtrip 和篡改测试通过。

## Task 2: 编排与恢复报告

Files: `scripts/dist_check.py`、`scripts/dist-check.sh`、同一测试文件、`scripts/rc-source-files.txt`。

- [x] 先补编排成功、失败、中断、超时、缺工具及已有目录测试，再实现入口。
- [x] 新 target 运行解包源码门禁和独立 SDK，指定解包产物跑 CLI/ACP；所有阶段必须执行，不提供 skip 成功路径。
- [x] 将 M21 文件加入源码导出清单，使 rc_gate 的 unittest discover 自动覆盖，不新增递归门禁。

## Task 3: 真实验收与文档

Files: `docs/distribution-acceptance.md`、README、CHANGELOG、发布清单与演进计划。

- [x] 完善使用说明、报告语义、信任/隐私/平台限制；运行所有脚本测试和 M19 门禁。
- [x] 新 M20 RC 构建通过，再将该目录交给 M21；核对解包产物、源码身份、SDK 请求和工具计数。
- [x] 记录实际环境与报告，更新任务勾选；仅文档补写后重跑最终门禁，保持未决发布条件。
