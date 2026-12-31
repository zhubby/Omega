# Omega terminal

Run `omega` to open the terminal. Use `omega tui` to name the mode explicitly, or `omega --demo` to try it offline. Run these examples from a source checkout with the locked Cargo dependencies available.

```sh
cargo build --offline --locked -p omega-cli --bin omega
target/debug/omega tui --demo --tui-mode full --workspace-root .
printf 'hello\n/history\n/quit\n' | target/debug/omega tui --demo --tui-mode line
target/debug/omega tui --models-file "$HOME/.config/omega/models.json" \
  --profile local --workspace-root . --session-dir "$HOME/.local/share/omega.db"
```

The last example expects an operator-owned model catalog containing the profile `local` and an existing session directory directory. The default session directory is `omega.db` and the default session is `terminal`. Choose a private session directory outside shared repositories. Prompts, file references, images and tool results can all be persisted there in plaintext.

`--demo` echoes the prompt locally and ignores image contents. Use the regular host for actual inference. Explicit MCP, extension and summary-model settings can start processes or contact services. Apply only trusted configurations. Workspace tools are read-only by default. Adding `--allow-write` enables write requests subject to approval. `--trust-reads` skips approval for independent local reads.

## Editing and navigation

The default `--tui-mode auto` chooses full screen when both input and output are terminals and TERM is set to a nonempty value other than `dumb`. `--tui-mode line` selects line-oriented operation. Redirecting either stream forces the line fallback. Pipes take one command per line and read the next line when idle or waiting for operator input. Use trusted input because each line can be a command.

| Key in full screen | Action |
| --- | --- |
| Enter | Submit a prompt or command. A prompt entered during execution becomes a follow-up. |
| Ctrl+J or Shift+Enter | Insert a newline if the terminal reports that key separately. |
| Left, Right, Backspace, Delete | Move or delete by Unicode grapheme. |
| Home, End, Ctrl+A, Ctrl+E | Jump to the start or end of the line or entire draft. |
| Up, Down, Ctrl+R | Browse the last 128 prompts in this process or find an earlier substring match. |
| Tab | Complete a workspace path. The menu shows up to eight matches and skips symlinks. |
| Page Up, Page Down, Ctrl+O | Review recent output or toggle tool details. |
| Alt+Enter | Send a steering instruction during a run. |
| Ctrl+U, Esc, Ctrl+C | Ctrl+U clears a draft. Esc and Ctrl+C cancel the current run or clear an idle draft. |
| Ctrl+V | Stage a clipboard PNG while idle. |
| Ctrl+D | Leave the terminal. Use `/cancel` to request cancellation first if desired. |

The editor accepts 64 KiB of UTF-8 input. The full-screen transcript retains up to 2,048 entries or 512 KiB. A bracketed paste is editable before submission. Pasted commands and file mentions at the start of a fresh draft receive a visible `/text` prefix. Line mode has no bracketed-paste protection.

Type `explain @src/main.rs` to include an explicit UTF-8 workspace file with an idle prompt. Use a separate whitespace-delimited token for each path. The expanded prompt must fit 64 KiB. Those file contents go to the model. Use `/text explain @src/main.rs` to send the literal text. Queued prompts, extension templates and command arguments do not expand mentions.

## Sessions and models

- `/history` lists command IDs. `/resume [id]` replays a recorded result or continues an interrupted command. Reopen with the original session directory, session, model and tool settings.
- `/tree [query]` shows session names, parents and summaries. The optional filter applies to names and summaries. `/switch NAME` changes to an existing session.
- `/fork NAME [id]` branches through the specified completed command. `/clone NAME [summary]` copies through the latest completed command. Both select the new session and leave workspace files in place.
- `/model` lists catalog profiles. `/model ALIAS` selects a profile for subsequent prompts. Finish pending work and send or clear a staged image before switching models, switching sessions or branching.
- `/project` lists project resources loaded with `--trust-project`. `/ext` lists trusted extension commands. `/ext NAMESPACE.COMMAND [text]` or its configured Alt+letter shortcut submits an expanded prompt. Template output is always treated as model input.
- `/image PATH [prompt]` accepts one PNG, JPEG, GIF or WebP workspace file up to 4 MiB. `/paste-image [prompt]` reads one PNG up to 4 MiB from the clipboard with a five-second timeout. Supply a prompt to send immediately or leave it off to attach the image to the next prompt. `/clear-image` discards it. Select a vision-capable profile or explicitly use `--vision` with a compatible endpoint.

Clipboard support invokes the local helper directly with the operator's OS permissions. It uses `/usr/bin/wl-paste` on Wayland, `/usr/bin/xclip` on X11 and `/usr/bin/osascript` on macOS. Use `/image` if a clipboard helper is unavailable.

## While a run is active

- Review the tool arguments and any proposed edit before entering `/allow` or `/reject`. The decision is bound to the displayed approval. If asked to reconcile an uncertain external effect, inspect the actual effect before using `/reconcile JSON` to supply the verified result.
- `/steer TEXT` asks for a course correction. `/follow TEXT` schedules a follow-up. Use `/queue` to inspect pending IDs, `/edit ID TEXT` to revise one and `/withdraw ID` to remove one before delivery.
- `/status` shows recorded usage and available context estimates. Set a context window through the profile or `--context-window`. `/compact` requests compaction. `/pause KEY` and `/signal KEY` control a named wait.
- `/cancel` requests cancellation. `/help` lists the commands and `/quit` exits.

## Tests

`cargo test --offline --locked -p omega-cli --test terminal` exercises the terminal through the installed command interface. On Unix, Python 3.11+ runs a real pseudo-terminal with an isolated loopback streaming model. It checks resizing, cancellation, rejection, queue editing, terminal cleanup and process restart around an approved file edit. Clipboard integration needs a desktop session for manual verification.
