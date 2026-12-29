//! Decides what to run and runs it. All jobs run one after the other on a single
//! thread, so two of them can never compete for the disk.

use crate::config::{Config, Nas, Protocol, Settings};
use crate::legacy;
use crate::logs;
use crate::paths::{write_atomic, Paths};
use crate::platform::{self, KeepAwake, ShareError, SystemMutex};
use crate::proto::*;
use crate::remote::{self, Remote};
use crate::restic::{self, Outcome, Restic};
use crate::restore_kit::{self, Storage};
use crate::route::Route;
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Duration as Days, Local};
use std::ffi::OsString;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_secs(30);
const RETRY_MINUTES: i64 = 5;
const MIN_PASSWORD: usize = 12;
/// Kept identical to LaptopBackup, so its snapshots stay part of the same history.
pub const TAG_FILES: &str = "laptop";
pub const TAG_IMAGE: &str = "system";

#[derive(Clone, Debug, PartialEq)]
struct RestoreJob {
    snapshot: String,
    folder: String,
    target: String,
}

#[derive(Clone, Debug, PartialEq)]
enum Work {
    Scheduled(JobKind),
    Restore(RestoreJob),
}

#[derive(Default)]
struct Shared {
    config: Option<Config>,
    history: History,
    phase: Phase,
    job: Option<Job>,
    /// How the running job reaches the repository.
    access: Option<Access>,
    requested: Option<Work>,
    retry_after: Option<DateTime<Local>>,
    nas_online: Option<bool>,
    space: Option<(u64, u64)>,
}

pub struct Engine {
    paths: Paths,
    shared: Mutex<Shared>,
    wake: Condvar,
    cancel: AtomicBool,
    /// Freezes the running job.
    hold: AtomicBool,
    stop: AtomicBool,
    /// Held while a job is chosen and runs, and while the password of the repository changes.
    working: Mutex<()>,
}

/// What a password finds in the place of the repository.
#[derive(Clone, Copy, PartialEq)]
enum Found {
    Opens,
    WrongPassword,
    NoRepository,
}

/// Nothing was stored in this place yet, and the user decides when that begins.
fn ready(h: &History) -> bool {
    !h.started && h.files_ok.is_none() && h.unfinished.is_empty()
}

fn older(now: DateTime<Local>, t: Option<DateTime<Local>>, d: Days) -> bool {
    t.is_none_or(|t| now - t >= d)
}

/// The first job that is due, in order of importance.
fn due(now: DateTime<Local>, s: &Settings, h: &History) -> Option<JobKind> {
    if ready(h) {
        return None;
    }
    // Without automatic backups only what the user started goes on
    let older = |t, d| s.automatic && older(now, t, d);
    let cut = |k| h.unfinished.contains(&k);
    if cut(JobKind::Files) || older(h.files_ok, Days::hours(s.interval_hours.into())) {
        Some(JobKind::Files)
    } else if s.system_image && (cut(JobKind::Image) || older(h.image_ok, Days::days(s.system_image_days.into()))) {
        Some(JobKind::Image)
    } else if cut(JobKind::Maintenance) || older(h.maintenance_ok, Days::days(s.retention.every_days.into())) {
        Some(JobKind::Maintenance)
    } else {
        None
    }
}

fn next_run(s: &Settings, h: &History) -> Option<DateTime<Local>> {
    h.files_ok.filter(|_| s.automatic).map(|t| t + Days::hours(s.interval_hours.into()))
}

fn same_network(n: &Nas) -> bool {
    let open = (n.host.as_str(), n.port())
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.find(|a| a.is_ipv4()))
        .is_some_and(|a| TcpStream::connect_timeout(&a, Duration::from_secs(3)).is_ok());
    open && match &n.mac {
        Some(want) => platform::mac_of(&n.host).is_some_and(|got| platform::same_mac(want, &got)),
        None => true,
    }
}

/// `C:\Users\me` as restic stores it: `/C/Users/me`.
fn inside_snapshot(folder: &str) -> Result<String> {
    if folder.split(['\\', '/']).any(|p| p == "..") {
        bail!("Give the folder without \"..\".");
    }
    let f = folder.trim_end_matches(['\\', '/']);
    let b = f.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Ok(format!("/{}{}", &f[..1], f[2..].replace('\\', "/")));
    }
    if folder.starts_with('/') {
        return Ok(if f.is_empty() { "/".into() } else { f.into() });
    }
    bail!("Give the full path of the folder, for example C:\\Users\\name\\Documents.")
}

