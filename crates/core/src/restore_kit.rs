//! What the computers leave next to their repositories for the restore USB stick.
//! None of it is secret: it is stored unencrypted, so that it can be read before
//! the encryption password is known.

use crate::config::Settings;
use crate::paths::write_atomic;
use crate::remote::Remote;
use anyhow::{bail, Context, Result};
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

/// Where the folders of all computers are.
#[derive(Clone, Debug)]
pub enum Storage {
    Folder(PathBuf),
    Remote(Remote),
}

fn below(root: &Path, path: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    p.extend(path.split(['\\', '/']).filter(|s| !s.is_empty()));
    p
}

/// Paths are relative to the storage, with slashes.
impl Storage {
    /// Names in a folder, and whether each is a folder. A missing folder is empty.
    pub fn list(&self, dir: &str) -> Result<Vec<(String, bool)>> {
        let mut v = match self {
            Self::Folder(root) => match std::fs::read_dir(below(root, dir)) {
                Ok(d) => {
                    d.flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.path().is_dir())).collect()
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
                Err(e) => return Err(e).with_context(|| below(root, dir).display().to_string()),
            },
            Self::Remote(r) => r.list(dir)?,
        };
        v.sort();
        Ok(v)
    }
    pub fn read(&self, file: &str) -> Result<Vec<u8>> {
        match self {
            Self::Folder(root) => Ok(std::fs::read(below(root, file))?),
            Self::Remote(r) => r.read(file),
        }
    }
    fn write(&self, file: &str, data: &[u8]) -> Result<()> {
        match self {
            Self::Folder(root) => {
                let p = below(root, file);
                std::fs::create_dir_all(p.parent().context("No folder")?)?;
                Ok(write_atomic(&p, data)?)
            }
            Self::Remote(r) => r.write(file, data),
        }
    }
    pub fn make_dir(&self, dir: &str) -> Result<()> {
        match self {
            Self::Folder(root) => Ok(std::fs::create_dir_all(below(root, dir))?),
            Self::Remote(r) => r.make_dir(dir),
        }
    }
    /// The repository in a folder, as restic names it.
    pub fn repository(&self, folder: &str) -> String {
        match self {
            Self::Folder(root) => below(root, folder).to_string_lossy().into_owned(),
            Self::Remote(r) => r.repository(folder),
        }
    }
    pub fn remote(&self) -> Option<&Remote> {
        match self {
            Self::Folder(_) => None,
            Self::Remote(r) => Some(r),
        }
    }
    /// The notes of all computers, with the names of their files.
    pub fn computers(&self) -> Result<Vec<(String, Computer)>> {
        let dir = format!("{KIT}/{COMPUTERS}");
        let mut v = Vec::new();
        for (name, _) in self.list(&dir)?.into_iter().filter(|(n, is_dir)| !is_dir && n.ends_with(".json")) {
            let file = format!("{dir}/{name}");
            let text = self.read(&file)?;
            let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text);
            // A damaged note is as good as none
            v.extend(serde_json::from_slice(text).ok().map(|c| (file, c)));
        }
        Ok(v)
    }
}

