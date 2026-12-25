# Omega 1.14.0 分发包与升级验收

## 当前范围

当前策略文件 `scripts/release-policy.json` 的产品版本是 `1.14.0`。本轮只验收 Linux x86_64 一个架构。交付对象是源码包和四个产品程序组成的二进制包。SDK 仍通过源码 path crate 消费。本版采用 Apache-2.0 许可证，Linux x86_64 的最低 Rust/Cargo 版本为 1.97.1。源码和二进制包通过 [GitHub Release](https://github.com/zhubby/Omega/releases/tag/v1.14.0) 分发。

<a id="verify"></a>

## 下载和验签

[Omega 1.14.0 的发布页](https://github.com/zhubby/Omega/releases/tag/v1.14.0)提供两个归档、一份签名信封、公钥和校验和。签名覆盖下面命令中具名的两个归档。GitHub 自动生成的源码压缩包不在签名范围内。

先从独立可信渠道确认公钥的 SHA-256 指纹。这里使用 DER 编码的 SubjectPublicKeyInfo 计算指纹。请在可信的 `v1.14.0` 仓库检出目录中执行以下命令，使用本地的验签脚本。需要 Bash、curl、sha256sum、OpenSSL 和 Python 3。

```bash
(
  set -euo pipefail
  verifier="$PWD/scripts/release_sign.py"
  work=$(mktemp -d)
  cd "$work"
  base=https://github.com/zhubby/Omega/releases/download/v1.14.0
  for file in omega-1.14.0-source.tar.gz omega-1.14.0-linux-x86_64.tar.gz \
              omega-1.14.0-public.pem omega-1.14.0-linux-x86_64.release.sig.json SHA256SUMS
  do
    curl --fail --location --output "$file" "$base/$file"
  done
  sha256sum --check --strict SHA256SUMS
  expected=17cf675a88337a52508b4474b63a06ede4eb9c0c28a3cc9224b5a99eaaff26b4
  openssl pkey -pubin -in omega-1.14.0-public.pem -outform DER -out public.der
  printf '%s  public.der\n' "$expected" | sha256sum --check --strict
  mkdir packages
  mv omega-1.14.0-source.tar.gz omega-1.14.0-linux-x86_64.tar.gz packages/
  python3 -B "$verifier" verify packages \
    --public-key omega-1.14.0-public.pem \
    --signature omega-1.14.0-linux-x86_64.release.sig.json
  mkdir omega
  tar -xzf packages/omega-1.14.0-linux-x86_64.tar.gz -C omega
  printf 'Verified Omega in %s/omega\n' "$work"
)
```

验签目录 `packages/` 只能包含这两个归档。任何一步失败都应停止安装。验证成功后，在输出的 `omega` 目录中运行 `./bin/omega --help` 或 `./bin/omega-tui --demo`。升级前停止写入进程并备份完整数据库，回退时使用对应版本的数据库备份。

## 生成待签名的正式包

先完成下文的 RC 和分发演练。将对应版本的第三方声明保存为仓库根目录的 `THIRD-PARTY-NOTICES.txt`，再运行以下命令。

```sh
python3 -B scripts/release_package.py --rc /tmp/omega-1.14-rc \
  --distribution /tmp/omega-1.14-dist --output /tmp/omega-1.14-release
```

脚本会检查 RC 和分发包的来源，逐一比对四个程序，核对允许变化的文档与发布脚本，然后解包复验。二进制归档包含 `LICENSE` 和 `THIRD-PARTY-NOTICES.txt`。签名时使用新目录下的 `packages/`。请保留原始演练报告，便于复核。

## 本地分发演练

先获得完整通过的 1.14.0 RC 目录，再运行：

```sh
sh scripts/rc-check.sh --output /tmp/omega-1.14-rc
sh scripts/dist-check.sh --rc /tmp/omega-1.14-rc \
  --output /tmp/omega-1.14-dist --timeout 1800
```

两个 output 都必须是不存在的新目录。输入必须是操作者审阅过的 RC 目录。脚本重新核对报告、源码清单、SHA-256、产品版本、平台和工具基线，在全新 target 中运行离线锁定门禁。

## 阶段和包内容

`scripts/dist_check.py` 当前定义 19 个阶段。阶段为 `preflight`、`cargo_version`、`rustc_version`、`python_version`、`policy`、`baseline`、`input`、`packages`、`unpack`、`gate`、`sdk_format`、`sdk_build`、`sdk_artifact`、`sdk_first`、`sdk_replay`、`cli`、`acp`、`tui` 和 `evals`。

演练生成两个 tar.gz。源码包保留 RC 清单中的源码和说明，二进制包包含 `bin/omega`、`bin/omega-acp`、`bin/omega-tui` 和 `bin/omega-evals`。每个包都有 `BUILD-INFO.json`、`GUIDE.md` 和 `BUNDLE-MANIFEST.json`，记录相对路径、字节数、SHA-256、执行位、源码身份、目标平台和工具信息。包内不携带 RC 路径、原始日志、数据库或环境变量。

解包逻辑拒绝绝对路径、越界路径、隐藏敏感路径、重复或额外成员、链接、目录、特殊文件、超限内容和执行位不匹配。验证全部成员后才创建新解包目录，不覆盖已有内容。解包源码重新运行 1.14.0 门禁，SDK 在新 target 中构建，四个产品分别执行帮助或最小运行检查。

## 安装、升级、回退和签名

本地安装器由 `scripts/install.py` 管理四个产品的同版本目录和 `bin` 链接。安装前校验每个可执行文件的 SHA-256。新版本写入临时目录后原子切换，内容冲突或校验失败保留当前版本。`scripts/upgrade_check.py` 在独立临时目录验证升级、SQLite 备份恢复、回退和错误安装不会改变活动版本。

```sh
python3 -B scripts/install.py --prefix "$HOME/.local/share/omega"
python3 -B scripts/install.py --prefix "$HOME/.local/share/omega" --use 1.14.0
python3 -B scripts/upgrade_check.py --old /path/to/old --new /path/to/new --output /tmp/omega-upgrade
python3 -B scripts/integrity.py /tmp/omega-1.14-dist/packages
python3 -B scripts/release_sign.py keygen \
  --private-key /secure/omega-release-key.pem \
  --public-key /secure/omega-release-public.pem
python3 -B scripts/release_sign.py sign /tmp/omega-1.14-release/packages \
  --private-key /secure/omega-release-key.pem \
  --public-key /secure/omega-release-public.pem \
  --output /tmp/omega-1.14-release/omega-1.14.0-linux-x86_64.release.sig.json
python3 -B scripts/release_sign.py verify /tmp/omega-1.14-release/packages \
  --public-key /secure/omega-release-public.pem \
  --signature /tmp/omega-1.14-release/omega-1.14.0-linux-x86_64.release.sig.json
```

`integrity.py` 仍用于生成规范化的双包摘要和历史测试签名。正式流程使用 `release_sign.py` 的 `omega-release-signature-v2` 信封，以 RSA-PSS-SHA256、3072 位 RSA 密钥、包清单哈希和公钥指纹绑定源码包与 Linux x86_64 二进制包。私钥必须由发布操作者保存在仓库之外，公钥通过独立可信渠道分发。脚本拒绝覆盖既有签名，验证包、版本、字节数、哈希、密钥指纹和签名。正式资产的验签方法见[下载和验签](#verify)。

## 报告语义和发布边界

报告格式为 `omega-dist-report-v1`。19 个阶段必须全部 `passed` 才能认为本机分发演练完成。`publication_ready` 固定为 `false`。真实模型和外部客户端由独立的 live 入口验收。实际发布状态见[发布清单](release-approval-checklist.md)。构建、解包、安装和测试程序拥有普通操作系统权限，演练不提供通用沙箱，也不自动发布或上传文件。

## 1.14.0 早期演练记录

以下记录仅对应当时的演练包。正式归档的哈希以通过验签的清单为准。

2026-12-24，Linux x86_64 的 19/19 阶段通过。本机报告为 `target/v14/acceptance/dist/report.json`，两个归档位于同目录的 `packages/`。输入为[本轮 RC 快照](rc-acceptance.md)。[真实模型与外部客户端记录](live-acceptance.md)列出相同归档的大小和 SHA-256，便于核对后续验收使用的版本。正式签名方案与测试证据见 `evidence/1.14.0-linux-x86_64/engineering/release-signing-plan.json`。

## 历史记录

以下保留 M21 的原始范围、目录、阶段和验收记录，适用于当时的 `0.1.0`/`1.9.0` 文档。它们用于追溯演练设计，不改变当前 1.14.0、四产品和 19 阶段定义。

# M21 交付范围冻结与分发包验收

## 范围

文末的 M21 演练记录对应历史版本 `0.1.0`。新版产物需在目标平台重新构建和验证。

当前策略为 `scripts/release-policy.json`：产品 `1.9.0`，目标 Darwin arm64；交付源码包与 CLI/ACP 二进制演练包，SDK 通过源码 path crate 消费。Rust/Cargo 1.98.1、Python 3.15.2 是实际验收基线，不是 MSRV 承诺。策略不批准许可证、公开分发或 registry 发布，不增加生产功能。

## 运行

先获得可信的 M20 全阶段通过目录，再运行：

```sh
sh scripts/rc-check.sh --output /tmp/omega-new-rc
sh scripts/dist-check.sh --rc /tmp/omega-new-rc --output /tmp/omega-new-dist --timeout 1800
```

两个 output 都必须尚不存在；dist 不指定 output 时创建新系统临时目录。入口可通过绝对路径从其他 cwd 调用。输入必须是自己审阅并信任的源码和产物，程序会执行解包后的代码；校验值不是签名，不能认证来源，也不是运行恶意代码的沙箱。需要 POSIX、上述原生工具链、rustfmt/Clippy、本地编译工具及已缓存的 Cargo 依赖。

编排清除继承的 `OMEGA_*`、compiler wrapper 与构建目标覆盖，使用全新 target，Cargo offline/locked；不访问真实模型服务、不复制旧 target。构建脚本具有普通 Cargo 进程权限，没有操作系统网络隔离。M19 门禁包含本地 HTTP/MCP 夹具，不能在完全禁用 loopback 的环境中运行。

## 输入与包内容

严格验证 M20 v1 的全部必需阶段、源码逐文件校验值/身份、导出清单、产品版本、平台、工具基线及三个迁移产物。输入缺失或被修改时拒绝，不将当前工作区产品文件补进包。原 M20 路径必须仍有效；不是对任意第三方归档的导入接口。

生成两个 tar.gz：

- `omega-1.9.0-source.tar.gz`：`source/` 中逐文件保留该 RC 快照。
- `omega-1.9.0-darwin-arm64.tar.gz`：只含 `bin/omega`、`bin/omega-acp` 与交付元数据；不交付 SDK 验收程序。

两者均有 `BUILD-INFO.json`、`GUIDE.md` 和 `BUNDLE-MANIFEST.json`；记录相对路径、字节数、SHA-256、执行位、源码身份、目标平台和工具信息。生成元数据不携带 RC 本机路径、原始报告/日志、环境变量或数据库。源码按已审阅清单原样保留，其中既有示例和历史验收记录的路径不会被改写；这不是通用凭证扫描，分发前仍需人工审阅源码。

## 解包与验收

检查压缩包整体身份，再核对整个归档的内部与外部清单；拒绝绝对/越界/非规范路径、隐藏敏感路径、重复/额外/缺失成员、链接/目录/特殊文件、内容或执行位不匹配。最多 4096 个文件、256 MiB 解包内容。全部检查通过后才新建解包目录并手工复制普通文件，不使用 extractall，不覆盖用户已有内容。

在解包后的源码执行完整 M19 门禁，再格式检查并构建独立 SDK 宿主；从临时 cwd 首次运行及另一个进程重开，验证模型请求 2/0、工具总调用 1。CLI/ACP 使用原有契约测试，但覆盖路径只指向解包后的 `bin/omega` 和 `bin/omega-acp`。构建日志、工作数据和新 SDK 验收程序均位于交付包之外。

目录布局：

```text
report.json                 omega-dist-report-v1
packages/                   两个归档
unpacked/source/source/     从源码包解出的快照
unpacked/binaries/bin/      从二进制包解出的产物
build/                      本轮独立 Cargo target
validation-artifacts/       新源码构建的 SDK 验收程序
logs/                       命令阶段 stdout/stderr
work/                       临时宿主数据与命令 cwd
```

## 报告与失败

17 个必需阶段：preflight、cargo_version、rustc_version、python_version、policy、baseline、input、packages、unpack、gate、sdk_format、sdk_build、sdk_artifact、sdk_first、sdk_replay、cli、acp。每阶段初始 `unverified`，执行后 `passed` 或 `failed`，原子保存报告；失败后不执行后续阶段。

命令阶段记录命令/cwd/日志、退出码、耗时和超时信息，默认每命令 1800 秒；超时 124、中断 130，普通命令失败保留退出码。同步校验/打包/解包不受命令超时控制。复用 M20 独立进程组清理，保留失败报告及已有包，不自动清理整个演练目录。SIGKILL/断电无法保证最终报告。

`status: passed` 只表示本机交付演练通过。`publication_ready` 始终 `false`，许可证、公开分发渠道、真实宿主/供应商、其他平台仍列入 blockers，不能把没有执行的外部验收算作通过。

## 2026-12-20 本机验收记录

- 实际环境 Darwin arm64，Rust/Cargo 1.98.1、Python 3.15.2。从 `/tmp` 调用绝对入口路径，先完成新的 M20，再运行 M21。
- M20 报告 `/private/tmp/omega-m21-rc-20261220/report.json` 的 15 阶段全部通过；M21 报告 `/private/tmp/omega-m21-dist-20261220/report.json` 的 17 阶段全部通过。两份报告的 publication_ready 均为 false。
- 本次快照 101 个文件，source_identity 为 `ae0a9a9e4e60fded5cc73bd939f20c68e4becaf175c045781f55425be3c27960`。重新核对了全部解包源码身份、归档及成员校验值，确认未混入当前工作区产品文件。
- 新 RC 与解包源码的门禁均为 96 passed、0 failed、1 ignored，跳过项为显式启用的本地 llama-server 测试。32 项 Python 用例单独运行通过，亦由门禁测试桥执行，不递归完整演练。
- 确认 SDK 由解包源码构建至全新 target，并启动新迁移的 SDK 验收程序。首次模型请求 2 次，另一个进程重开 0 次，工具总调用仍为 1；解包 release CLI/ACP 各 6 项测试通过。
- 二进制包有 5 个普通文件，源码包有 104 个普通文件（含各自的 3 个元数据/说明文件）；生成构建信息不含 RC 本机路径。另行核对 omega/omega-acp 的 Mach-O 头，均为原生 arm64。
- 与 M20 快照相比，61 个既有 Rust 源文件、Cargo manifests 和锁文件的身份均未改变。

演练包位于 `/private/tmp/omega-m21-dist-20261220/packages/`：

| 文件 | 字节数 | SHA-256 |
| --- | --- | --- |
| omega-0.1.0-source.tar.gz | 169014 | `a86347cb3eb3903f24581184f37782b2cbbff939a0d3ae433c48cc30b148cdf8` |
| omega-0.1.0-darwin-arm64.tar.gz | 13407027 | `b2a0e696b5e14d092fe319403c65f7ef28ade4b042b038c358ab87b87a18c9f4` |

源码包对应的是验收前导出的快照；本节、发布清单及任务状态在验收后补写，不冒充为原快照内容。包、日志和报告只保留在本机临时目录，并未上传或签名。没有验证干净 Git checkout、另一台机器、真实云模型/客户端、其他平台或最低工具链，也未解除许可证和公开分发决策阻塞。
