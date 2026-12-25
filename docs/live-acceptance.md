# 真实模型与外部编辑器验收

当前入口覆盖 OpenAI Chat、Anthropic Messages、OpenAI Responses 和 Gemini。每次验收绑定同一份源码与二进制包，四种模型协议和真实 ACP 编辑器分别记录结果。文末 M22 历史记录只适用于当时的两协议版本。本页的归档哈希和发布字段对应当次演练。正式包见[下载和验签](distribution-acceptance.md#verify)，发布状态见[发布清单](release-approval-checklist.md)。

## 准备分发包

从本次待验收源码重跑 M20 和 M21。每个命令都使用新的输出目录。

```sh
sh scripts/rc-check.sh --output /tmp/omega-rc
sh scripts/dist-check.sh --rc /tmp/omega-rc --output /tmp/omega-dist
sh scripts/live-check.sh --dist /tmp/omega-dist --output /tmp/omega-handoff
```

最后一条命令未提供 `--enable-live`，只验证包、解包并生成 ACP 交接配置与证据模板。它不构建、不调用模型，退出码为 `2`。可以同时指定 `--providers` 生成采用真实模型参数的交接配置，交接阶段无需提供密钥。

本轮只使用 Linux x86_64 原生包验收一个架构。Darwin arm64 只保留历史记录，不构成本轮支持声明。Rust、Cargo、Python 版本必须匹配分发包策略。脚本重新核对归档清单、哈希、构建信息和源码身份。独立 SDK 在全新 target 中执行格式检查、测试、Clippy 和 release 构建。CLI 与 ACP 只使用包内二进制。

## 按协议配置模型

将下面的 JSON 保存为可信的 `providers.json`，把示例地址、模型名、服务版本换成本次实测值。配置文件按协议名索引，同一协议只能出现一次。

```json
{
  "chat": {
    "endpoint": "http://127.0.0.1:18991",
    "model": "qwen3",
    "provider_label": "llama.cpp b13418 / Qwen3-0.6B Q8_0"
  },
  "messages": {
    "endpoint": "https://messages.example.org",
    "model": "messages-model",
    "provider_label": "Messages server v1 / snapshot A",
    "key_env": "MESSAGES_API_KEY"
  },
  "responses": {
    "endpoint": "https://responses.example.org/v1",
    "model": "responses-model",
    "provider_label": "Responses server v1 / snapshot B",
    "key_env": "RESPONSES_API_KEY"
  },
  "gemini": {
    "endpoint": "https://gemini.example.org/v1beta",
    "model": "gemini-model",
    "provider_label": "Gemini server v1 / snapshot C",
    "key_env": "GEMINI_API_KEY"
  }
}
```

- HTTP 只接受显式端口的回环地址和根路径或 `/v1`。本地配置省略 `key_env`。HTTPS 必须填写凭据环境变量名，每个变量只能对应一个端点。所有端点都拒绝用户名、密码、查询参数和片段。
- 使用可信的凭据管理方式把 HTTPS 测试密钥注入指定环境变量。不要在 URL、JSON、版本标签、命令行或人工证据中写密钥。构建与门禁会移除配置列出的变量，只有对应协议的 SDK 与 CLI 子进程收到映射后的 `OMEGA_API_KEY`。
- 脚本会清除代理、编译 wrapper 和目标覆盖。它不提供系统级网络隔离。仅使用可信的配置、分发包和服务，避免服务重定向。验收后撤销临时凭据。
- 可以只配置一部分协议。缺项保留为 `unverified`，整体验收保持 `blocked`。只测一个供应商时使用单项配置即可。

确认服务已运行并允许发送合成提示后，执行下列命令。脚本不会下载或启动模型，远程调用可能计费。

```sh
sh scripts/live-check.sh --dist /tmp/omega-dist --output /tmp/omega-live \
  --enable-live --providers /absolute/providers.json
```

兼容旧命令时，Chat 与 Messages 共用同一个端点和模型。HTTPS 使用 `OMEGA_API_KEY`。这组参数不能与 `--providers` 混用。以下命令即使成功跑完两种协议和编辑器验收，仍会因为缺少 Responses 与 Gemini 返回 `2`。

```sh
sh scripts/live-check.sh --dist /tmp/omega-dist --output /tmp/omega-two-protocols \
  --enable-live --endpoint http://127.0.0.1:18991 --model qwen3 \
  --provider-label 'llama.cpp b13418 / Qwen3-0.6B Q8_0'
```

## 自动技术场景

- 每种协议的 SDK 首次运行查询订单工具。最终回答必须包含工具返回的随机追踪码。限制为 4 轮、2 个工具调用，实际要求 2 到 4 次逻辑模型请求、恰好一次成功的工具执行和一次文件记录。
- SDK 将工具续接需要的内容顺序和签名传给模型适配器。第二个进程打开同一 SQLite 会话时，模型请求和新增工具执行必须均为 0，累计工具执行仍为 1。报告核对首次和回放标志，防止把第二次全新运行计为回放。
- 每种协议的 CLI 各执行查询、允许写入、拒绝写入三个 MCP 场景。审批票据必须匹配实际调用，审批前没有副作用。允许后检查 note 文件与追踪码，拒绝后要求错误为 `rejected` 且没有文件写入或工具执行。
- 每个场景由新 CLI 进程重开，核对事件、文件与工具调用次数。CLI 的重开检查仅衡量这些结果，SDK 另行计量模型请求。
- 包内离线门禁继续检查取消、崩溃恢复、审批核对和受限写入。

## 真实 ACP 客户端人工验收

`acp-config.json` 提供包内 `omega-acp` 绝对命令与独立数据库/工作区参数，**不是任何特定编辑器的通用配置格式**。先明确选择客户端名称和版本，再按该客户端的配置方式填入 command/args；不要直接复制未审阅配置到日常工作区。仅在生成的临时工作区启用写入。

脚本取配置文件的第一种协议生成 `--protocol`、端点和模型参数，交接文件的环境变量表为空。使用 HTTPS 时通过编辑器的安全配置单独向 `omega-acp` 提供 `OMEGA_API_KEY`。固定同一编辑器版本，人工观察并保留以下六个场景的脱敏文本证据。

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

共 26 个必需阶段，包含预检、输入、交接、三个工具版本、基线、门禁、五项 SDK 构建检查、四种协议各两项 SDK 运行与一项 CLI 运行，以及独立的 `acp_external`。

报告的 `providers` 保留各协议的端点、模型与操作者提供的版本标签，`missing_protocols` 列出缺项。各协议运行阶段的 `measurements` 记录 SDK 请求与工具执行次数、CLI 三个场景的执行次数和回放结果。

- `technical_status/status: passed` 只表示全部技术阶段通过，包括标为人工声明的 ACP 证据。
- 缺少 live 启用、协议配置或真实 ACP 证据为 `blocked`，未执行阶段 `unverified`，不能计入通过。
- 默认构建/门禁每命令 1800 秒；SDK 进程外层默认 120 秒且内部 90 秒。CLI 每进程默认 120 秒，单协议整轮上限 `9 * live_timeout + 30` 秒。命令外层或 CLI 内层超时为 124、中断为 130，其余命令失败保留退出码；SDK 内部 90 秒预算耗尽会取消运行并作为应用错误退出 1，而非外层超时。CLI 内层超时保留部分 stdout/stderr 和 timeout.json，并传播到阶段 timed_out；失败立即停止后续自动阶段，原子保存报告，清理该命令的进程组。
- 退出 0 为全部技术验收通过；退出 2 为条件不齐；其他非零为失败。SIGKILL/断电无法保证收尾报告；同步解包/文件校验不受命令超时控制。
- `release_status: blocked` 和 `publication_ready: false` 始终保持；不自动选择许可证、分发渠道、支持声明，不提升版本、不提交/tag/签名/上传，不修改历史 M20/M21 报告。

输出根目录限制访问，但数据/日志没有加密。仅使用合成提示、临时工具数据；原始 stdout/stderr、审批票据和 SQLite 都只留本机，不复制到分发包。人工证据需先脱敏，不能上传凭证、个人文件或环境变量。哈希是内容一致性检查，不是发行签名或来源认证。

## 发布判断

模型与编辑器证据只覆盖实测包。许可证、内部或公开渠道、干净 Git checkout、支持平台、工具链声明和版本发布授权需要单独核对。变更源码或分发包后，应在新包上重新验收。

## 1.14.0 本机验收 · Linux x86_64

本轮使用 2026-12-24 导出的 213 个文件，源码身份为 `aba2c73b45af68fa988978a8916f87788db647e54f36819b98059c4d3090186c`。本机使用 Rust/Cargo 1.100.1 和 Python 3.13.16。[RC 演练](rc-acceptance.md)通过 17/17 阶段，[分发演练](distribution-acceptance.md)通过 19/19 阶段。下列归档位于 `target/v14/acceptance/dist/packages/`。

| 实测归档 | 字节数 | SHA-256 |
| --- | ---: | --- |
| `omega-1.14.0-source.tar.gz` | 553318 | `5f314f2adcef4a485796b19a598ff07d7da267cc60feabe116efb0e079c8e5e2` |
| `omega-1.14.0-linux-x86_64.tar.gz` | 43835036 | `05f0535082975408b2544d0da880592a46c1a7e27ff373cdad541c11aad3badc` |

### 模型与协议范围

四种协议共用一份本地 Qwen3-0.6B Q4_K_M 权重，SHA-256 为 `7f4030143c1c477224c5434f8272c662a8b042079a0a584f0a27a1684fe2e1fa`。模型别名为 `qwen3-0.6b-7f403014`，llama.cpp 为 `b12359-b1b770d90d`，启用 Jinja，关闭推理模式，温度为 0，种子为 42。全部请求使用本机回环地址，没有调用云端供应商。

| Omega 协议 | HTTP 请求路径 | 接收端 |
| --- | --- | --- |
| Chat | `/v1/chat/completions` | llama.cpp，端口 19144 |
| Messages | `/v1/messages` | llama.cpp，端口 19144 |
| Responses | `/v1/responses` | llama.cpp，端口 19144 |
| Gemini | `/v1beta/models/qwen3-0.6b-7f403014:streamGenerateContent?alt=sse` | 本地适配器，端口 19145 |

该版本的 llama.cpp 对 Gemini 路径返回 404。适配器将本次用到的文本、工具 schema、调用和结果转为 Chat 请求，再将模型回复转换为单帧 SSE。它只覆盖这一子集。多帧流式行为、云端认证、供应商特有的签名和限流均未验证。

### 正式运行结果

2026-12-24 06:17:54–06:25:24 UTC，第二轮在全新目录运行，退出码为 0。26/26 阶段通过，`missing_protocols` 为空。首轮在 Chat SDK 停止，模型把工具返回的追踪码前缀 `OMEGA-` 复述成了 `OMA-`。保留了这次失败，重跑使用相同归档、权重、端点和校验条件，重新生成随机追踪码。结果只证明该次完整运行通过，模型仍可能抄错追踪码。

| 协议 | SDK 首次请求 / 执行工具 | SDK 重开请求 / 新增执行 | CLI 查询 / 允许 / 拒绝的执行次数 | CLI 回放一致 |
| --- | --- | --- | --- | --- |
| Chat | 2 / 1 | 0 / 0 | 1 / 1 / 0 | 3/3 |
| Messages | 2 / 1 | 0 / 0 | 1 / 1 / 0 | 3/3 |
| Responses | 2 / 1 | 0 / 0 | 1 / 1 / 0 | 3/3 |
| Gemini | 2 / 1 | 0 / 0 | 1 / 1 / 0 | 3/3 |

复查了 16 个 SQLite 会话库、4 份 SDK 调用记录和 12 对 CLI 决策与回放输出。12 个成功调用的随机追踪码都出现在对应的最终回答中。四次允许各生成一个内容匹配的文件，四次拒绝均未执行工具或生成文件。报告的 SDK `tool_calls` 统计累计次数，重开时仍为 1。

Gemini 的 8 组请求按本轮时间窗口选取。逐组比对工具定义、模型生成的调用名和参数、工具结果、模型原始回复、SSE 事件与入库结果，全部一致。SDK 查询的参数是 `{"id":42}`，CLI 三个场景的参数均为空对象。

### 外部 ACP 客户端

2026-12-24 06:05–06:08 UTC，使用无界面的 Neovim 0.12.6 和 [Agentic.nvim 0.0.1](https://github.com/carlos-algms/agentic.nvim/tree/cbc1fc974aca2891fe3e50c37e0f9458de3bef79)，在隔离的 HOME 和临时 Git 工作区通过 Chat 接口操作。Codex 读取编辑器缓冲区，分别选择允许和拒绝，由 Lua 驱动插件按键。证据类型为 `operator-attestation`，观察者为 AI，未获人工签字。两次运行时核对的 `omega-acp` 可执行文件 SHA-256 都是 `b2a9ada2313b312a9ecadbb2051dadf184d1791b3395ec3a22a0acef2d392b62`，与二进制包一致。

| 场景 | 观察结果 |
| --- | --- |
| 初始化 | 协商 ACP 1，agent 为 Omega 1.14.0，支持 `loadSession`。 |
| 新建会话和提问 | 模型返回 `HELLO`。六份记录中的会话 ID 一致。 |
| 允许写入 | 确认差异后按 1，`note.txt` 从不存在变为 5 字节的 `HELLO`。 |
| 拒绝写入 | 确认差异后按 2，工具结果为 `rejected`，没有生成 `denied.txt`。 |
| 工作区边界 | 实际工具参数为工作区外临时同级文件的绝对路径，审批前返回 `expected a workspace-relative path`，未生成文件。 |
| 重连并继续 | 编辑器与 agent 均以新进程重启。加载时数据库摘要未变，保留 18 条历史事件，未请求模型。续聊仅请求模型 1 次，回复 `RESUMED.`，未再次执行工具。原文件的内容、inode 和修改时间不变，拒绝与越界目标仍不存在。 |

另有 Zed 1.30.2 的独立观察。与本轮分发哈希相符的 Zed 会话只覆盖初始化和首次问答。开发版的其他场景单独保留在 `target/v14/acceptance/final/zed-supplement/`，未计入本轮六项。

### R1 同模型对照与 R3 Linux 交付

同一份 Linux x86_64 分发包还完成了六个编码场景的真实同模型对照。Omega 1.14.0 与 Pi 1.10.0 各运行 18 次，每个场景 3 次。两端都是 3/18 通过，成功项均为拒绝写入。其余 15 次各自因内容修复未达到独立校验器要求而失败，全部保留在分母中。完整请求计数、工具日志、耗时、文件哈希和失败记录见 `evidence/1.14.0-linux-x86_64/r1/summary.json`。

R3 仅覆盖 Linux x86_64。四个产品程序通过版本和哈希核对，1.9.0 升级、回退、备份恢复、v1 到 v3 SQLite 迁移、三个锁文件的依赖审计和一次性 RSA 测试签名正反例均通过。Rust/Cargo 1.97.1 的独立工具链检查通过，工作区测试为 237 passed、0 failed。证据见 `evidence/1.14.0-linux-x86_64/delivery/report.json` 和 `toolchain/report.json`。测试签名只验证验收脚本，不能作为发行签名或授权。

本轮没有验收 macOS 或其他架构。R1 结果只适用于记录中的模型、场景、预算和本机条件，不能据此宣称总体优劣。R3 也不改变许可证、发布渠道、MSRV 承诺或 `publication_ready=false` 的状态。

### 证据与复核

仓库根目录的 `evidence/1.14.0-linux-x86_64/` 保存脱敏汇总 `summary.json`、模型配置、Gemini 适配器及核验记录，以及 `acp/evidence.json` 和六份场景证据。`acp/buffers.json` 保留两次审批前和重连后的 Neovim 缓冲区摘录。原始数据库、审批票据和完整收发记录只保存在本机。前两项检查可直接在仓库根目录运行。保留本机原始目录时，还能核对分发包与原始报告，并逐条重验 Gemini 收发记录。

```sh
E=evidence/1.14.0-linux-x86_64
(cd "$E" && sha256sum -c SHA256SUMS)
python3 -B "$E/verify.py"

A=target/v14/acceptance
python3 -B "$E/verify.py" --live "$A/final/live-02/report.json" --packages "$A/dist/packages"
python3 -B "$E/check-wire.py" "$A/final/gemini-wire" --report "$A/final/live-02/report.json" \
  | diff -u "$E/gemini-wire.json" -
```

本机通过报告 `target/v14/acceptance/final/live-02/report.json` 的 SHA-256 为 `87ecdcebfd8cc2f80e13964a69eae2090da765812b1cfa6baa6ac8b2c58160c1`。首轮失败保留在 `target/v14/acceptance/final/live/report.json`。验收完成后已关闭模型服务和适配器。本节和证据目录均于导出后补写，结果仅绑定表中归档。技术验收通过，`release_status` 仍为 `blocked`，`publication_ready` 为 `false`。

## 历史记录 · 0.1.0 Darwin arm64

当时的真实验收窗口为 `2026-12-20T02:28:52Z` 至 `2026-12-20T02:32:55Z`（纽约当地为 12 月 19 日 21:28–21:32）。环境为 Darwin arm64、Rust/Cargo `1.98.1`、Python `3.15.2`；仅使用已有本地缓存模型，未下载或调用云模型。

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

当时尚未选择或观察真实外部 ACP 客户端；`acp-config.json` 与 `acp-evidence-template.json` 已生成在 M22 输出目录，六个客户端场景均不宣称通过。许可证、渠道、干净 Git 基线、最终支持声明及候选/正式版本仍需分别确定。当时源码全部未跟踪，版本保持 `0.1.0`，没有提交、tag 或发布。

本节及发布清单、路线图、实施计划的结果回写发生在上述快照导出后，不属于该源身份；重新发布文档后的快照需重新验收。为纳入审查修复而中止的首轮 `/private/tmp/omega-m22-rc-20261220` 不作为通过证据。
