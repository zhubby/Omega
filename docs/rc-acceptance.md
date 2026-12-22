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
