//! Keyboard reference with its own scroll position, independent of the conversation.
use super::{AMBER, Frame, INK, LILAC, MINT, PANEL, SKY, SOFT, TEXT, wrap};
use crossterm::{event::KeyCode, queue, style::ResetColor, terminal::EndSynchronizedUpdate};
use omega::RunStatus;
use std::io;

type Binding = (&'static str, &'static str);
const GROUPS: &[(&str, &[Binding])] = &[
    (
        "Compose",
        &[
            ("Enter", "Send or follow up"),
            ("Ctrl+J", "New line"),
            ("Shift+Enter", "New line if supported"),
            ("Tab", "Complete a path"),
            ("Ctrl+V", "Attach PNG when idle"),
            ("Ctrl+U", "Clear draft"),
        ],
    ),
    (
        "Edit",
        &[
            ("Ctrl+B / F", "Move one character"),
            ("Ctrl+← / →", "Move one word"),
            ("Ctrl+W", "Delete previous word"),
            ("Ctrl+Delete", "Delete next word"),
            ("Ctrl+K", "Delete to line end"),
            ("Home / End", "Line start / end"),
            ("Ctrl+A / E", "Draft start / end"),
        ],
    ),
    (
        "History & view",
        &[
            ("↑ / ↓", "Browse prompts"),
            ("Ctrl+P / N", "Previous / next"),
            ("Ctrl+R", "Find earlier match"),
            ("PgUp / PgDn", "Scroll conversation"),
            ("Ctrl+L", "Jump to latest"),
            ("Ctrl+O", "Toggle tool details"),
        ],
    ),
    (
        "Session",
        &[
            ("Alt+Enter", "Steer active run"),
            ("Esc / Ctrl+C", "Cancel or clear draft"),
            ("Ctrl+D", "Quit Omega"),
            ("F1 / Ctrl+G", "Toggle shortcuts"),
            ("/help", "List commands"),
            ("/allow", "Approve after review"),
            ("/reject", "Decline request"),
        ],
    ),
];

#[derive(Default)]
pub struct ShortcutPanel {
    offset: usize,
    page: usize,
}

impl ShortcutPanel {
    pub fn navigate(&mut self, key: KeyCode) {
        self.offset = match key {
            KeyCode::Up => self.offset.saturating_sub(1),
            KeyCode::Down => self.offset.saturating_add(1),
            KeyCode::PageUp => self.offset.saturating_sub(self.page),
            KeyCode::PageDown => self.offset.saturating_add(self.page),
            KeyCode::Home => 0,
            KeyCode::End => usize::MAX,
            _ => self.offset,
        };
    }

    pub(super) fn render(
        &mut self,
        w: usize,
        h: usize,
        state: Option<&RunStatus>,
    ) -> io::Result<Vec<u8>> {
        let mut frame = Frame::new(w, h, 0)?;
        let columns = if w >= 80 { 2 } else { 1 };
        let pad = if w >= 40 { 2 } else { 0 };
        let col_width = (w - 2 * pad) / columns;
        let top = if h >= 20 { 3 } else { 1 };
        let bottom = if h >= 20 { 2 } else { 1 };
        self.page = h.saturating_sub(top + bottom).max(1);

        let mut lines = Vec::new();
        let mut height: usize = 0;
        for pair in GROUPS.chunks(columns) {
            let mut end = height;
            for (column, &(title, bindings)) in pair.iter().enumerate() {
                let x = pad + column * col_width;
                let mut y = height;
                lines.push((x, y, MINT, title.to_owned()));
                y += 1;
                for &(key, action) in bindings {
                    lines.push((x, y, LILAC, key.to_owned()));
                    let indent = if col_width >= 36 {
                        14
                    } else {
                        y += 1;
                        2
                    };
                    for line in wrap(action, col_width.saturating_sub(indent).max(1)) {
                        lines.push((x + indent, y, TEXT, line));
                        y += 1;
                    }
                }
                end = end.max(y);
            }
            height = end + 1;
        }
        height = height.saturating_sub(1);
        self.offset = self.offset.min(height.saturating_sub(self.page));
        for (x, y, color, text) in lines {
            if (self.offset..self.offset + self.page).contains(&y) {
                frame.span(x, top + y - self.offset, color, INK, &text)?;
            }
        }

        let title_y = top / 2;
        frame.span(pad, title_y, TEXT, PANEL, &" ".repeat(w - 2 * pad))?;
        frame.span(pad, title_y, SKY, PANEL, " Ω")?;
        frame.span(pad + 4, title_y, TEXT, PANEL, "Keyboard shortcuts")?;
        let (label, color) = match state {
            Some(RunStatus::WaitingApproval) => ("Approval required", AMBER),
            Some(RunStatus::WaitingReconcile) => ("Verify the result", AMBER),
            _ => ("F1 / Ctrl+G", SOFT),
        };
        if w >= 2 * pad + 26 + label.len() {
            frame.span(w - pad - label.len() - 1, title_y, color, PANEL, label)?;
        }
        if h > 1 {
            let keys: &[Binding] = if height > self.page {
                &[
                    ("Esc", " close"),
                    ("↑ ↓", " scroll"),
                    ("PgUp / PgDn", " page"),
                ]
            } else {
                &[("Esc", " back to conversation")]
            };
            frame.keys(h - bottom, keys, false)?;
        }
        // Keep the text cursor hidden until the editor is visible again.
        queue!(frame.data, ResetColor, EndSynchronizedUpdate)?;
        Ok(frame.data)
    }
}
