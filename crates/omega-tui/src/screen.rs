//! Full-screen rendering. Line mode never emits styling or the welcome artwork.
mod shortcuts;

use crate::{brand, editor::Editor, safe};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{DisableBracketedPaste, EnableBracketedPaste},
    execute, queue,
    style::{Color, Print, ResetColor, SetBackgroundColor as Bg, SetForegroundColor as Fg},
    terminal::{
        self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate,
        EnterAlternateScreen, LeaveAlternateScreen,
    },
};
use omega::RunStatus;
use shortcuts::ShortcutPanel;
use std::{
    collections::VecDeque,
    io::{self, Write},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub const fn rgb(hex: u32) -> Color {
    Color::Rgb {
        r: (hex >> 16) as u8,
        g: (hex >> 8) as u8,
        b: hex as u8,
    }
}

const INK: Color = rgb(0x100f29);
const PANEL: Color = rgb(0x201e46);
const TEXT: Color = rgb(0xe9e9ff);
const SOFT: Color = rgb(0xaaa9cd);
const DIM: Color = rgb(0x8585ad);
const LILAC: Color = rgb(0xb6a2ff);
const AMBER: Color = rgb(0xffcd89);
const ROSE: Color = rgb(0xff8fa7);
pub const MINT: Color = rgb(0x43f3da);
pub const SKY: Color = rgb(0x22b6ff);
pub const VIOLET: Color = rgb(0x9071ff);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Answer,
    Note,
    Tool,
    Result,
    Approval,
    Error,
}

struct Entry {
    role: Role,
    text: String,
}

pub struct Screen {
    pub fullscreen: bool,
    pub editor: Editor,
    pub session: String,
    pub model: String,
    pub workspace: Option<String>,
    pub access: String,
    pub status: Option<(RunStatus, String)>,
    pub folded: bool,
    pub scroll: usize,
    pub shortcuts: Option<ShortcutPanel>,
    rows: VecDeque<Entry>,
    bytes: usize,
    welcome_size: Option<(usize, usize, usize)>,
}

impl Drop for Screen {
    fn drop(&mut self) {
        if self.fullscreen {
            #[cfg(unix)]
            let _ = execute!(io::stdout(), crossterm::event::PopKeyboardEnhancementFlags);
            let _ = execute!(
                io::stdout(),
                EndSynchronizedUpdate,
                ResetColor,
                Show,
                DisableBracketedPaste,
                LeaveAlternateScreen
            );
            let _ = terminal::disable_raw_mode();
        }
    }
}

/// Position the cursor using the same graphemes and line breaks as the rendered text.
fn layout(text: &str, width: usize, cursor: usize) -> (Vec<String>, (usize, usize)) {
    let mut rows = vec![];
    let mut row = String::new();
    let mut col = 0;
    let mut position = None;
    for (offset, g) in text.grapheme_indices(true) {
        let w = g.width();
        if g != "\n" && col + w > width && col > 0 {
            rows.push(std::mem::take(&mut row));
            col = 0;
        }
        if position.is_none() && offset >= cursor {
            position = Some((col, rows.len()));
        }
        if g == "\n" {
            rows.push(std::mem::take(&mut row));
            col = 0;
        } else {
            row.push_str(g);
            col += w;
        }
    }
    let position = position.unwrap_or((col, rows.len()));
    rows.push(row);
    (rows, position)
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    layout(text, width, 0).0
}

fn clipped(text: &str, width: usize) -> String {
    let mut used = 0;
    safe(text)
        .replace(['\n', '\t'], " ")
        .graphemes(true)
        .take_while(|g| {
            used += g.width();
            used <= width
        })
        .collect()
}

fn path_tail(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut used = 1;
    let mut start = text.len();
    for (i, g) in text.grapheme_indices(true).rev() {
        used += g.width();
        if used > width {
            break;
        }
        start = i;
    }
    format!("…{}", &text[start..])
}

/// Compose the entire frame before flushing, keeping styled spans within their row.
pub struct Frame {
    pub width: usize,
    height: usize,
    data: Vec<u8>,
}

impl Frame {
    fn new(width: usize, height: usize, from_row: usize) -> io::Result<Self> {
        let mut data = Vec::new();
        queue!(
            data,
            BeginSynchronizedUpdate,
            Hide,
            Bg(INK),
            MoveTo(0, from_row as u16),
            Clear(ClearType::FromCursorDown)
        )?;
        Ok(Self {
            width,
            height,
            data,
        })
    }

