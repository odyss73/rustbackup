//! One log per job kind and month.

use crate::proto::JobKind;
use chrono::Local;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const KEEP: usize = 12;

fn name(kind: JobKind) -> &'static str {
    match kind {
        JobKind::Files => "files",
        JobKind::Image => "image",
        JobKind::Maintenance => "maintenance",
        JobKind::Restore => "restore",
    }
}

fn all(dir: &Path, kind: JobKind) -> Vec<PathBuf> {
    let prefix = format!("{}-", name(kind));
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&prefix)))
        .collect();
    v.sort();
    v
}

/// Logging must never stop a backup, so errors are ignored.
pub fn write(dir: &Path, kind: JobKind, text: &str) {
    let now = Local::now();
    let file = dir.join(format!("{}-{}.log", name(kind), now.format("%Y-%m")));
    let is_new = !file.exists();
    let _ = std::fs::create_dir_all(dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&file) {
        let _ = writeln!(f, "{}  {}", now.format("%Y-%m-%d %H:%M:%S"), text.trim_end());
    }
    if is_new {
        let files = all(dir, kind);
        for old in files.iter().take(files.len().saturating_sub(KEEP)) {
            let _ = std::fs::remove_file(old);
        }
    }
}

/// The last lines of the newest log. Reads at most the final 256 KiB.
pub fn tail(dir: &Path, kind: JobKind, lines: usize) -> Vec<String> {
    let Some(file) = all(dir, kind).pop() else { return vec![] };
    let Ok(mut f) = std::fs::File::open(file) else { return vec![] };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(256 * 1024);
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(start)).is_err() || f.read_to_end(&mut buf).is_err() {
        return vec![];
    }
    let text = String::from_utf8_lossy(&buf);
    let mut v: Vec<String> = text.lines().skip(usize::from(start > 0)).map(String::from).collect();
    v.drain(..v.len().saturating_sub(lines));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_separate_and_tail_is_limited() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..5 {
            write(d.path(), JobKind::Files, &format!("f{i}"));
        }
        write(d.path(), JobKind::Image, "img");
        let t = tail(d.path(), JobKind::Files, 2);
        assert_eq!(t.len(), 2);
        assert!(t[1].ends_with("f4"));
        assert_eq!(tail(d.path(), JobKind::Image, 10).len(), 1);
        assert!(tail(d.path(), JobKind::Restore, 10).is_empty());
    }
}