fn check_restore(r: &RestoreJob) -> Result<()> {
    let id = &r.snapshot;
    if id != "latest" && !(8..=64).contains(&id.len()) || !id.bytes().all(|c| c.is_ascii_alphanumeric()) {
        bail!("Unknown backup: {id}");
    }
    inside_snapshot(&r.folder)?;
    let t = Path::new(&r.target);
    if !t.is_absolute() || t.parent().is_none() || r.target.starts_with('-') {
        bail!("Restore into a full path to a folder, not into a whole drive.");
    }
    match std::fs::read_dir(t) {
        Ok(mut d) => {
            if d.next().is_some() {
                bail!("{} already has files. Choose an empty or new folder.", r.target);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| r.target.clone()),
    }
    Ok(())
}

fn check_password(p: &str) -> Result<()> {
    if p.chars().count() < MIN_PASSWORD {
        bail!("The encryption password needs at least {MIN_PASSWORD} characters.");
    }
    // restic drops them where it reads a password from a file, and nobody sees them on paper
    if p.trim() != p || p.chars().any(char::is_control) {
        bail!("The encryption password cannot start or end with a space.");
    }
    Ok(())
}

fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

/// What the system image leaves out: personal files, which the file backup holds,
/// and data that Windows recreates.
fn image_exclusions(root_dirs: &[String], user_dirs: &[String]) -> String {
    const KEEP: [&str; 5] = ["Windows", "Program Files", "Program Files (x86)", "ProgramData", "Users"];
    const KEEP_USERS: [&str; 4] = ["Default", "Default User", "All Users", "Public"];
    let mut out: Vec<String> = [
        "[ExclusionList]",
        r"\$ntfs.log",
        r"\hiberfil.sys",
        r"\pagefile.sys",
        r"\swapfile.sys",
        r"\System Volume Information",
        r"\$Recycle.Bin",
        r"\Windows\CSC",
        r"\Windows\Temp",
        r"\Windows\SoftwareDistribution\Download",
        r"\ProgramData\rustbackup",
        r"\ProgramData\LaptopBackup",
    ]
    .map(String::from)
    .to_vec();
    let has = |list: &[&str], n: &str| list.iter().any(|k| k.eq_ignore_ascii_case(n));
    let done = ["System Volume Information", "$Recycle.Bin"];
    out.extend(root_dirs.iter().filter(|n| !has(&KEEP, n) && !has(&done, n)).map(|n| format!(r"\{n}")));
    out.extend(user_dirs.iter().filter(|n| !has(&KEEP_USERS, n)).map(|n| format!(r"\Users\{n}")));
    out.join("\r\n") + "\r\n"
}

fn dir_names(p: &Path) -> Result<Vec<String>> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(p).with_context(|| p.display().to_string())? {
        let e = e?;
        if e.file_type()?.is_dir() {
            v.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    Ok(v)
}

/// How the repository is reached right now.
#[derive(Clone)]
enum Access {
    Direct,
    Route(Box<Route>),
    Offline,
}

/// The local network always comes first. A route is tried only when the NAS is not there.
fn reach(c: &Config) -> Access {
    match (&c.settings.nas, &c.route) {
        (None, _) => Access::Direct,
        (Some(n), _) if same_network(n) => Access::Direct,
        (Some(_), Some(r)) if r.reachable() => Access::Route(Box::new(r.clone())),
        _ => Access::Offline,
    }
}

enum Failure {
    Login(String),
    Offline,
    Legacy,
    Cancelled,
    Other(anyhow::Error),
}
impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        Self::Other(e)
    }
}

