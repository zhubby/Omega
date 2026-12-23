# 1.1.0 发布准备与稳定性门禁

## 当前状态

当前工作区版本为 `1.1.0`。M19 至 M22 的验收记录对应 `0.1.0`。GitHub Actions 配置覆盖 Linux x86_64 与 macOS arm64。门禁通过不等于已发布 RC 或正式版，也不代表生产环境、真实云模型或所有操作系统已验证。

## v1.1.0 工具安全控制

工具可以通过 `ToolSpec::with_capabilities` 声明读取、写入、网络、秘密和破坏性影响，通过 `with_output_schema` 约束执行结果，并通过 `with_max_concurrency` 限制单个工具的并发执行数。旧工具保持兼容，未设置这些字段时分别使用默认 capability、无输出校验和不限制并发。

M20 在此基础上提供[独立源码与产物宿主演练](rc-acceptance.md)，由 `sh scripts/rc-check.sh` 生成分阶段报告。该入口补上交付预检证据，但仍不等同于公开发布或真实供应商验收。

M21 增加[源码与二进制分发演练](distribution-acceptance.md)，冻结 Darwin arm64 本地交付范围和实际工具基线，验证打包、解包后的源码与宿主。许可证与公开分发渠道仍未决，不承诺 MSRV、其他平台或 crates.io 安装。

## v1.0.0 完整性校验与只读存储

v0.2.2 增加只读 SQLite 连接和完整会话校验。`sessions verify` 不启动模型、不创建缺失数据库，并输出脱敏的会话摘要。只读连接支持多个检查进程并行读取，损坏的归档、缺失历史和无效事件顺序都会被拒绝。恢复状态提供稳定的机器可读名称。

## v0.2.1 可观测性、分页与故障注入

CLI 和 ACP 通过 `--trace-file` 启用结构化日志。默认门禁验证日志脱敏、并发任务隔离、审批恢复、模型超时和分页边界。SQLite 故障注入覆盖归档损坏、归档缺口、跨进程独占锁竞争、工具派发前与写入后的提交失败，以及取消与超时竞争。

以下命令单独运行 10,000 条命令的长会话压力测试。测试会重开数据库、按每页 127 条核对全部命令、校验末尾事件，并验证首条命令回放没有触发模型调用。

```sh
cargo test --release --offline --locked -p omega-sqlite --test fault_injection \
  ten_thousand_commands_survive_reopen_and_replay -- --ignored --nocapture
```

分页 API 和 CLI 示例见 [Storage and Compatibility](guide/storage.md)。这些测试不替代真实模型、ACP 客户端、跨平台和发布决策验收。

## v0.2.0 长会话与恢复验证

```sh
cargo run --locked --offline --release -p omega-sqlite --example long_session
cargo test --locked --offline -p omega-sqlite --test hardening --test timeouts
```

长会话基准在同一运行时连续执行 1,000 条命令，按 50 条一组报告耗时分位数和 Linux 常驻内存，随后重开数据库并回放首条命令。并发测试让 16 个会话各执行 16 条命令，并逐条检查重复提交和上下文隔离。存储测试覆盖 v1/v2 升级、归档不可重写、事务回滚、历史缺失及重复命令。超时测试检查模型半截输出和工具执行后的未知结果。

## 一条命令验收

在仓库根目录运行：

```sh
sh scripts/release-check.sh
```

也可以从其他目录传入脚本绝对路径。脚本先定位仓库根目录，检查 `cargo` 与 `python3`，再执行：

```sh
cargo fmt --all -- --check
cargo clippy --offline --locked --workspace --all-targets -- -D warnings
cargo test --offline --locked --workspace
```

前置条件：已安装支持 Rust 2024 edition 的工具链、rustfmt、Clippy、Python 3、POSIX shell，以及本地构建所需的编译/链接工具。依赖必须已缓存；首次准备缓存需要联网，门禁本身不下载依赖。`Cargo.lock` 必须与 manifests 一致，否则门禁失败，不自动更新锁文件。当前未声明经验证的最低 Rust 版本，不能把 edition 的最低版本当作依赖栈的 MSRV 承诺。

脚本设置 `CARGO_NET_OFFLINE=true`，任一步失败立即停止并返回该命令退出码，不打印成功结论。正常门禁包含测试构建与 doctest，不执行 `--ignored`、发布、版本提升或真实模型请求。门禁自身以假 Cargo 子进程测试顺序、工作目录、离线参数、前置条件及失败传播，不递归执行真实 Cargo。

这里的“离线”指不依赖外部服务或下载；HTTP 模型夹具仍监听临时 loopback 端口，MCP 夹具使用本地 Python 子进程。不可在禁止所有套接字的环境中直接等同运行。测试数据、SQLite 和工具调用日志均放入临时目录，不读取用户 API key 或默认数据库。

## 自动化稳定性矩阵