    fn span(&mut self, x: usize, y: usize, fg: Color, bg: Color, text: &str) -> io::Result<()> {
        if y < self.height && x < self.width && !text.is_empty() {
            let text = clipped(text, self.width - x);
            queue!(
                self.data,
                MoveTo(x as u16, y as u16),
                Bg(bg),
                Fg(fg),
                Print(text)
            )?;
        }
        Ok(())
    }

    pub fn pixel(
        &mut self,
        x: usize,
        y: usize,
        top: Option<Color>,
        bottom: Option<Color>,
    ) -> io::Result<()> {
        if top.is_none() && bottom.is_none() {
            return Ok(());
        }
        self.span(x, y, top.unwrap_or(INK), bottom.unwrap_or(INK), "▀")
    }

    pub fn center(&mut self, y: usize, color: Color, text: &str) -> io::Result<()> {
        self.span(
            self.width.saturating_sub(text.width()) / 2,
            y,
            color,
            INK,
            text,
        )
    }

    pub fn keys(&mut self, y: usize, keys: &[(&str, &str)], centered: bool) -> io::Result<()> {
        let gap = if self.width >= 70 { 4 } else { 2 };
        let mut length = 0;
        let mut count = 0;
        for &(key, label) in keys {
            let next = length + if count > 0 { gap } else { 0 } + key.width() + label.width();
            if next > self.width.saturating_sub(4) {
                break;
            }
            length = next;
            count += 1;
        }
        let mut x = if centered {
            (self.width - length) / 2
        } else {
            2
        };
        for &(key, label) in &keys[..count] {
            self.span(x, y, if centered { MINT } else { LILAC }, INK, key)?;
            x += key.width();
            self.span(x, y, SOFT, INK, label)?;
            x += label.width() + gap;
        }
        Ok(())
    }

    fn finish(mut self, x: usize, y: usize) -> io::Result<Vec<u8>> {
        let col = x.min(self.width.saturating_sub(1));
        let row = y.min(self.height.saturating_sub(1));
        queue!(
            self.data,
            ResetColor,
            MoveTo(col as u16, row as u16),
            Show,
            EndSynchronizedUpdate
        )?;
        Ok(self.data)
    }
}

impl Screen {
    pub fn new(fullscreen: bool) -> io::Result<Self> {
        let ui = Self {
            fullscreen,
            editor: Editor::default(),
            session: String::new(),
            model: String::new(),
            workspace: None,
            access: String::new(),
            status: None,
            folded: true,
            scroll: 0,
            shortcuts: None,
            rows: VecDeque::new(),
            bytes: 0,
            welcome_size: None,
        };
        if fullscreen {
            terminal::enable_raw_mode()?;
            execute!(
                io::stdout(),
                EnterAlternateScreen,
                EnableBracketedPaste,
                Hide
            )?;
            // Terminals supporting CSI u can distinguish Shift+Enter and Ctrl+Backspace.
            #[cfg(unix)]
            execute!(
                io::stdout(),
                crossterm::event::PushKeyboardEnhancementFlags(
                    crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                )
            )?;
        }
        Ok(ui)
    }

    pub fn redraw(&mut self) {
        self.scroll = 0;
        self.welcome_size = None;
    }

    pub fn write(&mut self, text: &str, role: Role) {
        let clean = safe(text);
        if !self.fullscreen {
            print!("{clean}");
            let _ = io::stdout().flush();
            return;
        }
        for segment in clean.split_inclusive('\n') {
            let mut rest = segment;
            while !rest.is_empty() {
                let end = rest.floor_char_boundary(rest.len().min(4096));
                if self.rows.back().is_none_or(|last| {
                    last.role != role || last.text.ends_with('\n') || last.text.len() + end > 4096
                }) {
                    self.rows.push_back(Entry {
                        role,
                        text: String::new(),
                    });
                }
                self.bytes += end;
                self.rows.back_mut().unwrap().text.push_str(&rest[..end]);
                rest = &rest[end..];
            }
            while self.rows.len() > 2048 || self.bytes > 512 * 1024 {
                self.bytes -= self.rows.pop_front().unwrap().text.len();
            }
        }
    }

