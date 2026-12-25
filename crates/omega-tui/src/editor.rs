//! UTF-8 prompt editing with grapheme-aware deletion and bounded local history.
use crossterm::event::{KeyCode as Key, KeyEvent, KeyModifiers as Mod};
use std::{
    fs,
    path::{Component, Path},
};
use unicode_segmentation::UnicodeSegmentation;

pub const LIMIT: usize = 65536;

#[derive(Default)]
pub struct Editor {
    pub text: String,
    pub cursor: usize,
    history: Vec<String>,
    position: Option<usize>,
    draft: String,
    query: Option<String>,
    pub hint: String,
}

impl Editor {
    pub fn insert(&mut self, text: &str) {
        if self.text.len() + text.len() > LIMIT {
            self.hint = "Prompt limit is 64 KiB".into();
            return;
        }
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.query = None;
        self.hint.clear();
    }
    pub fn submit(&mut self) -> String {
        self.position = None;
        self.query = None;
        self.hint.clear();
        self.cursor = 0;
        let text = std::mem::take(&mut self.text);
        if !text.trim().is_empty() && !text.starts_with('/') && self.history.last() != Some(&text) {
            if self.history.len() >= 128 {
                self.history.remove(0);
            }
            self.history.push(text.clone());
        }
        text
    }
    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.position = None;
        self.query = None;
        self.hint.clear();
    }
    fn recall(&mut self, forward: bool, search: bool) {
        let end = self.history.len();
        if self.position.is_none() {
            self.draft = self.text.clone();
        }
        let pos = self.position.unwrap_or(end);
        let i = if search {
            let query = self.query.get_or_insert_with(|| self.text.clone());
            self.hint = format!("History · {query}");
            let Some(found) = (0..pos)
                .rev()
                .find(|&i| self.history[i].contains(query.as_str()))
            else {
                self.hint.push_str(" · no earlier match");
                return;
            };
            found
        } else if forward {
            (pos + 1).min(end)
        } else {
            pos.saturating_sub(1)
        };
        self.position = (i < end).then_some(i);
        self.text = self.history.get(i).unwrap_or(&self.draft).clone();
        self.cursor = self.text.len();
    }
    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }
    fn next(&self) -> usize {
        self.cursor
            + self.text[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }
    pub fn key(&mut self, key: KeyEvent, root: Option<&Path>) {
        let ctrl = key.modifiers.contains(Mod::CONTROL);
        self.hint.clear();
        if !matches!(key.code,Key::Char('r') if ctrl) {
            self.query = None;
        }
        match key.code {
            Key::Char('r') if ctrl => self.recall(false, true),
            Key::Char('u') if ctrl => self.clear(),
            Key::Char('a') if ctrl => self.cursor = 0,
            Key::Char('e') if ctrl => self.cursor = self.text.len(),
            Key::Char('j') if ctrl => self.insert("\n"),
            Key::Char(c) if !ctrl && !c.is_control() => self.insert(&c.to_string()),
            Key::Left => self.cursor = self.previous(),
            Key::Right => self.cursor = self.next(),
            Key::Home => self.cursor = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1),
            Key::End => {
                self.cursor += self.text[self.cursor..]
                    .find('\n')
                    .unwrap_or(self.text.len() - self.cursor)
            }
            Key::Backspace => {
                let prev = self.previous();
                self.text.drain(prev..self.cursor);
                self.cursor = prev;
            }
            Key::Delete => {
                self.text.drain(self.cursor..self.next());
            }
            Key::Up => self.recall(false, false),
            Key::Down => self.recall(true, false),
            Key::Enter => self.insert("\n"),
            Key::Tab => self.complete(root),
            _ => {}
        }
    }
    fn complete(&mut self, root: Option<&Path>) {
        let Some(root) = root else {
            self.hint = "Select --workspace-root for path completion".into();
            return;
        };
        let token = self.text[..self.cursor]
            .split_whitespace()
            .next_back()
            .unwrap_or_default()
            .trim_start_matches('@');
        let (dir, prefix) = token
            .rsplit_once('/')
            .map_or(("", token), |(d, n)| (&token[..d.len() + 1], n));
        let mut path = root.to_owned();
        for component in Path::new(dir).components() {
            let Component::Normal(part) = component else {
                return;
            };
            path.push(part);
            if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                return;
            }
        }
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        let mut hits = vec![];
        for entry in entries.take(4096).flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Ok(ty) = entry.file_type() else {
                continue;
            };
            if !name.starts_with(prefix)
                || (!ty.is_dir() && !ty.is_file())
                || name.chars().any(|c| c.is_control() || c.is_whitespace())
                || (name.starts_with('.') && !prefix.starts_with('.'))
            {
                continue;
            }
            hits.push(if ty.is_dir() {
                format!("{name}/")
            } else {
                name
            });
        }
        hits.sort();
        match hits.as_slice() {
            [] => self.hint = "No matching path".into(),
            [one] => self.insert(&one[prefix.len()..]),
            _ => {
                let mut common = hits[0].as_str();
                for value in &hits[1..] {
                    while !value.starts_with(common) {
                        common = &common[..common.char_indices().next_back().unwrap().0];
                    }
                }
                self.insert(&common[prefix.len()..]);
                self.hint = hits[..hits.len().min(8)].join("  ");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(code: Key) -> KeyEvent {
        KeyEvent::new(code, Mod::NONE)
    }
    #[test]
    fn graphemes_history_and_draft() {
        let mut e = Editor::default();
        e.insert("中文👨‍👩‍👧‍👦");
        e.key(key(Key::Backspace), None);
        assert_eq!(e.submit(), "中文");
        e.insert("another");
        e.submit();
        e.insert("中");
        e.key(KeyEvent::new(Key::Char('r'), Mod::CONTROL), None);
        assert_eq!(e.text, "中文");
        e.key(key(Key::Down), None);
        e.key(key(Key::Down), None);
        assert_eq!(e.text, "中");
    }
    #[test]
    fn completion_stays_in_workspace() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("日本語.rs"), "").unwrap();
        let mut e = Editor::default();
        e.insert("read @日");
        e.complete(Some(dir.path()));
        assert_eq!(e.submit(), "read @日本語.rs");
        e.insert("@../");
        e.complete(Some(dir.path()));
        assert_eq!(e.text, "@../");
    }
}
