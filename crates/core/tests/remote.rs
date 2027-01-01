//! Runs the engine against real SFTP, FTP and WebDAV servers, which rclone plays. Set
//! RUSTBACKUP_TEST_RESTIC and RUSTBACKUP_TEST_RCLONE to the paths of the two programs.

use rustbackup_core::config::{Nas, Protocol, Settings};
use rustbackup_core::engine::Engine;
use rustbackup_core::paths::Paths;
use rustbackup_core::proto::*;
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

const USER: &str = "backup";
const LOGIN: &str = "NAS \"\u{3ba}\u{3c9}\u{3b4}\" $1'";
const PASSWORD: &str = "correct horse battery";
const FOLDER: &str = "PC-1";

const FTP_SERVER: &str = "
import sys
from pyftpdlib.authorizers import DummyAuthorizer
from pyftpdlib.handlers import FTPHandler, TLS_FTPHandler
from pyftpdlib.servers import FTPServer
port, root, user, password, *cert = sys.argv[1:]
H = TLS_FTPHandler if cert else FTPHandler
H.authorizer = DummyAuthorizer()
H.authorizer.add_user(user, password, root, perm='elradfmwMT')
if cert:
    H.certfile, H.keyfile = cert
    H.tls_control_required = H.tls_data_required = True
FTPServer(('127.0.0.1', int(port)), H).serve_forever()
";

