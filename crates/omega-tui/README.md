# Omega terminal

Run `omega` to open the terminal. Use `omega tui` to name the mode explicitly, or `omega --demo` to try it offline. Run these examples from a source checkout with the locked Cargo dependencies available.

The full-screen welcome page adapts the pixel octopus and gradient wordmark to the window size. Once the conversation starts, the transcript takes their place. The status bar shows the workspace and file permissions when space allows. An amber prompt marks a pending review. Line mode and redirected output stay plain text.

```sh
cargo build --offline --locked -p omega-cli --bin omega
target/debug/omega tui --demo --tui-mode full
printf 'hello\n/history\n/quit\n' | target/debug/omega tui --demo --tui-mode line
target/debug/omega tui --models-file "$HOME/.config/omega/models.json" \
  --profile local --session-dir "$HOME/.local/share/omega/sessions"
```

The last example expects an operator-owned model catalog containing the profile `local`. The default session is `terminal`. By default, Omega stores sessions under `~/.pi/agent/sessions/` in a directory scoped to the working directory. Choose a private session directory outside shared repositories. Prompts, file references, images and tool results can all be persisted there in plaintext.

`--demo` echoes the prompt locally and ignores image contents. Use the regular host for actual inference. Explicit MCP, extension and summary-model settings can start processes or contact services. Apply only trusted configurations.

## Workspace access

Omega uses the current directory unless you pass `--workspace-root DIR`. The model can list, search and read files without approval. These results go to the model. Explicit file paths can include files ignored by Git. Keep secrets outside the workspace.

Review each proposed file creation or edit, then type `/allow` or `/reject`. The flags `--trust-reads` and `--allow-write` remain valid and match the defaults.

- `--read-only` disables built-in file creation and editing. Separately configured checks or external tools can still change files after approval.
- `--confirm-reads` requires approval for each built-in read, listing and search.
- `--no-workspace` disables workspace tools, path completion and file references. Explicitly configured MCP servers and extensions remain available.

## Editing and navigation

The default `--tui-mode auto` chooses full screen when both input and output are terminals and TERM is set to a nonempty value other than `dumb`. `--tui-mode line` selects line-oriented operation. Redirecting either stream forces the line fallback. Pipes take one command per line and read the next line when idle or waiting for operator input. Use trusted input because each line can be a command.

Press **F1** or **Ctrl+G** for the shortcut reference. It uses two columns on wide screens. Scroll with Up, Down, Page Up or Page Down, or use Home and End. Esc or Ctrl+C closes the reference and returns to the same draft. While it is open, the run continues and the panel ignores typing, pastes and Enter. Close the panel before reviewing and answering an approval request.

| Key in full screen | Action |
| --- | --- |
| F1 or Ctrl+G | Toggle the shortcut reference. |
| Enter | Submit a prompt or command. A prompt entered during execution becomes a follow-up. |
| Ctrl+J or Shift+Enter | Insert a newline. Prefer Ctrl+J when the terminal sends Shift+Enter as Enter. |
| Left, Right or Ctrl+B, Ctrl+F | Move by one Unicode grapheme. Backspace and Delete erase one grapheme. |
| Ctrl+Left, Ctrl+Right | Move across whitespace and one word. Words are separated by whitespace. |
| Ctrl+W, Ctrl+Delete | Delete the previous or next word. Ctrl+Backspace also deletes the previous word if the terminal distinguishes it. |
| Ctrl+K | Delete to the end of the current line. At the end of a line, join the next one. |
| Home, End | Jump to the start or end of the current line. |
| Ctrl+A, Ctrl+E | Jump to the start or end of the whole draft. |
| Up, Down or Ctrl+P, Ctrl+N | Browse the last 128 prompts in this process. Moving past the newest one restores the draft. |
| Ctrl+R | Find an earlier prompt containing the draft. Repeat to continue searching. |
| Tab | Complete a workspace path. The menu shows up to eight matches and skips symlinks. |
| Page Up, Page Down | Scroll through recent output. |
| Ctrl+L | Jump to the latest output and redraw without clearing the draft or conversation. |
| Ctrl+O | Toggle tool details. |
| Alt+Enter | Send a steering instruction during a run. |
| Ctrl+U, Esc, Ctrl+C | Ctrl+U clears a draft. Esc and Ctrl+C cancel the current run or clear an idle draft. |
| Ctrl+V | Stage a clipboard PNG while idle. |
| Ctrl+D | Leave the terminal. Use `/cancel` to request cancellation first if desired. |

