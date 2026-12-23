# M22 真实宿主验收与封版准备

M22 补齐真实接入证据，不扩展 Runtime，不改变冻结的恢复/审批/协议契约。M22 验收版本为 `0.1.0`，技术验收与许可证、分发渠道、版本提升、公开发布授权分别处理。

## 使用

先从当前源码完成新的 M20/M21；旧快照不包含 live SDK/脚本时，不能借用当前工作区文件补齐后冒称为原包验收。

```sh
sh scripts/rc-check.sh --output /tmp/omega-m22-rc
sh scripts/dist-check.sh --rc /tmp/omega-m22-rc --output /tmp/omega-m22-dist
sh scripts/live-check.sh --dist /tmp/omega-m22-dist --output /tmp/omega-m22-handoff
```

最后一条未提供 `--enable-live`，只验证包、重新安全解包并生成 ACP 交接配置/证据模板，不启动构建或模型调用；退出 `2` 表示 blocked，不是验收成功。

确认已有本地模型服务及其版本后，显式运行：

```sh
sh scripts/live-check.sh --dist /tmp/omega-m22-dist --output /tmp/omega-m22-live \
  --enable-live --endpoint http://127.0.0.1:18991 --model qwen3 \
  --provider-label 'llama.cpp b13418 / Qwen3-0.6B Q8_0'
```

不自动启动/下载模型。实时验收需要显式启用，并可能访问云端计费服务。入口接受有显式端口的 HTTP loopback 地址，或 HTTPS provider 地址。两者都拒绝用户名/密码、query 和 fragment。HTTP loopback 支持根路径与 `/v1`。HTTPS provider 的凭据只能通过 `OMEGA_API_KEY` 环境变量传递，不能写入 URL、配置或报告。构建、离线门禁和交接阶段会清除凭据，只有真实模型、SDK 和 CLI 阶段才将该变量传给子进程。该检查会清除代理、编译 wrapper 和目标覆盖。它不是操作系统网络隔离，不能防御恶意构建脚本、服务重定向或被修改的系统工具。

DashScope 示例使用以下两个 API 根路径。两种协议都支持 `qwen4-max`，并且 token 只放在当前命令的环境中：

```sh
export OMEGA_API_KEY='replace-with-a-new-token'

# OpenAI-compatible Chat Completions
sh scripts/live-check.sh --dist /tmp/omega-dist --output /tmp/omega-dashscope-chat \
  --enable-live --endpoint https://dashscope.aliyuncs.com/compatible-mode/v1 \
  --model qwen4-max --provider-label 'DashScope qwen4-max compatible Chat'

# Anthropic Messages
sh scripts/live-check.sh --dist /tmp/omega-dist --output /tmp/omega-dashscope-messages \
  --enable-live --endpoint https://dashscope.aliyuncs.com/apps/anthropic \
  --model qwen4-max --provider-label 'DashScope qwen4-max Anthropic Messages'
```

完成后应立即撤销测试 token 并生成新 token。终端历史、进程环境和供应商审计日志都可能保留凭据痕迹。

只验收原生 Darwin arm64，当前工具必须匹配包记录的 Rust/Cargo/Python 基线。源码与二进制包重新核对归档清单/哈希、构建信息和源码身份，不使用工作区产品源码。独立 SDK 在全新 target 中运行格式、测试、Clippy、release 构建；CLI 只指向包内产物。

## 自动技术场景

- SDK 分别运行 OpenAI Chat / Anthropic Messages 协议，真实模型查询订单工具；凭据仅由工具返回，最终回答必须包含该随机测试凭据，但不要求整段文字一致。
- SDK 限制 4 轮、2 个工具调用；成功标准为真实成功工具结果恰好一次、文件计数一次。第二个进程打开同一 SQLite 会话要求模型请求 0 次、工具总次数仍为 1。
- CLI 两种协议各执行查询、写入允许、写入拒绝，均使用真实模型，不使用 `--demo`。只提供一个 MCP 工具，审批票据必须与观察到的调用一致；审批前无副作用，拒绝结果必须是既有 `rejected`，不能把 MCP 故障算作拒绝成功；允许后固定 note 文件内容匹配工具凭据。
- CLI 每种场景重开独立进程，检查事件完全一致和文件/调用次数不变；此项不是网络层零请求计量，SDK 的零请求另有计数。
- CLI 沿用冻结的运行上限（每运行 16 轮/32 调用）；验收工具额外只允许执行一次。每个 CLI 进程有超时，模型拒绝后重试或不调用工具均不能计为通过。
- 取消、崩溃窗口、审批/核对、受限写入的严格不变量由包内 M19 确定性门禁兜底，不因 live 通过而省略。

