# omega-mcp

Connect Omega to one or more Model Context Protocol (MCP) servers over stdio
or Streamable HTTP. Only load configurations chosen by a trusted operator.
A stdio command runs with the host's OS permissions. An HTTP configuration
selects which server receives credentials and tool arguments.

## Configure servers

Save the following JSON as `servers.json` and replace the example endpoints,
program and tool names with your own.

```json
{
  "mcpServers": {
    "shop": {
      "command": "python3",
      "args": ["/opt/shop/server.py"],
      "allowTools": ["order"],
      "timeoutSeconds": 15
    },
    "docs": {
      "url": "https://docs.example.org/mcp",
      "bearerTokenEnv": "DOCS_TOKEN",
      "optional": true,
      "allowTools": ["search", "index", "lookup"],
      "deferTools": true,
      "alwaysTools": ["search"],
      "allowResources": ["docs://intro", "docs://commands"],
      "allowTemplates": ["docs://{topic}"]
    },
    "reports": {
      "url": "https://reports.example.org/mcp",
      "oauth": {
        "tokenUrl": "https://auth.example.org/token",
        "clientId": "omega-reports",
        "clientSecretEnv": "REPORTS_CLIENT_SECRET",
        "scopes": ["reports.read"]
      },
      "allowTools": ["summary"]
    }
  }
}
```

- Use 1 to 32 unique names containing ASCII letters, digits and hyphens.
  `McpConfig::load` reads up to 1 MiB and rejects unknown fields.
- Each server needs either a command or a URL. Stdio receives the host's
  `PATH` and starts in the directory passed to `connect_in`. Use absolute
  paths to select trusted executables and scripts.
- `allowTools` contains original tool names. Omitting it exposes the full
  catalog. An empty array exposes none. A null list fails validation.
  Missing requested tools fail that server's setup.
- Each server is required by default. A required server that cannot connect
  prevents startup. Set `optional` to true to continue with the other servers.
  Inspect `McpSet::status()` before registration for a boolean per namespace.
  An offline server contributes no tools. Run setup again when it returns.
- HTTP requires HTTPS except on loopback IPs such as `127.0.0.1`. Userinfo,
  query strings and fragments are rejected. Use anonymous access or choose
  one of `bearerTokenEnv`, `oauth` and `bearerTokenFile`.
- `oauth` uses the client credentials grant with `client_secret_post`, a pinned
  token URL and the MCP URL as the resource. HTTPS servers require an HTTPS
  token URL. Use the named environment variables for secrets. The adapter
  obtains a fresh token on each connection. The token exchange is implemented
  directly with the configured HTTP client and accepts only a successful JSON
  response containing a nonempty access token. Redirects, retries, oversized
  responses and malformed tokens fail closed.

## Authorization code login

For interactive OAuth, let the host login helper handle authorization,
refresh and logout. Set `bearerTokenFile` to the absolute path of its private
JSON file. Keep it outside the project, in a directory owned by the operator.
Use mode `0600` on Unix. The file must be regular, up to 64 KiB, with these
fields.

```json
{
  "resource": "https://docs.example.org/mcp",
  "access_token": "example-only",
  "expires_at": 1900000000
}
```

`resource` must match the configured URL exactly. `expires_at` is a Unix
timestamp in seconds. Files with five seconds or less remaining are rejected.
Before each remote operation the adapter checks the file and reconnects on
rotation. A missing or expired file blocks new requests. Use a separate file
for each account and finish pending work before changing the account.

## Tool search and resources

With `deferTools` enabled, `alwaysTools` selects allowed tools to advertise
immediately. The example exposes `docs__search` and adds `docs__tool_search`
to find the remaining allowed tools. Query by name or the first 300 characters
of a description. Each page contains up to 10 matches. Pass `nextCursor` as
`cursor` with the same query to continue. Once the search batch completes,
matches become available on subsequent model turns in this command. Calling
a deferred tool in the search batch itself is denied. A new command starts
with the initial selection. Host policy and approval checks still apply.

Resource access is opt-in. A server can offer resources alone. It must
advertise the MCP resources capability when either resource list is configured.

- `allowResources` enables `docs__list_resources` and `docs__read_resource`.
  Reads require the exact permitted `uri`, and every returned item must have
  that same URI.
- `allowTemplates` enables `docs__list_resource_templates` for those exact
  template strings. Grant each concrete read URI separately.
- Pass a listing's `nextCursor` as `cursor` until it is null, even when
  filtering leaves a page empty. Pages and read results above 1 MiB fail.
  Choose distinct names for server tools and these generated tools.

## Register with the runtime

```no_run
use omega::{Builder, Call};
use omega_mcp::McpConfig;

async fn register(builder: Builder) -> Result<Builder, String> {
    let servers = McpConfig::load("servers.json")?.connect_in("/srv/project").await?;
    let names = servers.tool_names();
    Ok(servers.register(builder)
        .policy(move |call: &Call| names.contains(&call.name))
        .approval("operator", 300))
}
```

The model sees names such as `shop__order`. Registration leaves the runtime's
policy and approval choices to the host. This example allows only configured
MCP tools and requests operator approval. Treat server descriptions, progress
messages and tool results as untrusted input. The runtime validates declared
output schemas against structured results.

## Approval and recovery

Before each call the adapter requests a fresh catalog and checks the complete
tool definition. Changes can invalidate pending approvals. Stdio bindings
include the command, arguments and working directory. HTTP bindings include
the resource URL and credential configuration, including variable names or
the token file path.
Credential values stay out of the binding. Use distinct variable names for
different accounts. Finish pending commands before switching accounts.

If a registered connection closes, the next request opens a new one.
On transport failure a catalog lookup or resource read can be retried once.
Reconnection checks the endpoint binding and every registered remote tool
against the original filtered catalog. A mismatch stops dispatch.

`timeoutSeconds` accepts 1 to 86400 seconds and defaults to 30. The limit
applies separately to the OAuth exchange, initialization, discovery, and each
call including its catalog check. Progress appears in the run's transient
preview stream. Cancellation sends a best-effort notification and cannot
guarantee that remote work stopped. The adapter does not automatically replay
a failed tool call. If the run enters reconciliation, check the external
effect before resolving the original ticket.