    pub fn message(&mut self, role: Role, text: impl AsRef<str>) {
        self.write(&format!("{}\n", text.as_ref()), role);
    }

    pub fn line(&mut self, message: impl AsRef<str>) {
        self.message(Role::Note, message);
    }

    fn header(&self, frame: &mut Frame, y: usize) -> io::Result<()> {
        let w = frame.width;
        frame.span(2, y, MINT, INK, "Ω")?;
        frame.span(5, y, TEXT, INK, "Omega")?;
        let title = if w >= 68 {
            format!("v{}   ╱   {}", env!("CARGO_PKG_VERSION"), self.session)
        } else {
            self.session.clone()
        };
        let model = clipped(&self.model, w.saturating_sub(16) / 2);
        let right = w.saturating_sub(model.width() + 2);
        frame.span(12, y, SOFT, INK, &clipped(&title, right.saturating_sub(17)))?;
        if !model.is_empty() {
            frame.span(right - 2, y, SKY, INK, "◆")?;
            frame.span(right, y, TEXT, INK, &model)?;
        }
        Ok(())
    }

    fn transcript(&mut self, frame: &mut Frame, top: usize, height: usize) -> io::Result<()> {
        let pad = if frame.width >= 62 { 3 } else { 1 };
        let width = frame.width.saturating_sub(2 * pad + 3).max(1);
        let mut lines = Vec::new();
        let mut hidden = false;
        for (i, entry) in self.rows.iter().enumerate().rev() {
            if lines.len() >= height.saturating_add(self.scroll) {
                break;
            }
            if self.folded && entry.role == Role::Tool {
                if !hidden {
                    lines.push((entry.role, true, "… tool output · Ctrl+O".into()));
                }
                hidden = true;
                continue;
            }
            hidden = false;
            let first = i == 0 || self.rows[i - 1].role != entry.role;
            let text = entry.text.trim_end_matches('\n').replace('\t', "  ");
            lines.extend(
                wrap(&text, width)
                    .into_iter()
                    .enumerate()
                    .rev()
                    .map(|(n, line)| (entry.role, first && n == 0, line)),
            );
            if first && i > 0 && matches!(entry.role, Role::User | Role::Answer | Role::Approval) {
                lines.push((Role::Note, false, String::new()));
            }
        }
        self.scroll = self.scroll.min(lines.len().saturating_sub(height));
        for (row, (role, first, text)) in lines
            .into_iter()
            .skip(self.scroll)
            .take(height)
            .rev()
            .enumerate()
        {
            let (mark, accent, ink) = match role {
                Role::User => ("❯", SKY, TEXT),
                Role::Answer => ("Ω", MINT, TEXT),
                Role::Note => ("·", DIM, SOFT),
                Role::Tool => ("└", VIOLET, LILAC),
                Role::Result => ("◇", LILAC, SOFT),
                Role::Approval => ("!", AMBER, TEXT),
                Role::Error => ("×", ROSE, ROSE),
            };
            let y = top + row;
            let bg = if role == Role::User { PANEL } else { INK };
            if bg != INK {
                frame.span(
                    pad - 1,
                    y,
                    ink,
                    bg,
                    &" ".repeat(frame.width.saturating_sub(2 * pad - 2)),
                )?;
            }
            if first || role == Role::Approval {
                frame.span(pad, y, accent, bg, if first { mark } else { "│" })?;
            }
            frame.span(pad + 3, y, ink, bg, &text)?;
        }
        Ok(())
    }

    fn status_bar(&self, frame: &mut Frame, y: usize, state: Option<&RunStatus>) -> io::Result<()> {
        let w = frame.width;
        let (status, color) = if !self.editor.hint.is_empty() {
            (self.editor.hint.as_str(), LILAC)
        } else {
            let color = match state {
                Some(RunStatus::WaitingApproval | RunStatus::WaitingReconcile) => AMBER,
                Some(RunStatus::Failed | RunStatus::Cancelled) => ROSE,
                Some(RunStatus::Running | RunStatus::Queued) => SKY,
                _ => MINT,
            };
            (
                self.status
                    .as_ref()
                    .map_or("Ready", |(_, label)| label.as_str()),
                color,
            )
        };
        frame.span(2, y, color, INK, "●")?;
        frame.span(4, y, SOFT, INK, &clipped(status, w.saturating_sub(6)))?;
        let remaining = w.saturating_sub(10 + status.width());
        let access = if self.workspace.is_some() {
            &self.access
        } else {
            "Workspace off"
        };
        if remaining >= access.width() {
            let x = w - 2 - access.width();
            frame.span(x, y, LILAC, INK, access)?;
            if let Some(root) = &self.workspace {
                let room = remaining.saturating_sub(access.width() + 5);
                if room >= 6 {
                    let tail = path_tail(root, room);
                    frame.span(x - 5 - tail.width(), y, SOFT, INK, &tail)?;
                    frame.span(x - 3, y, DIM, INK, "·")?;
                }
            }
        }
        Ok(())
    }