The editor accepts 64 KiB of UTF-8 input. The full-screen transcript retains up to 2,048 entries or 512 KiB. A bracketed paste is editable before submission. Pasted commands and file mentions at the start of a fresh draft receive a visible `/text` prefix. Line mode has no bracketed-paste protection.

Type `explain @src/main.rs` to include an explicit UTF-8 workspace file with an idle prompt. Use a separate whitespace-delimited token for each path. The expanded prompt must fit 64 KiB. Those file contents go to the model. Use `/text explain @src/main.rs` to send the literal text. Queued prompts, extension templates and command arguments do not expand mentions.

## Sessions and models

The terminal reads [global configuration](../../docs/guide/cli-and-mcp.md#global-configuration) at startup. Use `omega tui --config PATH` to select another TOML file or `omega tui --no-config` to skip it.

- `/history` lists command IDs. `/resume [id]` replays a recorded result or continues an interrupted command. Reopen with the original session directory, session, model and tool settings.
- `/tree [query]` shows session names, parents and summaries. The optional filter applies to names and summaries. `/switch NAME` changes to an existing session.
- `/fork NAME [id]` branches through the specified completed command. `/clone NAME [summary]` copies through the latest completed command. Both select the new session and leave workspace files in place.
- `/model` shows the configured model or lists catalog profiles. `/model ALIAS` selects a profile for subsequent prompts. Finish pending work and send or clear a staged image before switching models, switching sessions or branching.
- `/project` lists project resources loaded with `--trust-project`. `/ext` lists trusted extension commands. `/ext NAMESPACE.COMMAND [text]` or its configured Alt+letter shortcut submits an expanded prompt. Template output is always treated as model input.
- `/image PATH [prompt]` accepts one PNG, JPEG, GIF or WebP workspace file up to 4 MiB. `/paste-image [prompt]` reads one PNG up to 4 MiB from the clipboard with a five-second timeout. Supply a prompt to send immediately or leave it off to attach the image to the next prompt. `/clear-image` discards it. Select a vision-capable profile or explicitly use `--vision` with a compatible endpoint.

Clipboard support invokes the local helper directly with the operator's OS permissions. It uses `/usr/bin/wl-paste` on Wayland, `/usr/bin/xclip` on X11 and `/usr/bin/osascript` on macOS. Use `/image` if a clipboard helper is unavailable.

## While a run is active

- Review the tool arguments and any proposed edit before entering `/allow` or `/reject`. The decision is bound to the displayed approval. If asked to reconcile an uncertain external effect, inspect the actual effect before using `/reconcile JSON` to supply the verified result.
- `/steer TEXT` asks for a course correction. `/follow TEXT` schedules a follow-up. Use `/queue` to inspect pending IDs, `/edit ID TEXT` to revise one and `/withdraw ID` to remove one before delivery.
- `/status` shows recorded usage and available context estimates. Set a context window through the profile or `--context-window`. `/compact` requests compaction. `/pause KEY` and `/signal KEY` control a named wait.
- `/cancel` requests cancellation. `/help` lists the commands and `/quit` exits.

## Tests

`cargo test --offline --locked -p omega-tui -p omega-cli --lib --test terminal` checks the editor and terminal. On Unix, Python 3.11+ runs a real pseudo-terminal with an isolated loopback streaming model. It checks shortcuts, Unicode editing, resizing, cancellation, rejection, queue editing, terminal cleanup and process restart around an approved file edit. Clipboard integration needs a desktop session for manual verification.
