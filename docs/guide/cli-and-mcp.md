# CLI and MCP

## Choose a command

After [building Omega](getting-started.md), use `./target/debug/omega` from the repository root or `omega` from your PATH after installation.

| Command | Behavior |
| --- | --- |
| `omega` or `omega tui` | Open the terminal. The default session is `terminal`. |
| `omega --demo` | Echo input locally until `/quit`. |
| `omega tui --tui-mode line` | Select line mode explicitly. Redirected input or output also selects line mode automatically. |
| `omega --id query-1 "Hello"` | Run one prompt in the default session `local`. Reusing the ID with the same input reopens the stored command. |
| `omega models` | Check [model profiles and login status](model-login.md). |
| `omega acp` | Serve the [Agent Client Protocol](acp.md) on standard input and output. |
| `omega evals --suite --trials 3` | Run eight offline scenarios three times each and print a JSON report. |

Use `omega --help` to list commands and `omega tui --help`, `omega acp --help` or `omega evals --help` for mode-specific options.

## Manage saved sessions

A completed command can be replayed without a model, skills directory, or MCP server.

```sh
./target/debug/omega sessions list --session-dir target/demo.db
./target/debug/omega sessions inspect --session-dir target/demo.db --session local
./target/debug/omega sessions replay --session-dir target/demo.db --id order1
umask 077
./target/debug/omega sessions export --session-dir target/demo.db > target/session.json
```

`list` prints session IDs. `inspect` prints command states and event counts. `replay` prints committed events as JSON Lines and preserves terminal exit codes. `export` includes prompts, results, configuration, and pending tickets, so keep it private.

Use `sessions verify` for a read-only full-history integrity check. It reports only session metadata, counts, status, recovery state, and `valid`, so prompts and command IDs are not printed.

To page through a long session, add `--offset 50 --limit 25` to `sessions inspect`. The result includes `offset`, `total`, and `hasMore`. On `sessions replay`, the same flags select events within the chosen command. Both offsets start at zero and limits must be positive. Omitting the flags returns the full output.

For [structured diagnostics](storage.md#observability), pass a fresh log path on each invocation. The file contains JSON Lines and is separate from the command output.

```sh
./target/debug/omega --session-dir target/demo.db --trace-file target/query.jsonl --id query-1 "Hello"
```

Use `sessions resume` when a command needs a model, MCP server, skills, approval, or reconciliation.

```sh
./target/debug/omega sessions resume --session-dir target/demo.db --id order1 \
  --demo --mcp python3 --arg "$PWD/crates/omega-mcp/tests/fixture.py" \
  --arg ok --approve KEY
```

The `--model-timeout` and `--tool-timeout` options accept positive whole seconds. MCP initialization and tool execution also have adapter deadlines. An uncertain MCP timeout preserves the original ticket and returns exit code 21 until the effect is checked.

See [Recovery and Safety](recovery.md) before approving a tool.
