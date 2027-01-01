//! A private way to the same share when the NAS is not on this network: its address
//! in Tailscale. It is loaded from a JSON file on the command line, see
//! docs/remote-route.md.

use crate::config::{Nas, Settings};
use crate::proto::JobKind;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    /// Shown in the panel.
    pub name: String,
    /// Address of the NAS in Tailscale. Share, user and password are those of the settings.
    pub tailscale: Ipv4Addr,
    /// KiB per second, 0 for no limit.
    #[serde(default)]
    pub upload_limit_kib: u32,
    /// Large jobs wait for the local network unless these are set.
    #[serde(default)]
    pub system_image: bool,
    #[serde(default)]
    pub maintenance: bool,
}

/// 100.64.0.0/10, where Tailscale gives every device its address.
fn in_tailscale(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v) if v.octets()[0] == 100 && v.octets()[1] & 0xC0 == 64)
}

impl Route {
    pub fn read(file: &Path) -> Result<Self> {
        let name = || format!("Reading {}", file.display());
        let text = std::fs::read_to_string(file).with_context(name)?;
        Self::parse(&text).with_context(name)
    }

    pub fn parse(json: &str) -> Result<Self> {
        // Windows PowerShell 5.1 starts UTF-8 files with a mark that is not JSON
        let r: Self = serde_json::from_str(json.trim_start_matches('\u{feff}'))?;
        r.validate()?;
        Ok(r)
    }

    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() || self.name.chars().count() > 40 || self.name.chars().any(char::is_control) {
            bail!("The name must have 1 to 40 characters.");
        }
        if !in_tailscale(self.tailscale.into()) {
            bail!("{} is not a Tailscale address. They are between 100.64.0.0 and 100.127.255.255.", self.tailscale);
        }
        Ok(())
    }

    /// The same share under the address of the route.
    pub fn share(&self, s: &Settings) -> Option<Nas> {
        s.nas.as_ref().map(|n| Nas { host: self.tailscale.to_string(), mac: None, ..n.clone() })
    }

    pub fn repository_url(&self, s: &Settings) -> String {
        Settings { nas: self.share(s), ..s.clone() }.repository_url()
    }

    pub fn restic_options(&self) -> Vec<String> {
        match self.upload_limit_kib {
            0 => vec![],
            n => vec!["--limit-upload".into(), n.to_string()],
        }
    }

    pub fn allows(&self, kind: JobKind) -> bool {
        match kind {
            JobKind::Files | JobKind::Restore => true,
            JobKind::Image => self.system_image,
            JobKind::Maintenance => self.maintenance,
        }
    }

    /// The own address shows that Tailscale carries the connection. Some providers use
    /// the same range, and a stranger there must not receive the login.
    pub fn reachable(&self) -> bool {
        TcpStream::connect_timeout(&(self.tailscale, 445).into(), Duration::from_secs(5))
            .and_then(|s| s.local_addr())
            .is_ok_and(|a| in_tailscale(a.ip()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../docs/remote-route.example.json");

    fn example() -> Route {
        serde_json::from_str(EXAMPLE).unwrap()
    }

    #[test]
    fn the_example_is_valid_and_keeps_large_jobs_at_home() {
        let r = example();
        r.validate().unwrap();
        assert!(r.allows(JobKind::Files) && !r.allows(JobKind::Image) && !r.allows(JobKind::Maintenance));
        assert!(r.restic_options().is_empty());
    }

    #[test]
    fn the_share_and_the_folder_stay_the_same() {
        let mac = Some("00-11-22-33-44-55".into());
        let nas =
            Nas { host: "192.0.2.10".into(), share: "Backup".into(), user: "u".into(), mac, ..Default::default() };
        let s = Settings { repository: "restic".into(), nas: Some(nas), ..Default::default() };
        assert_eq!(example().repository_url(&s), r"\\100.64.0.10\Backup\restic");
        assert_eq!(example().share(&s).unwrap().mac, None);
    }

    #[test]
    fn only_tailscale_addresses_are_accepted() {
        for (ip, ok) in [("100.64.0.1", true), ("100.127.255.1", true), ("100.128.0.1", false), ("192.0.2.1", false)] {
            assert_eq!(Route { tailscale: ip.parse().unwrap(), ..example() }.validate().is_ok(), ok, "{ip}");
        }
    }

    #[test]
    fn a_file_is_read_with_or_without_a_byte_order_mark() {
        let d = tempfile::tempdir().unwrap();
        for text in [EXAMPLE.to_string(), format!("\u{feff}{EXAMPLE}")] {
            let f = d.path().join("route.json");
            std::fs::write(&f, text).unwrap();
            assert_eq!(Route::read(&f).unwrap(), example());
        }
    }

    #[test]
    fn typing_errors_are_reported() {
        assert!(serde_json::from_str::<Route>(&EXAMPLE.replace("upload_limit_kib", "upload_limit")).is_err());
    }
}
