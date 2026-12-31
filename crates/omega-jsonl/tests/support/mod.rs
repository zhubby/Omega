use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Each of the fault fixtures starts with exactly one saved session.
pub fn session_file(dir: &Path) -> PathBuf {
    let mut files = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"));
    let file = files.next().expect("missing session file");
    assert!(files.next().is_none(), "multiple session files");
    file
}

pub fn entries(file: &Path) -> Vec<Value> {
    let text = fs::read_to_string(file).unwrap();
    assert!(text.ends_with('\n'));
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Simulate damaged or older records while keeping the JSONL framing intact.
pub fn edit(dir: &Path, change: impl FnOnce(&mut Vec<Value>)) {
    let file = session_file(dir);
    let mut items = entries(&file);
    change(&mut items);
    let mut contents = Vec::new();
    for entry in items {
        serde_json::to_writer(&mut contents, &entry).unwrap();
        contents.push(b'\n');
    }
    fs::write(file, contents).unwrap();
}
