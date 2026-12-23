# CLI and MCP

Build the CLI offline:

```sh
cargo build --locked --offline -p omega-cli
```

A completed command can be replayed without a model, skills directory, or MCP server.

```sh
./target/debug/omega sessions list --db target/demo.db
./target/debug/omega sessions inspect --db target/demo.db --session local
./target/debug/omega sessions replay --db target/demo.db --id order1
umask 077
./target/debug/omega sessions export --db target/demo.db > target/session.json
```

`list` prints session IDs. `inspect` prints command states and event counts. `replay` prints committed events as JSON Lines and preserves terminal exit codes. `export` includes prompts, results, configuration, and pending tickets, so keep it private.

Use `sessions resume` when a command needs a model, MCP server, skills, approval, or reconciliation.

```sh
./target/debug/omega sessions resume --db target/demo.db --id order1 \
  --demo --mcp python3 --arg "$PWD/crates/omega-mcp/tests/fixture.py" \
  --arg ok --approve KEY
```

The `--model-timeout` and `--tool-timeout` options accept positive whole seconds. MCP initialization and tool execution also have adapter deadlines. An uncertain MCP timeout preserves the original ticket and returns exit code 21 until the effect is checked.

See [Recovery and Safety](recovery.md) before approving a tool.
