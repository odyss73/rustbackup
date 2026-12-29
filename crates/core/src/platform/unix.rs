//! Development stand-in. Secrets are only encoded here, not encrypted.

use super::{base64, unbase64, GroupIo, ShareError};
use crate::config::Nas;
use crate::proto::Drive;
use anyhow::{Context, Result};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};

pub fn protect(plain: &str) -> Result<String> {
    Ok(base64(plain.as_bytes()))
}
pub fn unprotect(stored: &str) -> Result<String> {
    Ok(String::from_utf8(unbase64(stored).context("Not base64")?)?)
}

pub fn create_private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

pub fn prepare(c: &mut Command) {
    c.process_group(0);
}
pub fn normal_priority() {}

pub struct Group(i32);
impl Group {
    pub fn new(child: &Child) -> Result<Self> {
        Ok(Self(child.id() as i32))
    }
    pub fn io(&self) -> Option<GroupIo> {
        None
    }
    pub fn disk_priority(&self, _: &Child) -> Option<u32> {
        None
    }
    /// Freezes all processes of the group where they are.
    pub fn suspend(&self) -> bool {
        // SAFETY: as in `kill`
        unsafe { libc::kill(-self.0, libc::SIGSTOP) == 0 }
    }
    pub fn resume(&self) {
        // SAFETY: as in `kill`
        unsafe { libc::kill(-self.0, libc::SIGCONT) };
    }
    pub fn kill(&self, _: &mut Child) {
        // SAFETY: signals the process group that `prepare` created for this child
        unsafe { libc::kill(-self.0, libc::SIGKILL) };
    }
}

pub struct KeepAwake;
impl KeepAwake {
    pub fn new() -> Option<Self> {
        Some(Self)
    }
}

pub struct SystemMutex;
impl SystemMutex {
    pub fn try_lock(_: &str) -> Result<Option<Self>> {
        Ok(Some(Self))
    }
}

pub fn mac_of(_: &str) -> Option<String> {
    None
}
pub fn disconnect_share(_: &Nas) {}

pub fn connect_share(_: &Nas, _: &str) -> Result<(), ShareError> {
    Err(ShareError::Other("Shares are supported on Windows only".into()))
}
pub fn enable_nfs() -> Result<()> {
    anyhow::bail!("NFS is supported on Windows only.")
}
pub fn space(path: &str) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(path).ok()?;
    // SAFETY: `s` is a plain C struct filled by statvfs, read only after success
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(c.as_ptr(), &mut s) == 0)
            .then(|| (s.f_bavail as u64 * s.f_frsize as u64, s.f_blocks as u64 * s.f_frsize as u64))
    }
}
pub fn machine_id() -> Option<String> {
    None
}
pub fn on_ac_power() -> Option<bool> {
    None
}
pub fn drives(sources: &[String]) -> Vec<Drive> {
    let (free, total) = space("/").unwrap_or_default();
    vec![Drive {
        root: "/".into(),
        label: String::new(),
        file_system: "unix".into(),
        total,
        free,
        included: !sources.is_empty(),
        backed_up: false,
    }]
}