struct Server(Child);
impl Server {
    fn start(rclone: &Path, what: &str, port: u16, dir: &Path, more: &[&str]) -> Self {
        let mut c = Command::new(rclone);
        c.args(["serve", what, &dir.to_string_lossy(), "--addr", &format!("127.0.0.1:{port}")]);
        c.args(["--user", USER, "--pass", LOGIN])
            .args(more)
            .env("RCLONE_CONFIG", if cfg!(windows) { "NUL" } else { "/dev/null" });
        Self::wait(c, port)
    }
    fn wait(mut c: Command, port: u16) -> Self {
        let s = Self(c.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
        let until = Instant::now() + Duration::from_secs(20);
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(Instant::now() < until, "the server did not start");
            sleep(Duration::from_millis(100));
        }
        s
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Rig {
    dir: tempfile::TempDir,
    engine: Arc<Engine>,
    rclone: PathBuf,
    port: u16,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Rig {
    fn new() -> Option<Self> {
        let get = std::env::var_os;
        let (Some(restic), Some(rclone)) = (get("RUSTBACKUP_TEST_RESTIC"), get("RUSTBACKUP_TEST_RCLONE")) else {
            eprintln!("skipped: RUSTBACKUP_TEST_RESTIC or RUSTBACKUP_TEST_RCLONE is not set");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let paths = Self::paths(dir.path());
        for d in [&paths.tools, &dir.path().join("src"), &dir.path().join("server/Back up")] {
            fs::create_dir_all(d).unwrap();
        }
        fs::copy(restic, paths.restic()).unwrap();
        fs::copy(rclone, paths.rclone()).unwrap();
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let rclone = paths.rclone();
        let engine = Engine::new(paths).unwrap();
        let e = engine.clone();
        let thread = Some(std::thread::spawn(move || e.run()));
        Some(Self { dir, engine, rclone, port, thread })
    }
    /// With a space, as in `C:\Program Files`.
    fn paths(dir: &Path) -> Paths {
        Paths { data: dir.join("data"), tools: dir.join("Program Files") }
    }
    fn restart(&mut self) {
        self.engine.shutdown();
        self.thread.take().unwrap().join().unwrap();
        self.engine = Engine::new(Self::paths(self.dir.path())).unwrap();
        let e = self.engine.clone();
        self.thread = Some(std::thread::spawn(move || e.run()));
    }
    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }
    fn serve(&self, what: &str, more: &[&str]) -> Server {
        Server::start(&self.rclone, what, self.port, &self.path("server"), more)
    }
    /// The FTP server of rclone does not encrypt the way clients expect, and lists nothing on Windows.
    fn serve_ftp(&self, certificate: &[&str]) -> Option<Server> {
        let python = if cfg!(windows) { "python" } else { "python3" };
        let found = Command::new(python).args(["-c", "import pyftpdlib.handlers as h; h.TLS_FTPHandler"]).output();
        if !found.is_ok_and(|o| o.status.success()) {
            eprintln!("skipped: Python has no pyftpdlib with TLS");
            return None;
        }
        let mut c = Command::new(python);
        c.args(["-c", FTP_SERVER, &self.port.to_string(), &self.path("server").to_string_lossy(), USER, LOGIN]);
        c.args(certificate);
        Some(Server::wait(c, self.port))
    }
    fn settings(&self, protocol: Protocol) -> Settings {
        Settings {
            repository: FOLDER.into(),
            nas: Some(Nas {
                protocol,
                host: "127.0.0.1".into(),
                port: Some(self.port),
                share: "Back up".into(),
                user: USER.into(),
                ..Default::default()
            }),
            sources: vec![self.path("src").to_string_lossy().into()],
            excludes: vec![],
            ..Default::default()
        }
    }
    fn configure(&self, s: &Settings, login: Option<&str>) -> Result<(), String> {
        let r = self.engine.configure(s.clone(), login.map(String::from), Some(PASSWORD.into()));
        r.map_err(|e| format!("{e:#}"))
    }
    fn ok(&self, r: Request) {
        let a = self.engine.handle(r);
        assert!(matches!(a, Response::Ok), "{a:?}");
    }
    fn snapshots(&self) -> Vec<Snapshot> {
        match self.engine.handle(Request::Snapshots) {
            Response::Snapshots(s) => s,
            r => panic!("{r:?}"),
        }
    }
    fn wait(&self, what: &str, f: impl Fn(&Status) -> bool) -> Status {
        let until = Instant::now() + Duration::from_secs(180);
        loop {
            let s = self.engine.status();
            if f(&s) {
                return s;
            }
            assert!(Instant::now() < until, "timed out waiting for {what}: {s:#?}");
            sleep(Duration::from_millis(50));
        }
    }
    /// Settings, a wrong password, backup, maintenance, a new encryption password and restore.
    fn everything(&self, s: Settings) {
        fs::write(self.path("src/a.txt"), "content").unwrap();
        let e = self.configure(&s, Some("wrong")).unwrap_err();
        assert!(e.contains("refused the user or the password"), "{e}");
        self.configure(&s, Some(LOGIN)).unwrap();
        self.wait("ready", |s| s.phase == Phase::Ready && s.nas_online == Some(true));
        let home = self.path("server/Back up");
        assert!(home.join(FOLDER).is_dir(), "saving makes the folder");

        self.ok(Request::BackupNow { kind: JobKind::Files });
        let status = self.wait("maintenance", |s| s.history.maintenance_ok.is_some() && s.job.is_none());
        assert!(status.history.last_error.is_none() && !status.history.incomplete, "{status:#?}");
        assert!(home.join(FOLDER).join("config").is_file());
        self.ok(Request::ChangePassword { new: "another long password".into() });
        assert_eq!(self.snapshots().len(), 1);

        let target = self.path("restored");
        self.ok(Request::Restore {
            snapshot: "latest".into(),
            folder: self.path("src").to_string_lossy().into(),
            target: target.to_string_lossy().into(),
        });
        self.wait("restore", |s| s.job.is_none() && target.join("a.txt").is_file());
        assert_eq!(fs::read_to_string(target.join("a.txt")).unwrap(), "content");
        for file in ["config.json", "history.json", "logs/files.log"] {
            let text = fs::read_to_string(self.path("data").join(file)).unwrap_or_default();
            assert!(!text.contains(LOGIN), "{file} holds the password");
        }
    }
    /// A certificate that nobody vouches for, as a NAS makes it.
    fn certificate(&self) -> Option<(String, String)> {
        let (c, k) = (self.path("cert.pem"), self.path("key.pem"));
        let mut o = Command::new("openssl");
        o.args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=nas", "-keyout"]);
        let ok = o.arg(&k).arg("-out").arg(&c).output().is_ok_and(|o| o.status.success());
        if !ok {
            eprintln!("skipped: openssl made no certificate");
        }
        ok.then(|| (c.to_string_lossy().into(), k.to_string_lossy().into()))
    }
    /// The certificate is refused until the user accepts it.
    fn with_certificate(&self, p: Protocol) {
        let mut s = self.settings(p);
        let e = self.configure(&s, Some(LOGIN)).unwrap_err();
        assert!(e.contains("certificate"), "{e}");
        s.nas.as_mut().unwrap().any_certificate = true;
        self.everything(s);
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.engine.shutdown();
        let _ = self.thread.take().unwrap().join();
    }
}

#[test]
fn sftp() {
    let Some(rig) = Rig::new() else { return };
    let server = rig.serve("sftp", &[]);
    rig.everything(rig.settings(Protocol::Sftp));
    drop(server);

    // Another server at the same address does not get the password
    let key = rig.path("other-key");
    let made = Command::new("ssh-keygen").args(["-q", "-t", "rsa", "-N", "", "-f"]).arg(&key).output();
    if !made.is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: ssh-keygen made no key");
        return;
    }
    let _server = rig.serve("sftp", &["--key", &key.to_string_lossy()]);
    let r = rig.engine.handle(Request::Snapshots);
    assert!(matches!(&r, Response::Error(e) if e.contains("another key")), "{r:?}");
    // The user trusts it: the settings are saved without the old key
    let mut s = rig.settings(Protocol::Sftp);
    s.nas.as_mut().unwrap().host_key = None;
    rig.engine.configure(s, None, None).unwrap();
    assert_eq!(rig.snapshots().len(), 1);
}

#[test]
fn ftp() {
    let Some(rig) = Rig::new() else { return };
    let Some(_server) = rig.serve_ftp(&[]) else { return };
    rig.everything(rig.settings(Protocol::Ftp));
}

#[test]
fn ftps() {
    let Some(rig) = Rig::new() else { return };
    let Some((cert, key)) = rig.certificate() else { return };
    let Some(_server) = rig.serve_ftp(&[&cert, &key]) else { return };
    rig.with_certificate(Protocol::Ftps);
}

#[test]
fn webdav() {
    let Some(rig) = Rig::new() else { return };
    let _server = rig.serve("webdav", &[]);
    rig.everything(rig.settings(Protocol::Webdav));
}

#[test]
fn webdavs() {
    let Some(rig) = Rig::new() else { return };
    let Some((cert, key)) = rig.certificate() else { return };
    let _server = rig.serve("webdav", &["--cert", &cert, "--key", &key]);
    rig.with_certificate(Protocol::Webdavs);
}

#[test]
fn a_missing_folder_is_named() {
    let Some(rig) = Rig::new() else { return };
    let _server = rig.serve("sftp", &[]);
    let mut s = rig.settings(Protocol::Sftp);
    s.nas.as_mut().unwrap().share = "Typo".into();
    let e = rig.configure(&s, Some(LOGIN)).unwrap_err();
    assert!(e.contains("Typo") && e.contains("does not exist"), "{e}");
}

/// Windows updates the sizes in a folder late, so each file is asked.
fn size(p: &Path) -> u64 {
    let Ok(d) = fs::read_dir(p) else { return 0 };
    d.flatten()
        .map(|e| if e.path().is_dir() { size(&e.path()) } else { fs::metadata(e.path()).map_or(0, |m| m.len()) })
        .sum()
}

/// Pause, then a restart of the computer in the middle of an upload.
fn interrupted(what: &str, p: Protocol) {
    let Some(mut rig) = Rig::new() else { return };
    let mut x = 0x9E37_79B9u64;
    for i in 0..60 {
        let mut v = Vec::with_capacity(16 << 20);
        while v.len() < 16 << 20 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            v.extend_from_slice(&x.to_le_bytes());
        }
        fs::write(rig.path("src").join(format!("f{i}")), v).unwrap();
    }
    let total = 60 << 20 << 4;
    let server = if what == "ftp" { rig.serve_ftp(&[]) } else { Some(rig.serve(what, &[])) };
    let Some(_server) = server else { return };
    rig.configure(&rig.settings(p), Some(LOGIN)).unwrap();
    rig.ok(Request::BackupNow { kind: JobKind::Files });
    let data = rig.path("server/Back up").join(FOLDER).join("data");
    rig.wait("some data", |_| size(&data) > total / 3 * 2);
    rig.ok(Request::Pause);
    let s = rig.wait("pause", |s| s.phase == Phase::Paused);
    assert!(s.job.is_some_and(|j| j.progress.held), "it ended before the pause");
    sleep(Duration::from_secs(2));
    let held = size(&data);
    sleep(Duration::from_secs(2));
    assert_eq!(size(&data), held, "rclone is paused too");
    rig.restart();
    rig.wait("pause after the restart", |s| s.phase == Phase::Paused && s.job.is_none());
    let before = size(&data);
    rig.ok(Request::Resume);
    let s = rig.wait("completion", |s| s.history.maintenance_ok.is_some() && s.job.is_none());
    assert_eq!(s.history.last_error, None);
    let after = size(&data);
    println!("{what}: stored before the pause: {before}, at the end: {after}, source: {total}");
    // Up to five packs of 64 MB were on their way and are sent again, everything else is not
    assert!(after < total + (6 << 26), "data was sent twice");
}

#[test]
fn an_interrupted_sftp_backup_continues() {
    interrupted("sftp", Protocol::Sftp);
}

#[test]
fn an_interrupted_ftp_backup_continues() {
    interrupted("ftp", Protocol::Ftp);
}
