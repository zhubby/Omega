# Omega

可嵌入 Tokio 宿主的 Rust Agent Runtime。已实现 [M0 至 M4](docs/runtime-design.md) 的验收场景。默认 SDK 使用内存存储，SQLite、Rig 和 MCP 是独立的可选 crate。

## 运行

验证环境为 Rust 1.98.1。首次构建需下载锁定的依赖。MCP 测试需要 `python3`，双协议夹具使用本地环回端口。默认测试无需 API 密钥。

```sh
cargo fetch --locked
cargo run --locked --offline -p omega --example order
cargo test --locked --offline --workspace
cargo clippy --locked --offline --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

从 [订单示例](crates/omega/examples/order.rs) 开始。`ScriptedModel` 的两轮输出预先定义。第一轮请求工具，运行时校验参数并执行授权，第二轮收到工具结果并返回预设文本。[集成测试](crates/omega/tests/offline.rs) 检查第二轮的实际输入和调用次数。

## 嵌入与扩展

- [omega-core](crates/omega-core/src/lib.rs) 提供 `State::apply`、`State::replay` 和 `RunLogic`。重放只更新内存状态。`Decision::ExecuteNext` 只能请求处理当前批次的下一个调用。
- [omega-runtime](crates/omega-runtime/src/ports.rs) 提供 `Model`、`ContextBuilder`、`Policy`、`Executor`。模型适配器须组装完整 `Frame::Call`，仅在正常结束时发送 `Frame::Done`。断流会使本轮失败。每个工具按 `ToolSpec` 注册，默认策略拒绝，授权后才会向执行器传递 `AuthorizedAction`。
- [omega](crates/omega/src/lib.rs) 统一导出 SDK。`Runtime::start(session, input, command)` 在当前 Tokio runtime 启动任务。同会话同命令重用原句柄，输入冲突返回 `CommandConflict`。不同命令在运行中返回 `Busy`。默认上限为 16 轮、32 次调用、每轮 1 MiB 文本。
- `RunHandle::subscribe()` 通知当前事件数，可能合并通知。先订阅再从 `read_after(0)` 开始读，以已消费的事件数为游标补读，看到 `Ended` 即停止。`cancel()` 请求取消，`wait()` 等待终态。丢弃句柄不会取消任务。宿主需保持 Tokio runtime 存活。
- `event_stream()` 是只读的生命周期事件窗口，保留最近 256 条。先订阅再按已消费条数读取；窗口过期时用 `runtime_events(after)` 从已提交记录补读。重开同一命令保留 `RunId` 和生命周期游标。旧记录首次重开时补建标识和可从历史推导的事件。
- `preview_stream()` 单独提供最近 256 条模型文本及工具调用片段，不持久化，重开后从零开始。预览、生命周期和核心事件的游标互不通用。模型中断后以已提交的核心事件为准。
- `RestrictedWorkspace` 只接受工作区内相对文件路径，拒绝符号链接组件。授权不创建目录，实际读写使用根目录句柄重新约束路径。

## M2 会话和恢复

用 `.store(Arc::new(SqliteStore::open(path)?))` 接入 [SQLite](crates/omega-sqlite/src/lib.rs)。每个库由一个宿主独占。`rusqlite` 与同步 `RunStore` 对齐，每次用一条带修订号条件的 SQL 原子替换会话快照。数据库保存明文会话，请使用受控目录。长会话会增加序列化和同步写入开销，尚未做历史淘汰。

重启后以相同会话、输入与命令 ID 调用 `start`。使用 `Builder::version` 标识模型、流程、执行目标和策略版本，`ToolSpec::binding` 标识工具实现。改变这些配置前更新标识。恢复时目录或标识不匹配会返回 `Configuration`。`approval(principal, ttl_seconds)` 对策略允许的调用增加人工确认。宿主负责认证主体，使用 `phase()` 获取票据并调用 `resolve`。订阅也会在阶段变化时通知，即使事件数不变。

执行前先保存 `Executing`。只有明确声明 `replay_safe` 的执行器可使用相同 `idempotency_key` 重试，其他未确认操作暂停在 `Reconcile`。先查外部记录，再用 `reconcile` 提交实际结果。取消不能撤销副作用。只有成功结束的对话进入后续模型请求。[恢复测试](crates/omega-sqlite/tests/recovery.rs) 覆盖八次提交和一次写入后断电模拟。

## M3 本地模型

使用 llama.cpp b13418 和 Qwen3-0.6B Q8_0 GGUF 在本机运行，以下命令使用本次验证缓存。`cargo clean` 会清除这些文件。也可替换为自己的 `llama-server` 与模型路径。

```sh
target/local-model/llama-b13418/llama-server -m target/local-model/model.gguf --host 127.0.0.1 --port 18991 --no-webui --reasoning off --jinja -c 4096 -np 1 --alias qwen3
```

另开终端运行双协议测试和 CLI。测试在两个协议下分别生成运单号，检查模型是否发起一次工具调用并在第二轮回答中引用实际结果。

```sh
cargo test -p omega-rig --test protocols live_local -- --ignored --nocapture
cargo run -p omega-cli -- --id hello '用一句话介绍 Rust'
cargo run -p omega-rig --example workspace
```

`--messages` 选择 Anthropic Messages，默认 OpenAI Chat。`--endpoint` 接收服务根地址，`--model` 指定模型。CLI 仅在 HTTPS 端点读取 `OMEGA_API_KEY`。模型地址和参数会用于恢复校验，请勿将凭证放进地址。Rig 先完整接收 SSE 再输出帧，暂未提供逐字预览。实测使用同一本地模型的两种协议，云厂商服务未测试。受限写入示例使用 `cap-std` 在临时工作区验证拒绝、越界和正常写入。

## M4 MCP 与 CLI

下面的演示使用合成订单和本地 Python 夹具，无需启动模型。去掉 `--demo` 可由模型选择工具。`--mcp` 启动指定程序，`--arg` 可重复。子进程默认仅继承 PATH，仍拥有当前用户的系统权限，只运行可信程序。

```sh
cargo run -q -p omega-cli -- --db target/demo.db --id order1 --demo --mcp python3 --arg "$PWD/crates/omega-mcp/tests/fixture.py" --arg ok order
```

标准输出为 JSON Lines。待审批时退出码为 `20`，标准错误输出等待票据和动作详情。核对后在同一命令后追加 `--approve <key>` 或 `--reject <key>`，票据有效期为 600 秒。遇到 `Reconcile` 时退出码为 `21`，核实外部结果后追加 `--reconcile <key> --result '<JSON>'`。同一命令重开会输出完整历史。MCP 适配器使用 stdio，给工具名加命名空间，执行前重新核对工具定义。断连导致结果不明时暂停核对。

## M5 长会话与上下文预算

默认 `FullHistory` 保留完整对话，不额外调用模型。需要限制历史长度时，在 `Runtime::builder(model)` 上调用 `.context(ContextManager::new(ContextBudget::characters(8_000)))`。

- 预算按 Unicode 标量值估算正文、工具名称、调用 ID、参数和结果（JSON 值按紧凑序列化计数）。不含工具定义和供应商协议开销，不等同于 token 上限。
- 保留当前输入和最近一批助手消息及其全部工具结果，再从近到远添加当前任务的旧批次和完整历史轮次。必要内容超限或工具配对无效时，推理前返回失败，不发送该次请求。
- 可用 `.with_summarizer(|omitted: &[Event]| ...)` 提供同步摘要函数，返回 `Result<String, String>`。仅在有裁剪和剩余空间时调用。摘要带标记附在首条保留输入前，空摘要或超限摘要被忽略，错误会中止本次推理。原始历史不变。请使用可信、非阻塞的实现，变更摘要逻辑时更新 `Builder::version`。
- `RunHandle::context_report()` 返回最近一次已启动推理的统计，尚无报告时为 `None`。发生裁剪时，`ContextTrimmed` 在 `ModelStarted` 前提交，只包含计数。重开已完成命令可读取原报告；未完成命令恢复时须保持预算和摘要开关一致。

## M6 本地技能

默认不扫描或启用技能。将以下示例保存为 `.omega/skills/order-review/SKILL.md`，或用 `--skills-dir` 指定可信根目录。只扫描一级子目录；拒绝符号链接和重复名称，不执行技能目录中的脚本。

```markdown
---
name: order-review
description: 核对订单状态
allowed-tools: ["remote__order"]
---
核对订单的实际状态，区分已确认的结果与待核对的信息。
```

```sh
omega --list-skills
omega "检查订单状态" --id task-001 --skill order-review
```

列表只输出元数据，不打开数据库或连接模型。示例中的工具需宿主另行注册（CLI 通过 `--mcp`）。SDK 使用 `SkillCatalog::discover(root)`、`catalog.list()` 和 `Runtime::builder(model).skill(catalog.load("order-review")?)`。

- 头部采用严格的单行 `key: value` 格式（非完整 YAML），上限 8 KiB。必填 `name`（1–64 个 ASCII 字母、数字、连字符或下划线）和 `description`，可选 `allowed-tools` 为 JSON 字符串数组。正文为非空 UTF-8，最多 64 KiB。
- 可重复 `--skill` 启用不同技能。工具白名单取交集，省略表示不额外限制，`[]` 禁用所有工具。技能不能注册工具、绕过宿主策略或跳过审批。只启用可信指令，正文将随用户输入发送给模型。
- 按启用顺序将正文加入当前输入的模型副本，计入 M5 字符预算，不改写原始事件。恢复未完成命令时须使用相同的技能顺序、元数据和正文；配置仅保存技能名称和 SHA-256 指纹。

## M7 宿主子任务

在父任务仍活动时，通过同一个 `Runtime` 显式派发。模型没有创建子任务的工具。以下示例假定宿主已注册 `lookup`，且父任务尚未进入汇总阶段。

```rust
let parent = runtime.start("orders", "生成报告", "report")?;
let child = runtime.start_child(&parent,
    Subtask::new("check", "核对订单", 3, 2).allow_tool("lookup"))?;
