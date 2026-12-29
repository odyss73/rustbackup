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
    fn restart(&mut self) {
        self.engine.shutdown();
        self.thread.take().unwrap().join().unwrap();
        let paths = Paths { data: self.dir.path().join("data"), tools: self.dir.path().join("tools") };
        self.engine = Engine::new(paths).unwrap();
        let e = self.engine.clone();
        self.thread = Some(std::thread::spawn(move || e.run()));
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
    let Some(mut rig) = Rig::new() else { return };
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
    let s = rig.wait("pause", |s| s.phase == Phase::Paused);
    assert!(s.job.is_some_and(|j| j.progress.held));
    // Paused in place: nothing moves
    sleep(Duration::from_secs(1));
    let held = size(&data);
    sleep(Duration::from_secs(2));
    assert_eq!(size(&data), held);
    // The computer is switched off meanwhile
    rig.restart();
    let s = rig.wait("pause after the restart", |s| s.phase == Phase::Paused && s.job.is_none());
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
fn resume_continues_a_backup_that_was_not_due_yet() {
    let Some(rig) = Rig::new() else { return };
    rig.configure(Some(PASSWORD));
    fs::write(rig.src().join("a"), "a").unwrap();
    let first = rig.wait("first backups", |s| s.history.maintenance_ok.is_some() && s.phase == Phase::Idle);
    assert!(first.history.unfinished.is_empty());

    rig.ok(Request::Pause);
    rig.wait("pause without a job", |s| s.phase == Phase::Paused);
    rig.ok(Request::Resume);
    rig.wait("idle after the pause", |s| s.phase == Phase::Idle);

    for i in 0..60u64 {
        noise(&rig.src().join(format!("f{i}")), 16 << 20, 0x9E37_79B9 + i);
    }
    let data = rig.repo().join("data");
    rig.ok(Request::BackupNow { kind: JobKind::Files });
    rig.wait("some data", |_| size(&data) > 200 << 20);
    rig.ok(Request::Pause);
    let s = rig.wait("pause", |s| s.phase == Phase::Paused);
    let started = s.job.expect("the job is held").started;
    sleep(Duration::from_secs(2));
    assert_eq!((&s.history.unfinished[..], s.history.files_ok), (&[JobKind::Files][..], first.history.files_ok));
    rig.ok(Request::Resume);
    let s = rig.wait("the same job", |s| s.phase == Phase::Running);
    assert_eq!(s.job.unwrap().started, started, "it started again instead of continuing");
    let s = rig.wait("completion", |s| s.phase == Phase::Idle && s.history.files_ok > first.history.files_ok);
    assert!(s.history.unfinished.is_empty() && s.history.last_error.is_none(), "{s:#?}");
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

    // The job that failed runs again by itself once the settings are corrected
    fs::rename(rig.repo(), rig.dir.path().join("moved")).unwrap();
    rig.configure(Some(PASSWORD));
    let s = rig.wait("error", |s| s.history.last_error.is_some());
    assert!(s.history.last_error.unwrap().contains("missing"));
    assert!(!rig.repo().exists());
}
