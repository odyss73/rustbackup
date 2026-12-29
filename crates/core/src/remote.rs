//! Storage that Windows cannot open as a folder: SFTP, FTP and WebDAV. rclone talks to the
//! server, both for restic and for the few small files that rustbackup reads and writes itself.
//!
//! The settings go to rclone through its environment, so the password is never on a command
//! line and no file of rclone is read or written.

use crate::config::{Nas, Protocol};
use crate::platform::{self, ShareError};
use anyhow::{anyhow, bail, Context, Result};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

/// rclone: the folder does not exist.
const EXIT_NO_FOLDER: i32 = 3;

#[derive(Clone, Debug)]
pub struct Remote {
    exe: PathBuf,
    env: Vec<(String, String)>,
    /// Folder on the server that holds the folders of all computers. May be empty.
    base: String,
    /// For messages.
    name: String,
}

fn join(base: &str, path: &str) -> String {
    let path = path.replace('\\', "/");
    let path = path.trim_matches('/');
    match base.trim_end_matches('/') {
        "" if base.is_empty() => path.into(),
        b if path.is_empty() => if b.is_empty() { "/" } else { b }.into(),
        b => format!("{b}/{path}"),
    }
}

/// Removes what the environment of the service may hold for `prefix`.
pub(crate) fn clean_env(c: &mut Command, prefix: &str) {
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().to_ascii_uppercase().starts_with(prefix) {
            c.env_remove(k);
        }
    }
}

impl Remote {
    /// `dir`: a folder for the file with the key of the server.
    pub fn new(exe: PathBuf, nas: &Nas, password: &str, dir: &Path) -> Result<Self> {
        if !exe.is_file() {
            bail!("rclone was not found at {}.", exe.display());
        }
        let mut r = Self { exe, env: vec![], base: nas.share.replace('\\', "/"), name: nas.root() };
        let hidden = r.output(&["obscure", "-"], Some(password.as_bytes()))?;
        if !hidden.status.success() {
            bail!("rclone did not take the password: {}", last_line(&hidden));
        }
        let pass = String::from_utf8_lossy(&hidden.stdout).trim().to_string();
        let port = nas.port();
        let mut set = |k: &str, v: String| r.env.push((format!("RCLONE_CONFIG_NAS_{k}"), v));
        set("USER", nas.user.clone());
        set("PASS", pass);
        match nas.protocol {
            Protocol::Sftp => {
                let key =
                    nas.host_key.as_deref().context("The key of the server is not known. Save the settings again.")?;
                let kind = key.split(' ').next().unwrap_or_default();
                let known = dir.join("known_hosts");
                let line = format!("[{}]:{port} {key}\n", nas.host);
                // Another request may be reading it
                if !std::fs::read(&known).is_ok_and(|t| t == line.as_bytes()) {
                    crate::paths::write_atomic(&known, line.as_bytes()).context("Writing the key of the server")?;
                }
                set("TYPE", "sftp".into());
                set("KNOWN_HOSTS_FILE", known.to_string_lossy().into_owned());
                let kinds = if kind == "ssh-rsa" { "rsa-sha2-512 rsa-sha2-256 ssh-rsa" } else { kind };
                set("HOST_KEY_ALGORITHMS", kinds.into());
                // Many NAS allow SFTP without a shell, and restic checks its data by itself
                set("SHELL_TYPE", "none".into());
                set("DISABLE_HASHCHECK", "true".into());
            }
            Protocol::Ftp | Protocol::Ftps => {
                set("TYPE", "ftp".into());
                if nas.protocol == Protocol::Ftps {
                    set(if port == 990 { "TLS" } else { "EXPLICIT_TLS" }, "true".into());
                    // Uploads hang on some servers when TLS 1.3 resumes a session, and other servers insist
                    // on resuming. With TLS 1.2 both work
                    set("DISABLE_TLS13", "true".into());
                    set("NO_CHECK_CERTIFICATE", nas.any_certificate.to_string());
                }
            }
            Protocol::Webdav | Protocol::Webdavs => {
                set("TYPE", "webdav".into());
                set("VENDOR", "other".into());
                let scheme = if nas.protocol == Protocol::Webdavs { "https" } else { "http" };
                set("URL", format!("{scheme}://{}:{port}", nas.host));
                if nas.any_certificate && nas.protocol == Protocol::Webdavs {
                    r.env.push(("RCLONE_NO_CHECK_CERTIFICATE".into(), "true".into()));
                }
            }
            Protocol::Smb | Protocol::Nfs => bail!("Windows opens this storage by itself."),
        }
        if !matches!(nas.protocol, Protocol::Webdav | Protocol::Webdavs) {
            r.env.push(("RCLONE_CONFIG_NAS_HOST".into(), nas.host.clone()));
            r.env.push(("RCLONE_CONFIG_NAS_PORT".into(), port.to_string()));
        }
        Ok(r)
    }

