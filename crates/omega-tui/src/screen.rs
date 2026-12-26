//! Terminal drawing is separate from command dispatch and persistent history.
use crate::{editor::Editor, safe};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{DisableBracketedPaste, EnableBracketedPaste},
    execute, queue,
    style::{
        Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
    },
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

// Omega's mark uses a deep indigo ground with cyan, violet and mint accents.
// Keeping the palette here makes the terminal feel like the rest of the product
// while still working on terminals that support the usual 24-bit colors.
const INK: Color = Color::Rgb {
    r: 22,
    g: 21,
    b: 57,
};
const CYAN: Color = Color::Rgb {
    r: 34,
    g: 182,
    b: 255,
};
const VIOLET: Color = Color::Rgb {
    r: 144,
    g: 113,
    b: 255,
};
const MINT: Color = Color::Rgb {
    r: 67,
    g: 243,
    b: 218,
};
const PALE_MINT: Color = Color::Rgb {
    r: 156,
    g: 255,
    b: 240,
};
const MUTED: Color = Color::Rgb {
    r: 117,
    g: 117,
    b: 153,
};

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
        let width = w.saturating_sub(4).max(1);
        let editor = &self.editor;
        let input = wrap(&editor.text, width);
        let before = wrap(&editor.text[..editor.cursor], width);
        let cy = before.len() - 1;
        let cx = before[cy].width();
        let lines = input.len().min(h.saturating_sub(7).max(1));
        let start = (cy + 1).saturating_sub(lines);
        let visible = h.saturating_sub(lines + 5).max(1);
        let mut history = vec![];
        let mut hidden = false;
        for entry in self.rows.iter().rev() {
            if history.len() >= visible + self.scroll {
                break;
            }
            if self.folded && entry.tool {
                if !hidden {
                    history.push(("… tool output · Ctrl+O".to_string(), VIOLET, true));
                }
                hidden = true;
                continue;
            }
            hidden = false;
            let color = if entry.tool { VIOLET } else { Color::White };
            let text = entry.text.trim_end_matches('\n').replace('\t', "  ");
            history.extend(
                wrap(&text, width)
                    .into_iter()
                    .rev()
                    .map(|s| (s, color, entry.tool)),
            );
        }
        self.scroll = self.scroll.min(history.len().saturating_sub(visible));
        let mut out = io::stdout().lock();
        queue!(
            out,
            Hide,
            MoveTo(0, 0),
            SetBackgroundColor(INK),
            Clear(ClearType::CurrentLine),
            SetForegroundColor(MINT),
            SetAttribute(Attribute::Bold),
            Print(" Ω  OMEGA "),
            SetAttribute(Attribute::Reset),
            SetForegroundColor(VIOLET),
            Print("· "),
            SetForegroundColor(PALE_MINT),
            Print(clipped(&self.title, w.saturating_sub(12))),
            Clear(ClearType::UntilNewLine),
            MoveTo(0, 1),
            SetForegroundColor(Color::Rgb {
                r: 55,
                g: 49,
                b: 101,
            }),
            Print("─".repeat(w)),
            Clear(ClearType::UntilNewLine),
            SetAttribute(Attribute::Reset)
        )?;
        for line in 0..visible {
            let row = history.get(visible + self.scroll - 1 - line);
            let (message, color, tool) =
                row.map_or(("", Color::White, false), |(s, c, t)| (s.as_str(), *c, *t));
            queue!(
                out,
                MoveTo(0, (line + 2) as u16),
                SetBackgroundColor(INK),
                SetForegroundColor(color),
                Print(if tool { "  · " } else { "  │ " }),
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
            MoveTo(0, (visible + 2) as u16),
            SetBackgroundColor(Color::Rgb {
                r: 29,
                g: 28,
                b: 70,
            }),
            SetForegroundColor(if editor.hint.is_empty() { MINT } else { VIOLET }),
            Print(if editor.hint.is_empty() {
                "  ● "
            } else {
                "  ◆ "
            }),
            SetForegroundColor(PALE_MINT),
            Print(clipped(status, w.saturating_sub(5))),
            Clear(ClearType::UntilNewLine)
        )?;
        queue!(
            out,
            MoveTo(0, (visible + 3) as u16),
            SetBackgroundColor(INK),
            SetForegroundColor(Color::Rgb {
                r: 55,
                g: 49,
                b: 101,
            }),
            Print("─".repeat(w)),
            Clear(ClearType::UntilNewLine)
        )?;
        for i in 0..lines {
            let message = input.get(start + i).map_or("", String::as_str);
            queue!(
                out,
                MoveTo(0, (visible + 4 + i) as u16),
                SetBackgroundColor(INK),
                SetForegroundColor(if i == 0 { PALE_MINT } else { CYAN }),
                Print(if i == 0 { "  ❯ " } else { "    " }),
                SetForegroundColor(Color::White),
                Print(message),
                Clear(ClearType::UntilNewLine)
            )?;
        }
        queue!(
            out,
            MoveTo(0, (h - 1) as u16),
            SetBackgroundColor(Color::Rgb {
                r: 29,
                g: 28,
                b: 70,
            }),
            SetForegroundColor(MUTED),
            Print("  "),
            SetForegroundColor(CYAN),
            Print(if self.scroll == 0 { "Enter" } else { "Page Up" }),
            SetForegroundColor(MUTED),
            Print(if self.scroll == 0 {
                " submit · "
            } else {
                " / Page Down · "
            }),
            SetForegroundColor(VIOLET),
            Print(if self.scroll == 0 {
                "Ctrl+J"
            } else {
                "reviewing history"
            }),
            SetForegroundColor(MUTED),
            Print(if self.scroll == 0 {
                " newline · Ctrl+R history · Ctrl+O tools · /help"
            } else {
                ""
            }),
            Clear(ClearType::UntilNewLine),
            ResetColor,
            MoveTo((4 + cx).min(w) as u16, (visible + 4 + cy - start) as u16),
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