let child_id = child.run_id().clone();
let outcome = parent.wait().await?;
let results = parent.child_results()?;
```

- `Subtask::new(命令名, 输入, 推理次数, 工具次数)` 默认不开放工具。白名单必须是父级可见工具的子集，仍受技能限制、宿主策略和审批约束。子会话不继承父历史，结果也不自动注入父模型。
- 根深度为 0。默认每个父任务最多同时运行 4 个直接子任务，最多嵌套 3 层。`Builder::subtask_limits(并发数, 深度)` 可调整，深度硬上限为 8。每次模型启动计一次，整批工具调用在响应提交时计入；子额度一次划拨、不返还，请给父任务留足额度。
- 父任务进入 `WaitingChildren` 后不再接收新任务。`wait()` 等待整个子树终止，返回父任务自己的结果；`child_results()` 按命令名汇总已结束的直接子任务。取消只向下传播。需要审批或核对时，宿主须处理对应子句柄，不能只等待父任务。
- `child_commands()` 枚举直接子命令，`runtime.child(&parent, "check")` 取回句柄，`parent_id()` 查询父标识。相同命令和参数复用原句柄，参数冲突报错。父事件流记录 `ChildStarted` 和 `ChildCompleted`、`ChildFailed` 或 `ChildCancelled`。
- 重开根命令时自动恢复子会话及待处理票据，已结束任务不重跑。每次提交原子更新整棵树，适合小型单进程任务；不保证外部副作用恰好执行一次。

## M8 ACP 编辑器接入

`omega-acp` 是独立的 ACP v1 stdio 适配器。构建后，将编辑器的 Agent 命令设为 `target/release/omega-acp` 的绝对路径，参数按需配置。不要将普通 `omega` CLI 的输出接入 ACP。

```sh
cargo build --release -p omega-acp
target/release/omega-acp --model qwen3 --endpoint http://127.0.0.1:18991 --db "$HOME/omega-acp.db"
```

- 使用 OpenAI Chat 兼容模型端点。仅 HTTPS 端点读取 `OMEGA_API_KEY`。标准输入输出为逐行 JSON-RPC，单行最多 4 MiB。支持 `initialize`、`session/new`、`session/load`、`session/prompt`、`session/cancel`，通过 `session/update` 推送文本与工具状态。支持文本及内嵌文本资源，不主动下载资源链接。
- 默认不开启文件工具。指定 `--workspace-root /absolute/project` 后，只接受该目录或下级目录作为 `cwd`，启用 `read_file`、`list_files` 和 `search_text`。文件限常规 UTF-8 文本、最多 64 KiB，拒绝符号链接和父目录穿越。每次读取或搜索前发送 `session/request_permission`；只有明确单次批准才把正文或结果发给模型。审批有效期 300 秒。另加 `--allow-write` 才注册创建和精确替换工具，审批时展示实际文件差异，详见 M9。不提供终端或任意命令执行，`mcpServers` 请传空数组。
- 客户端保存 `session/new` 返回的 `sessionId`，使用相同数据库和规范化工作目录加载。回放已提交的用户消息、助手文本和工具状态，不重发模型请求。若上次进程在推理或审批时退出，加载时取消未结束轮次，不沿用旧授权；已进入写入执行但尚未记录结果时例外，返回 `-32003` 并保留现场，必须先通过可信 SDK 宿主人工核对。一个数据库同时只供一个进程使用，建议放在工作区外，妥善保护其中的对话、工具结果和已准备的完整文件差异。
- `cargo test -p omega-acp --test stdio` 用 Python 3 标准库启动本地流式模型夹具和真实子进程，无需模型权重或外部 API 密钥。

## M9 编码工具

`CodingTools` 是可复用的 SDK 工具集，ACP 不再独立实现文件读取。默认仅注册读取、目录枚举和字面量搜索；宿主必须显式调用 `.allow_write()` 才注册写工具，仍受 Runtime 策略与审批配置约束。

```rust
let workspace = RestrictedWorkspace::new("/absolute/project")?;
let runtime = CodingTools::new(workspace)
    .allow_write()
    .register(Runtime::builder(model)
        .policy(|_: &Call| true)
        .approval("owner", 300))
    .build()?;
