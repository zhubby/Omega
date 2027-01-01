# Omega 1.9 本地集成与升级指南

工作区把 1.1.1 至 1.9 的里程碑合并为 1.9.0 候选代码。下表按实现目标分组，回归与安装命令适用于当前源码。没有为中间版本分别创建标签或对外发布。

| 里程碑 | 交付能力 | 回归入口 |
|---|---|---|
| 1.1.1 | 取得并发许可后复核授权，兼容旧版工具字面量和未完成配置 | `bash scripts/compat/verify.sh` |
| 1.2 | 采样、输出预算、工具说明、请求统计、停止原因和错误分类 | `cargo test -p omega-rig --test protocols` |
| 1.3 | 持久输入、按优先级交付、只读批量执行、提交后通知 | `cargo test -p omega-runtime --test control` |
| 1.4 | 估算上下文、预留生成空间、摘要复用、溢出重试 | `cargo test -p omega-runtime --test control` |
| 1.5 | CLI、ACP 和终端共用文件读取、修改和检查命令 | `cargo test -p omega-coding -p omega-cli` |
| 1.6 | Responses、Gemini、多服务 MCP、HTTP 和 OAuth 客户端凭据 | `cargo test -p omega-mcp -p omega-rig` |
| 1.7 | 后台运行、恢复、定时等待、信号、子任务结果回传 | `cargo test -p omega-runtime -p omega-jsonl --test control` |
| 1.8 | 按需读取历史、并发会话基准、计时和行为评测 | `cargo run -p omega-cli --bin omega -- evals --trials 3` |
| 1.9 | 交互终端、进程外扩展、会话分支和本机安装回滚 | `cargo test -p omega-cli --test terminal`、`cargo test -p omega-extensions` 和安装测试 |

## 安装与回滚

从已校验的源码目录运行。需要 Unix、Python 3.11 或更新版、支持 2024 edition 的 Rust 和本机构建依赖。首次下载依赖后，安装脚本使用锁文件离线构建。

```sh
cargo fetch --locked
python3 -B scripts/install.py --prefix "$HOME/.local/omega"
export PATH="$HOME/.local/omega/bin:$PATH"
omega --demo --session-dir "$HOME/.local/omega/demo.db"
omega evals --trials 3
```

安装目录须由当前用户独占管理。升级时从新版本源码重跑安装命令。安装器通过 `bin` 符号链接选择活动版本，切换前会校验本地 SHA-256。当前源码只安装 `omega`，直接运行进入终端，编辑器和评测分别使用 `omega acp` 和 `omega evals`。用 `--use 版本号` 切回已安装的版本。相同版本的内容有差异时，请选择另一专用目录。摘要只能发现本地文件变化，来源可信度由操作者验证。此操作不修改系统 PATH、不下载发布包、不更新会话目录。

**升级前停止所有写入进程并备份完整会话目录。** 在副本上运行 `omega --session-dir COPY --session NAME sessions verify`。1.9 继续读取 JSONL v1 至 v3，新增字段有默认值。旧程序无法解释新输入、等待和并行状态，回退时需恢复对应的会话目录备份。会话目录和导出可能包含明文对话、执行结果与文件原文。

## 一次编程会话

直接在项目目录运行 `omega` 即可。交互终端和 `omega --id` 单次命令默认使用当前目录，也可用 `--workspace-root DIR` 指定其他目录。模型可以直接列出、搜索和读取工作区文件。每次创建或修改文件都需要审批。交互终端中用 `/allow` 批准本次操作，或用 `/reject` 拒绝。

使用 `--read-only` 可关闭内置写入工具，`--confirm-reads` 可让读取也逐次审批，`--no-workspace` 可关闭工作区工具和文件引用。旧参数 `--allow-write` 和 `--trust-reads` 仍然有效。ACP 仍需显式指定工作区，默认逐次审批。

```sh
omega tui \
  --model qwen3 --context-window 32768 --max-tokens 4096 \
  --history-window 32 --checks-file "$HOME/.config/omega/checks.json"
```

终端默认根据输入输出选择全屏或行式模式，流式显示结果。`/help` 列出操作。运行时输入 `/steer 先看错误日志`，下一安全边界优先处理。普通输入或 `/follow 补充测试` 在当前任务准备完成时处理。`/withdraw ID` 可撤回未送入模型的输入。使用 `/allow`、`/reject` 决定工具执行，`/cancel` 请求取消，`/status` 查用量，`/compact` 请求在下次推理压缩历史。退出后用相同配置和 `/resume` 重开。核验外部副作用后才能使用 `/reconcile JSON`。

在工作区外创建受信任的检查配置。以下配置允许模型请求执行一个固定命令。

```json
{"checks":[{"name":"test","program":"/usr/bin/make","args":["test"],"timeout_seconds":60}]}
```