    /// Gives restic the way to rclone and rclone the way to the server.
    pub(crate) fn prepare(&self, c: &mut Command) {
        self.environment(c);
        // restic splits this value like a list and then like a shell
        c.arg("-o").arg(format!("\"rclone.program=\"\"{}\"\"\"", self.exe.display()));
    }

    fn environment(&self, c: &mut Command) {
        clean_env(c, "RCLONE_");
        c.env("RCLONE_CONFIG", if cfg!(windows) { "NUL" } else { "/dev/null" });
        // A connection that says nothing for this long is dead, and rclone opens another one
        c.env("RCLONE_CONTIMEOUT", "15s").env("RCLONE_TIMEOUT", "60s");
        c.envs(self.env.iter().map(|(k, v)| (k, v)));
    }

    /// `path` below the base, as rclone names it.
    fn at(&self, path: &str) -> String {
        format!("nas:{}", join(&self.base, path))
    }

    pub fn repository(&self, folder: &str) -> String {
        format!("rclone:{}", self.at(folder))
    }

    fn output(&self, args: &[&str], input: Option<&[u8]>) -> Result<Output> {
        let mut c = Command::new(&self.exe);
        self.environment(&mut c);
        // One try each: a NAS may block a computer after a few wrong logins
        c.args(["--retries", "1", "--low-level-retries", "1"]);
        c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        platform::prepare(&mut c);
        let mut child = c.spawn().with_context(|| format!("Starting {}", self.exe.display()))?;
        // Only small texts are sent, so this cannot block. A failure shows in the exit code
        let _ = child.stdin.take().unwrap().write_all(input.unwrap_or_default());
        Ok(child.wait_with_output()?)
    }

    fn done(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
        let o = self.output(args, input)?;
        if !o.status.success() {
            bail!("{}: {}", self.name, last_line(&o));
        }
        Ok(o.stdout)
    }

    /// Tries the login and the base folder.
    pub fn check(&self) -> Result<(), ShareError> {
        let o = self.output(&["lsf", &self.at("")], None).map_err(|e| ShareError::Other(format!("{e:#}")))?;
        if o.status.success() {
            return Ok(());
        }
        if o.status.code() == Some(EXIT_NO_FOLDER) {
            return Err(ShareError::Other(format!("{}: this folder does not exist on the server.", self.name)));
        }
        let text = last_line(&o);
        let has = |list: &[&str]| list.iter().any(|t| text.contains(t));
        Err(if has(&["unable to authenticate", ": 530 ", "401 Unauthorized"]) {
            ShareError::Login(format!("{}: the server refused the user or the password.", self.name))
        } else if has(&["knownhosts:", "no common algorithm for host key"]) {
            ShareError::Other(format!(
                "{}: the server shows another key than before, so the password was not sent. If the NAS was \
                 replaced or set up again, choose to trust the new key in the settings.",
                self.name
            ))
        } else if has(&["x509:"]) {
            ShareError::Other(format!(
                "{}: the certificate of the server is not from a known authority. If it is your own NAS, accept \
                 its certificate in the settings.",
                self.name
            ))
        } else {
            ShareError::Other(format!("{}: {text}", self.name))
        })
    }

