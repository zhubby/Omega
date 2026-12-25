# Omega 1.14.0 RC 验收与本地交付演练

## 当前范围

当前工作区版本是 `1.14.0`。RC 演练构建并检查四个产品程序 `omega`、`omega-acp`、`omega-tui` 和 `omega-evals`，另构建独立的 `examples/rc_host` SDK 验收程序。演练只生成本地证据，不创建 tag、不上传 registry、不发布二进制，也不改变版本号。

```sh
sh scripts/rc-check.sh
sh scripts/rc-check.sh --output /tmp/omega-1.14-rc --timeout 1800
```

`--output` 必须是不存在的新目录。入口可从任意工作目录通过绝对路径调用。每个命令阶段默认超时 1800 秒，超时返回 124，中断返回 130。脚本使用独立进程组、全新构建目录和 `cargo --offline --locked`。RC 演练使用本地脚本和 loopback 夹具，不访问真实模型服务。

需要 POSIX、Cargo/Rust/rustfmt/Clippy、Python 3.11 或更新版本、已缓存的依赖和本机构建工具。Python 的实际版本写入报告，不能据此宣称 MSRV。

## 阶段、产物和计数

当前 `scripts/rc_check.py` 定义 17 个阶段。它们依次为 `preflight`、`cargo_version`、`rustc_version`、`python_version`、`source`、`gate`、`build`、`artifacts`、`sdk_format`、`sdk_build`、`sdk_artifact`、`sdk_first`、`sdk_replay`、`cli`、`acp`、`tui` 和 `evals`。

- `source` 导出 `scripts/rc-source-files.txt` 的逐文件快照和 SHA-256。清单必须包含新增 Rust、Python、测试夹具和说明文档，不能含 `target`、数据库、符号链接或清单外文件。
- `gate` 在独立源码中执行格式、Clippy、工作区测试和脚本回归。失败阶段停止后续阶段，后续状态保持 `unverified`。
- `build` 和 `artifacts` 只接受本轮全新 target 产出的四个可执行文件。产物目录应包含 `omega`、`omega-acp`、`omega-tui`、`omega-evals`。
- `sdk_format`、`sdk_build`、`sdk_artifact` 检查独立 SDK workspace。`sdk_first` 与 `sdk_replay` 通过两个进程验证首次请求和 SQLite 重开，要求模型请求为 2/0，工具总调用保持 1。
- `cli` 和 `acp` 将 `OMEGA_TEST_CLI_BIN`、`OMEGA_TEST_ACP_BIN` 指向本轮产物，分别覆盖 JSON、审批、拒绝、技能、外部核对、重连和无重复工具调用。
- `tui` 启动 `omega-tui --help`，并保留全屏终端与管道模式的定向测试。`evals` 启动 `omega-evals --trials 1`，确认发布产物可运行。

报告格式为 `omega-rc-report-v1`。`status: passed` 只表示本机 RC 演练通过。`publication_ready` 固定为 `false`。真实模型和 ACP 编辑器见[独立验收记录](live-acceptance.md)，MSRV、许可证、公开渠道和正式版本状态见[发布清单](release-approval-checklist.md)。

## 源码快照和安全边界

`scripts/rc-source-files.txt` 是人工审阅的逐文件清单，不是 Git commit 身份，也不是凭证扫描器。脚本拒绝缺失、重复、越界、隐藏目录、符号链接、数据库和非允许文件类型。构建脚本和测试程序拥有普通操作系统权限，未提供网络或进程沙箱。MCP、扩展、检查程序、工作区代码和数据库应放在操作者控制的路径，使用专用低权限账户或外部沙箱。

报告和日志保留在输出目录。中断、SIGKILL 或断电可能无法写出最终报告。源码身份来自导出内容，不能替代签名、干净 checkout 或可重现构建证明。

## 当前证据状态

2026-12-24 在 Linux x86_64 上使用 Rust/Cargo 1.100.1 和 Python 3.13.16 完成 1.14.0 演练，17/17 阶段通过。本机报告为 `target/v14/acceptance/rc/report.json`。导出的 213 个文件对应源码身份 `aba2c73b45af68fa988978a8916f87788db647e54f36819b98059c4d3090186c`。同一快照用于[分发验收](distribution-acceptance.md)和[真实模型与客户端验收](live-acceptance.md)。后补的验收说明和脱敏证据在快照之外。

## 历史记录

以下保留 M20 的原始验收说明和历史记录，适用于当时的 `0.1.0` 工作区。它们不改变 1.14.0 的四产品范围、17 阶段定义或当前发布状态。

# M20 RC 宿主验收与本地交付演练

## 运行

```sh
sh scripts/rc-check.sh
sh scripts/rc-check.sh --output /tmp/omega-rc-new-run --timeout 1800
```

入口可以通过绝对路径从任意工作目录调用；`--output` 是新建且不能已存在的目录。不指定时新建系统临时目录并在结束时打印报告路径。每个子进程阶段默认超时 1800 秒，超时返回 124，中断返回 130，普通命令失败保留退出码。日志与产物保留供检查，不自动删除整个演练目录；不要把它指向用户现有目录。

需要 POSIX、Cargo/Rust/rustfmt/Clippy、Python 3.9+、已缓存的依赖以及构建工具。当前 Python 的实际验收版本以报告为准，不把语法下限视为已测试版本承诺。缓存准备可联网，演练本身强制 Cargo offline/locked，模型由本地脚本和 loopback HTTP 夹具提供，不访问真实模型服务。

