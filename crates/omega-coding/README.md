# omega-coding

`CodingHost` registers the same workspace tools in an embedded Omega runtime,
CLI or ACP host. The default catalog is read-only. The host chooses the policy,
approval principal and persistence layer.

```rust
use omega::{Builder, Call};
use omega_coding::{CodingHost, is_coding_tool};
use std::path::Path;

fn register(builder: Builder, root: &Path, checks: &Path) -> Result<Builder, String> {
    let host = CodingHost::new(root)?
        .allow_write()
        .with_checks_file(checks)?;
    Ok(host.register(builder
        .policy(|call: &Call| is_coding_tool(&call.name))
        .approval("owner", 300)
        .approval_when(|_, caps| caps.is_side_effecting())
        .parallel_reads(4)))
}
```

Omit `allow_write()` to disable file mutation tools. Omit `with_checks_file()`
to disable process execution. A named check can change files even when file
mutation tools are disabled. For an older session that used the original
catalog, register its original `omega::CodingTools` configuration when resuming.

## Workspace tools

Paths are workspace-relative. Symbolic links, parent traversal, binary text
and non-UTF-8 text are rejected. Review `truncated` before assuming a complete
list, search or page.

| Tool | Behavior |
| --- | --- |
| `read_file` | Return a whole file up to 64 KiB. |
| `read_lines` | Read a file up to 4 MiB. Use one-based `start` and optional `limit` (default 200, maximum 1,000). The JSON page fits in 64 KiB. Continue with `next_start` and `next_offset` as `start` and `offset`. The offset counts UTF-8 bytes within a long line. |
| `list_files` | Traverse up to 16 levels and 4,096 entries, returning at most 512 files per page. |
| `search_text` | Find literal text or set `regex` to true for a Rust regular expression within a 4 MiB scan budget. Return up to 50 matching lines per page, with up to two lines of context per side and 256 characters per excerpt. |
| `create_file` | Create a file in an existing directory. |
| `replace_text` | Replace one unique literal match. |
| `edit_file` | Supply `path` and 1–32 `edits` containing `old_text` and `new_text`. Every match must be unique and disjoint in the original. |

Each write prepares one before/after snapshot, checks for intervening changes
and publishes the result in a single file operation. The original and final
files must each fit in 64 KiB by default. Opt into `allow_large_edits()`
alongside `allow_write()` to raise the `edit_file` limit to 4 MiB. Each
old and new patch string still has a 64 KiB limit. Approval and recovery
include complete file snapshots, which can significantly grow the database.

`list_files` and `search_text` accept a workspace-relative `glob`, a page
`limit` and a zero-based `offset`. For example, search with
`{"glob":"src/**/*.rs","query":"^pub fn ","regex":true,"limit":10}`.
Send the returned `next_offset` as `offset` with the same filters.
Each page scans the current files again, so results can shift if files
change. If `truncated` is true and there is no `next_offset`, narrow the
search or inspect matching files with `read_lines`. Use `legacy_search()`
to resume sessions opened with the v1.9 host catalog.

Recursive discovery skips `.git`, `target`, `node_modules`, `.next`, `.cache` and
`.omega-edit-*`. Each scan reads nested workspace `.gitignore` rules, including
negations, with a 64 KiB limit per rule file and 256 KiB in total. Unsafe or
unreadable rule files fail the scan. Global Git configuration is ignored.
Explicit file paths bypass discovery filters. Use policy to restrict access.

## Named checks

Keep the policy and executables in trusted locations outside every workspace
the host can edit. When sessions work under a common writable ancestor, use
`with_checks_file_for_root(checks, workspace_root)` to enforce that boundary
across sibling directories. A JSON policy may contain 1–32 checks and must
fit in 64 KiB. Use absolute executable paths. Names are unique and contain
1–64 ASCII letters, digits, hyphens or underscores.

```json
{
  "checks": [
    {
      "name": "test",
      "program": "/usr/bin/make",
      "args": ["test"],
      "timeout_seconds": 60
    }
  ]
}
```

The model calls `run_check` with `{"name":"test"}`. The approved payload
includes the exact program, arguments, workspace and timeout. Arguments
default to an empty list and the timeout defaults to 60 seconds (1–3,600).
Only one check runs per registered executor at a time. The process starts
in the workspace with closed stdin and a cleared environment. On Unix,
`PATH` contains the program's directory, `/usr/bin` and `/bin`. Toolchains
that require a home directory or other variables need a trusted wrapper.

To let the model select a specific test and package, declare typed slots in
the trusted check. Place the slot in its own argument. For example, use the
following entry with a host-managed test wrapper.

```json
{
  "name": "unit",
  "program": "/opt/omega/bin/test-wrapper",
  "args": ["-p", "{package}", "{test}", "--", "--exact"],
  "parameters": {"package": "package_name", "test": "test_name"}
}
```

Call with `{"name":"unit","params":{"package":"demo-app","test":"math::sum"}}`.
Approval displays the final arguments, and execution checks them again.
Supply every declared key and no others. Up to eight parameters are allowed.
Values are at most 256 ASCII characters and begin with a letter, digit or
underscore. The remaining characters may also include hyphens. Test names
additionally allow periods and colons. Each value becomes one argument.
Use these slots for selectors only. Never place them in options that
interpret code, paths or shell commands.

**Checks run with the host user's OS permissions.** Build scripts and tests
can execute project code, access secrets or use the network. Isolate
untrusted projects at the OS level. Keep secrets out of arguments, output
and approval records. Treat all tool output as untrusted text.

Stdout and stderr progress is transient. The recorded result contains
`success`, `exit_code`, `stdout`, `stderr` and `truncated`. Each stream is capped
at 24 KiB, accounting for JSON escaping. A nonzero exit is a completed check
with `success: false`. A timeout, process signal or uncertain interruption
requires host reconciliation. Inspect side effects before resolving the
ticket. Checks are never automatically replayed. Omega requests termination
of the child and, on Unix, its process group. Detached descendants can survive.
