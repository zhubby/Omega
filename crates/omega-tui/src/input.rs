use crate::{Result, editor::LIMIT, safe, screen::Screen};
use crossterm::event::{self, Event, KeyCode as Key, KeyEventKind, KeyModifiers as Mod};
use omega::{InputBlock, RestrictedWorkspace};
use omega_extensions::ExtensionUi;
use std::{
    io::{self, BufRead},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command, sync::mpsc};

pub enum Input {
    Line(String),
    Terminal(Event),
}
pub fn reader(fullscreen: bool) -> mpsc::Receiver<Input> {
    let (tx, rx) = mpsc::channel(64);
    std::thread::spawn(move || {
        if fullscreen {
            while let Ok(event) = event::read() {
                if tx.blocking_send(Input::Terminal(event)).is_err() {
                    break;
                }
            }
        } else {
            for line in io::stdin()
                .lock()
                .lines()
                .map_while(std::result::Result::ok)
            {
                if tx.blocking_send(Input::Line(line)).is_err() {
                    break;
                }
            }
        }
    });
    rx
}

pub fn line(
    input: Input,
    ui: &mut Screen,
    root: Option<&Path>,
    extensions: &ExtensionUi,
    active: bool,
) -> Option<String> {
    let event = match input {
        Input::Line(s) => return Some(s),
        Input::Terminal(ev) => ev,
    };
    match event {
        Event::Paste(text) => {
            let text = safe(&text.replace("\r\n", "\n").replace('\r', "\n")).replace('\t', "  ");
            // Bracketed paste is edited as text. A pasted /allow is never
            // treated as an approval, even if the operator presses Enter.
            let editor = &mut ui.editor;
            let paste_command = editor.text[..editor.cursor].trim().is_empty()
                && text.trim_start().starts_with('/');
            let paste_file = !editor.text.trim_start().starts_with('/')
                && text.split_whitespace().any(|word| word.starts_with('@'));
            if paste_command || paste_file {
                if editor.text.len() + text.len() + "/text ".len() > LIMIT {
                    editor.hint = "Prompt limit is 64 KiB".into();
                    return None;
                }
                editor.text.insert_str(0, "/text ");
                editor.cursor += "/text ".len();
            }
            editor.insert(&text);
        }
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            let ctrl = key.modifiers.contains(Mod::CONTROL);
            let alt = key.modifiers.contains(Mod::ALT);
            match key.code {
                Key::Char('d') if ctrl => return Some("/quit".into()),
                Key::Esc | Key::Char('c') if key.code == Key::Esc || ctrl => {
                    if active {
                        return Some("/cancel".into());
                    }
                    ui.editor.clear();
                }
                Key::Char('o') if ctrl => {
                    ui.folded = !ui.folded;
                    ui.scroll = 0;
                }
                Key::Char('v') if ctrl && !active => return Some("/paste-image".into()),
                Key::PageUp => ui.scroll = ui.scroll.saturating_add(8),
                Key::PageDown => ui.scroll = ui.scroll.saturating_sub(8),
                Key::Enter if !key.modifiers.contains(Mod::SHIFT) => {
                    ui.scroll = 0;
                    let text = ui.editor.submit();
                    if alt && active {
                        return Some(format!("/steer {text}"));
                    }
                    return Some(text);
                }
                Key::Char(c) if alt => {
                    let key = format!("alt+{c}");
                    if let Some(cmd) = extensions
                        .commands
                        .iter()
                        .find(|c| c.shortcut.as_deref() == Some(&key))
                    {
                        let text = ui.editor.submit();
                        return Some(format!("/ext {} {text}", cmd.name));
                    }
                }
                _ => ui.editor.key(key, root),
            }
        }
        _ => {}
    }
    None
}

/// Include only explicit workspace-relative file mentions. Shell arguments,
/// environment variables and links are never expanded.
pub fn references(text: &str, root: Option<&Path>) -> Result<String> {
    let Some(root) = root else {
        return Ok(text.into());
    };
    let mut payload = String::from(text);
    for word in text.split_whitespace() {
        let Some(name) = word.strip_prefix('@').filter(|p| !p.is_empty()) else {
            continue;
        };
        let data = RestrictedWorkspace::new(root)?.read_limited(name, LIMIT)?;
        let content = std::str::from_utf8(&data)?;
        if content.contains('\0') {
            return Err("Expected a text file".into());
        }
        payload.push_str(&format!("\n[Untrusted file {name}]\n{content}\n[/File]"));
        if payload.len() > LIMIT {
            return Err("Combined prompt exceeds 64 KiB".into());
        }
    }
    Ok(payload)
}

pub async fn clipboard() -> Result<InputBlock> {
    let (program, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        (
            "/usr/bin/osascript",
            &[
                "-e",
                "set png to the clipboard as «class PNGf»",
                "-e",
                "write png to (open for access POSIX file \"/dev/stdout\" with write permission)",
            ],
        )
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        (
            "/usr/bin/wl-paste",
            &["--no-newline", "--type", "image/png"],
        )
    } else {
        (
            "/usr/bin/xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
        )
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut bytes = vec![];
        child
            .stdout
            .take()
            .ok_or("missing clipboard output")?
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() > 4 * 1024 * 1024 || !child.wait().await?.success() {
            return Err("Expected a clipboard PNG up to 4 MiB".into());
        }
        let block = InputBlock::image_bytes("image/png", &bytes)?;
        Ok(block)
    })
    .await?
}
