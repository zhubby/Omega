//! Terminal drawing is separate from command dispatch and persistent history.
use crate::{editor::Editor, safe};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{DisableBracketedPaste, EnableBracketedPaste},
    execute, queue,
    style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{
    collections::VecDeque,
    io::{self, Write},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub struct Screen {
    pub fullscreen: bool,
    pub editor: Editor,
    pub title: String,
    pub status: String,
    pub folded: bool,
    pub scroll: usize,
    rows: VecDeque<Entry>,
    bytes: usize,
}
struct Entry {
    tool: bool,
    text: String,
}

impl Drop for Screen {
    fn drop(&mut self) {
        if self.fullscreen {
            let _ = execute!(
                io::stdout(),
                ResetColor,
                Show,
                DisableBracketedPaste,
                LeaveAlternateScreen
            );
            let _ = terminal::disable_raw_mode();
        }
    }
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut rows = vec![];
    let mut row = String::new();
    let mut col = 0;
    for g in text.graphemes(true) {
        let w = g.width();
        if g == "\n" || (col + w > width && col > 0) {
            rows.push(std::mem::take(&mut row));
            col = 0;
        }
        if g != "\n" {
            row.push_str(g);
            col += w;
        }
    }
    rows.push(row);
    rows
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
impl Screen {
    pub fn new(fullscreen: bool) -> io::Result<Self> {
        let ui = Self {
            fullscreen,
            editor: Editor::default(),
            title: String::new(),
            status: String::new(),
            folded: true,
            scroll: 0,
            rows: VecDeque::new(),
            bytes: 0,
        };
        if fullscreen {
            terminal::enable_raw_mode()?;
            execute!(
                io::stdout(),
                EnterAlternateScreen,
                EnableBracketedPaste,
                Hide
            )?;
        }
        Ok(ui)
    }
    pub fn write(&mut self, text: &str, tool: bool) {
        let clean = safe(text);
        if !self.fullscreen {
            print!("{clean}");
            let _ = io::stdout().flush();
            return;
        }
        for segment in clean.split_inclusive('\n') {
            if self.rows.back().is_none_or(|last| {
                last.tool != tool || last.text.ends_with('\n') || last.text.len() >= 4096
            }) {
                self.rows.push_back(Entry {
                    tool,
                    text: String::new(),
                });
            }
            let mut rest = segment;
            while !rest.is_empty() {
                let end = rest.floor_char_boundary(rest.len().min(4096));
                self.bytes += end;
                self.rows.back_mut().unwrap().text.push_str(&rest[..end]);
                rest = &rest[end..];
                if !rest.is_empty() {
                    self.rows.push_back(Entry {
                        tool,
                        text: String::new(),
                    });
                }
            }
            while self.rows.len() > 2048 || self.bytes > 512 * 1024 {
                self.bytes -= self.rows.pop_front().unwrap().text.len();
            }
        }
    }
    pub fn line(&mut self, message: impl AsRef<str>) {
        self.write(&format!("{}\n", message.as_ref()), false);
    }
    pub fn draw(&mut self) -> io::Result<()> {
        if !self.fullscreen {
            return Ok(());
        }
        let (cols, rows) = terminal::size()?;
        let w = cols.saturating_sub(1).max(4) as usize;
        let h = rows.max(5) as usize;
        let width = w.saturating_sub(2);
        let editor = &self.editor;
        let input = wrap(&editor.text, width);
        let before = wrap(&editor.text[..editor.cursor], width);
        let cy = before.len() - 1;
        let cx = before[cy].width();
        let lines = input.len().min((h / 3).clamp(1, 8));
        let start = (cy + 1).saturating_sub(lines);
        let visible = h - lines - 3;
        let mut history = vec![];
        let mut hidden = false;
        for entry in self.rows.iter().rev() {
            if history.len() >= visible + self.scroll {
                break;
            }
            if self.folded && entry.tool {
                if !hidden {
                    history.push(("… tool output · Ctrl+O".to_string(), Color::DarkGrey));
                }
                hidden = true;
                continue;
            }
            hidden = false;
            let color = if entry.tool {
                Color::DarkGrey
            } else {
                Color::Reset
            };
            let text = entry.text.trim_end_matches('\n').replace('\t', "  ");
            history.extend(wrap(&text, w).into_iter().rev().map(|s| (s, color)));
        }
        self.scroll = self.scroll.min(history.len().saturating_sub(visible));
        let mut out = io::stdout().lock();
        queue!(
            out,
            Hide,
            MoveTo(0, 0),
            SetForegroundColor(Color::Cyan),
            SetAttribute(Attribute::Bold),
            Print(clipped(&self.title, w)),
            Clear(ClearType::UntilNewLine),
            SetAttribute(Attribute::Reset)
        )?;
        for line in 0..visible {
            let row = history.get(visible + self.scroll - 1 - line);
            let (message, color) = row.map_or(("", Color::Reset), |(s, c)| (s.as_str(), *c));
            queue!(
                out,
                MoveTo(0, (line + 1) as u16),
                SetForegroundColor(color),
                Print(message),
                Clear(ClearType::UntilNewLine)
            )?;
        }
        let status = if editor.hint.is_empty() {
            &self.status
        } else {
            &editor.hint
        };
        queue!(
            out,
            MoveTo(0, (visible + 1) as u16),
            SetForegroundColor(Color::Green),
            Print(clipped(status, w)),
            Clear(ClearType::UntilNewLine)
        )?;
        for i in 0..lines {
            let message = input.get(start + i).map_or("", String::as_str);
            queue!(
                out,
                MoveTo(0, (visible + 2 + i) as u16),
                SetForegroundColor(Color::Cyan),
                Print(if i == 0 { "› " } else { "  " }),
                ResetColor,
                Print(message),
                Clear(ClearType::UntilNewLine)
            )?;
        }
        let help = if self.scroll == 0 {
            "Enter submit · Ctrl+J newline · Ctrl+R history · Ctrl+O tools · /help"
        } else {
            "Page Up / Page Down · reviewing history"
        };
        queue!(
            out,
            MoveTo(0, (h - 1) as u16),
            SetForegroundColor(Color::DarkGrey),
            Print(clipped(help, w)),
            Clear(ClearType::UntilNewLine),
            ResetColor,
            MoveTo((2 + cx).min(w) as u16, (visible + 2 + cy - start) as u16),
            Show
        )?;
        out.flush()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wraps_wide_text_without_splitting_graphemes() {
        assert_eq!(wrap("ab中文\nxy", 4), ["ab中", "文", "xy"]);
        assert_eq!(clipped("汉字x", 3), "汉");
        assert_eq!(clipped("\x1b[0m\ntext", 20), "[0m text");
    }
}