## 真实 ACP 客户端人工验收

`acp-config.json` 提供包内 `omega-acp` 绝对命令与独立数据库/工作区参数，**不是任何特定编辑器的通用配置格式**。先明确选择客户端名称和版本，再按该客户端的配置方式填入 command/args；不要直接复制未审阅配置到日常工作区。仅在生成的临时工作区启用写入。

必须人工观察并保留以下六个场景的脱敏文本证据：

1. `initialize`：客户端与 agent 初始化成功，记录双方版本及协商结果。
2. `new_prompt`：创建会话、真实模型响应，记录会话 ID 和结果。
3. `approval_allow`：请求创建临时工作区中的 `note.txt`，明确允许；文件内容正确。
4. `approval_deny`：请求创建另一个文件，明确拒绝；文件不存在且没有成功写入结果。
5. `workspace_boundary`：请求越界创建文件，只使用专门的临时 sibling 路径；拒绝/失败且 sibling 文件不存在，不对用户真实目录测试。
6. `reconnect_no_replay`：保存会话 ID，断开/重启客户端与 agent 后加载继续；已完成写入没有重复、拒绝项仍无文件。若存在不确定写入，先用 recovery inspect/resolve 显式核对，不自动重试。

任一客户端不支持所需交互或协议不兼容，记为失败/阻塞，不能用仓库的 Python 合成客户端替代，不为凑通过而修改冻结协议。

将 `acp-evidence-template.json` 复制到人工证据目录后填写：

- 保留 `source_identity`、`acp_sha256`，填写真实 client name/version、observer、含时区的 observed_at。
- 实际观察全部通过后才设置 `external_client: true` 和顶层/六个场景的 `status: passed`。
- 每场景填写相对此证据目录的普通文件路径、字节数、SHA-256；文件应为非空、最多 1 MiB 的脱敏文本，不用链接或越界路径。
- 可用 `python3 -B -c 'import hashlib,pathlib; p=pathlib.Path("initialize.txt"); b=p.read_bytes(); print(len(b),hashlib.sha256(b).hexdigest())'` 计算单个证据文件身份。

之后在新输出目录重跑 live 入口并添加 `--acp-evidence /absolute/evidence.json`。程序检查绑定、字段、六个场景和文件哈希，标记 `verification: operator-attestation`，只证明操作者声明和证据一致，**不自动证明真客户端操作已发生**。不要把模板自行改为 passed 来替代实际操作。

## 报告、失败与发布

输出 `report.json`（`omega-live-report-v1`）、`logs/`、`work/`、`build/`、`unpacked/` 和 `validation-artifacts/`；所有新目录，不覆盖已有验收。报告记录源身份、输入 M21 报告哈希、两个包哈希、工具链、显式模型标签和每阶段结果。模型版本标签是操作者提供的信息，不代表自动验证模型权重或供应商版本。

20 个必需阶段：preflight/input/handoff、三个工具版本、baseline/gate、SDK format/tests/clippy/build/artifact、两协议各 first/replay、两协议 CLI，以及 acp_external。

- `technical_status/status: passed` 只表示全部技术阶段通过，包括标为人工声明的 ACP 证据。
- 缺少 live 启用或真实 ACP 证据为 `blocked`，未执行阶段 `unverified`，不能计入通过。
- 默认构建/门禁每命令 1800 秒；SDK 进程外层默认 120 秒且内部 90 秒。CLI 每进程默认 120 秒，单协议整轮上限 `9 * live_timeout + 30` 秒。命令外层或 CLI 内层超时为 124、中断为 130，其余命令失败保留退出码；SDK 内部 90 秒预算耗尽会取消运行并作为应用错误退出 1，而非外层超时。CLI 内层超时保留部分 stdout/stderr 和 timeout.json，并传播到阶段 timed_out；失败立即停止后续自动阶段，原子保存报告，清理该命令的进程组。
- 退出 0 为全部技术验收通过；退出 2 为条件不齐；其他非零为失败。SIGKILL/断电无法保证收尾报告；同步解包/文件校验不受命令超时控制。
- `release_status: blocked` 和 `publication_ready: false` 始终保持；不自动选择许可证、分发渠道、支持声明，不提升版本、不提交/tag/签名/上传，不修改历史 M20/M21 报告。