```

- `list_files({path?})`：相对路径，默认 `.`。递归枚举常规文件，排序返回；最多检查 4096 项目录记录、递归 16 层、返回 512 个路径，JSON 输出最多 64 KiB。自动遍历时跳过 `.git`、`target`、`node_modules`、`.next`、`.cache`、符号链接及 `.omega-edit-*` 暂存文件；不解释 `.gitignore`。
- `search_text({query,path?,limit?,context?})`：字面量搜索而非正则；返回路径、从 1 开始的行号、命中行和上下文。默认最多 50 条，`context` 为 0–2 行；总扫描预算 4 MiB，单文件 64 KiB，JSON 结果最多 64 KiB。单行摘录最多 256 个字符并保留命中文字。达到上限、截短摘录或跳过过大/非文本文件时返回 `truncated: true`；可缩小 `path` 范围继续查找。
- `create_file({path,text})`：只创建新文件，父目录必须已存在；Unix 新文件权限为 `0600`。`replace_text({path,old_text,new_text})`：`old_text` 非空且在原文中恰好出现一次，包括拒绝重叠命中。原文和修改后全文均不得超过 64 KiB，不接受 NUL 字符或无效 UTF-8。
- Runtime 在策略检查后调用无副作用的 `Executor::prepare`，将实际 `oldText`/`newText` 持久化到 `Ticket.prepared`；审批后的执行通过 `AuthorizedAction::prepared()` 使用同一快照，不重新生成差异。工具 binding 同时绑定工作区规范路径，Unix 还绑定设备和 inode，恢复时拒绝把审批改用于另一个目录。拒绝审批不会改文件；执行时发现正文变化或目标已经存在则拒绝，不覆盖已检测到的外部编辑。
- 写入先在同目录创建唯一暂存文件并同步，重新检查原文后发布；替换使用重命名，创建使用不覆盖已有路径的硬链接。替换保留文件权限，但不保留 inode、ACL 或扩展属性，也不修改其他硬链接。无法确认发布结果或进程在发布与工具结果落盘之间退出时进入 `Reconcile`，绝不自动重试写操作。可信宿主检查真实文件与 `Ticket.prepared` 后，通过原审批主体调用 `RunHandle::reconcile`。
- SDK 的 `try_cancel()` 在自身或子任务存在不可安全重放的在途操作、或待核对结果时返回 `Error::ReconciliationRequired`，不记录取消意图，也不使票据失效；等待结果提交或完成核对后才可再次取消。`cancel()` 为忽略错误的便捷接口，有此类操作的宿主应优先使用 `try_cancel()`。
- ACP 示例：`omega-acp --workspace-root /absolute/project --allow-write --db /outside/project/omega-acp.db`。`--allow-write` 必须同时指定工作区；每次编辑都请求单次授权并展示实际 diff。写入状态不确定时提示 `-32003`，不通过取消、EOF 或加载抹掉待核对状态；通过下面的 M10 离线运维命令人工核对。

边界：最终原文检查与重命名不是跨进程 CAS，任意外部编辑器仍可能在两者之间竞争。目录句柄限制不是针对恶意同用户进程的 OS 沙箱，也不能阻止其并发移动已打开目录。要求更强隔离时应使用独立受控工作区。崩溃可能留下 `.omega-edit-*` 文件，确认无活动写入且核对结果后再人工清理，不自动删除或提交 Git。详细恢复说明见 [M9 设计](docs/superpowers/specs/2026-12-19-m9-coding-tools-design.md)。

## M10 离线人工核对

收到 `-32003` 后先停止使用该数据库的 ACP 进程，并暂停工作区的其他写入者。以下命令复用 ACP 的运行时构造，必须提供原来的数据库、endpoint、model、`--workspace-root` 和 `--allow-write` 配置；`--cwd` 是原会话的绝对工作目录，不一定等于工作区根目录。SQLite 仍采用独占锁；恢复命令只打开已有数据库，不创建数据库或补建表。

```sh
acp_recovery() {
  omega-acp --db /outside/project/omega-acp.db \
    --workspace-root /absolute/project --allow-write \
    --endpoint http://127.0.0.1:18991 --model qwen3 recovery "$@"
}

