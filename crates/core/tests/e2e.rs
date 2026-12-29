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
    /// Sets everything up and presses the button.
    fn start(&self) {
        self.configure(Some(PASSWORD));
        self.ok(Request::BackupNow { kind: JobKind::Files });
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
    fn plain_restic(&self, password: &str, args: &[&str]) -> bool {
        let mut c = Command::new(&self.restic);
        c.args(args).env("RESTIC_REPOSITORY", self.repo()).env("RESTIC_PASSWORD", password);
        c.output().unwrap().status.success()
    }
    fn opens(&self, password: &str) -> bool {
        self.plain_restic(password, &["cat", "config"])
    }
    /// Replaces PASSWORD without the engine.
    fn restic_key(&self, new: &str) {
        let file = self.dir.path().join("key.txt");
        fs::write(&file, new).unwrap();
        assert!(self.plain_restic(PASSWORD, &["key", "passwd", "--new-password-file", &file.to_string_lossy()]));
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
    rig.start();
    // Files first, then maintenance without another request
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
    rig.start();
    // Stop once a good part has reached the repository
    let data = rig.repo().join("data");
    rig.wait("some data", |_| data.is_dir() && size(&data) > total / 2);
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
    rig.start();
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
    rig.start();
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
    rig.start();
    rig.wait("first run", |s| s.history.maintenance_ok.is_some() && s.job.is_none());

    // Another password does not replace the one that opens the backups
    let e = rig.engine.configure(rig.settings(), None, Some("a different password".into())).unwrap_err();
    assert!(e.to_string().contains("does not open them"), "{e}");
    rig.configure(Some(PASSWORD));
    assert_eq!(rig.snapshots().len(), 1);

    // The password was changed by another program
    rig.restic_key("key-of-somebody-else");
    rig.ok(Request::BackupNow { kind: JobKind::Files });
    let s = rig.wait("error", |s| s.history.last_error.is_some());
    assert!(s.history.last_error.unwrap().contains("password is wrong"));
    // The right one is accepted, and the job that failed runs again by itself
    let first = s.history.files_ok;
    rig.configure(Some("key-of-somebody-else"));
    rig.wait("the backup", |s| s.history.files_ok > first && s.job.is_none());

    fs::rename(rig.repo(), rig.dir.path().join("moved")).unwrap();
    rig.ok(Request::BackupNow { kind: JobKind::Files });
    let s = rig.wait("error", |s| s.history.last_error.is_some());
    assert!(s.history.last_error.unwrap().contains("missing"));
    for password in [PASSWORD, "one more password"] {
        assert!(rig.engine.configure(rig.settings(), None, Some(password.into())).is_err());
        assert!(matches!(rig.engine.handle(Request::ChangePassword { new: password.into() }), Response::Error(_)));
    }
    assert!(!rig.repo().exists());
}

#[test]
fn the_password_changes_and_old_backups_stay() {
    let Some(mut rig) = Rig::new() else { return };
    fs::write(rig.src().join("a"), "1").unwrap();
    let change = |rig: &Rig, new: &str| rig.engine.handle(Request::ChangePassword { new: new.into() });
    assert!(!rig.engine.status().password_set);
    rig.start();
    assert!(rig.engine.status().password_set);
    let first = rig.wait("first run", |s| s.history.maintenance_ok.is_some() && s.job.is_none());

    for bad in ["short", " starts with a space", PASSWORD] {
        assert!(matches!(change(&rig, bad), Response::Error(_)), "{bad}");
    }
    let new = "\u{3bd}\u{3ad}\u{3bf}\u{3c2} \u{3ba}\u{3c9}\u{3b4}\u{3b9}\u{3ba}\u{3cc}\u{3c2} 2 \"x\" %";
    rig.ok(Request::ChangePassword { new: new.into() });
    assert_eq!((rig.opens(PASSWORD), rig.opens(new)), (false, true));
    assert!(!rig.dir.path().join("data/new-password.txt").exists());
    // Also after a restart, and with the same history
    rig.restart();
    rig.ok(Request::BackupNow { kind: JobKind::Files });
    let s = rig.wait("second backup", |s| s.history.files_ok > first.history.files_ok && s.job.is_none());
    assert_eq!(s.history.last_error, None);
    assert_eq!(rig.snapshots().len(), 2);

    // Not while a job is using the repository
    for i in 0..30u64 {
        noise(&rig.src().join(format!("f{i}")), 16 << 20, 0x9E37_79B9 + i);
    }
    rig.ok(Request::BackupNow { kind: JobKind::Files });
    rig.wait("the job", |s| s.job.is_some());
    rig.ok(Request::Pause);
    assert!(matches!(change(&rig, PASSWORD), Response::Error(e) if e.contains("running or paused")));
    rig.ok(Request::Resume);
}

#[test]
fn a_new_pc_needs_the_password_of_backups_that_exist() {
    let Some(rig) = Rig::new() else { return };
    rig.ok(Request::Pause);
    assert!(rig.plain_restic(PASSWORD, &["init", "--quiet"]));
    let e = rig.engine.configure(rig.settings(), None, Some("a random new password".into())).unwrap_err();
    assert!(e.to_string().contains("does not open them"), "{e}");
    assert!(matches!(rig.engine.handle(Request::Settings), Response::Settings(None)));
    rig.configure(Some(PASSWORD));

    // Nothing is stored in this place yet, so the password can still change freely
    let empty = Settings { repository: rig.dir.path().join("new").to_string_lossy().into(), ..rig.settings() };
    rig.engine.configure(empty, None, None).unwrap();
    rig.ok(Request::ChangePassword { new: "a random new password".into() });
    let e = rig.engine.configure(rig.settings(), None, None).unwrap_err();
    assert!(e.to_string().contains("does not open them"), "{e}");
}

fn drive(rig: &Rig) -> Drive {
    match rig.engine.handle(Request::Drives) {
        Response::Drives(mut d) => d.remove(0),
        r => panic!("{r:?}"),
    }
}

#[test]
fn the_user_starts_the_first_backup() {
    let Some(mut rig) = Rig::new() else { return };
    fs::write(rig.src().join("a"), "1").unwrap();
    rig.configure(Some(PASSWORD));
    rig.wait("ready", |s| s.phase == Phase::Ready);
    rig.restart();
    sleep(Duration::from_secs(2));
    let s = rig.engine.status();
    assert!(s.phase == Phase::Ready && s.job.is_none() && s.next_run.is_none(), "{s:#?}");
    assert!(!rig.repo().exists() && !drive(&rig).backed_up);
    assert!(matches!(rig.engine.handle(Request::BackupNow { kind: JobKind::Image }), Response::Error(_)));

    rig.ok(Request::BackupNow { kind: JobKind::Files });
    let s = rig.wait("both jobs", |s| s.history.maintenance_ok.is_some() && s.phase == Phase::Idle);
    assert!(s.next_run.is_some());
    if cfg!(unix) {
        assert!(drive(&rig).backed_up);
    }
}

#[test]
fn without_automatic_backups_everything_waits_for_the_user() {
    let Some(rig) = Rig::new() else { return };
    fs::write(rig.src().join("a"), "1").unwrap();
    let manual = Settings { automatic: false, ..rig.settings() };
    rig.engine.configure(manual, None, Some(PASSWORD.into())).unwrap();
    rig.ok(Request::BackupNow { kind: JobKind::Files });
    // The check belongs to the backup that the user started
    let s = rig.wait("both jobs", |s| s.history.maintenance_ok.is_some() && s.phase == Phase::Idle);
    assert!(s.next_run.is_none() && s.history.unfinished.is_empty(), "{s:#?}");
}

/// The size of the image comes from what its processes read, which only Windows reports.
#[cfg(windows)]
#[test]
fn an_image_reports_an_estimated_percentage() {
    use rustbackup_core::restic::Restic;
    use std::sync::atomic::AtomicBool;
    let Some(rig) = Rig::new() else { return };
    assert!(rig.plain_restic(PASSWORD, &["init", "--quiet"]));
    for i in 0..60u64 {
        noise(&rig.src().join(format!("f{i}")), 16 << 20, 0x9E37_79B9 + i);
    }
    let restic = Restic {
        exe: rig.restic.clone(),
        rclone: None,
        repository: rig.repo().to_string_lossy().into(),
        password: PASSWORD.into(),
        cache: rig.dir.path().join("cache"),
        options: vec![],
        remote: false,
    };
    // The one that was installed next to restic
    let wimlib = PathBuf::from(std::env::var_os("RUSTBACKUP_TEST_RESTIC").unwrap())
        .with_file_name("wimlib")
        .join("wimlib-imagex.exe");
    let mut a: Vec<std::ffi::OsString> =
        ["backup", "--json", "--stdin-filename", "system.wim", "--stdin-from-command", "--"].map(Into::into).into();
    a.extend([wimlib.into(), "capture".into(), rig.src().into(), "-".into(), "System".into()]);
    a.extend(["--compress=none".into(), "--quiet".into()]);
    let (mut seen, no) = (vec![], AtomicBool::new(false));
    let o = restic
        .run(JobKind::Image, &a, &rig.dir.path().join("logs"), &no, &no, |p| {
            seen.push((p.percent, p.bytes_done, p.bytes_total, p.io_read))
        })
        .unwrap();
    println!("{seen:?}");
    assert_eq!(o.code, 0);
    let (percent, _, total, _) = *seen.last().unwrap();
    assert!(percent.is_some_and(|p| p > 60.0), "{percent:?}");
    let real = 960u64 << 20;
    assert!((real * 9 / 10..real * 3 / 2).contains(&total), "{total}");
}