    fn render(&mut self, cols: usize, rows: usize) -> io::Result<Vec<u8>> {
        let w = cols.max(1);
        let h = rows.max(1);
        if let Some(panel) = &mut self.shortcuts {
            self.welcome_size = None;
            return panel.render(w, h, self.status.as_ref().map(|(state, _)| state));
        }
        let roomy = w >= 60 && h >= 16;
        let top = if roomy {
            3
        } else if h >= 7 {
            2
        } else {
            0
        };
        let indent = if roomy {
            6
        } else if w >= 8 {
            4
        } else {
            0
        };
        let width = w.saturating_sub(indent + if roomy { 4 } else { 1 }).max(1);
        let (input, (cx, cy)) = layout(&self.editor.text, width, self.editor.cursor);
        let bottom = if roomy {
            3
        } else if h >= 3 {
            1
        } else {
            0
        };
        let above = if roomy {
            2
        } else if h >= 5 {
            1
        } else {
            0
        };
        let max_lines = h.saturating_sub(top + bottom + above + 2).max(1);
        let count = input.len().min(max_lines);
        let start = (cy + 1).saturating_sub(count);
        let editor_y = h.saturating_sub(count + bottom);
        let height = editor_y.saturating_sub(top + above);
        let status_y = editor_y.saturating_sub(above);
        // Keep the static artwork on screen while editing the first prompt.
        let welcome = self.rows.is_empty().then_some((w, h, height));
        let reuse = welcome.is_some() && welcome == self.welcome_size;
        let mut frame = Frame::new(w, h, if reuse { status_y } else { 0 })?;
        if !reuse && top > 0 {
            self.header(&mut frame, top - 2)?;
        }
        if welcome.is_some() {
            self.scroll = 0;
            if !reuse {
                brand::welcome(&mut frame, top, height, self.workspace.is_some())?;
            }
        } else {
            self.transcript(&mut frame, top, height)?;
        }
        self.welcome_size = welcome;
        let state = self.status.as_ref().map(|(state, _)| state);
        let waiting = matches!(
            state,
            Some(RunStatus::WaitingApproval | RunStatus::WaitingReconcile)
        );
        if above > 0 {
            self.status_bar(&mut frame, status_y, state)?;
        }
        let pad = if roomy { 2 } else { 0 };
        let edge = if waiting { AMBER } else { MINT };
        for row in 0..count + if roomy { 2 } else { 0 } {
            let y = editor_y + row - usize::from(roomy);
            frame.span(pad, y, TEXT, PANEL, &" ".repeat(w - 2 * pad))?;
            frame.span(pad, y, edge, PANEL, "▎")?;
        }
        if indent > 0 {
            frame.span(indent - 2, editor_y, edge, PANEL, "❯")?;
        }
        if self.editor.text.is_empty() {
            let prompt = if waiting {
                "Review the request above"
            } else {
                "Ask Omega anything…"
            };
            frame.span(
                indent + 1,
                editor_y,
                DIM,
                PANEL,
                &clipped(prompt, width.saturating_sub(1)),
            )?;
        }
        for (i, line) in input.iter().skip(start).take(count).enumerate() {
            frame.span(indent, editor_y + i, TEXT, PANEL, line)?;
        }
        if bottom > 0 {
            let keys: &[(&str, &str)] = if self.scroll > 0 {
                &[
                    ("PgUp", " older"),
                    ("PgDn", " newer"),
                    ("Ctrl+L", " latest"),
                    ("F1", " keys"),
                ]
            } else if state == Some(&RunStatus::WaitingApproval) && w < 32 {
                &[("/allow", ""), ("/reject", "")]
            } else if state == Some(&RunStatus::WaitingApproval) {
                &[
                    ("/allow", " approve"),
                    ("/reject", " deny"),
                    ("Esc", " cancel"),
                    ("F1", " keys"),
                ]
            } else if state == Some(&RunStatus::WaitingReconcile) {
                &[
                    ("/reconcile", " JSON"),
                    ("PgUp", " review"),
                    ("F1", " keys"),
                ]
            } else if matches!(
                state,
                Some(RunStatus::Running | RunStatus::Queued | RunStatus::WaitingChildren)
            ) {
                &[
                    ("Enter", " follow up"),
                    ("Alt+Enter", " steer"),
                    ("Esc", " cancel"),
                    ("F1", " keys"),
                ]
            } else if w < 72 {
                &[
                    ("Enter", " send"),
                    ("F1", " keys"),
                    ("Ctrl+J", " newline"),
                    ("Ctrl+R", " history"),
                ]
            } else {
                &[
                    ("Enter", " send"),
                    ("Ctrl+J", " newline"),
                    ("F1", " keys"),
                    ("Ctrl+R", " history"),
                    ("Ctrl+O", " tools"),
                ]
            };
            frame.keys(h - bottom.min(2), keys, false)?;
        }
        frame.finish(indent + cx, editor_y + cy - start)
    }

