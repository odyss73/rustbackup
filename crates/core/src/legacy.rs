//! Takes over from the LaptopBackup PowerShell script, which used the same
//! repository layout. An old job that is still running is left to finish.

use crate::config::{Config, Nas, Settings};
use crate::proto::History;
use anyhow::{Context, Result};
use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const MUTEXES: [&str; 2] = [r"Global\LaptopBackup", r"Global\LaptopBackupImage"];

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Old {
    nas_ip: String,
    nas_mac: String,
    share: String,
    nas_user: String,
    nas_password: String,
    repo_password: String,
    sources: Vec<String>,
}

pub fn dir() -> PathBuf {
    let pd = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
    PathBuf::from(pd).join("LaptopBackup")
}

fn read_text(p: &Path) -> Result<String> {
    let t = std::fs::read_to_string(p).with_context(|| format!("Reading {}", p.display()))?;
    Ok(t.trim_start_matches('\u{feff}').to_string())
}

/// Both programs use machine-scope DPAPI, so the encrypted passwords are copied as they are.
pub fn import(dir: &Path) -> Result<Config> {
    let old: Old = serde_json::from_str(&read_text(&dir.join("config.json"))?)?;
    let mut settings = Settings {
        repository: "restic".into(),
        nas: Some(Nas {
            host: old.nas_ip,
            share: old.share,
            user: old.nas_user,
            mac: Some(old.nas_mac),
            ..Default::default()
        }),
        sources: old.sources,
        system_image: true,
        ..Default::default()
    };
    if let Ok(t) = read_text(&dir.join("excludes.txt")) {
        for line in t.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if !settings.excludes.iter().any(|e| e.eq_ignore_ascii_case(line)) {
                settings.excludes.push(line.into());
            }
        }
    }
    Ok(Config { settings, nas_password: old.nas_password, repository_password: old.repo_password, route: None })
}

fn stamp(p: &Path) -> Option<DateTime<Local>> {
    let t = read_text(p).ok()?;
    let n = NaiveDateTime::parse_from_str(t.lines().next()?.trim(), "%Y-%m-%dT%H:%M:%S").ok()?;
    Local.from_local_datetime(&n).earliest()
}

/// Picks up results of old jobs. Call only while holding the old program's mutexes.
pub fn adopt(dir: &Path, h: &mut History) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let mut changed = false;
    for (file, slot) in [("last-success.txt", &mut h.files_ok), ("last-image.txt", &mut h.image_ok)] {
        if let Some(t) = stamp(&dir.join(file)) {
            if slot.is_none_or(|s| t > s) {
                *slot = Some(t);
                changed = true;
            }
        }
    }
    for flag in ["incomplete.flag", "image-incomplete.flag"] {
        if std::fs::remove_file(dir.join(flag)).is_ok() {
            h.incomplete = true;
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_a_powershell_config() {
        let d = tempfile::tempdir().unwrap();
        let json = "\u{feff}{\"NasIp\":\"192.0.2.1\",\"NasMac\":\"00-11-22-33-44-55\",\"Share\":\"S\",\"NasUser\":\"u\",\"NasPassword\":\"QQ==\",\"RepoPassword\":\"Qg==\",\"Sources\":[\"C:\\\\\",\"D:\\\\\"]}";
        std::fs::write(d.path().join("config.json"), json).unwrap();
        std::fs::write(d.path().join("excludes.txt"), "extra\r\n").unwrap();
        let c = import(d.path()).unwrap();
        assert_eq!(c.settings.repository_url(), r"\\192.0.2.1\S\restic");
        assert_eq!(c.settings.sources, [r"C:\", r"D:\"]);
        assert!(c.settings.excludes.contains(&"extra".to_string()));
        assert_eq!((c.nas_password.as_str(), c.repository_password.as_str()), ("QQ==", "Qg=="));
    }

    #[test]
    fn adopts_results_and_an_interrupted_run_once() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("last-success.txt"), "2026-01-02T03:04:05\r\n").unwrap();
        std::fs::write(d.path().join("incomplete.flag"), "x").unwrap();
        let mut h = History::default();
        assert!(adopt(d.path(), &mut h));
        assert!(h.incomplete && h.files_ok.is_some());
        assert!(!adopt(d.path(), &mut h));
    }
}
