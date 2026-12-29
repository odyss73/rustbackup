//! Where rustbackup keeps its files.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Paths {
    /// Configuration, state and logs. Readable by administrators only.
    pub data: PathBuf,
    /// restic, rclone and wimlib. Writable by administrators only, since the service runs them.
    pub tools: PathBuf,
}

impl Paths {
    pub fn system() -> Self {
        if let Some(root) = dev_root() {
            return Self { data: root.join("data"), tools: root.join("tools") };
        }
        #[cfg(windows)]
        {
            let pd = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
            let tools = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("tools")))
                .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\rustbackup\tools"));
            Self { data: PathBuf::from(pd).join("rustbackup"), tools }
        }
        #[cfg(not(windows))]
        Self { data: "/var/lib/rustbackup".into(), tools: "/usr/bin".into() }
    }

    pub fn config(&self) -> PathBuf {
        self.data.join("config.json")
    }
    pub fn history(&self) -> PathBuf {
        self.data.join("history.json")
    }
    pub fn logs(&self) -> PathBuf {
        self.data.join("logs")
    }
    pub fn cache(&self) -> PathBuf {
        self.data.join("cache")
    }
    pub fn restic(&self) -> PathBuf {
        self.tools.join(if cfg!(windows) { "restic.exe" } else { "restic" })
    }
    pub fn rclone(&self) -> PathBuf {
        self.tools.join(if cfg!(windows) { "rclone.exe" } else { "rclone" })
    }
    pub fn wimlib(&self) -> PathBuf {
        self.tools.join("wimlib").join("wimlib-imagex.exe")
    }
}

/// Lets developers run everything from a scratch directory on non-Windows systems.
/// It is ignored on Windows, where the service runs as LocalSystem.
fn dev_root() -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    std::env::var_os("RUSTBACKUP_DEV_ROOT").map(PathBuf::from)
}

/// Writes a file so that a crash or power cut leaves either the old or the new content.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    // Windows refuses this for a moment while another program, often a virus scanner, has
    // one of the two files open
    for _ in 0..20 {
        match std::fs::rename(&tmp, path) {
            Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            r => return r,
        }
    }
    std::fs::rename(&tmp, path)
}