命令、参数、超时和目录会进入审批预览。检查程序可以执行工作区代码、写文件和使用网络。环境清理和进程组终止不能隔离不可信仓库。请使用单独的低权限账户或沙箱，并将会话目录、MCP 配置、扩展文件、程序和凭据置于可写工作区外。读取结果会发送给模型。可按行读取 4 MiB 内的文本，单次结果有 64 KiB 上限。多段修改仅作用于一个文件，最多 32 个互不重叠的唯一匹配。递归发现读取嵌套的 .gitignore，显式路径不受忽略规则限制。

## CLI 和 ACP

```sh
omega --session project --id a "检查测试"
omega --session project --id a sessions metrics
omega --session project --id a sessions fork --to review
omega --session project --id b --wait-for continue "继续分析"
omega --session project --id b --signal continue sessions resume
```

待审批和待核对沿用退出码 20、21。等待信号返回 22。恢复时带回原工具和模型参数。分支也可在终端用 `/fork NAME [ID]` 创建，只继承截止指定成功命令的成功对话，跳过失败和取消，生成新的运行 ID。审批、执行票据、未决输入和子任务不继承，磁盘文件保持原样。

CLI、ACP 与终端共用 `--protocol chat|messages|responses|gemini`、`--max-tokens`、`--temperature`、`--max-retries`、`--model-timeout`、`--tool-timeout`、`--skill` 和 `--skills-dir`。默认输出上限 4096，重试默认关闭。仅在 HTTPS 端点读取 OMEGA_API_KEY。Gemini 适配器尚未回传原始思考签名。供应商实际返回的输入、输出和缓存用量与估算分开保存，缺失值记零，缓存用量已包含在输入内。流式输出到达后不会因上下文溢出自动重试。

`--mcp-config FILE` 读取操作者指定的多服务配置。stdio、Streamable HTTP、Bearer 和 OAuth 客户端凭据的示例见仓库 crates/omega-mcp/README.md。令牌过期需重连。ACP 客户端继续传空的 mcpServers 数组，服务由宿主选择。使用 `--legacy-catalog` 恢复旧版 ACP 文件工具配置。旧版 SDK 工具可继续用原有三字段 ToolSpec 构造，附加控制通过 ConfiguredTool 注册。已有 1.1 宿主若直接初始化新增控制字段，需改用构建方法。

ACP 的可选请求包括 `session/steer`、`session/follow_up`、`session/withdraw`、`session/pause`、`session/signal` 和 `session/compact`。都需要活动会话的 sessionId。输入使用 key 和 text，撤回与信号使用 key，暂停使用 key 或绝对 Unix 秒 until。相同 key 与内容重复提交不会重复交付。普通 session/load 沿用既有的中断回放和取消规则。恢复未决外部操作时，先停止 ACP，在授权的工作区根下运行 `omega acp recovery inspect`，保存证据并独立核实结果。外部核对需要提供 --reason。核对不会启动 MCP 或扩展。文件变更仍需比对前后内容。

## 长任务、并发和评测

- SDK 中 Runtime::start 会启动后台驱动。丢弃句柄不会取消活动任务。Runtime::resume 可按会话和命令恢复，start_async 把启动时的同步加载移出异步工作线程。运行进程退出后需要宿主重新打开任务。时间等待在重开后按原绝对时间计算。
- 每次运行最多接收 128 条用户干预，每条至多 64 KiB。steer 在当前工具批次完整结束后交付，follow-up 在本轮正常结束时交付。消费标记和模型答复一起提交，模型调用本身在崩溃后可能重试。输入和原始事件分别存储。
- `Builder::child_feedback(true)` 在子任务结束后把有界结果作为不可信数据送回父任务。每次最多 8 条，每条最多 4096 字节。父任务需要给汇总保留推理轮次。子任务没有额外权限。
- `--trust-reads --parallel-reads 4` 仅跳过内置本地只读工具的单次审批。整个批次需要独立、只读、可重放且无需审批。并行结果按声明顺序提交，混合写入批次保持串行。调度限制为 1 至 64。
- `--context-window` 按序列化后每三字节约一个 token 加消息开销估算，计入工具结构和输出预留。保留当前输入和最后一个完整工具批次。摘录只保留部分历史文本和结果状态，依据被压缩内容的摘要复用。最小请求超限会明确失败。供应商明确报告溢出且尚无流式内容时，允许缩小历史重试一次。
- `--history-window N` 只选择最近 N 条历史命令和当前命令。旧命令仍可回放。JSONL 写连接打开后首次加载全量校验，后续在写入事务和版本一致时按窗口读取。默认使用完整历史。单次 CLI 进程通常仍需首次扫描。
- `cargo run --release -p omega-jsonl --example long_session` 使用 16 条命令窗口和 8000 字符预算。`mixed_sessions` 测量一个长会话和 400 个短会话的启动及完成 p95。两者都用模拟模型。
- `omega evals` 在新临时目录用固定脚本复现失败、两处修改、复查，并独立检查最终内容与目录范围。默认结果衡量宿主链路。用 `--live --endpoint URL --model NAME` 才会调用实际模型，可能产生费用。用相同模型、仓库、权限、轮次和预算进行比较。不要把离线通过率当作模型能力分数。
