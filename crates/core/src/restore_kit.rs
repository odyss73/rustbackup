//! What the computers leave next to their repositories for the restore USB stick.
//! None of it is secret: it is stored unencrypted, so that it can be read before
//! the encryption password is known.

use crate::config::Settings;
use crate::paths::write_atomic;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const KIT: &str = "restore-kit";
pub const DRIVERS: &str = "drivers";
pub const COMPUTERS: &str = "computers";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Computer {
    pub computer: String,
    pub model: String,
    /// Folder of its repository, relative to the storage.
    pub repository: String,
}

/// The share, or the folder that holds the repository.
pub fn storage_root(s: &Settings) -> Option<PathBuf> {
    match &s.nas {
        Some(n) => Some(n.root().into()),
        None => Path::new(&s.repository).parent().filter(|p| p.is_absolute()).map(Into::into),
    }
}

/// Lets the USB stick show the name of this computer instead of a folder name.
pub fn announce(s: &Settings, computer: &str) -> Result<()> {
    let Some(root) = storage_root(s) else { return Ok(()) };
    let folder = match &s.nas {
        Some(_) => s.repository.trim_matches(['\\', '/']).to_string(),
        None => Path::new(&s.repository).file_name().unwrap_or_default().to_string_lossy().into_owned(),
    };
    let name: String = computer.chars().filter(|c| c.is_alphanumeric() || "-_".contains(*c)).collect();
    if name.is_empty() || folder.is_empty() {
        return Ok(());
    }
    let dir = root.join(KIT).join(COMPUTERS);
    std::fs::create_dir_all(&dir)?;
    let c = Computer { computer: name.clone(), repository: folder, ..Default::default() };
    write_atomic(&dir.join(name + ".json"), &serde_json::to_vec_pretty(&c)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_announces_its_repository() {
        let d = tempfile::tempdir().unwrap();
        let s = Settings { repository: d.path().join("pc1").to_string_lossy().into(), ..Default::default() };
        announce(&s, "../PC-1").unwrap();
        let t = std::fs::read(d.path().join(KIT).join(COMPUTERS).join("PC-1.json")).unwrap();
        let c: Computer = serde_json::from_slice(&t).unwrap();
        assert_eq!((c.computer.as_str(), c.repository.as_str()), ("PC-1", "pc1"));
    }

    #[test]
    fn remote_repositories_have_no_folder_for_it() {
        let s = Settings { repository: "sftp:host:/x".into(), ..Default::default() };
        assert!(storage_root(&s).is_none());
    }
}