    /// Names in a folder, and whether each is a folder. A missing folder is empty.
    pub fn list(&self, dir: &str) -> Result<Vec<(String, bool)>> {
        let o = self.output(&["lsf", &self.at(dir)], None)?;
        if o.status.code() == Some(EXIT_NO_FOLDER) {
            return Ok(vec![]);
        }
        if !o.status.success() {
            bail!("{}: {}", self.name, last_line(&o));
        }
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        Ok(text.lines().map(|l| (l.trim_end_matches('/').to_string(), l.ends_with('/'))).collect())
    }

    pub fn read(&self, file: &str) -> Result<Vec<u8>> {
        self.done(&["cat", &self.at(file)], None)
    }

    pub fn write(&self, file: &str, data: &[u8]) -> Result<()> {
        self.done(&["rcat", &self.at(file)], Some(data)).map(drop)
    }

    pub fn make_dir(&self, dir: &str) -> Result<()> {
        self.done(&["mkdir", &self.at(dir)], None).map(drop)
    }

    /// Makes `dir` on the server the same as the local folder.
    pub fn upload(&self, from: &Path, dir: &str) -> Result<()> {
        self.done(&["sync", &from.to_string_lossy(), &self.at(dir)], None).map(drop)
    }

    pub fn download(&self, dir: &str, to: &Path) -> Result<()> {
        self.done(&["copy", &self.at(dir), &to.to_string_lossy()], None).map(drop)
    }

    /// Free and total bytes. Not every server tells.
    pub fn space(&self) -> Option<(u64, u64)> {
        let o = self.output(&["about", "--json", &self.at("")], None).ok().filter(|o| o.status.success())?;
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).ok()?;
        Some((v["free"].as_u64()?, v["total"].as_u64()?))
    }
}

/// The last message of rclone without its time and level.
fn last_line(o: &Output) -> String {
    let text = String::from_utf8_lossy(&o.stderr);
    let line = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no details");
    let line = ["CRITICAL: ", "ERROR : ", "NOTICE: "].iter().find_map(|m| line.split_once(m)).map_or(line, |p| p.1);
    line.trim().to_string()
}

// ---------- the key of an SSH server ----------

/// Asks an SSH server for its public key, as `known_hosts` stores it. Nothing secret is sent:
/// the connection ends before a login. rclone later accepts only a server that owns this key.
pub fn host_key(host: &str, port: u16) -> Result<String> {
    use std::net::ToSocketAddrs;
    let limit = Duration::from_secs(10);
    let a = (host, port).to_socket_addrs()?.next().with_context(|| format!("{host} has no address."))?;
    let s = TcpStream::connect_timeout(&a, limit).with_context(|| format!("{host}:{port}"))?;
    s.set_read_timeout(Some(limit))?;
    s.set_write_timeout(Some(limit))?;
    read_host_key(s).with_context(|| format!("{host}:{port} does not answer like an SSH server"))
}

fn put(out: &mut Vec<u8>, s: &[u8]) {
    out.extend((s.len() as u32).to_be_bytes());
    out.extend(s);
}

fn take<'a>(p: &mut &'a [u8]) -> Result<&'a [u8]> {
    let (n, rest) = p.split_first_chunk::<4>().context("A short message")?;
    let (s, rest) = rest.split_at_checked(u32::from_be_bytes(*n) as usize).context("A short message")?;
    *p = rest;
    Ok(s)
}

fn send(s: &mut impl Write, payload: &[u8]) -> Result<()> {
    let pad = 8 - (payload.len() + 5) % 8;
    let pad = if pad < 4 { pad + 8 } else { pad };
    let mut p = ((payload.len() + pad + 1) as u32).to_be_bytes().to_vec();
    p.push(pad as u8);
    p.extend(payload);
    p.resize(p.len() + pad, 0);
    Ok(s.write_all(&p)?)
}