/// The share, or the folder that holds the repository, where Windows can open it.
pub fn storage_root(s: &Settings) -> Option<PathBuf> {
    match &s.nas {
        Some(n) if !n.protocol.is_folder() => None,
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

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Chooses the folder of this computer inside the share. A computer that was used there
/// before, also under another name or before Windows was installed again, gets its old one.
pub fn choose_folder(at: &Storage, computer: &str, id: Option<&str>) -> Result<String> {
    let name = clean(computer);
    if name.is_empty() {
        bail!("This computer has no usable name. Type a folder for its backups.");
    }
    let stored = |f: &str| Ok::<_, anyhow::Error>(at.list(f)?.contains(&("config".into(), false)));
    let notes: Vec<Computer> = at.computers()?.into_iter().map(|n| n.1).collect();
    let mine = |c: &Computer| id.is_some_and(|id| c.id == id);
    for c in notes.iter().filter(|c| mine(c)) {
        if stored(&c.repository)? {
            return Ok(c.repository.clone());
        }
    }
    for n in 1..100 {
        let folder = if n == 1 { name.clone() } else { format!("{name}-{n}") };
        let owner = notes.iter().find(|c| same(&c.repository, &folder));
        let known = owner.is_some_and(|c| !c.id.is_empty()) && id.is_some();
        if stored(&folder)? {
            if !known {
                bail!("The folder {folder} already holds backups, and it is not certain that they are of this computer. If they are, type {folder} as the folder. If not, type a new name.");
            }
        } else if owner.is_none_or(|c| mine(c) || c.id.is_empty()) && at.list(&folder)?.is_empty() {
            return Ok(folder);
        }
    }
    bail!("Type a folder for the backups of this computer.")
}

/// Lets the USB stick show the name of this computer instead of a folder name, and lets
/// `choose_folder` recognise it later.
pub fn announce(at: &Storage, s: &Settings, computer: &str, id: Option<&str>) -> Result<()> {
    let folder = match &s.nas {
        Some(_) => s.repository.trim_matches(['\\', '/']).to_string(),
        None => Path::new(&s.repository).file_name().unwrap_or_default().to_string_lossy().into_owned(),
    };
    note(at, &folder, computer, id)
}

pub fn note(at: &Storage, folder: &str, computer: &str, id: Option<&str>) -> Result<()> {
    let name = clean(computer);
    if name.is_empty() || folder.is_empty() {
        return Ok(());
    }
    // One note for each folder: two computers may have the same name
    let notes = at.computers()?;
    let old = notes.iter().find(|(_, c)| same(&c.repository, folder));
    let file = match old {
        // Nothing new to write
        Some((_, c)) if c.computer == name && c.id == id.unwrap_or_default() => return Ok(()),
        Some((file, _)) => file.clone(),
        None => {
            let dir = format!("{KIT}/{COMPUTERS}");
            let used = at.list(&dir)?;
            let file = |n| if n == 1 { format!("{name}.json") } else { format!("{name}-{n}.json") };
            let free = (1..).map(file).find(|f| !used.iter().any(|(u, _)| same(u, f)));
            format!("{dir}/{}", free.context("No free name")?)
        }
    };
    let c = Computer {
        computer: name.clone(),
        repository: folder.into(),
        id: id.unwrap_or_default().into(),
        ..Default::default()
    };
    at.write(&file, &serde_json::to_vec_pretty(&c)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_announces_its_repository() {
        let d = tempfile::tempdir().unwrap();
        let s = Settings { repository: d.path().join("pc1").to_string_lossy().into(), ..Default::default() };
        announce(&Storage::Folder(d.path().into()), &s, "../PC-1", None).unwrap();
        let t = std::fs::read(d.path().join(KIT).join(COMPUTERS).join("PC-1.json")).unwrap();
        let c: Computer = serde_json::from_slice(&t).unwrap();
        assert_eq!((c.computer.as_str(), c.repository.as_str()), ("PC-1", "pc1"));
    }

    #[test]
    fn every_computer_gets_its_own_folder_and_finds_it_again() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let at = &Storage::Folder(root.into());
        let back_up = |f: &str| {
            std::fs::create_dir_all(root.join(f)).unwrap();
            std::fs::write(root.join(f).join("config"), "x").unwrap();
        };
        let add = |name: &str, id: &str| {
            let f = choose_folder(at, name, Some(id)).unwrap();
            note(at, &f, name, Some(id)).unwrap();
            back_up(&f);
            f
        };
        // A computer from before, in a folder with a name of its own
        back_up("restic");
        note(at, "restic", "LAPTOP", None).unwrap();
        note(at, "restic", "LAPTOP", Some("id-l")).unwrap();
        assert_eq!(add("LAPTOP", "id-l"), "restic");

        assert_eq!(add("PC", "id-1"), "PC");
        assert_eq!(add("pc", "id-2"), "pc-2", "the same name on another computer");
        // Windows was installed again, with the old name and with a new one
        assert_eq!(add("PC", "id-1"), "PC");
        assert_eq!(add("DESKTOP-7", "id-2"), "pc-2");
        assert_eq!(at.computers().unwrap().len(), 3);

        // Configured but not backed up yet: nobody else takes the folder
        note(at, "NEW", "NEW", Some("id-3")).unwrap();
        assert_eq!(choose_folder(at, "NEW", Some("id-4")).unwrap(), "NEW-2");
        assert_eq!(choose_folder(at, "NEW", Some("id-3")).unwrap(), "NEW");

        // Backups of somebody unknown, or a computer without an id: the user decides
        back_up("OLD");
        assert!(choose_folder(at, "OLD", Some("id-5")).is_err());
        assert!(choose_folder(at, "PC", None).is_err());
        // Other files are left alone
        std::fs::create_dir(root.join("DOCS")).unwrap();
        std::fs::write(root.join("DOCS/a"), "").unwrap();
        assert_eq!(choose_folder(at, "DOCS", None).unwrap(), "DOCS-2");
    }

    #[test]
    fn remote_repositories_have_no_folder_for_it() {
        let s = Settings { repository: "sftp:host:/x".into(), ..Default::default() };
        assert!(storage_root(&s).is_none());
    }
}
