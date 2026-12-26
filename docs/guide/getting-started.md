# Getting Started

## Start the terminal

From the repository root, fetch the locked dependencies and build the current source. This produces one executable for the terminal, single prompts, editor integration and evaluations.

```sh
cargo fetch --locked
cargo build --locked --offline -p omega-cli --bin omega
./target/debug/omega --demo
```

Enter a message to see a local echo, type `/help` for commands, then `/quit` to exit. Run `./target/debug/omega` without `--demo` to connect to your [configured model](model-login.md). See [CLI and MCP](cli-and-mcp.md) for other commands.

The [published 1.14.0 archive](../distribution-acceptance.md#verify) still ships separate executables. For that release, use `omega-tui`, `omega-acp` and `omega-evals` in place of `omega tui`, `omega acp` and `omega evals`.

## Run the SDK example

The SDK can run entirely offline with a scripted model.

```sh
cargo run --locked --offline -p omega --example order
```

The example follows this event sequence:

```text
Started → Assistant → ToolResult → Assistant → Ended
```

Use the [standalone SDK host](https://github.com/zhubby/Omega/blob/main/examples/rc_host/Cargo.toml) as a reference for consuming Omega from another Cargo workspace.

## Requirements

- A Rust toolchain that supports the 2024 edition
- Cargo dependencies available locally for offline verification
- Python 3 for the MCP and acceptance fixtures
- A Tokio runtime kept alive until active work completes

## Dependency mirror

The repository includes `.cargo/config.toml`, which uses the `rsproxy.cn` sparse index as the crates.io replacement. This speeds up dependency downloads in mainland China while keeping package identities and `Cargo.lock` entries canonical. Set a higher-precedence Cargo configuration or use another `CARGO_HOME` when you need a different registry.

## Concepts

A session contains ordered commands. Each command has a stable ID and a user input. Reusing an ID with the same input reopens the stored result and preserves the original run ID. Reusing it with different input returns `CommandConflict`. Starting another command while a previous command is active returns `Busy`.

Dropping a handle does not stop an active driver. Completed handles release their cached history after the last owner drops them. Persistent storage remains the source of truth.
