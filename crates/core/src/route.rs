//! A private way to the same repository when the NAS is not on this network. Either
//! the same share at its Tailscale address, or SFTP to the NAS, carried by a server
//! that can reach it (`jump`). That server only passes on an encrypted connection
//! and never sees backups or logins.
//!
//! It is loaded from a JSON file on the command line. See docs/remote-route.md.

use crate::config::{Nas, Settings};
use crate::paths::{write_atomic, Paths};
use crate::proto::JobKind;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

const JUMP: &str = "rustbackup-jump";
const NAS_ALIAS: &str = "rustbackup-nas";

fn port_22() -> u16 {
    22
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hop {
    pub host: String,
    #[serde(default = "port_22")]
    pub port: u16,
    pub user: String,
    /// Public key of the server, `ssh-ed25519 AAAA...`. Another server is refused.
    pub host_key: String,
}

/// SFTP to the NAS through another server.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ssh {
    /// The server that this PC reaches from anywhere.
    pub jump: Hop,
    /// The SSH server of the NAS, with the address that `jump` uses for it.
    pub nas: Hop,
    /// The folder of the repository as SFTP on the NAS shows it.
    pub repository: String,
    /// Opens both servers. Only in the file that is loaded: it is stored apart from the settings.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub private_key: String,
}

/// Exactly one of `tailscale` and `ssh` is set.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    /// Shown in the panel.
    pub name: String,
    /// Address of the NAS in Tailscale. Share, user and password are those of the settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale: Option<Ipv4Addr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<Ssh>,
    /// KiB per second, 0 for no limit.
    #[serde(default)]
    pub upload_limit_kib: u32,
    /// Large jobs wait for the local network unless these are set.
    #[serde(default)]
    pub system_image: bool,
    #[serde(default)]
    pub maintenance: bool,
}

impl Hop {
    /// Strict, because these become lines of a configuration that LocalSystem uses.
    fn validate(&self, name: &str) -> Result<()> {
        let plain = |s: &str, extra: &str| {
            !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
        };
        if !plain(&self.host, ".-:") {
            bail!("{name}: the host is not a plain name or address.");
        }
        if self.port == 0 {
            bail!("{name}: the port is not valid.");
        }
        if !plain(&self.user, "._-") {
            bail!("{name}: the user is not a plain name.");
        }
        let mut k = self.host_key.split(' ');
        let ok = k.next().is_some_and(|t| plain(t, "-@.")) && k.next().is_some_and(|b| plain(b, "+/="));
        if !ok || k.next().is_some() {
            bail!("{name}: the host key must look like \"ssh-ed25519 AAAA...\", without a comment.");
        }
        Ok(())
    }
}

/// OpenSSH keys without a passphrase start with these bytes, which name the cipher "none".
fn has_passphrase(key: &str) -> bool {
    let body: String = key.lines().map(str::trim).filter(|l| !l.starts_with("-----")).collect();
    !body.starts_with("b3BlbnNzaC1rZXktdjEAAAAABG5vbmU")
}

fn ssh_exe() -> PathBuf {
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        PathBuf::from(root).join(r"System32\OpenSSH\ssh.exe")
    } else {
        "/usr/bin/ssh".into()
    }
}

fn key_file(p: &Paths) -> PathBuf {
    p.data.join("route-key")
}
fn hosts_file(p: &Paths) -> PathBuf {
    p.data.join("route-hosts")
}
fn config_file(p: &Paths) -> PathBuf {
    p.data.join("route-ssh.conf")
}

/// 100.64.0.0/10, where Tailscale gives every device its address.
fn in_tailscale(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v) if v.octets()[0] == 100 && v.octets()[1] & 0xC0 == 64)
}

impl Ssh {
    fn validate(&self) -> Result<()> {
        self.jump.validate("jump")?;
        self.nas.validate("nas")?;
        let r = &self.repository;
        if !r.starts_with('/') || r.len() < 2 || r.chars().any(char::is_control) || r.split('/').any(|p| p == "..") {
            bail!("The repository must be a full path on the NAS, for example /volume1/Backup/restic.");
        }
        if !self.private_key.trim_start().starts_with("-----BEGIN OPENSSH PRIVATE KEY-----") {
            bail!("The private key must be in the OpenSSH format.");
        }
        if has_passphrase(&self.private_key) {
            bail!("The private key has a passphrase. The service needs one without it.");
        }
        Ok(())
    }

