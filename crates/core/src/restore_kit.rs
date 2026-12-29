//! What the computers leave next to their repositories for the restore USB stick.
//! None of it is secret: it is stored unencrypted, so that it can be read before
//! the encryption password is known.

use crate::config::Settings;
use crate::paths::write_atomic;
use anyhow::{bail, Result};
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
    /// Tells computers with the same name apart, and stays the same when Windows is installed again.
    pub id: String,
}

/// The share, or the folder that holds the repository.
pub fn storage_root(s: &Settings) -> Option<PathBuf> {
    match &s.nas {
        Some(n) => Some(n.root().into()),
        None => Path::new(&s.repository).parent().filter(|p| p.is_absolute()).map(Into::into),
    }
}

/// The name of this computer, without characters that a folder cannot have.
pub fn computer_name() -> String {
    clean(&std::env::var("COMPUTERNAME").unwrap_or_default())
}

fn clean(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric() || "-_".contains(*c)).collect()
}

fn notes(root: &Path) -> Vec<(PathBuf, Computer)> {
    let read = |p: PathBuf| Some((p.clone(), serde_json::from_slice(&std::fs::read(p).ok()?).ok()?));
    let dir = std::fs::read_dir(root.join(KIT).join(COMPUTERS));
    let mut v: Vec<_> = dir.into_iter().flatten().flatten().filter_map(|e| read(e.path())).collect();
    v.sort_by(|a: &(PathBuf, Computer), b| a.0.cmp(&b.0));
    v
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Chooses the folder of this computer inside the share. A computer that was used there
/// before, also under another name or before Windows was installed again, gets its old one.
pub fn choose_folder(root: &Path, computer: &str, id: Option<&str>) -> Result<String> {
    let name = clean(computer);
    if name.is_empty() {
        bail!("This computer has no usable name. Type a folder for its backups.");
    }
    let stored = |f: &str| root.join(f).join("config").is_file();
    let notes: Vec<Computer> = notes(root).into_iter().map(|n| n.1).collect();
    let mine = |c: &Computer| id.is_some_and(|id| c.id == id);
    if let Some(c) = notes.iter().find(|c| mine(c) && stored(&c.repository)) {
        return Ok(c.repository.clone());
    }
    for n in 1..100 {
        let folder = if n == 1 { name.clone() } else { format!("{name}-{n}") };
        let owner = notes.iter().find(|c| same(&c.repository, &folder));
        let known = owner.is_some_and(|c| !c.id.is_empty()) && id.is_some();
        if stored(&folder) {
            if !known {
                bail!("The folder {folder} already holds backups, and it is not certain that they are of this computer. If they are, type {folder} as the folder. If not, type a new name.");
            }
        } else if owner.is_none_or(|c| mine(c) || c.id.is_empty())
            && std::fs::read_dir(root.join(&folder)).map_or(true, |mut d| d.next().is_none())
        {
            return Ok(folder);
        }
    }
    bail!("Type a folder for the backups of this computer.")
}

/// Lets the USB stick show the name of this computer instead of a folder name, and lets
/// `choose_folder` recognise it later.
pub fn announce(s: &Settings, computer: &str, id: Option<&str>) -> Result<()> {
    let Some(root) = storage_root(s) else { return Ok(()) };
    let folder = match &s.nas {
        Some(_) => s.repository.trim_matches(['\\', '/']).to_string(),
        None => Path::new(&s.repository).file_name().unwrap_or_default().to_string_lossy().into_owned(),
    };
    note(&root, &folder, computer, id)
}

pub fn note(root: &Path, folder: &str, computer: &str, id: Option<&str>) -> Result<()> {
    let name = clean(computer);
    if name.is_empty() || folder.is_empty() {
        return Ok(());
    }
    let dir = root.join(KIT).join(COMPUTERS);
    std::fs::create_dir_all(&dir)?;
    // One note for each folder: two computers may have the same name
    let old = notes(root).into_iter().find(|(_, c)| same(&c.repository, folder)).map(|n| n.0);
    let free = || {
        let file = |n| dir.join(if n == 1 { format!("{name}.json") } else { format!("{name}-{n}.json") });
        (1..).map(file).find(|f| !f.exists())
    };
    let Some(file) = old.or_else(free) else { return Ok(()) };
    let c = Computer {
        computer: name.clone(),
        repository: folder.into(),
        id: id.unwrap_or_default().into(),
        ..Default::default()
    };
    write_atomic(&file, &serde_json::to_vec_pretty(&c)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_announces_its_repository() {
        let d = tempfile::tempdir().unwrap();
        let s = Settings { repository: d.path().join("pc1").to_string_lossy().into(), ..Default::default() };
        announce(&s, "../PC-1", None).unwrap();
        let t = std::fs::read(d.path().join(KIT).join(COMPUTERS).join("PC-1.json")).unwrap();
        let c: Computer = serde_json::from_slice(&t).unwrap();
        assert_eq!((c.computer.as_str(), c.repository.as_str()), ("PC-1", "pc1"));
    }

    #[test]
    fn every_computer_gets_its_own_folder_and_finds_it_again() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let back_up = |f: &str| {
            std::fs::create_dir_all(root.join(f)).unwrap();
            std::fs::write(root.join(f).join("config"), "x").unwrap();
        };
        let add = |name: &str, id: &str| {
            let f = choose_folder(root, name, Some(id)).unwrap();
            note(root, &f, name, Some(id)).unwrap();
            back_up(&f);
            f
        };
        // A computer from before, in a folder with a name of its own
        back_up("restic");
        note(root, "restic", "LAPTOP", None).unwrap();
        note(root, "restic", "LAPTOP", Some("id-l")).unwrap();
        assert_eq!(add("LAPTOP", "id-l"), "restic");

        assert_eq!(add("PC", "id-1"), "PC");
        assert_eq!(add("pc", "id-2"), "pc-2", "the same name on another computer");
        // Windows was installed again, with the old name and with a new one
        assert_eq!(add("PC", "id-1"), "PC");
        assert_eq!(add("DESKTOP-7", "id-2"), "pc-2");
        assert_eq!(notes(root).len(), 3);

        // Configured but not backed up yet: nobody else takes the folder
        note(root, "NEW", "NEW", Some("id-3")).unwrap();
        assert_eq!(choose_folder(root, "NEW", Some("id-4")).unwrap(), "NEW-2");
        assert_eq!(choose_folder(root, "NEW", Some("id-3")).unwrap(), "NEW");

        // Backups of somebody unknown, or a computer without an id: the user decides
        back_up("OLD");
        assert!(choose_folder(root, "OLD", Some("id-5")).is_err());
        assert!(choose_folder(root, "PC", None).is_err());
        // Other files are left alone
        std::fs::create_dir(root.join("DOCS")).unwrap();
        std::fs::write(root.join("DOCS/a"), "").unwrap();
        assert_eq!(choose_folder(root, "DOCS", None).unwrap(), "DOCS-2");
    }

    #[test]
    fn remote_repositories_have_no_folder_for_it() {
        let s = Settings { repository: "sftp:host:/x".into(), ..Default::default() };
        assert!(storage_root(&s).is_none());
    }
}
