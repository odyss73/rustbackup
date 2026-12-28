//! Runs the engine against a real restic. Set RUSTBACKUP_TEST_RESTIC to its path.
//! On Windows this needs administrator rights, because the engine uses VSS.

use rustbackup_core::config::Settings;
use rustbackup_core::engine::Engine;
use rustbackup_core::paths::Paths;
use rustbackup_core::proto::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

const PASSWORD: &str = "correct horse battery";

struct Rig {
    dir: tempfile::TempDir,
    engine: Arc<Engine>,
    restic: PathBuf,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Rig {
    fn new() -> Option<Self> {
        let Some(exe) = std::env::var_os("RUSTBACKUP_TEST_RESTIC") else {
            eprintln!("skipped: RUSTBACKUP_TEST_RESTIC is not set");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { data: dir.path().join("data"), tools: dir.path().join("tools") };
        fs::create_dir_all(&paths.tools).unwrap();
        fs::create_dir_all(dir.path().join("src/sub")).unwrap();
        fs::copy(exe, paths.restic()).unwrap();
        let restic = paths.restic();
        let engine = Engine::new(paths).unwrap();
        let e = engine.clone();
        let thread = Some(std::thread::spawn(move || e.run()));
        Some(Self { dir, engine, restic, thread })
    }
    fn src(&self) -> PathBuf {
        self.dir.path().join("src")
    }
    fn repo(&self) -> PathBuf {
        self.dir.path().join("repo")
    }
    fn settings(&self) -> Settings {
        Settings {
            repository: self.repo().to_string_lossy().into(),
            sources: vec![self.src().to_string_lossy().into()],
            excludes: vec!["*.skip".into()],
            ..Default::default()
        }
    }
    fn configure(&self, password: Option<&str>) {
        self.engine.configure(self.settings(), None, password.map(String::from)).unwrap();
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
    fn snapshots(&self) -> Vec<Snapshot> {
        match self.engine.handle(Request::Snapshots) {
            Response::Snapshots(s) => s,
            r => panic!("{r:?}"),
        }
    }
    fn ok(&self, r: Request) {
        let a = self.engine.handle(r);
        assert!(matches!(a, Response::Ok), "{a:?}");
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.engine.shutdown();
        let _ = self.thread.take().unwrap().join();
    }
}

fn noise(path: &Path, len: usize, mut x: u64) {
    let mut v = Vec::with_capacity(len);
    while v.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    fs::write(path, v).unwrap();
}

fn size(p: &Path) -> u64 {
    fs::read_dir(p)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            if e.file_type().unwrap().is_dir() {
                size(&e.path())
            } else {
                e.metadata().unwrap().len()
            }
        })
        .sum()
}

#[test]
fn backs_up_maintains_and_restores() {
    let Some(rig) = Rig::new() else { return };
    let name = "sub/\u{3b1}\u{3c1}\u{3c7}\u{3b5}\u{3af}\u{3bf}.txt";
    fs::write(rig.src().join(name), "content").unwrap();
    fs::write(rig.src().join("no.skip"), "x").unwrap();
    assert_eq!(rig.wait("setup", |s| s.phase == Phase::NeedsSetup).history.files_ok, None);
    rig.configure(Some(PASSWORD));
    // Files first, then maintenance, without any request
    let s = rig.wait("maintenance", |s| s.history.maintenance_ok.is_some() && s.job.is_none());
    assert!(s.history.files_ok.is_some() && !s.history.incomplete && s.history.last_error.is_none(), "{s:#?}");
    assert!(s.next_run.is_some() && s.storage_free.is_some());

    let snaps = rig.snapshots();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].tags, ["laptop"]);

    let target = rig.dir.path().join("restored");
    let folder: String = rig.src().to_string_lossy().into();
    rig.ok(Request::Restore { snapshot: snaps[0].id.clone(), folder, target: target.to_string_lossy().into() });
    rig.wait("restore", |s| s.job.is_none() && target.join(name).is_file());
    assert_eq!(fs::read_to_string(target.join(name)).unwrap(), "content");
    assert!(!target.join("no.skip").exists());
}

