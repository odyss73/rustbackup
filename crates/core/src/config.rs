//! Configuration of the service. Secrets are stored encrypted with DPAPI (machine
//! scope) in a folder that only administrators can read, and never leave the service.

use crate::{paths::Paths, platform, route::Route};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// How the storage is reached. Windows opens the first two as folders, rclone the others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// Windows share.
    #[default]
    Smb,
    Nfs,
    Sftp,
    /// Sends everything unencrypted, the password too.
    Ftp,
    Ftps,
    /// Over HTTP, unencrypted.
    Webdav,
    /// Over HTTPS.
    Webdavs,
}

impl Protocol {
    pub const ALL: [Self; 7] = [Self::Smb, Self::Sftp, Self::Ftps, Self::Ftp, Self::Webdavs, Self::Webdav, Self::Nfs];

    pub fn port(self) -> u16 {
        match self {
            Self::Smb => 445,
            Self::Nfs => 2049,
            Self::Sftp => 22,
            Self::Ftp | Self::Ftps => 21,
            Self::Webdav => 80,
            Self::Webdavs => 443,
        }
    }
    /// Its name in addresses and on the command line.
    pub fn name(self) -> &'static str {
        match self {
            Self::Smb => "smb",
            Self::Nfs => "nfs",
            Self::Sftp => "sftp",
            Self::Ftp => "ftp",
            Self::Ftps => "ftps",
            Self::Webdav => "webdav",
            Self::Webdavs => "webdavs",
        }
    }
    /// Windows opens it like a folder.
    pub fn is_folder(self) -> bool {
        matches!(self, Self::Smb | Self::Nfs)
    }
    pub fn has_login(self) -> bool {
        self != Self::Nfs
    }
    pub fn encrypts(self) -> bool {
        !matches!(self, Self::Ftp | Self::Webdav | Self::Nfs)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Nas {
    pub protocol: Protocol,
    /// IPv4 address or host name.
    pub host: String,
    /// Only where it is not the usual one. Windows shares and NFS always use that.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Name of the share, or the folder on the server that holds the folders of all computers.
    pub share: String,
    pub user: String,
    /// SFTP: the key that the server showed when the settings were saved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_key: Option<String>,
    /// FTPS and WebDAV: accept a certificate that the NAS made for itself.
    pub any_certificate: bool,
    /// When set, the share is used only if the host answers with this hardware
    /// address, so a different network with the same IP never receives the login.
    pub mac: Option<String>,
}

impl Nas {
    pub fn root(&self) -> String {
        if self.protocol.is_folder() {
            return format!(r"\\{}\{}", self.host, self.share.replace('/', r"\").trim_matches('\\'));
        }
        let (p, port) = (self.protocol.name(), self.port());
        format!("{p}://{}@{}:{port}/{}", self.user, self.host, self.share.trim_end_matches('/'))
    }
    pub fn port(&self) -> u16 {
        self.port.filter(|_| !self.protocol.is_folder()).unwrap_or(self.protocol.port())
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
    /// Where the backups are, for people and to notice another place.
    pub fn repository_url(&self) -> String {
        match &self.nas {
            Some(n) if !n.protocol.is_folder() => {
                format!("{}/{}", n.root(), self.repository.replace('\\', "/").trim_matches('/'))
            }
            Some(n) => format!(r"{}\{}", n.root(), self.repository.trim_matches('\\')),
            None => self.repository.clone(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.repository.trim().is_empty() {
            bail!("The repository is empty.");
        }
        if let Some(n) = &self.nas {
            let p = n.protocol;
            if n.host.is_empty() || (p.has_login() && n.user.is_empty()) || (p.is_folder() && n.share.is_empty()) {
                bail!(
                    "The NAS needs an address{}.",
                    if p.has_login() { ", a share or folder and a user" } else { " and an export" }
                );
            }
            if n.host.contains(['\\', '/', ':', '@', ' ']) || (p == Protocol::Smb && n.share.contains(['\\', '/'])) {
                bail!("The NAS address and share are plain names without slashes. A port has its own field.");
            }
            if n.port == Some(0) || [&n.host, &n.share, &n.user].iter().any(|t| t.chars().any(char::is_control)) {
                bail!("The NAS address, folder, user or port is not valid.");
            }
            if n.share.split(['\\', '/']).any(|p| p == "..") || self.repository.split(['\\', '/']).any(|p| p == "..") {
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
        let nas = Nas { host: "192.0.2.10".into(), share: "Backup".into(), user: "u".into(), ..Default::default() };
        let mut s = Settings { nas: Some(nas), ..ok() };
        assert_eq!(s.repository_url(), r"\\192.0.2.10\Backup\restic");
        s.validate().unwrap();
        s.repository = r"a\..\..\b".into();
        assert!(s.validate().is_err());
    }

    #[test]
    fn other_protocols_have_their_own_address() {
        let host = "192.0.2.10".to_string();
        let nas =
            Nas { protocol: Protocol::Sftp, host, share: "Backup/".into(), user: "u".into(), ..Default::default() };
        let mut s = Settings { nas: Some(nas), ..ok() };
        s.validate().unwrap();
        assert_eq!(s.repository_url(), "sftp://u@192.0.2.10:22/Backup/restic");
        let n = s.nas.as_mut().unwrap();
        (n.port, n.share) = (Some(2222), String::new());
        s.validate().unwrap();
        assert_eq!(s.nas.as_ref().unwrap().port(), 2222);
        let n = s.nas.as_mut().unwrap();
        (n.protocol, n.share, n.user) = (Protocol::Nfs, "/share/Backup".into(), String::new());
        s.validate().unwrap();
        assert_eq!(s.repository_url(), r"\\192.0.2.10\share\Backup\restic");
        assert_eq!(s.nas.as_ref().unwrap().port(), 2049);
        s.nas.as_mut().unwrap().share = "a/../..".into();
        assert!(s.validate().is_err());
    }

    #[test]
    fn settings_from_before_are_windows_shares() {
        let n: Nas = serde_json::from_str(r#"{"host":"h","share":"s","user":"u","mac":null}"#).unwrap();
        assert_eq!((n.protocol, n.port()), (Protocol::Smb, 445));
        for p in Protocol::ALL {
            assert_eq!(serde_json::to_value(p).unwrap(), p.name());
        }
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
