# CLI and MCP

## Choose a command

After [building Omega](getting-started.md), use `./target/debug/omega` from the repository root or `omega` from your PATH after installation.

| Command | Behavior |
| --- | --- |
| `omega` or `omega tui` | Open the terminal. The default session is `terminal`. |
| `omega --demo` | Echo input locally until `/quit`. |
| `omega tui --tui-mode line` | Select line mode explicitly. Redirected input or output also selects line mode automatically. |
| `omega --id query-1 "Hello"` | Run one prompt in the default session `local`. Reusing the ID with the same input reopens the stored command. |
| `omega config` | Inspect or [manage global settings](#global-configuration) offline. |
| `omega models` | Check [model profiles and login status](model-login.md). |
| `omega acp` | Serve the [Agent Client Protocol](acp.md) on standard input and output. |
| `omega evals --suite --trials 3` | Run eight offline scenarios three times each and print a JSON report. |

Use `omega --help` to list commands and `omega tui --help`, `omega acp --help` or `omega evals --help` for mode-specific options.

In the full-screen terminal, press **F1** or **Ctrl+G** to view keyboard shortcuts. **Esc** closes the panel and keeps the draft. Use **Ctrl+J** to insert a newline, **Ctrl+R** to search prompt history and **Ctrl+L** to return to the latest output. Type `/help` in the editor to list commands.

## Global configuration

The terminal, one-shot prompts, `omega models` and `omega sessions resume` read one TOML file at startup. Omega uses `$XDG_CONFIG_HOME/omega/config.toml` when `XDG_CONFIG_HOME` is an absolute path. Otherwise it uses `~/.config/omega/config.toml`. A missing default file leaves the built-in defaults in effect. Omega never searches the project for this file.

Use `omega config --help` for the full command list. Configuration commands run without opening a session, contacting providers or starting MCP servers and extensions.

| Command | Behavior |
| --- | --- |
| `omega config path` | Print the absolute path even if the file is missing or invalid. |
| `omega config init` | Create the example configuration. An existing file is left intact and the command reports an error. |
| `omega config`, `omega config show`, `omega config list` | Print the saved file including comments. Check it for private information before sharing. |
| `omega config get model.name` | Print one saved value. Unset keys return a nonzero exit code. |
| `omega config set permissions.read ask` | Save a value, creating the file if necessary. Supply plain text for strings, numbers for limits or temperature, and `true` or `false` for switches. |
| `omega config unset model.temperature` | Remove a saved setting to restore its default behavior. |
| `omega config edit` | Edit a draft with `$VISUAL`, `$EDITOR` or `vi`, in that order. Choose an editor that waits until the file is saved and closed. This also works for repairing invalid TOML. |
| `omega config validate`, `omega config check` | Check the saved TOML, field names, types and value constraints. Referenced files and service availability are outside this check. |

Use `omega config --config PATH` with any action to manage a separate file. For example, try `omega config --config trial.toml set model.max_tokens 2048` followed by `omega --config trial.toml models`. The `--no-config` switch is incompatible with configuration management.

Omega validates changes before replacing the file. Invalid edits and editor failures leave the original intact. Single-setting updates retain unrelated comments. If the configuration file is a symbolic link, pass its target with `--config` to save changes.

The following example preserves the built-in defaults.

```toml
[model]
provider = "openai"
endpoint = "http://127.0.0.1:18991"
name = "qwen3"

[workspace]
root = "."

[permissions]
read = "allow"
write = "ask"
shell = "ask"
```

Restart Omega after saving changes. Command-line arguments override the file, and omitted settings use built-in defaults. Select a different file with `omega --config PATH`, or use `omega --no-config` for one invocation. A missing explicit file, invalid TOML or an unknown key stops startup. Help, offline session commands, ACP and evaluations run independently of this file. Resume pending commands with the same effective settings.

| Setting | Meaning |
| --- | --- |
| `model.provider` | `openai` or `chat` for Chat Completions, `anthropic` or `messages` for Messages, `responses` or `gemini`. |
| `model.endpoint`, `model.name` | Server root and model name. Supply credentials through `OMEGA_API_KEY` for HTTPS or use a [model profile](model-login.md). Keep secrets out of the TOML file. |
| `model.models_file`, `model.profile` | JSON catalog and optional alias. A selected profile supplies the endpoint, model, protocol, vision capability and token limits. Explicit `--max-tokens` and `--context-window` override its limits. |
| `model.max_tokens`, `model.context_window`, `model.vision` | Direct model output limit, optional context budget and image support. The context window must exceed the output limit, which defaults to 4096. |
| `model.temperature`, `model.max_retries` | Optional sampling temperature and up to five retries before streamed output begins. |
| `workspace.root`, `workspace.enabled` | Resolve a relative root from the launch directory. Set `enabled = false` to disable workspace tools, or supply `--workspace-root DIR` to enable them for one invocation. |
| `permissions.read` | `allow` or `ask` for built-in listing, search and read tools. Override with `--trust-reads` or `--confirm-reads`. |
| `permissions.write` | `ask` or `deny` for built-in file creation and editing. Override with `--allow-write` or `--read-only`. Writes always require approval when enabled. |
| `permissions.shell` | `ask` enables approval for named `run_check` commands in the checks manifest. `deny` skips that manifest. An explicit `--checks-file` takes precedence. Omega provides no general shell through this setting. |

The following optional sections reference existing JSON manifests. Configure only trusted files. MCP servers and extensions can start programs during startup. Their tools still require approval. Keep the checks manifest outside the workspace.

```toml
[mcp]
config = "mcp.json"

[extensions]
config = "extensions.json"

[checks]
config = "checks.json"
```

Paths in the TOML file support `~/`. Relative catalog and manifest paths resolve from the directory containing the TOML file. Use `omega models` or `/model` to inspect the configured model or catalog without contacting the model server. A direct model reports `available: null` because no login or connectivity check runs.

## Choose a workspace

The terminal and one-shot commands use the current directory by default. The model can list, search and read files there without approval. Read results go to the model. Use `--workspace-root DIR` to choose a different directory or `--no-workspace` to disable local workspace tools, for example when testing an MCP server alone.

Each file creation or edit requires approval. Review the proposed change, then use `/allow` or `/reject` in the terminal. One-shot commands exit with code 20 and print the ticket on stderr. Resume with the same settings and `--approve KEY` or `--reject KEY`.

Use `--read-only` to disable built-in file creation and editing. Add `--confirm-reads` to require approval for local read tools as well. These options also let you match the original permissions of an unfinished command.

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