#[test]
fn an_interrupted_backup_continues() {
    let Some(rig) = Rig::new() else { return };
    let mut total = 0;
    for i in 0..60u64 {
        noise(&rig.src().join(format!("f{i}")), 16 << 20, 0x9E37_79B9 + i);
        total += 16 << 20;
    }
    rig.configure(Some(PASSWORD));
    // Stop once a good part has reached the repository
    let data = rig.repo().join("data");
    rig.wait("some data", |_| data.is_dir() && size(&data) > total / 4);
    rig.ok(Request::Pause);
    let s = rig.wait("pause", |s| s.phase == Phase::Paused && s.job.is_none());
    assert!(s.history.incomplete && s.history.files_ok.is_none(), "the backup ended before the pause: {s:#?}");
    let before = size(&data);
    rig.ok(Request::Resume);
    let s = rig.wait("completion", |s| s.history.files_ok.is_some());
    assert_eq!(s.history.last_error, None);
    let after = size(&data);
    println!("stored before the pause: {before}, at the end: {after}, source: {total}");
    // Sending everything again would add `before` once more
    assert!(after < total + before / 2, "data was sent twice");
}

#[test]
fn maintenance_keeps_files_and_image_of_the_same_day() {
    let Some(rig) = Rig::new() else { return };
    fs::write(rig.src().join("a"), "1").unwrap();
    rig.configure(Some(PASSWORD));
    rig.wait("first run", |s| s.history.maintenance_ok.is_some() && s.job.is_none());
    let image = Command::new(&rig.restic)
        .args(["backup", "--quiet", "--tag", "system", "--stdin-filename", "system.wim", "--stdin-from-command", "--"])
        .arg(&rig.restic)
        .arg("version")
        .env("RESTIC_REPOSITORY", rig.repo())
        .env("RESTIC_PASSWORD", PASSWORD)
        .status()
        .unwrap();
    assert!(image.success());
    let first = rig.engine.status().history.maintenance_ok;
    rig.ok(Request::BackupNow { kind: JobKind::Maintenance });
    rig.wait("maintenance", |s| s.history.maintenance_ok != first);
    let mut tags: Vec<_> = rig.snapshots().into_iter().flat_map(|s| s.tags).collect();
    tags.sort();
    assert_eq!(tags, ["laptop", "system"]);
}

#[test]
fn a_wrong_password_or_a_lost_repository_never_starts_over() {
    let Some(rig) = Rig::new() else { return };
    fs::write(rig.src().join("a"), "1").unwrap();
    rig.configure(Some(PASSWORD));
    rig.wait("first run", |s| s.history.maintenance_ok.is_some() && s.job.is_none());

    rig.configure(Some("a different password"));
    rig.ok(Request::BackupNow { kind: JobKind::Files });
    let s = rig.wait("error", |s| s.history.last_error.is_some());
    assert!(s.history.last_error.unwrap().contains("password is wrong"));

    rig.configure(Some(PASSWORD));
    fs::rename(rig.repo(), rig.dir.path().join("moved")).unwrap();
    rig.ok(Request::BackupNow { kind: JobKind::Files });
    let s = rig.wait("error", |s| s.history.last_error.is_some());
    assert!(s.history.last_error.unwrap().contains("missing"));
    assert!(!rig.repo().exists());
}

/// Two SSH servers on this computer stand in for the server in the middle and the NAS.
#[cfg(unix)]
mod route {
    use super::*;
    use rustbackup_core::config::Nas;
    use rustbackup_core::route::{Hop, Route, Ssh};
    use std::net::{TcpListener, TcpStream};
    use std::process::{Child, Stdio};

    struct Server(Child, u16);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn keygen(file: &Path) -> String {
        let o = Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-C", "", "-f"]).arg(file).output();
        assert!(o.unwrap().status.success());
        fs::read_to_string(file.with_extension("pub")).unwrap().trim().into()
    }

