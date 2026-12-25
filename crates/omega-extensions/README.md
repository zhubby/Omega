# Trusted process extensions

Pass a host-owned file with `--extensions /absolute/extensions.json` to the CLI,
ACP or terminal. Executables have the invoking user's OS permissions. Keep
programs, arguments and configuration outside every writable workspace.
Only PATH is inherited. Treat responses as untrusted. Tools require approval.

```json
{"extensions":[{"namespace":"notes","program":"/usr/local/bin/notes","args":[],"lifecycle":true,"timeout_seconds":30,"tools":[{"name":"find","schema":{"type":"object","description":"Look up a note"}}]}]}
```

The registered tool name is `ext__notes__find`. Use one UTF-8 JSON object
per line. Read a call from stdin and return exactly one response on stdout.
Echo the unique id. Use a single result or a string error for a known failure.

```json
{"v":1,"type":"call","id":"example","name":"find","args":{}}
{"v":1,"id":"example","result":{"matches":[]}}
```

Event notifications look like `{"v":1,"type":"event","phase":"run_started","run":"sha256:..."}`.
Send no reply. Events are best-effort and omit prompts, tool arguments,
approval keys and results. Each process uses a bounded 32-message queue.
Timeouts, disconnects and malformed responses after dispatch require manual
reconciliation. Request and response limits are 1 MiB. Up to 16 processes
and 32 tools per process can be configured. No process is loaded implicitly.

## Version 2

Declare `"protocol":2` to require a handshake. The host sends
`{"v":2,"type":"initialize","id":"initialize","versions":[2]}` and expects
`{"v":2,"id":"initialize","result":{"version":2}}` on one line, up to 4096 bytes.
All subsequent messages carry `"v":2`. An unsupported version closes this
extension. Existing manifests default to version 1 and skip the handshake.

```json
{"extensions":[{"namespace":"audit","protocol":2,"program":"/opt/review","tools":[],"status":"read only","allow_tools":["read_file","list_files"],"commands":[{"name":"review","shortcut":"alt+r","template":"Review {{input}}"}]}]}
```

Use `/ext audit.review src/lib.rs` in the terminal. Templates produce plain
model prompts. The terminal never executes embedded slash commands.
Shortcuts use a unique Alt and lowercase letter. Status is a static label.
All declared `allow_tools` lists intersect with host restrictions during
tool listing and dispatch. An empty list hides all tools. These restrictions
do not sandbox processes. See [local package management](PACKAGES.md).
