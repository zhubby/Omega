# 模型目录和交互登录

使用宿主拥有的文件，放在项目可写目录之外。先给模型起别名。以下示例中的服务器、部署名、用户目录均需替换。省略 `vision` 时禁用图片。上下文窗口包含预留的输出上限。

```json
{
  "local": {
    "endpoint": "http://127.0.0.1:18991", "protocol": "chat",
    "model": "qwen3", "context_window": 16384, "max_tokens": 2048
  },
  "azure": {
    "endpoint": "https://RESOURCE.openai.azure.com/openai/v1",
    "protocol": "chat", "model": "DEPLOYMENT", "vision": true,
    "context_window": 32768, "max_tokens": 2048,
    "token_file": "/home/USER/.local/state/omega/azure/access.json"
  }
}
```

运行 `omega models --models-file /absolute/models.json` 查看能力和凭据是否可用。它只检查本地配置、凭据及过期时间。用 `--profile azure` 选择条目。也可使用 `key_env` 指向专用环境变量，不能与 `token_file` 同时设置。不同端点须分开配置凭据来源。所有凭据都需要 HTTPS。无凭据的本地回环端点可使用 HTTP。

## Microsoft Entra 公共客户端示例

使用租户管理员批准的应用、Azure OpenAI 部署和模型访问权限。参阅 [Microsoft 授权码流程](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-auth-code-flow)、[回环地址限制](https://learn.microsoft.com/en-us/entra/identity-platform/reply-url) 与 [Azure OpenAI 身份验证](https://learn.microsoft.com/en-us/azure/ai-foundry/openai/how-to/managed-identity)。注册桌面公共客户端，以回环地址 `http://127.0.0.1/callback` 接收授权码，发行方必须允许临时端口。需要时通过应用清单登记 IPv4 地址。授权 Azure Cognitive Services 的委托权限。使用下列宿主配置，勿填写客户端密钥。

```json
{
  "authorization_endpoint": "https://login.microsoftonline.com/TENANT/oauth2/v2.0/authorize",
  "token_endpoint": "https://login.microsoftonline.com/TENANT/oauth2/v2.0/token",
  "client_id": "APPLICATION_ID",
  "scope": "https://cognitiveservices.azure.com/.default offline_access",
  "resource": "https://RESOURCE.openai.azure.com/openai/v1"
}
```

```sh
config="$HOME/.config/omega/azure-issuer.json"
state="$HOME/.local/state/omega/azure"
python3 -B scripts/omega_auth.py login --config "$config" --state "$state"
python3 -B scripts/omega_auth.py status --config "$config" --state "$state"
python3 -B scripts/omega_auth.py refresh --config "$config" --state "$state"
python3 -B scripts/omega_auth.py watch --config "$config" --state "$state"
```

登录会打开系统浏览器，使用 PKCE S256 和随机 state，最多等待 180 秒。刷新令牌写入独立的 `session.json`。两个文件均以 0600 写入，目录权限应为 0700。前台 `watch` 在临近到期时续期，可用 Ctrl+C 停止。模型适配器在每次请求前重新读取访问令牌。若令牌被撤销，刷新时遇到 `invalid_grant` 会删除本地登录信息。令牌文件为明文，使用私有目录并妥善保护备份。切换账户前请完成或核对现有操作。

```sh
python3 -B scripts/omega_auth.py logout --config "$config" --state "$state"
```

注销会清除本地文件。如果服务提供同源的 `revocation_endpoint`，辅助程序会向该地址申请撤销。没有撤销端点时，需要通过供应商控制台另行管理已授权的会话。已发出的请求可能继续执行。

## MCP 服务

每个资源和账户使用独立目录。把配置中的 `resource` 改为与 MCP 服务 URL 完全相同的值，按服务要求选择客户端、授权端点和作用域。需要 RFC 8707 时设置 `"send_resource":true`。在服务配置的 `bearerTokenFile` 中填写对应 `access.json` 的绝对路径。授权、刷新和撤销端点必须属于同一 HTTPS 来源，程序不跟随令牌端点重定向。

`python3 -B -m unittest discover -s scripts/tests -p test_auth.py` 使用本地回调和模拟令牌响应验证登录、续期、失效和注销。实际租户授权及远程服务需要各自的验收记录。