    fn server(dir: &Path, name: &str) -> (Server, String) {
        let key = keygen(&dir.join(name));
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let conf = dir.join(format!("{name}.conf"));
        let d = dir.display();
        let text = format!(
            "Port {port}\nListenAddress 127.0.0.1\nHostKey {d}/{name}\nAuthorizedKeysFile {d}/client.pub\n\
             PidFile none\nStrictModes no\nPasswordAuthentication no\nPermitRootLogin yes\n\
             Subsystem sftp internal-sftp\n"
        );
        fs::write(&conf, text).unwrap();
        let child =
            Command::new("/usr/sbin/sshd").args(["-D", "-e", "-f"]).arg(&conf).stderr(Stdio::null()).spawn().unwrap();
        let s = Server(child, port);
        let until = Instant::now() + Duration::from_secs(10);
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(Instant::now() < until, "sshd did not start");
            sleep(Duration::from_millis(50));
        }
        (s, key)
    }

    #[test]
    fn backs_up_through_a_server_when_the_nas_is_elsewhere() {
        if !Path::new("/usr/sbin/sshd").exists() {
            eprintln!("skipped: there is no sshd");
            return;
        }
        let Some(rig) = Rig::new() else { return };
        let dir = rig.dir.path();
        fs::write(rig.src().join("a.txt"), "hello").unwrap();
        keygen(&dir.join("client"));
        let (jump, jump_key) = server(dir, "jump");
        let (nas, nas_key) = server(dir, "nas");
        let o = Command::new("id").arg("-un").output().unwrap();
        let user = String::from_utf8(o.stdout).unwrap().trim().to_string();
        let hop =
            |s: &Server, k: &str| Hop { host: "127.0.0.1".into(), port: s.1, user: user.clone(), host_key: k.into() };
        let ssh = Ssh {
            jump: hop(&jump, &jump_key),
            nas: hop(&nas, &nas_key),
            repository: rig.repo().to_string_lossy().into(),
            private_key: fs::read_to_string(dir.join("client")).unwrap(),
        };
        let load = |ssh: &Ssh| {
            let r = Route {
                name: "VPS".into(),
                tailscale: None,
                ssh: Some(ssh.clone()),
                upload_limit_kib: 50_000,
                system_image: false,
                maintenance: false,
            };
            rig.ok(Request::SetRoute { route: Some(Box::new(r)) });
        };

        // A NAS that does not exist on this network
        let far = Nas { host: "192.0.2.10".into(), share: "Backup".into(), user: "u".into(), mac: None };
        let settings = Settings { repository: "restic".into(), nas: Some(far), ..rig.settings() };
        rig.engine.configure(settings, Some("x".into()), Some(PASSWORD.into())).unwrap();
        rig.wait("no NAS", |s| s.phase == Phase::WaitingForNas);

        // A wrong path must not create a second repository
        load(&ssh);
        let s = rig.wait("missing repository", |s| s.history.last_error.is_some());
        let e = s.history.last_error.unwrap();
        assert!(e.contains("missing") && !rig.repo().exists(), "{e}");

        let init = Command::new(&rig.restic)
            .args(["init", "-r"])
            .arg(rig.repo())
            .env("RESTIC_PASSWORD", PASSWORD)
            .output()
            .unwrap();
        assert!(init.status.success());
        rig.ok(Request::TestRoute);
        load(&ssh);
        rig.wait("backup", |s| s.history.files_ok.is_some());
        // Maintenance is due but not allowed away from home
        let s = rig.wait("waiting", |s| s.phase == Phase::WaitingForNas && s.job.is_none());
        assert!(s.history.maintenance_ok.is_none() && s.history.last_error.is_none(), "{s:#?}");
        assert_eq!((s.route.as_deref(), s.nas_online), (Some("VPS"), Some(false)));
        assert_eq!(rig.snapshots().len(), 1);

        let out = dir.join("out");
        rig.ok(Request::Restore {
            snapshot: "latest".into(),
            folder: rig.src().to_string_lossy().into(),
            target: out.to_string_lossy().into(),
        });
        rig.wait("restore", |s| s.job.is_none() && out.join("a.txt").is_file());
        assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "hello");

        // The key stays out of the settings, and another server is refused
        let config = fs::read_to_string(dir.join("data/config.json")).unwrap();
        assert!(config.contains("VPS") && !config.contains("PRIVATE KEY"));
        rig.ok(Request::Pause);
        let mut fake = ssh;
        fake.nas.host_key = jump_key;
        load(&fake);
        assert!(matches!(rig.engine.handle(Request::TestRoute), Response::Error(_)));
        rig.ok(Request::SetRoute { route: None });
        assert!(!dir.join("data/route-key").exists() && rig.engine.status().route.is_none());
    }
}