impl Engine {
    pub fn new(paths: Paths) -> Result<Arc<Self>> {
        platform::create_private_dir(&paths.data)?;
        let config = Config::load(&paths)?;
        let mut history: History =
            std::fs::read(paths.history()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        // Versions before 0.3.3 did not write down which job was cut off
        if history.incomplete && history.unfinished.is_empty() {
            history.unfinished.push(JobKind::Files);
        }
        let shared = Shared { config, history, ..Default::default() };
        Ok(Arc::new(Self {
            paths,
            shared: Mutex::new(shared),
            wake: Condvar::new(),
            cancel: AtomicBool::new(false),
            hold: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            working: Mutex::new(()),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update_history(&self, f: impl FnOnce(&mut History)) {
        let mut s = self.lock();
        f(&mut s.history);
        if let Ok(b) = serde_json::to_vec_pretty(&s.history) {
            let _ = write_atomic(&self.paths.history(), &b);
        }
    }

    /// Ends the running job and the loop. The job continues at the next start.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.cancel.store(true, Ordering::Relaxed);
        let _guard = self.lock();
        self.wake.notify_all();
    }

    pub fn run(&self) {
        while !self.stop.load(Ordering::Relaxed) {
            let worked = self.step();
            let s = self.lock();
            if !worked && s.requested.is_none() && !self.stop.load(Ordering::Relaxed) {
                let _ = self.wake.wait_timeout(s, TICK);
            }
        }
    }

    /// Picks and runs one job. Returns false when there was nothing to do.
    fn step(&self) -> bool {
        let _working = self.working.lock().unwrap_or_else(|e| e.into_inner());
        let now = Local::now();
        let (config, work) = {
            let mut s = self.lock();
            let Some(config) = s.config.clone() else {
                s.phase = Phase::NeedsSetup;
                return false;
            };
            self.hold.store(false, Ordering::Relaxed);
            let waiting = s.retry_after.is_some_and(|t| now < t);
            let work = match s.requested.take() {
                Some(w) => Some(w),
                None if s.history.paused => {
                    s.phase = Phase::Paused;
                    None
                }
                None if s.history.login_failed => {
                    s.phase = Phase::LoginFailed;
                    None
                }
                None if waiting => None,
                None => due(now, &config.settings, &s.history).map(Work::Scheduled),
            };
            if work.is_none() && !s.history.paused && !s.history.login_failed && !waiting {
                s.phase = if ready(&s.history) { Phase::Ready } else { Phase::Idle };
            }
            (config, work)
        };
        let mut access = Access::Direct;
        if let Some(n) = &config.settings.nas {
            // Without work there is no reason to look further than this network
            access = if work.is_some() {
                reach(&config)
            } else if same_network(n) {
                Access::Direct
            } else {
                Access::Offline
            };
            self.lock().nas_online = Some(matches!(access, Access::Direct));
            let usable = match (&access, &work) {
                (Access::Direct, _) => true,
                (Access::Route(r), Some(Work::Scheduled(k))) => r.allows(*k),
                (Access::Route(_), _) => true,
                (Access::Offline, _) => false,
            };
            if !usable && work.is_some() {
                self.lock().phase = Phase::WaitingForNas;
                if matches!(work, Some(Work::Restore(_))) {
                    self.fail("The NAS is not on this network, so the restore did not start.".into());
                }
                return false;
            }
        }
        let Some(work) = work else { return false };

        self.cancel.store(self.stop.load(Ordering::Relaxed), Ordering::Relaxed);
        let kind = match &work {
            Work::Scheduled(k) => *k,
            Work::Restore(_) => JobKind::Restore,
        };
        self.lock().access = Some(access.clone());
        let result = self.execute(&config, &access, &work, kind);
        let mut s = self.lock();
        s.job = None;
        s.phase = Phase::Idle;
        s.retry_after = None;
        drop(s);
        let text = match result {
            Ok(()) => {
                self.update_history(|h| {
                    h.last_error = None;
                    h.unfinished.retain(|k| *k != kind);
                    if kind == JobKind::Files {
                        h.sources = Some(config.settings.sources.clone());
                        // Old backups are removed and checked also when nothing runs by itself
                        let every = Days::days(config.settings.retention.every_days.into());
                        if !config.settings.automatic && older(Local::now(), h.maintenance_ok, every) {
                            h.unfinished.push(JobKind::Maintenance);
                        }
                    }
                });
                return true;
            }
            Err(Failure::Cancelled) => return true,
            Err(Failure::Legacy) => {
                self.lock().phase = Phase::WaitingForLegacy;
                return false;
            }
            Err(Failure::Offline) => {
                self.lock().phase = Phase::WaitingForNas;
                return false;
            }
            Err(Failure::Login(t)) => {
                self.update_history(|h| h.login_failed = true);
                self.lock().phase = Phase::LoginFailed;
                t
            }
            Err(Failure::Other(e)) => {
                self.lock().retry_after = Some(Local::now() + Days::minutes(RETRY_MINUTES));
                format!("{e:#}")
            }
        };
        logs::write(&self.paths.logs(), kind, &format!("FAILED: {text}"));
        self.fail(text);
        false
    }

    fn fail(&self, text: String) {
        self.update_history(|h| h.last_error = Some(text));
    }

    fn restic(&self, config: &Config, access: &Access) -> Result<Restic> {
        let exe = self.paths.restic();
        if !exe.is_file() {
            bail!("restic was not found at {}.", exe.display());
        }
        let mut rclone = None;
        let (repository, options) = match access {
            Access::Route(r) => (r.repository_url(&config.settings), r.restic_options()),
            _ => {
                rclone = self.rclone(config)?;
                let folder = &config.settings.repository;
                let url = rclone.as_ref().map(|r| r.repository(folder));
                (url.unwrap_or_else(|| config.settings.repository_url()), vec![])
            }
        };
        Ok(Restic {
            exe,
            repository,
            rclone,
            options,
            remote: matches!(access, Access::Route(_)),
            password: config.repository_password_plain()?,
            cache: self.paths.cache(),
        })
    }

    /// The way to storage that Windows cannot open by itself.
    fn rclone(&self, config: &Config) -> Result<Option<Remote>> {
        let Some(n) = config.settings.nas.as_ref().filter(|n| !n.protocol.is_folder()) else { return Ok(None) };
        Remote::new(self.paths.rclone(), n, &config.nas_password_plain()?, &self.paths.data).map(Some)
    }

    fn storage(&self, config: &Config) -> Result<Option<Storage>> {
        Ok(match self.rclone(config)? {
            Some(r) => Some(Storage::Remote(r)),
            None => restore_kit::storage_root(&config.settings).map(Storage::Folder),
        })
    }

    fn connect(&self, config: &Config, access: &Access) -> Result<(), Failure> {
        let nas = match access {
            Access::Direct => config.settings.nas.clone(),
            Access::Route(r) => r.share(&config.settings),
            Access::Offline => return Err(Failure::Offline),
        };
        let Some(n) = &nas else { return Ok(()) };
        let tried = match self.rclone(config)? {
            Some(r) => r.check(),
            None => {
                let password = if n.protocol.has_login() { config.nas_password_plain()? } else { String::new() };
                platform::connect_share(n, &password)
            }
        };
        tried.map_err(|e| match e {
            ShareError::Login(t) => Failure::Login(t),
            ShareError::Other(_) if matches!(access, Access::Direct) && !same_network(n) => Failure::Offline,
            ShareError::Other(t) => Failure::Other(anyhow!(t)),
        })
    }

    fn refresh_space(&self, r: &Restic) {
        let v = match &r.rclone {
            Some(r) => r.space(),
            None => platform::space(&r.repository),
        };
        self.lock().space = v;
    }

    fn execute(&self, config: &Config, access: &Access, work: &Work, kind: JobKind) -> Result<(), Failure> {
        // The old program may still be writing to the same repository
        let mut old = Vec::new();
        if cfg!(windows) && legacy::dir().is_dir() {
            for name in legacy::MUTEXES {
                match SystemMutex::try_lock(name)? {
                    Some(m) => old.push(m),
                    None => return Err(Failure::Legacy),
                }
            }
            let mut finished = false;
            self.update_history(|h| {
                finished = legacy::adopt(&legacy::dir(), h) && due(Local::now(), &config.settings, h) != Some(kind);
            });
            // The old job did this very work while we were waiting for it
            if finished && matches!(work, Work::Scheduled(_)) {
                return Ok(());
            }
        }

        if kind != JobKind::Restore {
            self.update_history(|h| {
                if !h.unfinished.contains(&kind) {
                    h.unfinished.push(kind);
                }
            });
        }
        self.lock().phase = Phase::Running;
        self.lock().job = Some(Job { kind, started: Local::now(), progress: Progress::default() });
        self.connect(config, access)?;
        if let Access::Route(r) = access {
            logs::write(&self.paths.logs(), kind, &format!("The NAS is not on this network. Using {}.", r.name));
        }
        let restic = self.restic(config, access)?;
        self.open_repository(&restic, kind)?;
        self.refresh_space(&restic);
        if matches!(access, Access::Direct) && kind != JobKind::Restore {
            let (name, id) = (restore_kit::computer_name(), platform::machine_id());
            let announce = |at| restore_kit::announce(&at, &config.settings, &name, id.as_deref());
            if let Err(e) = self.storage(config).and_then(|at| at.map_or(Ok(()), announce)) {
                logs::write(&self.paths.logs(), kind, &format!("The note for the restore USB was not saved: {e:#}"));
            }
        }
        if kind != JobKind::Restore && self.lock().history.incomplete {
            self.recover(&restic, kind)?;
        }

        match work {
            Work::Restore(r) => self.restore(config, &restic, r),
            Work::Scheduled(JobKind::Files) => self.files(config, &restic),
            Work::Scheduled(JobKind::Image) => self.image(config, &restic),
            Work::Scheduled(_) => self.maintenance(config, &restic),
        }
    }

    fn open_repository(&self, r: &Restic, kind: JobKind) -> Result<(), Failure> {
        let (code, _, err) = r.output(&["cat", "config", "--no-lock"])?;
        match code {
            0 => return Ok(()),
            restic::EXIT_NO_REPOSITORY => {}
            _ => return Err(anyhow!(restic::explain(code, &err)).into()),
        }
        if kind != JobKind::Files || r.remote || self.lock().history.files_ok.is_some() {
            // Creating an empty one here would hide that the backups are gone
            return Err(anyhow!("The repository {} is missing.", r.repository).into());
        }
        let (code, _, err) = r.output(&["init"])?;
        if code != 0 {
            return Err(anyhow!("Creating the repository: {}", restic::explain(code, &err)).into());
        }
        logs::write(&self.paths.logs(), kind, &format!("Created repository {}", r.repository));
        Ok(())
    }

    /// restic writes its index only every few minutes. Without this step, a run that
    /// was cut off would send the newest data again.
    fn recover(&self, r: &Restic, kind: JobKind) -> Result<(), Failure> {
        self.lock().phase = Phase::Recovering;
        logs::write(&self.paths.logs(), kind, "The previous run was cut off. Indexing what is already stored.");
        // One PC per repository: locks that are left belong to that run
        let (code, _, err) = r.output(&["unlock", "--remove-all"])?;
        if code != 0 {
            return Err(anyhow!(restic::explain(code, &err)).into());
        }
        let o = self.supervise(r, kind, &args(&["repair", "index", "--quiet"]))?;
        if o.code != 0 {
            return Err(anyhow!(restic::explain(o.code, o.last_error.as_deref().unwrap_or(""))).into());
        }
        self.update_history(|h| h.incomplete = false);
        self.lock().phase = Phase::Running;
        Ok(())
    }

    /// Lets a held job go on, or ends it when the way to the NAS has changed meanwhile.
    /// Then it starts again over the new one.
    fn resume(&self) {
        let (config, access) = {
            let s = self.lock();
            if !s.job.as_ref().is_some_and(|j| j.progress.held) {
                self.hold.store(false, Ordering::Relaxed);
                return;
            }
            (s.config.clone(), s.access.clone())
        };
        let same = match (config.map(|c| reach(&c)), access) {
            (Some(Access::Direct), Some(Access::Direct)) => true,
            (Some(Access::Route(a)), Some(Access::Route(b))) => a == b,
            _ => false,
        };
        if same {
            self.hold.store(false, Ordering::Relaxed);
        } else {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn supervise(&self, r: &Restic, kind: JobKind, a: &[OsString]) -> Result<Outcome, Failure> {
        let mut last_space = Instant::now();
        let keep_awake = self.lock().config.as_ref().is_some_and(|c| c.settings.keep_awake);
        let mut awake = keep_awake.then(KeepAwake::new).flatten();
        let o = r.run(kind, a, &self.paths.logs(), &self.cancel, &self.hold, |p| {
            // A paused job must not keep the computer awake
            if p.held {
                awake = None;
            } else if keep_awake && awake.is_none() {
                awake = KeepAwake::new();
            }
            if let Some(j) = &mut self.lock().job {
                j.progress = p.clone();
            }
            // rclone would hold up the progress, so there it is read once for each job
            if last_space.elapsed() > Duration::from_secs(60) && r.rclone.is_none() {
                last_space = Instant::now();
                self.refresh_space(r);
            }
        })?;
        if o.cancelled {
            return Err(Failure::Cancelled);
        }
        Ok(o)
    }

    fn files(&self, config: &Config, r: &Restic) -> Result<(), Failure> {
        let s = &config.settings;
        let mut a = args(&["backup", "--json", "--tag", TAG_FILES, "--group-by", "host,tags"]);
        if cfg!(windows) {
            a.extend(args(&["--use-fs-snapshot", "--exclude-cloud-files"]));
        }
        let mut excludes = s.excludes.clone();
        if cfg!(windows) {
            // Links to apps of the Microsoft Store. Windows does not let other programs read
            // them and makes them again with the app.
            excludes.push(r"AppData\Local\Microsoft\WindowsApps".into());
        }
        if !excludes.is_empty() {
            let f = self.paths.data.join("excludes.txt");
            write_atomic(&f, (excludes.join("\n") + "\n").as_bytes()).context("Writing the exclude list")?;
            a.extend([OsString::from("--iexclude-file"), f.into()]);
        }
        a.push("--".into());
        let sources: Vec<_> = s.sources.iter().filter(|p| Path::new(p).exists()).collect();
        for missing in s.sources.iter().filter(|p| !sources.contains(p)) {
            logs::write(
                &self.paths.logs(),
                JobKind::Files,
                &format!("WARNING: {missing} was not found and is skipped."),
            );
        }
        if sources.is_empty() {
            return Err(anyhow!("None of the chosen folders exists.").into());
        }
        a.extend(sources.into_iter().map(OsString::from));

        self.update_history(|h| h.incomplete = true);
        logs::write(&self.paths.logs(), JobKind::Files, "File backup started");
        let o = self.supervise(r, JobKind::Files, &a)?;
        if o.code != 0 && o.code != restic::EXIT_INCOMPLETE {
            return Err(anyhow!(restic::explain(o.code, o.last_error.as_deref().unwrap_or(""))).into());
        }
        self.update_history(|h| {
            h.incomplete = false;
            h.files_ok = Some(Local::now());
            h.last_warnings = o.errors;
        });
        let text = if o.code == 0 { "FINISHED OK" } else { "FINISHED WITH WARNINGS: some files could not be read" };
        logs::write(&self.paths.logs(), JobKind::Files, text);
        Ok(())
    }

    fn image(&self, _: &Config, r: &Restic) -> Result<(), Failure> {
        let wimlib = self.paths.wimlib();
        if !wimlib.is_file() {
            return Err(
                anyhow!("wimlib was not found at {}. It is needed for the system image.", wimlib.display()).into()
            );
        }
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()) + "\\";
        let root = Path::new(&drive);
        let list = image_exclusions(&dir_names(root)?, &dir_names(&root.join("Users"))?);
        let file = self.paths.data.join("image-exclusions.ini");
        write_atomic(&file, list.as_bytes()).context("Writing the image exclusions")?;

        let mut a = args(&[
            "backup",
            "--json",
            "--tag",
            TAG_IMAGE,
            "--stdin-filename",
            "system.wim",
            "--stdin-from-command",
            "--",
        ]);
        a.push(wimlib.into());
        a.extend(args(&["capture", &drive, "-", "System", "--snapshot", "--compress=none", "--quiet"]));
        let mut config = OsString::from("--config=");
        config.push(&file);
        a.push(config);

        self.update_history(|h| h.incomplete = true);
        logs::write(
            &self.paths.logs(),
            JobKind::Image,
            "System image started. It reads everything once before it sends.",
        );
        let o = self.supervise(r, JobKind::Image, &a)?;
        if o.code != 0 {
            return Err(anyhow!(restic::explain(o.code, o.last_error.as_deref().unwrap_or(""))).into());
        }
        self.update_history(|h| {
            h.incomplete = false;
            h.image_ok = Some(Local::now());
        });
        logs::write(&self.paths.logs(), JobKind::Image, "FINISHED OK");
        Ok(())
    }

    fn maintenance(&self, config: &Config, r: &Restic) -> Result<(), Failure> {
        let k = &config.settings.retention;
        let (d, w, m) = (k.daily.to_string(), k.weekly.to_string(), k.monthly.to_string());
        let mut a = args(&["forget", "--prune", "--group-by", "host,tags"]);
        for (flag, n) in [("--keep-daily", &d), ("--keep-weekly", &w), ("--keep-monthly", &m)] {
            if n != "0" {
                a.extend([OsString::from(flag), n.into()]);
            }
        }
        self.update_history(|h| h.incomplete = true);
        for step in [a, args(&["check", "--read-data-subset=2%"])] {
            let o = self.supervise(r, JobKind::Maintenance, &step)?;
            if o.code != 0 {
                let name = step[0].to_string_lossy().into_owned();
                return Err(
                    anyhow!("{name}: {}", restic::explain(o.code, o.last_error.as_deref().unwrap_or(""))).into()
                );
            }
        }
        self.update_history(|h| {
            h.incomplete = false;
            h.maintenance_ok = Some(Local::now());
        });
        logs::write(&self.paths.logs(), JobKind::Maintenance, "FINISHED OK");
        Ok(())
    }

    fn restore(&self, _: &Config, r: &Restic, job: &RestoreJob) -> Result<(), Failure> {
        check_restore(job)?;
        let from = format!("{}:{}", job.snapshot, inside_snapshot(&job.folder)?);
        logs::write(&self.paths.logs(), JobKind::Restore, &format!("Restoring {from} to {}", job.target));
        let o = self.supervise(
            r,
            JobKind::Restore,
            &args(&["restore", "--json", "--no-lock", "--target", &job.target, "--", &from]),
        )?;
        if o.code != 0 {
            return Err(anyhow!("Restore: {}", restic::explain(o.code, o.last_error.as_deref().unwrap_or(""))).into());
        }
        logs::write(&self.paths.logs(), JobKind::Restore, "FINISHED OK");
        Ok(())
    }

    // ---------- requests ----------

    pub fn status(&self) -> Status {
        let s = self.lock();
        let settings = s.config.as_ref().map(|c| &c.settings);
        Status {
            version: crate::VERSION.into(),
            phase: if s.job.as_ref().is_some_and(|j| j.progress.held) { Phase::Paused } else { s.phase },
            job: s.job.clone(),
            history: s.history.clone(),
            next_run: settings.and_then(|c| next_run(c, &s.history)),
            nas_online: s.nas_online,
            route: s.config.as_ref().and_then(|c| c.route.as_ref()).map(|r| r.name.clone()),
            storage_free: s.space.map(|v| v.0),
            storage_total: s.space.map(|v| v.1),
            on_ac_power: platform::on_ac_power(),
            keep_display_on: settings.is_some_and(|c| c.keep_display_on),
            password_set: s.config.as_ref().is_some_and(|c| !c.repository_password.is_empty()),
        }
    }

    pub fn handle(&self, r: Request) -> Response {
        self.try_handle(r).unwrap_or_else(|e| Response::Error(format!("{e:#}")))
    }

    fn try_handle(&self, r: Request) -> Result<Response> {
        Ok(match r {
            Request::Status => Response::Status(Box::new(self.status())),
            Request::Settings => Response::Settings(self.lock().config.as_ref().map(|c| Box::new(c.settings.clone()))),
            Request::Drives => {
                let (sources, stored) = {
                    let s = self.lock();
                    let sources = s.config.as_ref().map(|c| c.settings.sources.clone()).unwrap_or_default();
                    let stored = s.history.files_ok.map(|_| s.history.sources.clone().unwrap_or(sources.clone()));
                    (sources, stored.unwrap_or_default())
                };
                let mut drives = platform::drives(&sources);
                for (d, old) in drives.iter_mut().zip(platform::drives(&stored)) {
                    d.backed_up = d.root == old.root && old.included;
                }
                Response::Drives(drives)
            }
            Request::Log { kind, lines } => Response::Log(logs::tail(&self.paths.logs(), kind, lines.min(5000))),
            Request::Snapshots => {
                let config = self.lock().config.clone().context("Not configured yet.")?;
                let access = reach(&config);
                match self.connect(&config, &access) {
                    Ok(()) => {}
                    Err(Failure::Login(t)) => bail!("{t}"),
                    Err(Failure::Other(e)) => return Err(e),
                    Err(_) => bail!("The NAS is not on this network."),
                }
                Response::Snapshots(self.restic(&config, &access)?.snapshots()?)
            }
            Request::BackupNow { kind } => {
                if kind == JobKind::Restore {
                    bail!("A restore needs a backup and a folder.");
                }
                if kind != JobKind::Files && ready(&self.lock().history) {
                    bail!("Start with a backup of the files.");
                }
                self.request(Work::Scheduled(kind))?;
                self.update_history(|h| {
                    h.paused = false;
                    // It is remembered until it is done, also when the NAS is away now
                    if !h.unfinished.contains(&kind) {
                        h.unfinished.push(kind);
                    }
                });
                Response::Ok
            }
            Request::Restore { snapshot, folder, target } => {
                let job = RestoreJob { snapshot, folder, target };
                check_restore(&job)?;
                self.request(Work::Restore(job))?;
                Response::Ok
            }
            Request::Pause => {
                self.update_history(|h| {
                    h.paused = true;
                    self.hold.store(true, Ordering::Relaxed);
                });
                self.nudge();
                Response::Ok
            }
            Request::Resume => {
                self.resume();
                self.update_history(|h| h.paused = false);
                self.lock().retry_after = None;
                self.nudge();
                Response::Ok
            }
            Request::Configure { settings, nas_password, repository_password } => {
                self.configure(*settings, nas_password, repository_password)?;
                Response::Ok
            }
            Request::ChangePassword { new } => {
                self.change_password(&new)?;
                Response::Ok
            }
            Request::SetRoute { route } => {
                self.set_route(route.map(|r| *r))?;
                Response::Ok
            }
            Request::TestRoute => {
                self.test_route()?;
                Response::Ok
            }
        })
    }

    fn nudge(&self) {
        let _guard = self.lock();
        self.wake.notify_all();
    }

    fn request(&self, w: Work) -> Result<()> {
        let mut s = self.lock();
        if s.config.is_none() {
            bail!("Not configured yet.");
        }
        if s.job.is_some() || s.requested.is_some() {
            bail!("Another job is running. Wait for it or pause it first.");
        }
        if s.history.login_failed {
            bail!("The NAS rejected the login. Correct it in the settings first.");
        }
        s.requested = Some(w);
        s.retry_after = None;
        self.wake.notify_all();
        Ok(())
    }

    /// Without a folder inside the share, this computer gets one of its own.
    fn own_folder(&self, c: &Config, s: &Settings) -> Result<String> {
        let nas = s.nas.as_ref().context("The repository is empty.")?;
        if let Some(old) = &c.settings.nas {
            if old.root().eq_ignore_ascii_case(&nas.root()) && !c.settings.repository.is_empty() {
                return Ok(c.settings.repository.clone());
            }
        }
        if !same_network(nas) {
            bail!("The NAS is not on this network. It is needed now to make a folder for this computer.");
        }
        let c = Config { settings: s.clone(), ..c.clone() };
        match self.connect(&c, &Access::Direct) {
            Ok(()) => {}
            Err(Failure::Login(t)) => bail!("{t}"),
            Err(Failure::Other(e)) => return Err(e),
            Err(_) => bail!("The NAS does not answer."),
        }
        let at = self.storage(&c)?.context("The repository is empty.")?;
        let (name, id) = (restore_kit::computer_name(), platform::machine_id());
        let folder = restore_kit::choose_folder(&at, &name, id.as_deref())?;
        restore_kit::note(&at, &folder, &name, id.as_deref()).context("Writing to the storage")?;
        Ok(folder)
    }

    pub fn configure(&self, mut settings: Settings, nas: Option<String>, repo: Option<String>) -> Result<()> {
        let automatic = settings.nas.is_some() && settings.repository.trim().is_empty();
        if automatic {
            // Checked now and chosen below, once the passwords are known
            settings.repository = "-".into();
        }
        settings.validate()?;
        let mut c = self.lock().config.clone().unwrap_or_default();
        let new_login = nas.is_some() || self.lock().history.login_failed;
        if let Some(p) = nas {
            c.set_nas_password(&p)?;
        }
        let had_password = !c.repository_password.is_empty();
        // A stored password that cannot be decrypted has to be typed again
        let new_password = repo.as_ref().is_some_and(|p| c.repository_password_plain().ok().as_ref() != Some(p));
        if let Some(p) = &repo {
            check_password(p)?;
            c.set_repository_password(p)?;
        }
        if c.repository_password.is_empty() {
            bail!("The encryption password is missing.");
        }
        if settings.nas.as_ref().is_some_and(|n| n.protocol.has_login()) && c.nas_password.is_empty() {
            bail!("The NAS password is missing.");
        }
        if let Some(n) = &mut settings.nas {
            let old = c.settings.nas.as_ref();
            // The first time, the user vouches for the server. After that its key has to stay the same
            let same = old.is_some_and(|o| o.protocol == n.protocol && o.host == n.host && o.port() == n.port());
            if n.protocol != Protocol::Sftp {
                n.host_key = None;
            } else if n.host_key.is_none() || !same {
                n.host_key = Some(remote::host_key(&n.host, n.port()).context("Nothing was saved")?);
            }
            if n.protocol == Protocol::Nfs {
                platform::enable_nfs().context("Nothing was saved")?;
            }
        }
        // The connection is tried whenever it may have changed
        let new_nas = settings.nas.is_some() && (new_login || c.settings.nas != settings.nas);
        if let Some(old) =
            c.settings.nas.as_ref().filter(|n| n.protocol.is_folder() && new_nas && self.lock().job.is_none())
        {
            platform::disconnect_share(old);
        }
        if automatic {
            settings.repository = self.own_folder(&c, &settings)?;
        }
        let moved = !c.settings.repository.is_empty() && c.settings.repository_url() != settings.repository_url();
        let mut holds_backups = false;
        c.settings = settings;
        if moved {
            // It was loaded for the previous NAS
            c.route = None;
        }
        if new_password || moved || new_nas {
            holds_backups = self.check_repository(&c, had_password && !moved)?;
        }
        c.save(&self.paths)?;
        self.lock().config = Some(c);
        self.lock().retry_after = None;
        self.update_history(|h| {
            h.login_failed = false;
            h.last_error = None;
            if moved {
                // Another repository starts its own history
                // Only the address of the same backups may be new: then they go on by themselves
                let started = holds_backups && !ready(h);
                *h = History { paused: h.paused, started, ..Default::default() };
            }
        });
        self.nudge();
        Ok(())
    }

    /// Tries the password of `c` on its repository, wherever that is reachable now.
    fn probe(&self, c: &Config) -> Result<(Found, Restic)> {
        let access = reach(c);
        match self.connect(c, &access) {
            Ok(()) => {}
            Err(Failure::Login(t)) => bail!("{t}"),
            Err(Failure::Other(e)) => return Err(e),
            Err(_) => bail!("The NAS is not on this network."),
        }
        let r = self.restic(c, &access)?;
        let (code, _, err) = r.output(&["cat", "config", "--no-lock"])?;
        let found = match code {
            0 => Found::Opens,
            restic::EXIT_WRONG_PASSWORD => Found::WrongPassword,
            restic::EXIT_NO_REPOSITORY => Found::NoRepository,
            _ => bail!("{}", restic::explain(code, &err)),
        };
        Ok((found, r))
    }

    /// Tries the storage and the password before they are saved, and makes the folder on the
    /// NAS. Returns whether there are backups. `replaces`: the password takes the place of a
    /// stored one, which would be lost.
    fn check_repository(&self, c: &Config, replaces: bool) -> Result<bool> {
        let (found, r) = match self.probe(c) {
            Ok(p) => p,
            Err(e) if replaces || c.settings.nas.is_some() => {
                return Err(e.context("Nothing was saved, because the storage could not be tried"));
            }
            // For example a USB disk that is not connected. The first backup tries it again
            Err(_) => return Ok(false),
        };
        match found {
            Found::Opens => {}
            Found::WrongPassword => bail!("There are backups in this place already, and this encryption password does not open them. Nothing was saved."),
            Found::NoRepository if replaces && self.lock().history.files_ok.is_some() => {
                bail!("The repository {} is missing. Nothing was saved.", r.repository)
            }
            Found::NoRepository if c.settings.nas.is_some() && !r.remote => {
                let made = match self.storage(c)? {
                    Some(at) => at.make_dir(&c.settings.repository),
                    None => Ok(()),
                };
                made.with_context(|| format!("Nothing was saved. Making the folder {}", c.settings.repository_url()))?;
            }
            Found::NoRepository => {}
        }
        self.refresh_space(&r);
        Ok(found == Found::Opens)
    }

    /// Gives the repository a new password. The old one is removed last, so whatever goes
    /// wrong in between, the stored password opens the backups.
    fn change_password(&self, new: &str) -> Result<()> {
        check_password(new)?;
        let until = Instant::now() + Duration::from_secs(20);
        let _working = loop {
            if self.lock().job.is_some() {
                bail!("A job is running or paused. Let it finish before you change the encryption password.");
            }
            match self.working.try_lock() {
                Ok(g) => break g,
                Err(TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(TryLockError::WouldBlock) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(_) => bail!("rustbackup is busy. Try again in a minute."),
            }
        };
        let old = self.lock().config.clone().context("Not configured yet.")?;
        if old.repository_password_plain().is_ok_and(|p| p == new) {
            bail!("This is the current encryption password.");
        }
        let mut c = old.clone();
        c.set_repository_password(new)?;
        let (found, with_new) = self.probe(&c).context("Nothing was changed")?;
        let mut old_key = None;
        match found {
            // The stored one was wrong or older
            Found::Opens => {}
            Found::NoRepository if self.lock().history.files_ok.is_none() => {}
            Found::NoRepository => bail!("The repository {} is missing. Nothing was changed.", with_new.repository),
            Found::WrongPassword => {
                let (found, with_old) = self.probe(&old).context("Nothing was changed")?;
                if found != Found::Opens {
                    bail!("The backups open neither with the stored encryption password nor with this one. Nothing was changed.");
                }
                old_key = Some(with_old.current_key()?);
                let file = self.paths.data.join("new-password.txt");
                write_atomic(&file, new.as_bytes()).context("Nothing was changed")?;
                let added = with_old.output(&["key", "add", "--new-password-file", &file.to_string_lossy()]);
                let removed = std::fs::remove_file(&file);
                let (code, _, err) = added?;
                if code != 0 {
                    bail!("Nothing was changed. {}", restic::explain(code, &err));
                }
                removed.context("Removing the temporary password file")?;
                if self.probe(&c)?.0 != Found::Opens {
                    bail!("The new encryption password did not open the backups. The old one stays in use.");
                }
            }
        }
        c.save(&self.paths)?;
        {
            let mut s = self.lock();
            s.config = Some(c);
            s.retry_after = None;
        }
        self.update_history(|h| h.last_error = None);
        let log = |t: &str| logs::write(&self.paths.logs(), JobKind::Files, t);
        log("The encryption password was changed.");
        if let Some(key) = old_key {
            // Removes only locks of programs that no longer run
            let _ = with_new.output(&["unlock"]);
            let why = match with_new.output(&["key", "remove", &key]) {
                Ok((0, ..)) => None,
                Ok((code, _, err)) => Some(restic::explain(code, &err)),
                Err(e) => Some(format!("{e:#}")),
            };
            if let Some(why) = why {
                log(&format!("WARNING: the old encryption password still opens the backups too. {why}"));
            }
        }
        self.nudge();
        Ok(())
    }

    fn set_route(&self, route: Option<Route>) -> Result<()> {
        let mut c = self.lock().config.clone().context("Not configured yet.")?;
        if self.lock().job.is_some() {
            bail!("A job is running. Wait for it or pause it first.");
        }
        match route {
            Some(r) => {
                r.validate()?;
                if c.settings.nas.is_none() {
                    bail!("A route needs a NAS in the settings.");
                }
                if c.settings.nas.as_ref().is_some_and(|n| n.protocol != Protocol::Smb) {
                    bail!("A route works only with a Windows share. With another protocol, type the other address in the settings.");
                }
                c.route = Some(r);
            }
            None => c.route = None,
        }
        c.save(&self.paths)?;
        let mut s = self.lock();
        s.config = Some(c);
        s.retry_after = None;
        drop(s);
        self.nudge();
        Ok(())
    }

    /// Proves that the route opens the repository of the settings and not another one.
    fn test_route(&self) -> Result<()> {
        let config = self.lock().config.clone().context("Not configured yet.")?;
        let route = Box::new(config.route.clone().context("No route is loaded.")?);
        let id = |a: &Access| -> Result<String> {
            let (code, out, err) = self.restic(&config, a)?.output(&["cat", "config", "--no-lock"])?;
            if code != 0 {
                bail!("{}", restic::explain(code, &err));
            }
            let v: serde_json::Value = serde_json::from_slice(&out)?;
            Ok(v["id"].as_str().context("The repository has no id.")?.into())
        };
        match self.connect(&config, &Access::Route(route.clone())) {
            Err(Failure::Login(t)) => bail!("{t}"),
            Err(Failure::Other(e)) => return Err(e),
            _ => {}
        }
        let far = id(&Access::Route(route.clone())).with_context(|| format!("Through {}", route.name))?;
        // Away from home the encryption password alone has to match
        if config.settings.nas.as_ref().is_some_and(same_network) {
            if self.connect(&config, &Access::Direct).is_err() {
                bail!("The NAS did not accept the local connection, so the two could not be compared.");
            }
            if id(&Access::Direct)? != far {
                bail!("{} leads to a different repository. Correct the address in the file.", route.name);
            }
        }
        Ok(())
    }

    /// Replaces the configuration with that of LaptopBackup.
    pub fn import_legacy(paths: &Paths, dir: &Path) -> Result<()> {
        if Config::load(paths)?.is_some() {
            bail!("rustbackup is already configured.");
        }
        let c = legacy::import(dir)?;
        c.settings.validate()?;
        c.repository_password_plain()?;
        // It has been making backups, so they go on
        let h = History { started: true, ..Default::default() };
        write_atomic(&paths.history(), &serde_json::to_vec_pretty(&h)?)?;
        c.save(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(hours_ago: i64) -> Option<DateTime<Local>> {
        Some(Local::now() - Days::hours(hours_ago))
    }

    #[test]
    fn files_come_first_then_image_then_maintenance() {
        let s = Settings { system_image: true, ..Default::default() };
        let now = Local::now();
        assert_eq!(due(now, &s, &History::default()), None, "the user starts the first one");
        let mut h = History { started: true, ..Default::default() };
        assert_eq!(due(now, &s, &h), Some(JobKind::Files));
        h.files_ok = at(1);
        assert_eq!(due(now, &s, &h), Some(JobKind::Image));
        h.image_ok = at(1);
        assert_eq!(due(now, &s, &h), Some(JobKind::Maintenance));
        h.maintenance_ok = at(1);
        assert_eq!(due(now, &s, &h), None);
        h.files_ok = at(21);
        assert_eq!(due(now, &s, &h), Some(JobKind::Files));
        let no_image = Settings { system_image: false, ..Default::default() };
        assert_eq!(due(now, &no_image, &History { files_ok: at(1), ..Default::default() }), Some(JobKind::Maintenance));
    }

    #[test]
    fn without_automatic_backups_only_started_ones_go_on() {
        let s = Settings { automatic: false, system_image: true, ..Default::default() };
        let mut h = History { files_ok: at(1000), ..Default::default() };
        assert_eq!((due(Local::now(), &s, &h), next_run(&s, &h)), (None, None));
        h.unfinished.push(JobKind::Maintenance);
        assert_eq!(due(Local::now(), &s, &h), Some(JobKind::Maintenance));
    }

    #[test]
    fn folders_map_into_the_snapshot() {
        assert_eq!(inside_snapshot(r"C:\Users\me\").unwrap(), "/C/Users/me");
        assert_eq!(inside_snapshot(r"D:\").unwrap(), "/D");
        assert_eq!(inside_snapshot("/home/x").unwrap(), "/home/x");
        for bad in ["Users", "", r"C:\a\..\b", "../x"] {
            assert!(inside_snapshot(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn restore_refuses_risky_targets() {
        let d = tempfile::tempdir().unwrap();
        let folder = if cfg!(windows) { r"C:\x" } else { "/x" };
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        let job = |snapshot: &str, target: &str| RestoreJob {
            snapshot: snapshot.into(),
            folder: folder.into(),
            target: target.into(),
        };
        let new = d.path().join("new");
        check_restore(&job("latest", new.to_str().unwrap())).unwrap();
        check_restore(&job("0a1b2c3d", d.path().to_str().unwrap())).unwrap();
        assert!(check_restore(&job("latest", root)).is_err());
        assert!(check_restore(&job("latest", "relative")).is_err());
        assert!(check_restore(&job("--option", new.to_str().unwrap())).is_err());
        std::fs::write(d.path().join("f"), "x").unwrap();
        assert!(check_restore(&job("latest", d.path().to_str().unwrap())).is_err());
    }

    #[test]
    fn image_keeps_the_system_and_drops_personal_data() {
        let root = ["Windows", "Program Files", "Users", "Games", "$Recycle.Bin"].map(String::from);
        let t = image_exclusions(&root, &["me", "Public"].map(String::from));
        let lines: Vec<_> = t.lines().collect();
        assert_eq!(lines[0], "[ExclusionList]");
        assert!(lines.contains(&r"\Games") && lines.contains(&r"\Users\me"));
        for keep in [r"\Windows", r"\Program Files", r"\Users", r"\Users\Public"] {
            assert!(!lines.contains(&keep), "{keep}");
        }
        assert_eq!(lines.iter().filter(|l| l.contains("Recycle")).count(), 1);
    }
}