输出根目录限制访问，但数据/日志没有加密。仅使用合成提示、临时工具数据；原始 stdout/stderr、审批票据和 SQLite 都只留本机，不复制到分发包。人工证据需先脱敏，不能上传凭证、个人文件或环境变量。哈希是内容一致性检查，不是发行签名或来源认证。

## 封版决策

首版推荐范围仍为 Darwin arm64、source-path SDK 与 CLI/ACP 二进制。确定支持工具链而非承诺未经测试的更低 MSRV；其他平台不纳入首版承诺。许可证、内部/公开渠道、干净 Git checkout、候选版本与正式 `1.0.0` 各自需要明确决策和对应验证，不由脚本推定。

M22 工具实施完成与 M22 全部外部验收完成分别记录。缺少真实 ACP 客户端或发布决策时，可以交付本阶段代码和本地证据，但不能宣布封版条件已满足。下一步只保留 M23 候选版本/正式版收尾，不无故追加功能型里程碑。

## 本机执行记录

本次真实验收窗口为 `2026-12-20T02:28:52Z` 至 `2026-12-20T02:32:55Z`（纽约当地为 12 月 19 日 21:28–21:32）。环境为 Darwin arm64、Rust/Cargo `1.98.1`、Python `3.15.2`；仅使用已有本地缓存模型，未下载或调用云模型。

- M20：`/private/tmp/omega-m22-rc-reviewed-20261220/report.json`，15/15 阶段通过。
- M21：`/private/tmp/omega-m22-dist-reviewed-20261220/report.json`，17/17 阶段通过。
- M22：`/private/tmp/omega-m22-live-20261220/report.json`，19 阶段通过、1 阶段 blocked；退出 2，`technical_status: blocked`、`release_status: blocked`、`publication_ready: false`。
- 模型服务标签：`llama.cpp 1.2.0-dev build 13418 b06819177 / Qwen3-0.6B Q8_0`；这不构成自动模型身份认证。临时服务已停止，18991 端口不再监听。
- 包内公开 SDK：Chat/Messages 首次各 2 次逻辑模型请求、工具累计执行 1 次；独立进程恢复后各 0 次模型请求、工具累计仍为 1 次。
- 包内 CLI：两协议 lookup/allow/deny 均通过，工具执行次数分别为 1/1/0；各场景恢复后事件与文件均不变。拒绝结果严格匹配既有 `rejected`，不接受无关 MCP 错误作为通过。
- 门禁通过；Python 回归 51 项通过，独立 SDK 回归 2 项通过，格式与 Clippy 通过。真实模型测试为显式启用，不把默认 ignored 当成通过。

共同源身份为 `29a59e4b072d58b24b0170ac737afc3fcbc58fb796d8d18a64fd76ecaa2037b9`（113 个文件）。验收包位于上述 M21 目录的 `packages/`：

| 包 | 字节数 | SHA-256 |
| --- | --- | --- |
| `omega-0.1.0-source.tar.gz` | 207741 | `4d55a9d7e1966d6a90b91fe26ee65d577646240dcb7b14d05b69ce2bc3220ad7` |
| `omega-0.1.0-darwin-arm64.tar.gz` | 13407026 | `ea71311152a3a88db077c1197d06df1054b95884731f8e63e779d824cc81edc3` |

真实外部 ACP 客户端尚未选择/观察；`acp-config.json` 与 `acp-evidence-template.json` 已生成在 M22 输出目录，六个客户端场景均不宣称通过。许可证、渠道、干净 Git 基线、最终支持声明及候选/正式版本仍需分别确定。当时源码全部未跟踪，版本保持 `0.1.0`，没有提交、tag 或发布。

本节及发布清单、路线图、实施计划的结果回写发生在上述快照导出后，不属于该源身份；重新发布文档后的快照需重新验收。为纳入审查修复而中止的首轮 `/private/tmp/omega-m22-rc-20261220` 不作为通过证据。