acp_recovery list
umask 077
acp_recovery inspect --session "$SESSION_ID" --cwd /absolute/project \
  > /outside/project/evidence.json

acp_recovery resolve --session "$SESSION_ID" --cwd /absolute/project \
  --evidence /outside/project/evidence.json --outcome success
```

- `list` 只列出指定工作区范围内、最后一轮尚未终结的编码写入票据。`inspect` 校验原运行时配置和工具绑定，输出会话、command、revision、完整票据与冻结 diff、当前文件内容和分类；不启动驱动器、不发送模型请求、不执行或重新准备工具，也不改动会话记录。
- `before` 表示当前内容等于 `oldText`（创建操作则是文件不存在）；`after` 表示等于 `newText`；`diverged` 表示两者均不匹配；二进制、过大、符号链接、无法读取等情况标为 `unavailable`。内容相等只是核对线索，不证明写入原因、历史或目录同步已完成，操作者仍须结合外部证据确认。
- 只有 `after` 可以人工提交 `--outcome success`。核实操作未生效且分类为 `before` 时，使用 `--outcome failure --reason '已核实未发布的依据'`；失败原因必须非空且不超过 4096 字节。`diverged`、`unavailable` 或结果仍未知时保持阻塞，不提供强制确认或自动猜测。
- `resolve` 重新检查完整证据，包括数据库路径、工作区、会话、原配置、revision、票据和当前内容；不匹配、重复确认或已结束的记录均拒绝。证据 JSON 上限为 2 MiB，包含完整文件内容，须保密并保存在工作区外，避免 shell 重定向覆盖待核对文件。证据是可信操作者的本地核对材料，不是签名或身份认证凭据。
- 成功提交只原子追加一条工具结果并将轮次置为 `Ready`，不会改文件、调用模型或自动继续生成。之后重新启动原配置的 ACP 并正常 `session/load`；沿用现有加载逻辑收尾未结束轮次、回放记录，用户可发起新 prompt。恢复没有跨进程文件 CAS，最终检查到记录提交之间仍须排除外部写入。

SDK 可信宿主也可以在没有活动驱动器、并独占存储和工作区的前提下调用 `runtime.inspect_reconciliation(session)` 获取 `(revision, ticket)`，人工核实后调用 `runtime.reconcile_stored(session, revision, &ticket, result)`。接口验证原配置、审批主体、工具 binding 和完整票据，并以存储 revision 做条件提交；同一 Runtime 已打开该会话时拒绝操作，跨 Runtime/宿主的活动所有者必须由调用者排除。过期票据仍可核对既有副作用，但不会因此重新获得执行权限。此离线入口仅处理最后一轮无子任务的不可安全重放操作；有活动任务时继续使用 `RunHandle::reconcile`。

## M11 ACP 状态与事件回放

ACP 额外提供两个只读 JSON-RPC 方法。会话未加载时必须携带原会话的 `cwd`；已加载会话可只传 `sessionId`。两者都只读取 SQLite 快照，不创建 Runtime、不启动模型、不执行工具、不取消运行，也不修改 revision。

`session/status` 返回 `sessionId`、`revision`、`eventCount`、最后一轮的 `phase`、`terminal`、`unresolvedWrite` 和 `command`。新建但尚未 prompt 的会话为 `phase: "idle"`；活动写入核对时 `unresolvedWrite` 为 `true`，但该状态查询不会绕过 M10 的 `session/load` 拒绝。

`session/events` 的 `cursor` 是从 0 开始的 session 事件索引，事件按各 run 的持久化顺序拼接；`limit` 默认 64、最大 128。返回 `events`、`nextCursor` 和 `hasMore`，使用 `nextCursor` 请求下一页。游标越界、`limit` 为 0 或超过上限返回 `Invalid params`。重复请求相同 cursor 和 revision 得到相同页面；revision 变化后客户端应重新查询状态并从 0 重建视图。

## M12 上下文预算与裁剪报告

`ContextManager` 使用字符预算选择完整历史轮次；工具调用和对应结果保持在同一批次，当前输入与当前未完成批次不会被静默截断。预算不足以容纳当前输入或完整批次时，模型调用前直接失败。可选摘要也计入同一预算，不会引入隐式模型请求。

每次模型调用的 `ContextReport` 持久记录 `max_characters`、原始/选中/丢弃事件数、估算字符数、`retained_ranges` 和 `summary_included`。ACP 的 `session/status` 通过 `contextReport` 返回这些信息，便于断线后解释历史为何被裁剪。旧数据库中缺少新增字段时使用兼容默认值。

## M13 受限检索与上下文来源

`ContextManager::with_source` 可注入只读的 `ContextSource`。内置 `LiteralContextSource` 只对宿主提供的文档做确定性、不区分大小写的 literal 匹配，并按文档 ID 排序；它不联网、不调用工具、不修改会话，也不自动重试。命中内容作为当前输入的上下文前缀加入，不增加运行事件。

检索结果与历史、摘要共享同一个字符预算。无法容纳的命中不会截断当前输入，且会在 `ContextReport.retrieval_sources` 中记录来源名、命中数、纳入数和丢弃数。来源配置参与运行配置身份，恢复时来源或内容变化会被拒绝，而不会静默使用旧会话配置。

## M14 Skills 可解释性报告

每次模型调用的 `ContextReport.skills` 记录 Runtime 实际启用的 Skill：`name`、`description`、启用顺序 `order`、正文与元数据的 SHA-256 `digest`，以及 `allowed_tools` 工具白名单。该列表保持 Builder 的启用顺序，ACP `session/status` 通过已有 `contextReport` 返回它，便于客户端解释模型上下文和工具范围。

`SkillCatalog::list()` 仍是发现结果；未启用的 Skill 不会出现在运行报告中。报告只读、不执行 Skill 目录脚本，也不改变原始会话事件；恢复继续使用 Skill 指纹校验配置一致性。

## M15 子任务树状态与预算报告

Runtime 提供只读 `RunHandle::subtask_report()`，返回根任务和嵌套子任务的稳定树。每个节点包含命令名、Run ID、父 Run ID、深度、状态、终态结果、推理/工具预算、已用与剩余额度，以及按命令名排序的子节点。报告只从已持久化记录计算，不启动、重试或取消任务。

ACP 新增只读 `session/subtasks`，返回 `sessionId`、快照 `revision` 和 `root`。它沿用 `session/status` 的会话定位规则；无活动或无子任务时仍返回根节点，未加载会话不会创建数据库或 Runtime。旧记录缺失根预算时使用兼容默认值。

## M16 公共契约冻结

M16 冻结 1.0.0 前的公共命名和兼容边界。`RunStatus::as_str()` 与 `FromStr` 使用稳定的 snake_case 名称；`Phase::as_str()` 是 ACP `phase` 字段的唯一命名来源。`SubtaskReport`、`SubtaskBudget` 从 `omega-runtime` 根导出，便于 SDK 直接引用。

持久化快照采用“新增字段必须有默认值”的规则。当前 `Record` 的预算、生命周期、子任务、上下文报告、决策表和 `Ticket` 的新增字段都能从旧 JSON/SQLite 快照恢复；缺失字段不会改变已有事件或恢复语义。M16 不重命名已有 serde 字段、不改变 ACP 字段、不引入破坏性重构。

## M17 持久化与恢复硬化

SQLite 快照从 M17 起写入 schema version `2`，仍兼容读取 version `1`；遇到更高的未知版本会返回 `UnsupportedSnapshotVersion`，不会降级覆盖。`Session::recovery_state()` 在恢复入口校验事件历史可重放，并区分空会话、可继续运行、等待审批、需要外部核对和已完成状态。

恢复不会改变既有副作用语义：非幂等 `Executing` 和 `Reconcile` 仍必须进入 `NeedsReconciliation`，已完成运行不会重新调用模型或工具，损坏事件历史会在 `RunHandle::begin` 入口直接拒绝。M17 保持单宿主 SQLite、现有 revision 乐观并发控制和 ACP 协议不变。

## M18 ACP/CLI 协议稳定

新增 `omega-protocol` 共享 crate，集中维护 ACP 协议版本、初始化响应、稳定错误码名称/数字码，以及 CLI 机器模式退出码。ACP 保留既有 `agentInfo`、`agentCapabilities` 和 JSON-RPC 数字错误码，同时在错误 `data.code` 中提供稳定机器名称；协议版本不匹配会返回 `PROTOCOL_VERSION_UNSUPPORTED`。

CLI 新增 `--json` 机器输出模式。`--list-skills --json` 输出单个 JSON 数组，运行事件继续按 JSON 行输出；等待审批和需要外部核对分别使用退出码 `20` 和 `21`。M18 不改变 Runtime 语义、不重写传输层，也不破坏旧 ACP 客户端。

## M19 发布候选与稳定性门禁

运行 `sh scripts/release-check.sh`，以锁定依赖的离线模式依次执行格式检查、Clippy 和工作区测试（含 doctest），失败立即停止。需要 Cargo、rustfmt、Clippy、Python 3、POSIX shell 和已缓存的依赖；测试使用临时目录、本地子进程及 loopback HTTP 夹具，不调用真实模型服务。

M19 增加固定快照、ACP 初始化/错误码、SDK 报告和 CLI 审批/外部核对兼容矩阵。版本仍为 `0.1.0`，门禁通过不等于发布正式版。见[发布准备与兼容边界](docs/release-readiness.md)及[变更记录](CHANGELOG.md)。本地 llama-server 测试显式启用，跨平台、真实供应商和 RC 实际宿主验收仍需单独验证。

## M20 RC 宿主验收与交付预检

`sh scripts/rc-check.sh` 将明确清单中的源码导出到独立目录，用新的 Cargo target 执行 M19 门禁，再构建 release CLI/ACP 和独立 SDK 宿主，复制产物后验收审批、核对、重连、受限写入和无重复工具调用。每个命令阶段有超时、进程组清理和失败传播，输出机器报告、源码清单、日志及产物；详见 [M20 使用与报告边界](docs/rc-acceptance.md)。

本机演练通过不等于公开发布就绪：版本继续保持 `0.1.0`，真实模型、未实测平台/MSRV、许可证和 registry 决策仍需明确。脚本不暂存、不提交、不提升版本或上传产物。

## M21 交付范围冻结与分发包验收

`sh scripts/dist-check.sh --rc /tmp/omega-passed-rc --output /tmp/omega-new-dist` 从全阶段通过的 M20 目录生成源码包与 Darwin arm64 的 CLI/ACP 二进制演练包。验证输入身份与相对路径清单，拒绝危险归档，解包后以全新 target 重新运行门禁、独立 SDK 和迁移二进制宿主测试。只使用该 RC 对应的产品文件，不混入当前工作区内容。

输入必须可信并已审阅；生成包不是签名发行物，许可证和公开分发尚未批准。SDK 通过源码 path crate 消费，不承诺 crates.io 或 MSRV；报告 `publication_ready` 保持 false，详见 [交付策略、使用及失败边界](docs/distribution-acceptance.md)。

## M22 真实宿主验收与封版准备

`sh scripts/live-check.sh --dist /tmp/omega-passed-dist --output /tmp/omega-new-live` 验证 M21 包并生成真实 ACP 客户端交接配置，默认不构建或调用模型，缺少验收条件退出 2。显式添加 `--enable-live --endpoint http://127.0.0.1:18991 --model qwen3 --provider-label 'server/model version'` 才从包内源码构建独立 SDK，并用包内 CLI 验收两种模型协议、审批允许/拒绝和独立进程重开。