独立 release 构建比 M19 门禁更慢，且需要额外磁盘空间；该入口不替代日常快速门禁，不发布、不改版本、不自动提交。

## 源码和产物

`scripts/rc-source-files.txt` 是逐文件清单，包含当前未跟踪但属于项目的源码、测试、夹具、文档和两个锁文件。不是 `git archive HEAD`，也不表示已经取得干净 Git checkout。脚本拒绝缺失、重复、越界路径、符号链接、隐藏目录、数据库和非允许类型；只复制清单内文件。清单需要人工评审，不能把这等同于通用凭证扫描器。

目录布局：

```text
report.json              分阶段机器报告
source-manifest.json     源码逐文件 SHA-256 与字节数
source/                  独立源码快照，不含 .git 和 target
build/                   本轮新建的 Cargo target
artifacts/               从 release 构建复制的 omega、omega-acp、omega-rc-host
logs/                    每阶段 stdout/stderr
work/                    SDK 演练数据和命令工作目录
```

源文件身份来自导出后的内容，不是 Git commit 身份，也不是签名或可重现构建保证。Cargo registry 缓存可复用，但不复制旧 target，禁用继承的 compiler wrapper；构建过程中对第三方 build script 的权限与普通 Cargo 构建相同，不提供操作系统网络沙箱。

## 必需阶段

1. 检查工具并记录版本、系统和架构。
2. 导出源码与校验清单，建立独立构建目录。
3. 在独立源码运行完整 M19 门禁；其中 Python 编排单元测试使用假 Cargo，不递归执行完整 RC。
4. 构建 release CLI/ACP，解析 Cargo 产物记录，只接受独立 build 下的可执行文件，复制到 artifacts。
5. 格式检查并独立构建 `examples/rc_host`；它有自己的 workspace/lockfile，只通过公开 SDK 和 SQLite 适配器消费库。
6. 从临时工作目录两次启动迁移后的 SDK 宿主：首次两次模型请求、一次工具调用；重开后零模型请求，工具总调用仍为一次。
7. CLI 契约测试显式设置 `OMEGA_TEST_CLI_BIN` 指向 artifacts，覆盖 JSON、审批、Skill 变化、外部核对及无重复工具调用。
8. ACP 契约测试显式设置 `OMEGA_TEST_ACP_BIN` 指向 artifacts，覆盖初始化、事件/状态、重连、受限写入及核对；ACP 子进程的 cwd 使用临时工作区。

这两个 `OMEGA_TEST_*` 变量只被测试代码读取，指定值必须是已存在的绝对文件路径。不设置时继续使用 Cargo 默认测试二进制，不改变任何生产宿主接口。不得在日常验证中意外继承旧产物覆盖；RC 编排会清除继承的 `OMEGA_*`，仅在对应阶段显式注入指定路径。

## 报告语义

`format` 为 `omega-rc-report-v1`。`status` 与每个阶段的状态均为 `unverified`、`passed` 或 `failed`。命令阶段保存命令、cwd、退出码、耗时、超时标记和日志路径；本地导出/产物收集阶段保存状态，对应详细证据在清单及 artifacts 中。每阶段结束原子更新报告。

必需阶段失败或超时后立即停止，后续阶段仍为 `unverified`，不能把未执行记为成功。子进程使用独立进程组，正常退出、失败、超时和可处理的中断均清理该组；SIGKILL、断电等不可处理终止不能保证生成最终报告。源码复制是本地同步步骤，不受子进程超时限制。

`status: passed` 仅代表本次本机交付演练通过。`publication_ready` 保持 `false`，真实模型、其他平台/MSRV、许可证与公开发布决策列入 `unverified`，不从离线夹具结果推断这些事项。

## 后续正式发布

M20 验收时 workspace 为 `0.1.0`；M20 不生成 RC tag，不上传 registry、不自动选择许可证。本机演练证据可关闭“独立源码构建与产物宿主”准备项，但不能代替真实 Git checkout、真实模型、额外平台或公开包发布预检。M21 开始前需确认正式交付范围和剩余发布阻塞项，清零后才单独批准 `1.0.0`。

## 2026-12-20 本机验收记录

- 环境：Darwin arm64，Rust 1.98.1、Cargo 1.98.1、Python 3.15.2。
- 从 `/tmp` 调用仓库入口，输出保留在 `/private/tmp/omega-m20-rc-20261220-final/`；`report.json` 的 15 个必需阶段全部 `passed`，`publication_ready` 仍为 `false`。
- 导出 93 个文件，使用全新 `build/`，未复制原工作区 target。`source_identity` 为 `4aa4525841076ef1ccfa7c11c4571bb9d8b93382c7adb02ffa7da0aa83576e01`；已重新核对逐文件清单和三个迁移产物的字节数及 SHA-256。
- 独立源码的格式、Clippy 与工作区测试门禁通过：96 passed、0 failed、1 ignored；跳过项为需另行启动 llama-server 的本地模型测试。编排测试桥包含的 15 项 Python 用例也已单独执行通过。
- 迁移后的 release CLI 与 ACP 各 6 项宿主/契约测试通过。SDK 首次为 2 次模型请求、1 次工具调用；第二个独立进程重开为 0 次模型请求，工具总调用仍为 1。

本节、发布清单及计划状态在导出后补写；源码身份只标识演练目录内的快照，不代表补写文档后的整个工作区。日志与二进制仍在上述本机临时目录，不是已上传的发行附件。真实模型、其他平台/MSRV、许可证和公开发布条件没有据此转为已验证。