    /// Writes the files that ssh reads into the private folder and forgets the key.
    fn install(&mut self, paths: &Paths) -> Result<()> {
        if !ssh_exe().is_file() {
            bail!("{} was not found. Add the OpenSSH client in the optional features of Windows.", ssh_exe().display());
        }
        let key = std::mem::take(&mut self.private_key);
        let key = key.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n") + "\n";
        write_atomic(&key_file(paths), key.as_bytes()).context("Saving the key")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(key_file(paths), std::fs::Permissions::from_mode(0o600))?;
        }
        let hosts = format!("{JUMP} {}\n{NAS_ALIAS} {}\n", self.jump.host_key, self.nas.host_key);
        write_atomic(&hosts_file(paths), hosts.as_bytes())?;
        write_atomic(&config_file(paths), self.ssh_config(paths).as_bytes())?;
        Ok(())
    }

    fn ssh_config(&self, paths: &Paths) -> String {
        // ssh accepts forward slashes on Windows, where a backslash could be read as an escape
        let slashes = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let hop = |alias: &str, h: &Hop| {
            format!(
                "Host {alias}\n  HostName {}\n  Port {}\n  User {}\n  HostKeyAlias {alias}\n",
                h.host, h.port, h.user
            )
        };
        format!(
            "{}{}  ProxyCommand \"{}\" -F \"{}\" -W [%h]:%p {JUMP}\n\
             Host *\n  IdentityFile \"{}\"\n  IdentitiesOnly yes\n  UserKnownHostsFile \"{}\"\n  \
             StrictHostKeyChecking yes\n  UpdateHostKeys no\n  BatchMode yes\n  ConnectTimeout 20\n  \
             ServerAliveInterval 30\n  ServerAliveCountMax 4\n",
            hop(JUMP, &self.jump),
            hop(NAS_ALIAS, &self.nas),
            ssh_exe().display(),
            slashes(&config_file(paths)),
            slashes(&key_file(paths)),
            slashes(&hosts_file(paths)),
        )
    }
}

