<p align="center">
  <img src="assets/omega-256.png" width="128" height="128" alt="Omega logo">
</p>

<h1 align="center">Omega</h1>

<p align="center">
  A Rust runtime for AI agents built on Tokio.
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#rust-sdk">Rust SDK</a> ·
  <a href="#cli-and-mcp">CLI and MCP</a> ·
  <a href="#editor-integration">Editor integration</a> ·
  <a href="#recovery">Recovery</a> ·
  <a href="#development">Development</a>
</p>

> Read the [Omega mdBook](https://zhubby.github.io/Omega/) or browse the [table of contents](docs/SUMMARY.md) in this repository.

Cargo is configured to use the `rsproxy.cn` sparse mirror for crates.io dependencies. Override it with `CARGO_HOME` or a higher-precedence Cargo configuration when your network requires another registry.

Omega runs the loop between a model and your tools. Your application decides which tools the model can see, which calls need approval, and where to store the conversation. You can embed the SDK, run a command from the terminal, or connect an editor over the Agent Client Protocol (ACP).

If a process stops halfway through a tool call, the most important question is whether the action already happened. With JSONL enabled, Omega saves the execution ticket before it calls the tool. On restart, it can replay a completed command, retry a safe call with its original key, or pause while you verify the result.

## Quick start

The current source builds one executable, `omega`. Run it without arguments to open the interactive terminal. To try it offline, build from the repository root and start the local echo demo.

```sh
cargo fetch --locked
cargo build --locked --offline -p omega-cli --bin omega
./target/debug/omega --demo
```

Type `/help` for terminal commands and `/quit` to exit. After [installing Omega](docs/guide/roadmap-1.9.md#安装与回滚), you can use these commands from any directory.

| Command | Purpose |
| --- | --- |
| `omega` or `omega tui` | Open the [interactive terminal](crates/omega-tui/README.md). |
| `omega --id hello "Hello"` | Send one prompt to the configured model. Use a fresh ID for each new command. |
| `omega config` | Show the saved TOML. Run `omega config --help` for editing and validation commands. |
| `omega models` | Inspect model profiles and [login status](docs/guide/model-login.md). |
| `omega sessions list` | List saved sessions offline. |
| `omega acp` | Start the [editor adapter](#editor-integration) over standard input and output. |
| `omega evals --suite --trials 3` | Run all eight [offline evaluation scenarios](crates/omega-evals/README.md) three times each. |

**Workspace access.** Start `omega`, `omega tui` or a one-shot prompt in the project directory. The model can list, search and read files there without asking. Each file creation or edit needs approval. Review the proposed change and enter `/allow` or `/reject` in the terminal. A one-shot command exits with code 20 and prints an approval ticket.

Use `--workspace-root DIR` to choose another directory, `--read-only` to disable built-in edits, `--confirm-reads` to review each local read or `--no-workspace` to disable workspace tools. Read results go to the model, including files explicitly requested by path even if Git ignores them. Keep secrets outside the workspace. Project instructions, checks, MCP servers and extensions still require explicit configuration.

**Global configuration.** Run `omega config path` to locate your settings. On first use, `omega config init` creates the [example TOML](examples/config.toml) without overwriting an existing file. Use `omega config edit` to edit it or `omega config set permissions.read ask` to change one setting. The terminal and one-shot commands load it at startup. Command-line options take precedence. Use `omega --config PATH` to select a different file or `omega --no-config` to skip it. See the [configuration guide](docs/guide/cli-and-mcp.md#global-configuration).

**Using the published release?** The [Omega 1.14.0 Linux x86_64 archive](https://github.com/zhubby/Omega/releases/tag/v1.14.0) predates these changes. After [verifying the archive](docs/distribution-acceptance.md#verify), use its separate `omega-tui`, `omega-acp`, and `omega-evals` executables for those commands. The examples below use the current source.

The [1.14 guide](docs/guide/roadmap-1.14.md) covers project rules, targeted checks, images, session trees and MCP discovery. See also the [coding host](crates/omega-coding/README.md), [MCP configuration](crates/omega-mcp/README.md), [extension protocol](crates/omega-extensions/README.md) and [extension packages](crates/omega-extensions/PACKAGES.md).

### Try the Rust SDK

Run the [order example](crates/omega/examples/order.rs) from the repository root with a Rust toolchain that supports the 2024 edition. After fetching the locked dependencies, the example runs offline without a model server or API key.

```sh
cargo run --locked --offline -p omega --example order
```

The example prints five events. A scripted model asks for order 42, the host authorizes the lookup, and the second model turn reports that the order shipped. The sample conversation is in Chinese.

```text
Started → Assistant (order) → ToolResult → Assistant (answer) → Ended
```

The [offline tests](crates/omega/tests/offline.rs) check what the second request receives and how many times the tool runs. To try an approval yourself, jump to the [CLI demo](#cli-and-mcp).

## Rust SDK

Use the [`omega` crate](crates/omega/src/lib.rs) as a local path dependency. The [standalone host](examples/rc_host/Cargo.toml) shows how to consume the SDK and JSONL adapter from a separate Cargo workspace.

```toml
[dependencies]
omega = { path = "../Omega/crates/omega" }
tokio = { version = "1", features = ["macros", "rt"] }
```

Adjust the path to your checkout. This complete program starts an in-memory run and checks its final answer.

```rust
use omega::{Error, Frame, Outcome, Runtime, ScriptedModel};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let model = ScriptedModel::new([vec![Frame::Text("Ready".into()), Frame::Done]]);
    let runtime = Runtime::builder(model).build()?;
    let run = runtime.start("session-1", "Are you ready?", "request-1")?;

    assert_eq!(run.wait().await?, Outcome::Completed("Ready".into()));
    Ok(())
}
```

The three arguments to `start` are the session ID, user input, and command ID. Choose a new command ID for each new request. Reusing the same ID and input returns a live handle or reopens the stored result with its original run ID. Changing the input returns `CommandConflict`. Starting a different command in a busy session returns `Busy`.

Keep the Tokio runtime alive until the run finishes. Dropping a handle leaves its task running. The runtime releases completed handles when their last owner drops them. A retained terminal handle keeps only its own record. The default memory store keeps the full session until you drop the store. The default limits are 16 model turns, 32 tool calls, and 1 MiB of generated text per turn.

### Set timeouts

Set `.model_timeout(Duration::from_secs(90))` and `.tool_timeout(Duration::from_secs(15))` on the builder with `std::time::Duration`. Both the CLI and ACP accept `--model-timeout 90 --tool-timeout 15` in positive whole seconds. The runtime has no default deadlines. You can change them when resuming a command.

- The model deadline covers one complete streamed response. A timeout fails the run and discards partial calls. ACP reports `MODEL_TIMEOUT` with code `-32009`.
- The tool deadline starts after approval. A replay-safe timeout becomes a tool error. A possible external effect keeps its original ticket and requires reconciliation.
- Both deadlines request cooperative cancellation. They cannot interrupt blocking synchronous code or prove that a remote action stopped. Adapter deadlines also apply. MCP defaults to 30 seconds for each of initialization, catalog discovery and execution. The CLI sets the execution limit with `--tool-timeout`. SDK hosts can use `Mcp::call_timeout` before registration.

### Connect a model or tool

| Component | What the host supplies |
| --- | --- |
| [`omega-core`](crates/omega-core/src/lib.rs) | Customize decisions with `RunLogic`. `State::apply` and `State::replay` reconstruct state in memory. `ExecuteNext` processes the next pending call in order. |
| [`omega-runtime`](crates/omega-runtime/src/ports.rs) | Implement `Model`, `ContextBuilder`, `Policy`, or `Executor`. Register each executor with a `ToolSpec`, input/output JSON Schemas, capability metadata, and an optional per-tool concurrency limit. |
| [`omega-rig`](crates/omega-rig/src/lib.rs) | Connect an OpenAI Chat or Anthropic Messages endpoint with `RigModel`. |
| [`omega-mcp`](crates/omega-mcp/src/lib.rs) | Use `Mcp::connect` and `register` to expose namespaced tools from a trusted stdio server. |
| [`omega-jsonl`](crates/omega-jsonl/src/lib.rs) | Persist sessions across process restarts with `JsonlStore`. |

Model adapters may stream text. They must assemble a complete `Frame::Call` for each tool and send `Frame::Done` only after a successful response. An interrupted stream fails the turn before any calls from that turn can run.

**SDK tool access defaults to deny.** Omega validates the arguments against the registered schema and checks the host policy. The executor receives an `AuthorizedAction` only after any required approval. See the [order executor and policy](crates/omega/examples/order.rs) for a working example.

### Follow a run

Each stream has its own cursor. Subscribe before reading so you can catch changes that arrive during the initial read.

| API | What it contains | How to resume |
| --- | --- | --- |
| `subscribe()` and `read_after(cursor)` | Committed conversation events | Start at `0`, advance by the number of events consumed, and stop at `Ended`. Notifications can coalesce. Check `phase()` even if the count stays the same. |
| `event_stream()` | The latest 256 lifecycle events | Use `runtime_events(after)` to catch up from storage if the cursor expires. The run ID and cursor survive a restart with persistent storage. |
| `preview_stream()` | The latest 256 text and tool-call fragments | Previews are transient. Start at zero after reopening and use committed events to recover from an interrupted response. |

Use `try_cancel()` when a tool may have external effects. If this run or a child has a non-replayable call in flight or a pending reconciliation, it returns `ReconciliationRequired` and leaves the ticket intact. Wait for the result or reconcile it before trying again. The convenience method `cancel()` discards that error.

## CLI and MCP

This demo starts a local Python Model Context Protocol (MCP) server and uses a scripted model. Run it from the repository root with Python 3 on your path.

```sh
cargo build --locked --offline -p omega-cli

omega_demo() {
  ./target/debug/omega --json --session-dir target/demo.db --id order1 \
    --demo --mcp python3 --arg "$PWD/crates/omega-mcp/tests/fixture.py" \
    --arg ok order "$@"
}

omega_demo
```

On the first run, expect exit code **20**. The CLI prints the conversation as JSON Lines on stdout and a ticket on stderr. Review the tool name and arguments, then copy the ticket's `key` value into the command you choose.

| Exit code | Meaning | Next step |
| --- | --- | --- |
| `20` | Approval required | Run `omega_demo --approve KEY` or `omega_demo --reject KEY`. |
| `21` | The tool may have acted before the connection failed | Check the external system, then use `omega_demo --reconcile KEY --result '<verified JSON>'` with the actual result. |
| `0` | The command completed | Run `omega_demo` again to replay the saved events. |

Approvals expire after 600 seconds. Reopening an expired request records `approval expired` and discards any supplied decision. A later call needs its own approval. Use a fresh `--id` to run the demo again.

For a model-driven run, omit `--demo`. Pass the server executable with `--mcp` and repeat `--arg` for its arguments. The CLI prefixes tool names with `remote__` and rechecks definitions before execution. The child inherits only `PATH` from the host environment and runs with your OS permissions. Use trusted servers.

**When upgrading**, finish pending MCP commands with the original binary in the original directory. The tool binding includes the canonical working directory and, on Unix, its device and inode. Older bindings lack this information, so resuming an unfinished command can return `Configuration`. Completed commands remain replayable.

### Manage saved sessions

The following commands open an existing session directory without starting the model, loading skills, or connecting to MCP. Stop any other process holding the session directory first. The default session is `local`.

```sh
./target/debug/omega sessions list --session-dir target/demo.db
./target/debug/omega sessions inspect --session-dir target/demo.db --session local
./target/debug/omega sessions replay --session-dir target/demo.db --id order1
umask 077
./target/debug/omega sessions export --session-dir target/demo.db > target/session.json
```

`list` prints a JSON array of session IDs. `inspect` reports the revision, command IDs, states and event counts. `export` writes the complete session as JSON, including prompts, tool results, configuration and any pending tickets. Keep exports private.

`replay` prints committed events as JSON Lines. It preserves the original terminal exit code or reports pending tickets with code 20 or 21. Other incomplete commands exit with code 1. Repeating the original prompt with the same ID also replays a terminal result offline. A different input still fails.

Run `sessions verify` to validate the complete stored history and print a redacted integrity summary. It never starts a model or writes to the session directory.

Add `--offset 0 --limit 50` to `sessions inspect` for a page of commands with `offset`, `total`, and `hasMore`. The same flags on `sessions replay` count events within the selected command. Omit both flags for the full output. See [storage and compatibility](docs/guide/storage.md) for SDK and ACP cursor semantics.

The CLI and ACP accept `--trace-file PATH` for opt-in JSON Lines diagnostics. Use a new file for each process. Logs include hashed identifiers, timings, sizes, and status. Prompts, model output, tool arguments, results, and approval keys stay out of the trace. Keep the file private because predictable identifiers can be guessed.

To continue work, use `sessions resume` with the original model, skills and tool settings. For older commands that had no workspace, add `--no-workspace`. For older workspace commands, add `--read-only` if writes were disabled and `--confirm-reads` if reads required approval. It reads the saved prompt and rejects unknown IDs. Both `resume` and `replay` select the latest command if you omit `--id`. For example, to approve a pending demo request after verifying its ticket, run

```sh
./target/debug/omega sessions resume --session-dir target/demo.db --id order1 \
  --demo --mcp python3 --arg "$PWD/crates/omega-mcp/tests/fixture.py" \
  --arg ok --approve KEY
```

### Use a local model

The CLI defaults to OpenAI Chat at `http://127.0.0.1:18991` with model `qwen3`. Use `--messages` for Anthropic Messages. Set `--endpoint` to the server root and `--model` to its model name. The CLI and ACP adapter read `OMEGA_API_KEY` only for HTTPS endpoints. Keep credentials out of URLs because the endpoint is part of the saved configuration.

For DashScope, use `https://dashscope.aliyuncs.com/compatible-mode/v1` for OpenAI-compatible Chat or `https://dashscope.aliyuncs.com/apps/anthropic` with `--messages` for Anthropic Messages. Set `OMEGA_API_KEY` in the process environment. The live acceptance scripts pass it only to real model stages and keep it out of saved configuration, logs, and reports.

The local test setup uses llama.cpp b13418 with Qwen3-0.6B Q8_0 GGUF. Substitute the paths to your own server and model. Files under `target/` are removed by `cargo clean`.

```sh
llama-server -m /path/to/model.gguf --host 127.0.0.1 --port 18991 \
  --no-webui --reasoning off --jinja -c 4096 -np 1 --alias qwen3
```

In a second terminal, send a prompt or run the opt-in test. The test checks that each protocol returns a tracking code supplied by a tool.

```sh
./target/debug/omega --id hello 'Describe Rust in one sentence.'
./target/debug/omega --messages --id hello-messages 'What is ownership in Rust?'
cargo test -p omega-rig --test protocols live_local -- --ignored --nocapture
```

## Context and skills

The default `FullHistory` builder includes the current run and earlier completed conversations. To bound the input, add `.context(ContextManager::new(ContextBudget::characters(8_000)))` to the runtime builder.

Omega counts Unicode scalar values in text, tool names, call IDs, and compact JSON arguments and results. The estimate excludes tool definitions and protocol overhead. Use the provider's tokenizer if you need an exact token count.

- **History.** Omega keeps the current input and the latest assistant message with all its tool results. It adds older batches and complete prior turns from newest to oldest. If the required content exceeds the budget or a batch is incomplete, the request fails before reaching the model.
- **Retrieval.** Use `.with_source(...)` to attach a read-only `ContextSource`. The built-in `LiteralContextSource` matches the original user input against host-provided documents, ignores case, and orders matches by document ID. Skill instructions stay out of the query. Matching documents share the character budget with history and summaries.
- **Summaries.** A trusted, synchronous `.with_summarizer(...)` callback receives omitted events when space remains. Omega prepends a nonempty summary if it fits. Callback errors stop the request. Keep the callback nonblocking and update `Builder::version` when its behavior changes.

`RunHandle::context_report()` returns the latest model request's budget, estimated size, event counts, retained ranges, summary flag, retrieval counts by source, and enabled skills. It returns `None` before the first model request. When history is trimmed, Omega commits `ContextTrimmed` before `ModelStarted`. The original events stay intact.

### Enable a local skill

Save this file as `.omega/skills/order-review/SKILL.md`. You can choose a different trusted root with `--skills-dir`.

```markdown
---
name: order-review
description: Check the current order status
allowed-tools: ["remote__order"]
---
Look up the order. Separate confirmed facts from details that still need verification.
```

```sh
./target/debug/omega --list-skills --json
./target/debug/omega --id order-review-1 --skill order-review \
  --mcp python3 --arg "$PWD/crates/omega-mcp/tests/fixture.py" --arg ok \
  'Check the order status.'
```

Listing skills reads metadata without opening the session directory or contacting a model. The second command needs a running model. In Rust, use `SkillCatalog::discover(root)`, `catalog.list()`, and `builder.skill(catalog.load("order-review")?)`.

Discovery is opt-in and scans one directory level. Omega rejects symlinks and duplicate names. The header accepts single-line `key: value` fields up to 8 KiB in total. Supply a name of 1–64 ASCII letters, digits, hyphens or underscores, a description, and a nonempty UTF-8 body up to 64 KiB.

Repeat `--skill` to combine skills. Their `allowed-tools` arrays intersect. Omitting the field adds no restriction and `[]` disables every tool. A skill can narrow access to host tools. It cannot register new tools, execute scripts, or bypass policy and approval. Enabled instructions go to the model in activation order and count toward the budget. The report records each skill's name, description, order, tool list, and SHA-256 digest.

## Subtasks

A host can start a child while the parent is active. The model has no built-in tool for spawning children. This example assumes the parent has access to a registered `lookup` tool.

```rust
let parent = runtime.start("orders", "Prepare a report", "report")?;
let child = runtime.start_child(
    &parent,
    Subtask::new("check", "Check the order", 3, 2).allow_tool("lookup"),
)?;
let child_id = child.run_id().clone();
let outcome = parent.wait().await?;
let results = parent.child_results()?;
```

The last two arguments to `Subtask::new` reserve model turns and tool calls. Each model start counts as a turn. Omega charges the whole batch of calls when it commits the assistant response. The parent's `used` count covers its own work, and `remaining` also subtracts all child reservations. **Reservations stay allocated even if a child finishes early or is cancelled.**

- Children start with an empty tool list and separate history. Grant a subset of the parent's tools. Skills, policy, and approvals still apply. The host decides how to use child results.
- Each parent can run four direct children concurrently by default. The root has depth zero and the default maximum depth is three. Set `Builder::subtask_limits(concurrency, depth)` to change these limits. The hard depth limit is eight.
- Once the parent enters `WaitingChildren`, it accepts no new children. Handle approval and reconciliation on each child while waiting. `wait()` waits for the entire tree and returns the parent's outcome. Cancellation propagates down the tree.
- Use `child_commands()`, `runtime.child(&parent, "check")`, and `parent_id()` to navigate. Identical child requests return the original handle. Conflicting arguments fail. `child_results()` lists completed direct children by command name.
- `subtask_report()` reads the stored tree, including IDs, depths, statuses, outcomes, and budgets. Reopening the root restores children and pending tickets. Each commit saves the tree atomically, which suits small tasks on a single host.

## Editor integration

Set your editor's command to the absolute path of `target/release/omega` and put `acp` first in its argument list, followed by any adapter options. The editor communicates over stdin and stdout using ACP v1. Omitting `acp` opens the terminal instead.

```sh
cargo build --release --locked -p omega-cli --bin omega
./target/release/omega acp --model qwen3 --endpoint http://127.0.0.1:18991 \
  --session-dir "$HOME/omega.db"
```

The adapter defaults to OpenAI Chat. Use `--protocol` to select Messages, Responses or Gemini. It accepts newline-delimited JSON-RPC messages up to 4 MiB per line. Start with `initialize`, then use `session/new` or `session/load`. Send text or embedded text resources through `session/prompt` and listen for `session/update`. Use `session/cancel` to request cancellation. Pass an empty `mcpServers` array. The adapter does not fetch resource links or expose a shell.

Save the `sessionId` returned by `session/new`. Reconnect with the same session directory and canonical working directory. Loading replays committed messages and tool status without sending a new model request. It cancels interrupted inference and pending approvals. An unresolved write blocks loading with `-32003` until you [verify the write](#recover-an-interrupted-editor-write).

### Inspect a session

These read-only methods use the stored snapshot. Pass `sessionId` and, for an unloaded session, its original absolute `cwd`. Queries leave the revision unchanged.

| Method | Returned data |
| --- | --- |
| `session/status` | Session ID, revision, event count, phase, terminal state, and `unresolvedWrite`. After a run starts, the response also includes `command` and `contextReport`. A new session starts in `idle`. |
| `session/events` | A page of committed events in run order, with `nextCursor` and `hasMore`. |
| `session/subtasks` | Session ID, revision, and the latest run's task tree. Before the first run, `root` is null. |

Omit `cursor` and `limit` to start at index 0 with a page size of 64. Both must be integers. Valid cursors range from 0 through the event count, and valid limits range from 1 through 128. Invalid values return `INVALID_PARAMS`. Follow `nextCursor` while `hasMore` is true. If the revision changes, refresh the status and rebuild the view from index 0.

### Grant file access

In ACP, file tools are off by default. Pass `--workspace-root /absolute/project` to allow read operations in that directory or a subdirectory chosen as the session's `cwd`. Add `--allow-write` to enable edits. By default each call requires a one-time approval through `session/request_permission`. The ticket lasts 300 seconds. For edits, the editor receives the prepared diff.

The SDK exposes the same tools. With a model supplied by the host, enable writes and require approval like this.

```rust
let workspace = RestrictedWorkspace::new("/absolute/project")?;
let runtime = CodingTools::new(workspace)
    .allow_write()
    .register(
        Runtime::builder(model)
            .policy(|_: &Call| true)
            .approval("owner", 300),
    )
    .build()?;
```

Paths must be relative to the workspace. Omega rejects symlink components and parent traversal. Text files must be regular UTF-8 files of at most 64 KiB with no NUL bytes.

| Tool | Behavior |
| --- | --- |
| `read_file` | Reads one text file by path. |
| `list_files` | Lists sorted paths below the requested directory, defaulting to `.`. Traversal stops at 4,096 entries, 16 levels, 512 paths, or 64 KiB of JSON output. |
| `search_text` | Searches for a literal string. Returns up to 50 matches, one-based line numbers, and 0–2 context lines. The scan budget is 4 MiB and the output limit is 64 KiB. |
| `create_file` | Creates a new file in an existing directory. Unix permissions are `0600`. An existing target blocks creation. |
| `replace_text` | Replaces a nonempty `old_text` that occurs exactly once, counting overlapping matches. The new file must fit the same size limit. |

Recursive traversal skips symlinks, `.git`, `target`, `node_modules`, `.next`, `.cache`, and `.omega-edit-*` staging files. It does not interpret `.gitignore`. Search excerpts are capped at 256 characters per line. Check `truncated` before treating results as complete.

<details>
<summary>How Omega prepares and publishes edits</summary>

After the policy check, `Executor::prepare` records the original and proposed text in `Ticket.prepared`. The executor uses that exact snapshot through `AuthorizedAction::prepared()`. The tool binding includes the canonical workspace path and, on Unix, its device and inode.

Omega writes and syncs a temporary file in the destination directory, checks the original again, and publishes by rename for replacements or by a non-overwriting hard link for creation. It then syncs the directory. Replacements preserve permissions. They change the inode, leave other hard links untouched, and may lose ACLs and extended attributes.

An external writer can still change the file between the final check and rename. Directory handles constrain paths, but another process running as the same user can move an open directory. Use a dedicated workspace for stronger isolation. A crash may leave `.omega-edit-*` files. Check for active writers and reconcile any pending operation before removing them. See the [coding tools design](docs/superpowers/specs/2026-12-19-m9-coding-tools-design.md).

</details>

## Recovery

The default store lives in memory. To survive a restart, add the [JSONL adapter](crates/omega-jsonl/src/lib.rs) to your host and pass `.store(Arc::new(JsonlStore::open(path)?))` to the builder. CLI, TUI, ACP, and SDK hosts can share one session directory from separate processes. append-only JSONL and revision checks coordinate concurrent readers and writers. Store it outside the working tree in a protected directory. Conversations, tool results, and prepared file contents are stored in plaintext.

Restart with the same session, input, and command ID. Use `Builder::version` to identify the model, workflow, target, and policy. Set `ToolSpec::binding` to identify the tool implementation. Keep the context budget, summarizer settings, retrieval sources, and skill order and contents consistent. A configuration mismatch on an unfinished run returns `Configuration`.

| Phase | What to do |
| --- | --- |
| `Waiting` | Authenticate the principal, inspect the ticket returned by `phase()`, and call `resolve(key, principal, allow)`. Configure the principal and lifetime with `approval(principal, ttl_seconds)`. |
| `Executing` | On restart, Omega can retry with the same `idempotency_key` only if the stored ticket and current executor both declare `replay_safe` and the authorization remains valid. Otherwise, verify the result externally. |
| `Reconcile` | Check the actual effect before calling `RunHandle::reconcile` with the original ticket key, principal, and result. A caught panic during execution or error classification also preserves the ticket for review. |

Cancellation cannot undo a side effect. Omega never retries a coding write automatically. The [JSONL recovery tests](crates/omega-jsonl/tests/recovery.rs) simulate restarts at commit boundaries and after an external write.

### Recover an interrupted editor write

When ACP reports `-32003`, stop the ACP process using the session directory and pause other writers. Use the original session directory, workspace root, endpoint, model, and write settings. Replace the example paths below with yours. The recovery commands open an existing session directory and do not run the model or repeat the edit.

```sh
acp_recovery() {
  ./target/release/omega acp --session-dir /outside/project/omega.db \
    --workspace-root /absolute/project --allow-write \
    --endpoint http://127.0.0.1:18991 --model qwen3 recovery "$@"
}

acp_recovery list
```

Set `SESSION_ID` and `SESSION_CWD` from the listed session. The original working directory may be below the workspace root. Write the evidence to a fresh, private file outside the workspace. It can contain the full file contents and is limited to 2 MiB.

```sh
umask 077
acp_recovery inspect --session "$SESSION_ID" --cwd "$SESSION_CWD" \
  > /outside/project/evidence.json
```

Compare the file, the prepared diff, and independent records of the write. Matching text alone cannot establish who wrote the file or whether the directory sync completed.

| Classification | Interpretation | Permitted decision |
| --- | --- | --- |
| `after` | The file matches the proposed content. | Record success only after verifying the write. |
| `before` | The original content remains, or a proposed new file is absent. | Record failure only after verifying the write did not occur. Include a nonempty reason up to 4,096 bytes. |
| `diverged` or `unavailable` | The file differs from both versions or cannot be inspected safely. | Leave the operation unresolved and investigate. |

For a verified `after` result, record success with the following command. For a verified `before` result, replace `--outcome success` with `--outcome failure --reason 'your verified reason'`.

```sh
acp_recovery resolve --session "$SESSION_ID" --cwd "$SESSION_CWD" \
  --evidence /outside/project/evidence.json --outcome success
```

Resolution rechecks the session directory, session, configuration, revision, ticket, and current file against the evidence. Stale or repeated decisions fail. A successful resolution appends one tool result and returns the run to `Ready` without modifying the file. Restart ACP with its original settings and use `session/load` to close the interrupted turn and replay the history.

A trusted SDK host with exclusive access can use `runtime.inspect_reconciliation(session)` and `runtime.reconcile_stored(session, revision, &ticket, result)` for a non-replayable operation in the latest run with no children or active driver. An expired ticket can still identify an earlier effect for reconciliation. It grants no new execution rights.

## Development

The offline checks require Cargo, rustfmt, Clippy, Python 3.11 or later, a POSIX shell, and cached dependencies. Install [mdBook 0.4.52](docs/guide/development.md#build-and-preview-the-documentation) for the documentation check. Tests use temporary directories, subprocesses, and loopback HTTP fixtures.

The repository `.cargo/config.toml` replaces the crates.io source with the `rsproxy.cn` sparse index for dependency fetching in mainland China. `Cargo.lock` still records the canonical crates.io package sources. The release and acceptance scripts run with `--offline` after dependencies have been fetched, so they do not require network access.

```sh
cargo fetch --locked
sh scripts/release-check.sh
python3 -B -m unittest discover -s scripts/tests -q
sh scripts/docs-check.sh
```

The release check runs formatting, Clippy with warnings denied, workspace tests, and doctests in order. For focused checks, run `cargo test --locked --offline -p omega-cli --test stdio --test protocol_contract --test terminal` or `cargo run --locked --offline -p omega-rig --example workspace`.

GitHub Actions runs on Linux x86_64. It audits the three lockfiles and checks Rust 1.97.1, compatibility with v1.0.0, and the workspace and standalone SDKs. It also builds the documentation, installs `omega` and runs the offline evaluation suite.

To exercise one persistent runtime with 1,000 sequential commands, run the [long-session workload](crates/omega-jsonl/examples/long_session.rs).

```sh
cargo run --locked --offline --release -p omega-jsonl --example long_session
```

It uses a temporary JSONL session directory, fixed 1 KiB inputs, an 8,000-character budget and a local model that always returns `OK`. It prints p50 and p95 latency in microseconds for each block of 50 commands, plus resident memory in KiB on Linux. It then reopens the session directory, checks all 1,000 records and replays the first command with its original run ID.

### Provider compatibility

The [provider probe](examples/provider_probe/tests/stream.rs) uses Rig 0.47.0 and a mock OpenAI Chat stream. Run `cargo test --locked --offline -p provider-probe` to check interleaved tool calls, response IDs, usage, the sample vendor field, missing finish frames, and stream cleanup. The default SDK has no Rig dependency. Only the probe enables Rig's test utilities.

The Rig adapter streams text as it arrives and emits complete tool calls after the response finishes. The [protocol tests](crates/omega-rig/tests/protocols.rs) cover both Chat and Messages with local fixtures. These checks do not establish cloud-provider behavior, remote cancellation, or billing.

### Storage and protocol compatibility

**Back up your session directory before upgrading.** JSONL reads snapshot versions 1, 2 and 3. A successful write upgrades that session to version 3, which older binaries cannot read. Offline inspection and replay leave legacy snapshots unchanged. Unknown versions return `UnsupportedSnapshotVersion`.

Version 3 keeps the current record in `sessions` and archives previous records in `session_runs`. Starting a new command archives its predecessor and updates the head in one revision-checked transaction. Later transitions rewrite only the current record. `RunStore::commit` still accepts a complete session. Custom stores inherit a full-snapshot fallback for `commit_latest`.

`Session::recovery_state()` checks event history, command uniqueness and ordering, then distinguishes empty, resumable, waiting, unresolved and completed sessions. Starting a command still loads and validates the full history, so read costs grow with session length. Trimming model inputs leaves stored history intact.

New snapshot fields use defaults for older records. A legacy run gets a run ID and reconstructable lifecycle events when first reopened. `RunStatus` uses stable snake_case names, and `Phase::as_str()` supplies ACP phase names. [`omega-protocol`](crates/omega-protocol/src/lib.rs) defines the initialization response, CLI exit codes, and JSON-RPC errors. Clients can read the stable error name in `data.code`, including `PROTOCOL_VERSION_UNSUPPORTED` for a version mismatch.

### Release checks

The workspace version is **1.14.0**. Omega uses the [Apache-2.0 license](LICENSE). The minimum supported Rust and Cargo version for Linux x86_64 is 1.97.1. The following checks run locally and do not publish artifacts.

| Check | Command | What it verifies |
| --- | --- | --- |
| [Release candidate](docs/rc-acceptance.md) | `sh scripts/rc-check.sh --output /tmp/omega-rc` | Exports the source manifest, builds in a fresh target directory, and tests the copied `omega` executable and standalone SDK host, including restart and replay. |
| [Distribution](docs/distribution-acceptance.md) | `sh scripts/dist-check.sh --rc /tmp/omega-rc --output /tmp/omega-dist` | Validates a passing rehearsal on Linux x86_64, builds source and binary archives, unpacks them, and reruns the checks. |
| [Live hosts](docs/live-acceptance.md) | `sh scripts/live-check.sh --dist /tmp/omega-dist --output /tmp/omega-live` | Checks package identity and prepares an ACP client handoff. Without the required live evidence it exits with code 2. |

Choose a new output directory for each run. The scripts clear inherited Cargo build targets, compiler wrappers, and target runners. The [distribution policy](scripts/release-policy.json) pins Rust and Cargo 1.100.1 with Python 3.13.16 for Linux x86_64. The MSRV check uses an isolated Rust/Cargo 1.97.1 toolchain and does not extend support to other platforms.

For four-protocol live acceptance, use [separate provider configurations](docs/live-acceptance.md). The legacy two-protocol check accepts an existing loopback server. Add `--enable-live --endpoint http://127.0.0.1:18991 --model qwen3 --provider-label 'server/model version'` to the live-host command. A real ACP client requires separate operator evidence. The scripts record local checks only. See the [release decision](https://github.com/zhubby/Omega/blob/main/evidence/1.14.0-linux-x86_64/engineering/release-approval.json) and [download verification](https://github.com/zhubby/Omega/blob/main/evidence/1.14.0-linux-x86_64/engineering/publication.json) on `main` for publication status.

See the [Omega mdBook](https://zhubby.github.io/Omega/) for the maintained documentation, or open the [runtime design](docs/runtime-design.md), [release readiness notes](docs/release-readiness.md), and [changelog](CHANGELOG.md) directly for design decisions and milestone history.