    pub fn draw(&mut self) -> io::Result<()> {
        if !self.fullscreen {
            return Ok(());
        }
        let (cols, rows) = terminal::size()?;
        let data = self.render(cols.into(), rows.into())?;
        let mut out = io::stdout().lock();
        out.write_all(&data)?;
        out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(ui: &mut Screen, width: usize, height: usize) -> String {
        String::from_utf8(ui.render(width, height).unwrap()).unwrap()
    }

    #[test]
    fn wraps_wide_text_without_splitting_graphemes() {
        assert_eq!(wrap("ab中文\nxy", 4), ["ab中", "文", "xy"]);
        assert_eq!(clipped("汉字x", 3), "汉");
        assert_eq!(clipped("\x1b[0m\ntext", 20), "[0m text");
        assert_eq!(path_tail("~/项目/终端", 6), "…/终端");
        assert_eq!(layout("a👩‍💻", 3, "a👩‍".len()).1, (3, 0));
        assert_eq!(layout("a\nb", 1, 1).1, (1, 0));
    }

    #[test]
    fn welcome_stays_in_place_until_resize_or_first_message() {
        let mut ui = Screen::new(false).unwrap();
        ui.workspace = Some("~/projects/omega".into());
        ui.access = "Ask to write".into();
        let initial = render(&mut ui, 88, 26);
        for text in ["▀", "Ready", "Ask to write", "@file"] {
            assert!(initial.contains(text));
        }
        ui.editor.insert("中文草稿");
        ui.scroll = 8;
        let typing = render(&mut ui, 88, 26);
        assert!(!typing.contains('▀'));
        assert!(typing.contains("中文草稿"));
        assert_eq!(ui.scroll, 0);
        assert!(render(&mut ui, 48, 19).contains('▀'));
        ui.rows.push_back(Entry {
            role: Role::User,
            text: "first question".into(),
        });
        let chat = render(&mut ui, 88, 26);
        assert!(!chat.contains('▀'));
        assert!(chat.contains("first question"));
    }

    #[test]
    fn tool_output_folds_and_approval_actions_fit_a_narrow_window() {
        let mut ui = Screen::new(false).unwrap();
        ui.rows.push_back(Entry {
            role: Role::Tool,
            text: "tool details".into(),
        });
        let folded = render(&mut ui, 88, 26);
        assert!(folded.contains("… tool output"));
        assert!(!folded.contains("tool details"));
        ui.folded = false;
        ui.status = Some((RunStatus::WaitingApproval, "Approval required".into()));
        let expanded = render(&mut ui, 24, 12);
        for text in ["tool details", "/allow", "/reject"] {
            assert!(expanded.contains(text));
        }
    }

    #[test]
    fn cursor_follows_wide_character_to_the_next_line() {
        let mut ui = Screen::new(false).unwrap();
        ui.editor.insert(&("a".repeat(42) + "中"));
        ui.editor.cursor = 42;
        let output = render(&mut ui, 48, 19);
        assert!(output.contains("\x1b[18;5H\x1b[?25h"));
        for (width, height) in [(1, 1), (7, 4), (8, 7)] {
            render(&mut ui, width, height);
        }
    }
}