impl Route {
    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() || self.name.chars().count() > 40 || self.name.chars().any(char::is_control) {
            bail!("The name must have 1 to 40 characters.");
        }
        match (&self.tailscale, &self.ssh) {
            (Some(ip), None) if in_tailscale((*ip).into()) => Ok(()),
            (Some(ip), None) => bail!("{ip} is not a Tailscale address. They start with 100."),
            (None, Some(s)) => s.validate(),
            _ => bail!("Give either \"tailscale\" or \"ssh\"."),
        }
    }

    pub fn install(&mut self, paths: &Paths) -> Result<()> {
        self.validate()?;
        Self::uninstall(paths)?;
        match &mut self.ssh {
            Some(s) => s.install(paths),
            None => Ok(()),
        }
    }

    pub fn uninstall(paths: &Paths) -> Result<()> {
        for f in [key_file(paths), hosts_file(paths), config_file(paths)] {
            match std::fs::remove_file(&f) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(e).with_context(|| f.display().to_string())
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The same share under the address of the route.
    pub fn share(&self, s: &Settings) -> Option<Nas> {
        let ip = self.tailscale?;
        s.nas.as_ref().map(|n| Nas { host: ip.to_string(), mac: None, ..n.clone() })
    }

    pub fn repository_url(&self, s: &Settings) -> String {
        match &self.ssh {
            Some(ssh) => format!("sftp:{NAS_ALIAS}:{}", ssh.repository),
            None => Settings { nas: self.share(s), ..s.clone() }.repository_url(),
        }
    }

    pub fn restic_options(&self, paths: &Paths) -> Vec<String> {
        let mut v = Vec::new();
        if self.ssh.is_some() {
            let config = config_file(paths);
            let command = format!("\"{}\" -F \"{}\" {NAS_ALIAS} -s sftp", ssh_exe().display(), config.display());
            // restic reads the option as a line of CSV, where quotes are doubled
            v.extend(["-o".into(), format!("\"sftp.command={}\"", command.replace('"', "\"\""))]);
        }
        if self.upload_limit_kib > 0 {
            v.extend(["--limit-upload".into(), self.upload_limit_kib.to_string()]);
        }
        v
    }

    pub fn allows(&self, kind: JobKind) -> bool {
        match kind {
            JobKind::Files | JobKind::Restore => true,
            JobKind::Image => self.system_image,
            JobKind::Maintenance => self.maintenance,
        }
    }

    pub fn reachable(&self) -> bool {
        let wait = Duration::from_secs(5);
        match (&self.tailscale, &self.ssh) {
            // The own address shows that Tailscale carries the connection. Some providers
            // use the same range, and a stranger there must not receive the login.
            (Some(ip), _) => TcpStream::connect_timeout(&(*ip, 445).into(), wait)
                .and_then(|s| s.local_addr())
                .is_ok_and(|a| in_tailscale(a.ip())),
            (None, Some(s)) => (s.jump.host.as_str(), s.jump.port)
                .to_socket_addrs()
                .is_ok_and(|mut a| a.any(|a| TcpStream::connect_timeout(&a, wait).is_ok())),
            (None, None) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSH: &str = include_str!("../../../docs/remote-route.ssh.example.json");
    const TAILSCALE: &str = include_str!("../../../docs/remote-route.tailscale.example.json");
    const KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAE\n";

    fn with_key() -> Route {
        let mut r: Route = serde_json::from_str(SSH).unwrap();
        r.ssh.as_mut().unwrap().private_key = KEY.into();
        r
    }

    #[test]
    fn the_examples_are_valid() {
        let r: Route = serde_json::from_str(SSH).unwrap();
        assert!(r.validate().unwrap_err().to_string().contains("passphrase"));
        with_key().validate().unwrap();
        let r: Route = serde_json::from_str(TAILSCALE).unwrap();
        r.validate().unwrap();
        assert!(r.allows(JobKind::Files) && !r.allows(JobKind::Image) && !r.allows(JobKind::Maintenance));
    }

    #[test]
    fn tailscale_keeps_the_share_and_the_folder() {
        let r: Route = serde_json::from_str(TAILSCALE).unwrap();
        let mac = Some("00-11-22-33-44-55".into());
        let nas = Nas { host: "192.0.2.10".into(), share: "Backup".into(), user: "u".into(), mac };
        let s = Settings { repository: "restic".into(), nas: Some(nas), ..Default::default() };
        assert_eq!(r.repository_url(&s), r"\\100.64.0.10\Backup\restic");
        assert_eq!(r.share(&s).unwrap().mac, None);
    }

    #[test]
    fn only_tailscale_addresses_and_one_way_are_accepted() {
        let good: Route = serde_json::from_str(TAILSCALE).unwrap();
        for (ip, ok) in [("100.64.0.1", true), ("100.127.255.1", true), ("100.128.0.1", false), ("192.0.2.1", false)] {
            assert_eq!(Route { tailscale: Some(ip.parse().unwrap()), ..good.clone() }.validate().is_ok(), ok, "{ip}");
        }
        assert!(Route { ssh: with_key().ssh, ..good.clone() }.validate().is_err());
        assert!(Route { tailscale: None, ..good }.validate().is_err());
    }

    #[test]
    fn nothing_can_add_lines_or_options_to_the_ssh_configuration() {
        let edits: [fn(&mut Ssh, String); 3] =
            [|s, v| s.jump.host = v, |s, v| s.nas.user = v, |s, v| s.nas.host_key = v];
        for bad in ["a\nProxyCommand x", "-oProxyCommand=x", "a b c", "a\"b", "%h", ""] {
            for edit in edits {
                let mut r = with_key();
                edit(r.ssh.as_mut().unwrap(), bad.into());
                assert!(r.validate().is_err(), "{bad:?}");
            }
        }
        for bad in ["restic", "/", "/a/../b", "/a\nb"] {
            let mut r = with_key();
            r.ssh.as_mut().unwrap().repository = bad.into();
            assert!(r.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn typing_errors_are_reported() {
        assert!(serde_json::from_str::<Route>(&TAILSCALE.replace("upload_limit_kib", "upload_limit")).is_err());
    }
}
