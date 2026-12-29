//! Configuration of the service. Secrets are stored encrypted with DPAPI (machine
//! scope) in a folder that only administrators can read, and never leave the service.

use crate::{paths::Paths, platform, route::Route};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Nas {
    /// IPv4 address or host name.
    pub host: String,
    pub share: String,
    pub user: String,
    /// When set, the share is used only if the host answers with this hardware
    /// address, so a different network with the same IP never receives the login.
    pub mac: Option<String>,
}

impl Nas {
    pub fn root(&self) -> String {
        format!(r"\\{}\{}", self.host, self.share)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Retention {
    pub daily: u32,
    pub weekly: u32,
    pub monthly: u32,
    /// Days between maintenance runs (retention and integrity check).
    pub every_days: u32,
}

impl Default for Retention {
    fn default() -> Self {
        Self { daily: 14, weekly: 8, monthly: 12, every_days: 7 }
    }
}

/// Everything except the secrets. This is also what clients see.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Any restic repository. With `nas` set this is a folder inside the share.
    pub repository: String,
    pub nas: Option<Nas>,
    pub sources: Vec<String>,
    pub excludes: Vec<String>,
    /// Backups run by themselves once the user has started the first one.
    pub automatic: bool,
    pub interval_hours: u32,
    pub system_image: bool,
    pub system_image_days: u32,
    pub retention: Retention,
    /// Ask Windows not to sleep during a job.
    pub keep_awake: bool,
    /// The GUI also keeps the display on during a job. On Modern Standby laptops
    /// a dark display can slow a backup to a crawl.
    pub keep_display_on: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            repository: String::new(),
            nas: None,
            sources: if cfg!(windows) { vec![r"C:\".into()] } else { vec![] },
            excludes: default_excludes(),
            automatic: true,
            interval_hours: 20,
            system_image: false,
            system_image_days: 7,
            retention: Retention::default(),
            keep_awake: true,
            keep_display_on: false,
        }
    }
}

impl Settings {
    pub fn repository_url(&self) -> String {
        match &self.nas {
            Some(n) => format!(r"{}\{}", n.root(), self.repository.trim_matches('\\')),
            None => self.repository.clone(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.repository.trim().is_empty() {
            bail!("The repository is empty.");
        }
        if let Some(n) = &self.nas {
            if n.host.is_empty() || n.share.is_empty() || n.user.is_empty() {
                bail!("The NAS needs an address, a share and a user.");
            }
            if n.host.contains(['\\', '/']) || n.share.contains(['\\', '/']) {
                bail!("The NAS address and share are plain names without slashes.");
            }
            if self.repository.split(['\\', '/']).any(|p| p == "..") {
                bail!("The repository folder must be inside the share.");
            }
        }
        if self.sources.is_empty() {
            bail!("Choose at least one folder or drive to back up.");
        }
        for s in &self.sources {
            if s.starts_with('-') || !Path::new(s).is_absolute() {
                bail!("Not a full path: {s}");
            }
        }
        if self.interval_hours == 0 || self.system_image_days == 0 || self.retention.every_days == 0 {
            bail!("Intervals must be at least 1.");
        }
        if self.retention.daily + self.retention.weekly + self.retention.monthly == 0 {
            bail!("The retention must keep at least one backup.");
        }
        Ok(())
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(flatten)]
    pub settings: Settings,
    pub nas_password: String,
    pub repository_password: String,
    /// Not part of the settings that clients see.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<Route>,
}

impl Config {
    pub fn load(paths: &Paths) -> Result<Option<Self>> {
        let file = paths.config();
        let text = match std::fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("Reading {}", file.display())),
        };
        serde_json::from_str(&text).map(Some).with_context(|| format!("Reading {}", file.display()))
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        platform::create_private_dir(&paths.data)?;
        crate::paths::write_atomic(&paths.config(), &serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    pub fn set_nas_password(&mut self, plain: &str) -> Result<()> {
        self.nas_password = platform::protect(plain)?;
        Ok(())
    }
    pub fn set_repository_password(&mut self, plain: &str) -> Result<()> {
        self.repository_password = platform::protect(plain)?;
        Ok(())
    }
    pub fn nas_password_plain(&self) -> Result<String> {
        platform::unprotect(&self.nas_password).context("The stored NAS password cannot be decrypted")
    }
    pub fn repository_password_plain(&self) -> Result<String> {
        platform::unprotect(&self.repository_password).context("The stored encryption password cannot be decrypted")
    }
}

/// Written in the syntax of a restic exclude file, where `$$` is a literal `$`.
pub fn default_excludes() -> Vec<String> {
    if !cfg!(windows) {
        return vec![];
    }
    [
        r"C:\Windows",
        r"C:\Windows.old",
        r"C:\Recovery",
        r"C:\$$WINDOWS.~BT",
        r"C:\$$WinREAgent",
        r"C:\ProgramData\rustbackup",
        r"C:\ProgramData\LaptopBackup",
        r"C:\Users\*\AppData\Local\Temp",
        r"C:\Users\*\AppData\Local\Microsoft\Windows\INetCache",
        r"C:\Users\*\AppData\Local\CrashDumps",
        r"C:\Users\*\AppData\Local\**\Code Cache",
        r"C:\Users\*\AppData\Local\**\GPUCache",
        r"C:\Users\*\AppData\Local\**\Cache_Data",
        r"C:\Users\*\AppData\Local\**\cache2",
        "$$Recycle.Bin",
        "System Volume Information",
        "pagefile.sys",
        "hiberfil.sys",
        "swapfile.sys",
    ]
    .map(String::from)
    .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok() -> Settings {
        let src = if cfg!(windows) { r"C:\" } else { "/home" };
        Settings { repository: "restic".into(), sources: vec![src.into()], ..Default::default() }
    }

    #[test]
    fn repository_inside_share() {
        let nas = Nas { host: "192.0.2.10".into(), share: "Backup".into(), user: "u".into(), mac: None };
        let mut s = Settings { nas: Some(nas), ..ok() };
        assert_eq!(s.repository_url(), r"\\192.0.2.10\Backup\restic");
        s.validate().unwrap();
        s.repository = r"a\..\..\b".into();
        assert!(s.validate().is_err());
    }

    #[test]
    fn rejects_options_and_relative_sources() {
        for bad in ["-o", "--password-command=x", "docs"] {
            assert!(Settings { sources: vec![bad.into()], ..ok() }.validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn retention_never_deletes_everything() {
        let retention = Retention { daily: 0, weekly: 0, monthly: 0, every_days: 7 };
        assert!(Settings { retention, ..ok() }.validate().is_err());
    }

    #[test]
    fn unknown_and_missing_fields_are_tolerated() {
        let c: Config = serde_json::from_str(r#"{"repository":"x","future":1}"#).unwrap();
        assert_eq!(c.settings.repository, "x");
        assert_eq!(c.settings.retention, Retention::default());
    }

    #[test]
    fn secrets_round_trip_and_are_not_plain() {
        let mut c = Config::default();
        c.set_repository_password("p\u{3b1}ss").unwrap();
        assert!(!c.repository_password.contains("p\u{3b1}ss"));
        assert_eq!(c.repository_password_plain().unwrap(), "p\u{3b1}ss");
    }
}