| 范围 | 固定契约/行为 | 证据入口 |
| --- | --- | --- |
| SDK 状态 | `RunStatus::as_str/from_str`、`Phase::as_str` 名称及错误文本 | `crates/omega-runtime/tests/public_contract.rs` |
| SDK 报告 | ContextReport（检索、Skills）、SubtaskReport 完整序列化字段 | 同目录 `fixtures/reports.json`；实际报告语义另由 context/skills/subtasks 测试验证 |
| SQLite 版本 | v1/v2 兼容读取、v3 分条归档和回滚、未知版本拒绝 | `crates/omega-sqlite/tests/release_compatibility.rs`、`hardening.rs` |
| SQLite 恢复 | completed、resume、waiting、executing/reconcile 分类；损坏历史拒绝，逻辑行不变 | 同目录 `fixtures/release-snapshots.json` |
| 崩溃与副作用 | 提交边界重启、已完成不重调模型、写入未确认必须核对 | `recovery.rs`、`coding_recovery.rs`、`subtasks.rs` |
| ACP 初始化/错误 | 完整初始化字段、全部共享码表；真实进程的版本拒绝、解析错误及未知方法 | `apps/acp/tests/protocol_contract.rs`、`client.py` |
| ACP 只读与恢复 | 状态、游标分页、子任务报告、客户端重连、写入核对 | `apps/acp/tests/stdio.rs` 驱动 `client.py` |
| CLI JSON | 技能列表单个数组（含空列表）、不泄漏正文、不创建数据库 | `apps/cli/tests/json_contract.rs` |
| CLI 审批 | 退出码 20、审批重启、Skill 变化拒绝、已完成回放不重复工具调用 | `apps/cli/tests/host.rs` |
| CLI 外部核对 | 退出码 21、无决策重启仍暂停、核对后继续、调用次数保持一次 | `apps/cli/tests/reconciliation_contract.rs` |
| 发布门禁 | 任意工作目录、锁定离线检查、失败即停止 | `crates/omega/tests/release_gate.rs` |

快照 JSON 是按已知格式人工构造的固定兼容输入，不是历史已发布版本的真实数据库导出；版本 1/2/3 是 SQLite 行中的格式版本，不是产品版本。测试验证数据库的 revision/body/version 不变，不声称数据库文件字节完全不变。样本应受评审，禁止为使测试通过而无说明地整体重录。

## 1.0 兼容承诺边界

- 进入正式 1.0 后，SDK 公共 API 的破坏性变更需主版本升级；本阶段只是固化回归基线，尚未发布该承诺。
- `RunStatus::as_str()` 的公共小写名称与枚举自身的 serde 表示是不同契约，不能混用；不重命名已有序列化字段。
- ACP 协议版本保持 1，保留 `protocolVersion`、`agentInfo`、`agentCapabilities`、`authMethods`，数字错误码不变并提供 `error.data.code`。新增可选信息需旧客户端测试；不把共享枚举中所有码都视为每个错误路径已接入。
- CLI 运行事件保持 JSON Lines；`--json --list-skills` 为一个 JSON 数组。审批票据与核对票据写 stderr，不混入 stdout；它们的 `key` 用于后续决定。
- 实际 CLI 退出码：成功 `0`，普通失败 `1`，Clap 参数错误 `2`，待审批 `20`，待外部核对 `21`。共享枚举里的 `10/11/30/40` 目前不是完整 CLI 错误映射，不能据此编写调用方分支。
- 一般错误的 stderr 仍可能是人类可读文本；`--json` 不意味着所有失败都输出统一 JSON 错误 envelope。
- SQLite 支持快照版本 1 到 3。每个会话首次成功写入时升级，旧程序无法读取 v3。升级前先备份数据库。未知版本会被拒绝。恢复要求原配置、Skill 指纹和工作区身份匹配。
- 非幂等外部副作用不能保证 exactly-once：结果不明时保留 reconciliation，由操作者核对。已完成回放不得再次调用模型/工具。
- 仍为单宿主 SQLite；不承诺分布式接管、多实例并发写、跨会话记忆或后台执行服务。

## 在线与跨平台验证

本地模型测试显式启用，不能计入默认离线门禁：

```sh
cargo test --offline --locked -p omega-rig --test protocols live_local -- --ignored --nocapture
```

这需要自行启动 README 所述的本地 llama-server（18991）。真实云服务、认证、供应商用量/限流行为需要另行明确验证，不从本地 SSE 夹具推断。门禁脚本支持 POSIX shell；假可执行文件门禁测试限 Unix。Windows 原生门禁与完整 Linux 测试结果在未实测前不作承诺。

## 后续 RC 与正式版清单

以下事项是后续发布条件，不由 M19 离线测试自动判定：

- [x] M20 本机交付演练：显式清单导出独立源码，全新 target 离线构建，验收迁移后的 SDK/CLI/ACP release 产物并保留报告；见 [验收记录](rc-acceptance.md)。仅覆盖 Darwin arm64 与本地脚本模型，不替代下面的真实发布条件。
- [x] M21 本机分发演练：同一 RC 快照生成源码/二进制包，解包后以全新 target 和包内 CLI/ACP 完成 17 阶段验收；见 [交付记录](distribution-acceptance.md)。只是本机演练，不是公开发行或另一台机器验收。
- [ ] M22 真实宿主验收：工具实施及两协议本地 SDK/CLI 自动验收已完成（19 通过、1 blocked），仍缺真实 ACP 客户端证据及封版决策；见 [使用与执行记录](live-acceptance.md)。工具实施不等于全部外部条件通过。
- [ ] 在干净 checkout 中重跑门禁，记录 OS、Rust、Cargo、Python 版本与日志。
- [ ] 确定支持平台和 MSRV；在每个承诺的平台上验证，不用单机结果替代。
- [ ] 确认发布方式（内部/二进制/crates.io）、包名可用性、许可证、包元数据和依赖发布顺序，执行对应打包预检。
- [ ] 用真实宿主跑一轮 RC：SDK 查询、CLI 审批/核对、ACP 重连与受限写入。
- [ ] 记录 RC 缺陷与回归证据；存在破坏性问题或未解决的数据安全问题则阻止正式发布。
- [ ] 单独批准后统一提升候选版本；RC 验收结束再单独批准 `1.0.0`，更新 CHANGELOG 与发布说明。

M19 不宣称已完成这些发布步骤，也不创建 tag、commit、发行附件或 registry 发布。