/// The next message that is not just talk (disconnect is an error).
fn receive(s: &mut impl Read) -> Result<Vec<u8>> {
    for _ in 0..20 {
        let mut head = [0; 5];
        s.read_exact(&mut head)?;
        let (len, pad) = (u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize, head[4] as usize);
        if len > 100_000 || len < pad + 2 {
            bail!("A message of {len} bytes");
        }
        let mut p = vec![0; len - 1];
        s.read_exact(&mut p)?;
        p.truncate(len - 1 - pad);
        match p[0] {
            1 => bail!("The server ended the connection."),
            2..=4 => {}
            _ => return Ok(p),
        }
    }
    bail!("Too many messages")
}

fn read_host_key(mut s: impl Read + Write) -> Result<String> {
    s.write_all(b"SSH-2.0-rustbackup\r\n")?;
    // The server may send some lines before its version
    let mut line = Vec::new();
    for _ in 0..8192 {
        let mut b = [0];
        s.read_exact(&mut b)?;
        if b[0] != b'\n' {
            line.push(b[0]);
        } else if line.starts_with(b"SSH-") {
            break;
        } else {
            line.clear();
        }
    }
    if !line.starts_with(b"SSH-") {
        bail!("No version");
    }

    const EXCHANGES: [&str; 3] = ["curve25519-sha256", "ecdh-sha2-nistp256", "diffie-hellman-group14-sha256"];
    let ciphers = "aes128-ctr,aes256-ctr,aes128-gcm@openssh.com,aes256-gcm@openssh.com,chacha20-poly1305@openssh.com";
    let macs = "hmac-sha2-256,hmac-sha2-512,hmac-sha2-256-etm@openssh.com,hmac-sha2-512-etm@openssh.com,hmac-sha1";
    let keys =
        "ssh-ed25519,ecdsa-sha2-nistp256,ecdsa-sha2-nistp384,ecdsa-sha2-nistp521,rsa-sha2-512,rsa-sha2-256,ssh-rsa";
    let mut init = vec![20];
    init.extend([0; 16]);
    for list in [&EXCHANGES.join(","), keys, ciphers, ciphers, macs, macs, "none", "none", "", ""] {
        put(&mut init, list.as_bytes());
    }
    init.extend([0; 5]);
    send(&mut s, &init)?;

    let theirs = receive(&mut s)?;
    if theirs[0] != 20 || theirs.len() < 17 {
        bail!("No key exchange");
    }
    let theirs = String::from_utf8_lossy(take(&mut &theirs[17..])?).into_owned();
    let chosen = EXCHANGES.iter().find(|e| theirs.split(',').any(|t| t == **e));
    // The key comes with the first answer. No secret is agreed on, so any valid number will do
    let mut mine = vec![30];
    match *chosen.ok_or_else(|| anyhow!("The server offers only old methods: {theirs}"))? {
        "curve25519-sha256" => put(&mut mine, &[9; 32]),
        "ecdh-sha2-nistp256" => {
            // The base point of the curve
            const G: &str = "046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296\
                             4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5";
            let g: Vec<u8> = (0..G.len()).step_by(2).map(|i| u8::from_str_radix(&G[i..i + 2], 16).unwrap()).collect();
            put(&mut mine, &g);
        }
        _ => put(&mut mine, &[0x55; 255]),
    }
    send(&mut s, &mine)?;
    let answer = receive(&mut s)?;
    if answer[0] != 31 {
        bail!("No key");
    }
    let key = take(&mut &answer[1..])?;
    let kind = std::str::from_utf8(take(&mut &key[..])?)?;
    if !keys.split(',').any(|k| k == kind) {
        bail!("An unknown kind of key");
    }
    Ok(format!("{kind} {}", platform::base64(key)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_below_the_base() {
        for (base, path, whole) in [
            ("", "PC", "PC"),
            ("", "", ""),
            ("/", "PC", "/PC"),
            ("/", "", "/"),
            ("Backup/", r"a\b", "Backup/a/b"),
            ("/share/Backup", "", "/share/Backup"),
        ] {
            assert_eq!(join(base, path), whole, "{base} {path}");
        }
    }
}
