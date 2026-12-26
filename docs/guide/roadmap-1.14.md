# Omega 1.14 本地集成、验收与复核指南

## 使用范围

1.9.1 至 1.14 的能力在 1.14.0 中交付，未分别创建公开版本或标签。下文命令面向当前源码。直接运行 `omega` 进入交互终端，也可显式运行 `omega tui`。在已发布的 [1.14.0 安装包](../distribution-acceptance.md#verify)中，终端、编辑器和评测仍使用 `omega-tui`、`omega-acp` 和 `omega-evals` 三个独立命令。

通用门禁如下。依赖已经缓存时，所有 Cargo 命令加 `--offline --locked`。

```sh
sh scripts/release-check.sh
bash scripts/compat/verify.sh
python3 -B -m unittest discover -s scripts/tests -q
cargo run --locked --offline -p omega-cli --bin omega -- evals --suite --trials 3
```

本页中的 `cargo test -p ...` 是组件定向入口。完整 RC、分发包和真实模型入口分别见 [`docs/rc-acceptance.md`](../rc-acceptance.md)、[`docs/distribution-acceptance.md`](../distribution-acceptance.md) 和 [`docs/live-acceptance.md`](../live-acceptance.md)。模型登录和凭据生命周期见 [`model-login.md`](model-login.md)。

## 1.9.1 至 1.14 能力

| 版本 | 交付内容 | 主要入口 |
| --- | --- | --- |
| 1.9.1 | 八个编码场景、独立校验器、Omega/Pi 受限对照 | `cargo test -p omega-evals`、`python3 -B scripts/compare.py --omega target/debug/omega --trials 3` |
| 1.10 | 项目规则和技能授权、忽略规则、搜索和大文件修改、类型化检查 | `cargo test -p omega-host -p omega-coding --tests` |
| 1.11 | 有序文本/图片块、模型目录、凭据隔离、四协议续接和会话内切换 | `cargo test -p omega-rig --test content -p omega-host --test settings` |
| 1.12 | 结构化压缩、会话树和分支、全屏终端、队列编辑、审批预览 | `cargo test -p omega-runtime -p omega-sqlite --test control`、`cargo test -p omega-cli --test terminal` |
| 1.13 | MCP 可选服务、重连、资源和模板、按需工具搜索、扩展协议 2、离线扩展包 | `cargo test -p omega-mcp --test config --test http -p omega-extensions --test process`、`python3 -B scripts/tests/test_extension_packages.py -q` |
| 1.14 | 四协议真实验收编排、安装升级回退、包完整性、ACP 和 RC 门禁 | `python3 -B -m unittest discover -s scripts/tests -p 'test_live*.py' -q`、`python3 -B scripts/upgrade_check.py --old OLD --new NEW --output /tmp/omega-upgrade` |

## E 评测与交付清单

### E1 场景集和独立校验

`omega evals` 将任务描述、临时仓库、固定执行器和独立校验器分开。八个场景覆盖单文件、跨文件、大文件、项目规则、指定测试、拒绝写入、中断恢复和长上下文。校验器读取实际文件、事件和工具结果，忽略助手自称的成功。每个场景都有错误结果反例。

```sh
cargo test --offline --locked -p omega-evals
cargo build --offline --locked -p omega-cli --bin omega
./target/debug/omega evals --suite --trials 3
./target/debug/omega evals --fixtures > /tmp/omega-fixtures.json
```

### E2 同条件对照

`compare.py` 为两端建立全新临时目录，固定快照、提示、MCP 工具、权限、轮次、输出预算和超时。脚本模型只验证适配器和报告。真实模型必须是操作者授权的本地 OpenAI Chat 兼容服务。

```sh
python3 -B scripts/compare.py --omega target/debug/omega \
  --trials 3 > /tmp/omega-paired.json
# 真实本地服务
python3 -B scripts/compare.py --omega target/debug/omega \
  --live --port "$MODEL_PORT" \
  --model "$MODEL_ID" --trials 3 > /tmp/omega-paired-live.json
```

报告中的 `recovery` 和 `long-context` 属于宿主特有的非配对项。离线通过只能说明夹具可复现，不能说明任务成功率、费用或速度领先。

### E3 安装、升级和打包

`install.py` 只安装 `omega`。验收脚本对同一个文件分别运行 CLI、`omega acp`、`omega tui` 和 `omega evals` 检查。先完成 RC，再验证分发包、升级、回滚、数据库备份恢复和签名方案。当前只验收 Linux x86_64。

```sh
sh scripts/rc-check.sh --output /tmp/omega-rc-1.14
sh scripts/dist-check.sh --rc /tmp/omega-rc-1.14 --output /tmp/omega-dist-1.14
python3 -B scripts/upgrade_check.py --old /path/to/old --new /path/to/new --output /tmp/omega-upgrade
python3 -B scripts/integrity.py /tmp/omega-dist-1.14/packages
python3 -B scripts/release_sign.py verify /tmp/omega-dist-1.14/packages \
  --public-key /secure/omega-release-public.pem \
  --signature /tmp/omega-dist-1.14/omega-1.14.0-linux-x86_64.release.sig.json
```

正式签名由 `scripts/release_sign.py` 生成 `omega-release-signature-v2` 信封，使用 RSA-PSS-SHA256 和 3072 位 RSA 密钥。私钥必须在仓库外由发布操作者管理，公钥通过独立可信渠道提供。测试签名不能替代生产签名。[正式资产的下载和验签步骤](../distribution-acceptance.md#verify)列出了发布公钥指纹和校验命令。

## C 编程安全和工程链路

### C1 项目规则和技能

项目资源只有在 `--trust-project` 下发现，技能正文须由宿主按名称加载。父子目录规则、同名技能和未信任项目由 `omega-host` 测试。

```sh
cargo test --offline --locked -p omega-host --test settings
cargo test --offline --locked -p omega-runtime --test skills
```

验收要确认请求中出现的规则来源可见，未授权项目资源不进入模型上下文，工具权限只会收窄。

### C2 搜索和大文件

路径必须位于工作区，搜索支持分页、正则和忽略规则，大文件修改需要显式能力和审批前后复核。测试包括 256 KiB 中文文件、首尾分页、冲突、越界和只读目录。

```sh
cargo test --offline --locked -p omega-coding --test checks --test workflow
```

### C3 类型化检查

检查配置使用宿主拥有的绝对程序、固定参数、工作目录和超时。未声明参数不得启动进程，超时保留核对票据。

```sh
cargo test --offline --locked -p omega-coding --test checks typed_checks_require_declared_parameters
```

### C4 跨文件恢复

跨文件工作流要求先复现失败，再按顺序批准两处修改，重跑指定检查。拒绝第二处修改必须保持部分完成状态，第一次写入后断线恢复不得重复写入。

```sh
cargo test --offline --locked -p omega-coding --test workflow
cargo test --offline --locked -p omega-sqlite --test coding_recovery
```

## M 模型内容、凭据和图片

### M1 有序内容块

文本、图片、调用、调用结果和供应商续接数据以有序内容块持久化。交错文本、两次调用、截断参数和旧库重开需要保持顺序，半截调用不能派发。

```sh
cargo test --offline --locked -p omega-rig --test content
cargo test --offline --locked -p omega-runtime --test public_contract
```

### M2 模型目录与凭据隔离

模型目录固定协议、端点、视觉能力、上下文窗口、输出上限和凭据来源。两个模拟端点必须互不发送凭据，数据库和日志不能出现凭据值。原始命令行配置继续可用。

```sh
cargo test --offline --locked -p omega-host --test settings
cargo test --offline --locked -p omega-rig --test protocols
```

### M3 图片输入和工具续接

图片路径必须是工作区内的常规文件，类型和大小在请求前校验。文本模型收到图片时应明确拒绝，Gemini 等协议要保留供应商要求的续接签名，切换端点不能跨端转发历史签名。

```sh
cargo test --offline --locked -p omega-host --test settings attachments_require_an_in_workspace_regular_image
cargo test --offline --locked -p omega-rig --test content
```

### M4 会话内切换

`/model` 和 ACP 模型选择共用目录。待审批或待核对期间禁止切换，切换供应商不重复执行旧工具调用。登录、刷新和注销由 [`model-login.md`](model-login.md) 说明。

```sh
cargo test --offline --locked -p omega-host --test settings
cargo test --offline --locked -p omega-cli --test stdio --test protocol_contract
```

## S 长会话和终端

### S1 结构化压缩

上下文预算保留目标、约束、已改文件、失败测试、下一步和压缩事件范围。连续压缩三次并重启后事实可恢复，工具批次完整，溢出重试最多一次。

```sh
cargo test --offline --locked -p omega-runtime --test control
cargo test --offline --locked -p omega-sqlite --test control
```

### S2 会话树和分支

分支记录父节点、来源命令和摘要。`/tree`、`/switch`、`/clone`、`/fork` 和 CLI `sessions tree|clone|fork` 只继承已完成的成功历史，不复制审批票据、待决输入或磁盘回滚。

```sh
cargo test --offline --locked -p omega-sqlite --test control
cargo test --offline --locked -p omega-cli --test workflow
```

### S3 终端编辑器

`omega tui` 分离编辑器、事件消费和渲染，提供全屏与行式模式、多行粘贴、中文 grapheme 编辑、历史搜索、路径补全、`@文件` 和工具输出折叠。全屏测试使用真实伪终端验证缩放、长行和取消。

```sh
cargo test --offline --locked -p omega-cli --test terminal
python3 -B apps/cli/tests/pty.py "$PWD/target/debug/omega"
```

### S4 交互控制

终端支持会话树、模型选择、图片路径与剪贴板、上下文用量、审批变更预览、纠偏、撤回、取消和可编辑输入队列。每条输入至多交付一次，预览绑定票据，恢复后无重复写入。

```sh
cargo test --offline --locked -p omega-cli --test terminal
cargo test --offline --locked -p omega-cli --test stdio --test protocol_contract
```

## I MCP 与扩展

### I1 MCP 连接管理

MCP 配置区分必需与可选服务，按 stdio 或 Streamable HTTP 建立连接并复核工具目录。Bearer、OAuth、令牌文件和重连均绑定端点配置，已派发但结果未知的写调用转入核对。

```sh
cargo test --offline --locked -p omega-mcp --test config --test http
```

### I2 资源和工具搜索

延迟工具只通过搜索入口暴露，100 个模拟工具在命中前不可见。资源列表、模板列表和分页读取严格检查允许的 URI、光标和返回大小。

```sh
cargo test --offline --locked -p omega-mcp --test config --test http
```

### I3 扩展协议演进

扩展协议 1 保持兼容，协议 2 支持版本协商、状态、命令、Alt 快捷键和工具筛选。模板输出始终是普通提示，不能被解释成宿主命令，扩展崩溃后宿主应继续操作。

```sh
cargo test --offline --locked -p omega-extensions --test process
cargo test --offline --locked -p omega-cli --test terminal
```

### I4 扩展包安装和回退

本地目录和固定 Git 提交由 `extension_packages.py` 管理。安装锁定来源、版本、摘要和权限声明，升级、禁用、移除、回退和离线恢复都保留旧版本，校验失败不替换当前选择。

```sh
python3 -B -m unittest discover -s scripts/tests -p 'test_extension_packages.py' -q
python3 -B scripts/extension_packages.py --prefix "$HOME/.local/share/omega/extensions" list
```

## R 真实证据和发布状态

### R1 同模型实测

2026-12-24 在 Linux x86_64 使用 1.14.0 分发包完成 R1。Chat 接口连接本地 llama.cpp，模型为 Qwen3-0.6B Q4_K_M，温度 0、种子 42。六个可比场景各运行 3 次，Omega 与 Pi 各完成 18 次真实推理。两端都是 3/18 通过，其中拒绝写入场景各 3/3，通过结果和失败分母均已保留。其余内容修复场景均因模型未达到独立校验器要求而失败。完整分母、请求数、耗时、工具记录和失败明细见 `evidence/1.14.0-linux-x86_64/r1/summary.json`。该结果只适用于本模型、任务集和预算，不能推断总体领先。

### R2 真实模型和编辑器

2026-12-24 在 Linux x86_64 完成 [1.14.0 本机技术验收](../live-acceptance.md)，26/26 阶段通过。Chat、Messages、Responses 直连 llama.cpp，Gemini 经本机适配器访问同一份 Qwen3-0.6B 权重。四种协议的 SDK 重开均无新请求或新工具执行，CLI 共 12 个场景的回放一致。Neovim 0.12.6 与固定版本的 Agentic.nvim 完成六项 ACP 交互，由 Codex 观察并操作，未获人工签字。脱敏记录在仓库根目录 `evidence/1.14.0-linux-x86_64/`。云端供应商行为仍未验证。

复验时先按验收说明生成交接配置，使用本轮的归档和客户端生成证据。

```sh
python3 -B -m unittest discover -s scripts/tests -p 'test_live*.py' -q
sh scripts/live-check.sh --dist /tmp/omega-dist-1.14 --output /tmp/omega-live \
  --enable-live --providers /absolute/providers.json \
  --acp-evidence /absolute/evidence.json --live-timeout 180
```

### R3 交付支持矩阵

2026-12-24 在 Linux x86_64 完成 R3 单架构验收。使用同一 1.14.0 分发包和隔离 HOME，完成四个程序的版本与哈希核对、1.9.0 升级、回退、备份恢复、v1 到 v3 SQLite 迁移、三个 Cargo.lock 的依赖审计，以及一次性 RSA 测试签名的正反例。Rust/Cargo 1.97.1 的独立工具链检查也通过，工作区测试为 237 passed、0 failed。证据见 `evidence/1.14.0-linux-x86_64/delivery/report.json` 和 `toolchain/report.json`。这次演练只覆盖 Linux x86_64 和测试签名。生产签名和下载复核另见[发布清单](../release-approval-checklist.md)。

## 复核限制

文档中的“已实现”表示代码和离线测试具备入口。“已验收”必须以当前输出目录中的机器报告、日志、校验清单和产物摘要为准。Linux/macOS 之外的平台、最低 Rust 版本、许可证、公共渠道、真实云模型和外部编辑器不因本页命令而自动通过。
