# 1.14.0 发布清单

本清单只覆盖 Linux x86_64，项目类型是个人项目。技术检查由本地脚本产生，发布只需要项目维护者完成一次自我确认。法律、渠道、MSRV 和签名字段保留用于记录发布决定，个人项目不会把它们拆成独立审批门禁。

## 发布状态

本版采用 Apache-2.0 许可证，Linux x86_64 的最低 Rust/Cargo 版本为 1.97.1。源码和二进制包通过 [GitHub Release](https://github.com/zhubby/Omega/releases/tag/v1.14.0) 分发。

维护者采用 `personal_project_single_maintainer` 模式，批准记录见 `main` 上的[发布清单](https://github.com/zhubby/Omega/blob/main/evidence/1.14.0-linux-x86_64/engineering/release-approval.json)。上传后从 GitHub 重新下载并核对签名和哈希，结果写入[发布回验记录](https://github.com/zhubby/Omega/blob/main/evidence/1.14.0-linux-x86_64/engineering/publication.json)。只有确认公开发布并回验成功后，清单才记录 `release_status=released` 和 `publication_ready=true`。标签中的清单保留打标时的状态。

在包含证据目录的仓库根目录运行以下命令，可校验本次检出的发布清单。

```sh
python3 -B scripts/approval_check.py evidence/1.14.0-linux-x86_64/engineering/release-approval.json
```

## 必需证据

下表中的相对路径基于 `evidence/1.14.0-linux-x86_64/`。

| 项目 | 状态 | 证据 |
| --- | --- | --- |
| RC、分发和技术验收 | 已通过 | `summary.json`（初次演练）、`engineering/release-approval.json`（发布批次） |
| 干净 checkout | 已通过 | `engineering/clean-checkout-report.json` |
| 依赖漏洞审计 | 已通过 | `engineering/dependency-license-audit.json` 中的 `security_audit` |
| MSRV 验证 | 已通过 | `engineering/msrv-candidate.json` |
| 许可证元数据预检 | 已通过 | `engineering/license-precheck.json` |
| 依赖许可证完整审计 | 已通过 | `engineering/dependency-license-audit.json`，三个锁文件共覆盖 351、135、255 个包 |
| 发布渠道预检 | 已通过 | `engineering/channel-precheck.json` |
| 正式签名流程 | 已通过 | `engineering/release-signing-plan.json` |
| R1/R2/R3 | 已通过 | `r1/summary.json`、`acp/evidence.json`、`delivery/audit-summary.json` |

## 签名与复核

[下载和验签](distribution-acceptance.md#verify)说明如何验证双包清单和发布公钥指纹。签名私钥和凭据不得写入仓库。历史报告中的测试签名只用于演练。

## 审计复验

在依赖缓存可用的 Linux x86_64 工作区运行以下命令可重建许可证预检和聚合证据。命令会绑定三个 Cargo.lock 的 SHA-256 以及现有 cargo-audit 摘要，不会填写法律批准字段。

```bash
python3 -B scripts/license_check.py \
  --output evidence/1.14.0-linux-x86_64/engineering/license-precheck.json \
  --dependency-audit-output evidence/1.14.0-linux-x86_64/engineering/dependency-license-audit.json \
  --security-summary target/v14/r3-audit/summary.json
```