仅支持已有本地 loopback 模型，不下载、不调用云模型；真实 ACP 客户端需另行选定并留存人工证据，仓库合成客户端不能替代。技术通过不等于发布就绪，许可证、渠道、干净 Git 基线和版本批准仍独立阻塞。详见 [M22 使用、证据与封版边界](docs/live-acceptance.md)。

## M0 依赖验证

[探针](examples/provider_probe/tests/stream.rs) 使用 `rig-core = 0.47.0` 的 `driver::Model`、OpenAI Chat 解析器和 `MockStreamingClient`。通过 `cargo test -p provider-probe --locked --offline` 复现。仅探针启用 `test-utils`。默认 SDK 依赖树不含 Rig，`jsonschema` 关闭默认的 HTTP 与文件解析功能。

| 本地 SSE 夹具 | 验收结果 |
| --- | --- |
| 两个交错索引 | 顺序、原始调用 ID 和参数均保留。低层接口返回调用数据，无工具执行器参与 |
| 完整响应 | `ToolCalls`、输入 8、输出 4、总计 12、响应 ID 与 `raw.x_vendor` 均保留 |
| 缺少结束帧 | `finish()` 返回错误，禁止派发工具 |
| 消费第一个事件后丢弃流 | 模拟传输释放共享字节缓冲区 |

`raw` 是重建的响应文档，单个附加字段通过测试只说明该夹具可保留。真实网络取消、服务端计费、其他供应商字段及跨协议回填需要单独验证。
