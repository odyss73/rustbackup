//! Runs restic and turns its JSON output into progress.

use crate::platform::{Group, GroupIo};
use crate::proto::{JobKind, Progress, Snapshot};
use crate::remote::{self, Remote};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// restic: the snapshot was saved, but some files could not be read.
pub const EXIT_INCOMPLETE: i32 = 3;
pub const EXIT_NO_REPOSITORY: i32 = 10;
pub const EXIT_LOCKED: i32 = 11;
pub const EXIT_WRONG_PASSWORD: i32 = 12;

/// A stalled job is reported after this long without progress.
pub const STALL: Duration = Duration::from_secs(300);
const LOG_EVERY: Duration = Duration::from_secs(300);
/// A held file backup or image keeps its shadow copy, which needs more space the longer it stays.
const MAX_HOLD: Duration = Duration::from_secs(8 * 3600);
/// For short commands over rclone. A Windows share has the limits of Windows.
const SHORT_LIMIT: Duration = Duration::from_secs(600);
const WINDOW: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct Restic {
    pub exe: PathBuf,
    pub repository: String,
    /// Set when rclone carries the data.
    pub rclone: Option<Remote>,
    pub password: String,
    pub cache: PathBuf,
    /// Global options.
    pub options: Vec<String>,
    /// Reached through a route and not on the local network.
    pub remote: bool,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "message_type", rename_all = "snake_case")]
enum Message {
    Status {
        #[serde(default)]
        percent_done: f64,
        #[serde(default)]
        total_files: u64,
        #[serde(default)]
        files_done: u64,
        #[serde(default)]
        files_restored: u64,
        #[serde(default)]
        files_skipped: u64,
        #[serde(default)]
        total_bytes: u64,
        #[serde(default)]
        bytes_done: u64,
        #[serde(default)]
        bytes_restored: u64,
        #[serde(default)]
        bytes_skipped: u64,
        #[serde(default)]
        current_files: Vec<String>,
    },
    Error {
        #[serde(default)]
        error: ErrorText,
        #[serde(default)]
        item: String,
    },
    ExitError {
        #[serde(default)]
        message: String,
    },
    Summary(serde_json::Value),
    #[serde(other)]
    Other,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ErrorText {
    message: String,
}

/// Speed over a sliding window, and how long nothing has moved.
struct Meter {
    samples: VecDeque<(Instant, u64)>,
    last: u64,
    moved: Instant,
}

impl Meter {
    fn new(now: Instant) -> Self {
        Self { samples: VecDeque::from([(now, 0)]), last: 0, moved: now }
    }
    /// Forgets the time that passed while the job was held.
    fn restart(&mut self, now: Instant) {
        self.samples = VecDeque::from([(now, self.last)]);
        self.moved = now;
    }
    fn add(&mut self, now: Instant, value: u64) {
        if value != self.last {
            self.last = value;
            self.moved = now;
        }
        self.samples.push_back((now, value));
        while self.samples.len() > 2 && now - self.samples[1].0 >= WINDOW {
            self.samples.pop_front();
        }
    }
    fn rate(&self) -> f64 {
        let (Some(a), Some(b)) = (self.samples.front(), self.samples.back()) else { return 0.0 };
        let dt = (b.0 - a.0).as_secs_f64();
        if dt < 1.0 {
            0.0
        } else {
            b.1.saturating_sub(a.1) as f64 / dt
        }
    }
}

pub struct Outcome {
    pub code: i32,
    pub cancelled: bool,
    pub errors: u64,
    /// "path: cause" of each, up to a limit.
    pub messages: Vec<String>,
    pub last_error: Option<String>,
}

const MAX_MESSAGES: usize = 10_000;

enum Event {
    Out(String),
    Err(String),
}

fn forward(r: impl Read + Send + 'static, tx: mpsc::Sender<Event>, wrap: fn(String) -> Event) {
    std::thread::spawn(move || {
        let mut r = BufReader::new(r);
        let mut buf = Vec::new();
        while matches!(r.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
            let line = String::from_utf8_lossy(&buf).trim().to_string();
            buf.clear();
            if !line.is_empty() && tx.send(wrap(line)).is_err() {
                break;
            }
        }
    });
}

impl Restic {
    /// restic with its repository, password and global options, and without a command.
    pub fn command(&self) -> Command {
        let mut c = Command::new(&self.exe);
        // Nothing from the environment of the service may redirect restic
        remote::clean_env(&mut c, "RESTIC_");
        if let Some(r) = &self.rclone {
            r.prepare(&mut c);
        }
        c.env("RESTIC_REPOSITORY", &self.repository)
            .env("RESTIC_PASSWORD", &self.password)
            .env("RESTIC_CACHE_DIR", &self.cache)
            .env("RESTIC_PACK_SIZE", "64")
            .env("RESTIC_PROGRESS_FPS", "1")
            .args(&self.options)
            .stdin(Stdio::null());
        crate::platform::prepare(&mut c);
        c
    }

    /// Short commands: returns the exit code, stdout and stderr.
    pub fn output(&self, args: &[&str]) -> Result<(i32, Vec<u8>, String)> {
        let mut c = self.command();
        c.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().with_context(|| format!("Starting {}", self.exe.display()))?;
        // rclone belongs to the group, so that it never outlives restic
        let group = match Group::new(&child) {
            Ok(g) => Some(g),
            // Windows refuses a program that has already ended, and a short command can be that fast
            Err(_) if ends_within(&mut child, Duration::from_secs(1)) => None,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        let read = |mut r: Box<dyn Read + Send>| {
            std::thread::spawn(move || {
                let mut v = Vec::new();
                let _ = r.read_to_end(&mut v);
                v
            })
        };
        let (out, err) = (read(Box::new(child.stdout.take().unwrap())), read(Box::new(child.stderr.take().unwrap())));
        let start = Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break s;
            }
            if self.rclone.is_some() && start.elapsed() > SHORT_LIMIT {
                match &group {
                    Some(g) => g.kill(&mut child),
                    None => drop(child.kill()),
                }
                let _ = child.wait();
                bail!("The server stopped answering.");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
        Ok((status.code().unwrap_or(-1), out, String::from_utf8_lossy(&err).trim().to_string()))
    }

    /// The id of the key that belongs to the password.
    pub fn current_key(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Key {
            current: bool,
            id: String,
        }
        let (code, out, err) = self.output(&["key", "list", "--json", "--no-lock"])?;
        if code != 0 {
            bail!("{}", explain(code, &err));
        }
        let keys: Vec<Key> = serde_json::from_slice(&out)?;
        Ok(keys.into_iter().find(|k| k.current).context("The repository names no key in use.")?.id)
    }

    pub fn snapshots(&self) -> Result<Vec<Snapshot>> {
        let (code, out, err) = self.output(&["snapshots", "--json", "--no-lock"])?;
        if code != 0 {
            bail!("{}", explain(code, &err));
        }
        // An empty repository answers "null" in some versions
        Ok(serde_json::from_slice::<Option<Vec<Snapshot>>>(&out)?.unwrap_or_default())
    }

    /// Runs a long command, reporting progress until it ends or `cancel` is set.
    /// While `hold` is set, its processes are frozen. restic is made for computers that
    /// sleep, so it renews its lock and its connections afterwards.
    pub fn run(
        &self,
        kind: JobKind,
        args: &[OsString],
        logs: &Path,
        cancel: &AtomicBool,
        hold: &AtomicBool,
        mut report: impl FnMut(&Progress),
    ) -> Result<Outcome> {
        let log = |t: &str| crate::logs::write(logs, kind, t);
        let mut child = self
            .command()
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("Starting {}", self.exe.display()))?;
        // From here on, dropping the group ends restic and everything it started
        let group = match Group::new(&child) {
            Ok(g) => g,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        let (tx, rx) = mpsc::channel();
        forward(child.stdout.take().unwrap(), tx.clone(), Event::Out);
        forward(child.stderr.take().unwrap(), tx, Event::Err);

        let start = Instant::now();
        let mut p = Progress { disk_priority: group.disk_priority(&child), ..Default::default() };
        let (mut bytes, mut io) = (Meter::new(start), Meter::new(start));
        let (mut next_tick, mut next_log) = (start, start + LOG_EVERY);
        let (mut cancelled, mut stalled) = (false, false);
        let (mut last_error, mut messages) = (None, Vec::new());
        let mut held: Option<Instant> = None;

        loop {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Event::Out(line)) => match serde_json::from_str::<Message>(&line) {
                    Ok(m) => apply(m, &mut p, &mut last_error, &mut messages, &log),
                    Err(_) => log(&line),
                },
                Ok(Event::Err(line)) => match serde_json::from_str::<Message>(&line) {
                    Ok(m) => apply(m, &mut p, &mut last_error, &mut messages, &log),
                    Err(_) => {
                        log(&line);
                        last_error = Some(line);
                    }
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if kind == JobKind::Image && p.bytes_done > 0 {
                let read = if p.estimated { None } else { group.io().map(|io| io.read) };
                estimate(&mut p, read);
            }
            if cancel.load(Ordering::Relaxed) && !cancelled {
                cancelled = true;
                log("Stopping on request. It continues later from what is already stored.");
                group.kill(&mut child);
            }
            let now = Instant::now();
            match held {
                None if hold.load(Ordering::Relaxed) && !cancelled => {
                    // Windows gives up a shadow copy that is being made while its owner is frozen
                    let snapshot = matches!(kind, JobKind::Files | JobKind::Image)
                        && p.files_total == 0
                        && now - start < Duration::from_secs(120);
                    if !snapshot && group.suspend() {
                        held = Some(now);
                        p.held = true;
                        p.bytes_per_second = 0.0;
                        p.io_read_per_second = 0.0;
                        log("Paused.");
                        report(&p);
                    } else {
                        cancel.store(true, Ordering::Relaxed);
                    }
                    continue;
                }
                Some(since) if !cancelled => {
                    if !hold.load(Ordering::Relaxed) {
                        group.resume();
                        held = None;
                        p.held = false;
                        bytes.restart(now);
                        io.restart(now);
                        log("Continuing from the same point.");
                        report(&p);
                    } else if now - since >= MAX_HOLD {
                        log("Paused for too long.");
                        cancel.store(true, Ordering::Relaxed);
                    }
                    continue;
                }
                _ => {}
            }
            if now < next_tick {
                continue;
            }
            next_tick = now + Duration::from_secs(1);
            bytes.add(now, p.bytes_done);
            if let Some(GroupIo { read, .. }) = group.io() {
                p.io_read = Some(read);
                io.add(now, read);
                p.io_read_per_second = io.rate();
            }
            p.bytes_per_second = bytes.rate();
            let left = p.bytes_total.saturating_sub(p.bytes_done);
            p.eta_seconds =
                (p.bytes_total > 0 && p.bytes_per_second > 1.0).then_some((left as f64 / p.bytes_per_second) as u64);
            let idle = now - bytes.moved.max(io.moved);
            p.idle_seconds = idle.as_secs();
            if idle >= STALL && !stalled {
                log("WARNING: no progress for 5 minutes. The disk, the network or the NAS is not answering.");
            }
            stalled = idle >= STALL;
            if now >= next_log {
                next_log = now + LOG_EVERY;
                log(&summary_line(&p));
            }
            report(&p);
        }
        let status = child.wait()?;
        report(&p);
        Ok(Outcome { code: status.code().unwrap_or(-1), cancelled, errors: p.errors, messages, last_error })
    }
}

fn ends_within(child: &mut Child, limit: Duration) -> bool {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(10)),
            _ => return false,
        }
    }
}

/// restic does not know how large the image will be. wimlib reads everything once before the
/// first byte arrives and then again to send it, so what was read until then is the size.
/// `read`: now, while `io_read` in `p` is from the last tick.
fn estimate(p: &mut Progress, read: Option<u64>) {
    if !p.estimated {
        let Some(read) = read.filter(|_| p.bytes_done > 0 && p.bytes_total == 0) else { return };
        // What has arrived meanwhile was read twice more: from the disk and from the pipe
        p.bytes_total = read.saturating_sub(2 * p.bytes_done).max(p.io_read.unwrap_or(0));
        p.estimated = true;
    }
    p.bytes_total = p.bytes_total.max(p.bytes_done);
    // The end itself comes when restic says so
    p.percent = Some((p.bytes_done as f64 / p.bytes_total.max(1) as f64 * 100.0).min(99.0));
}

fn apply(
    m: Message,
    p: &mut Progress,
    last_error: &mut Option<String>,
    messages: &mut Vec<String>,
    log: &impl Fn(&str),
) {
    match m {
        Message::Status {
            percent_done,
            total_files,
            files_done,
            files_restored,
            files_skipped,
            total_bytes,
            bytes_done,
            bytes_restored,
            bytes_skipped,
            current_files,
        } => {
            if !p.estimated {
                p.percent = (total_bytes > 0).then_some((percent_done * 100.0).clamp(0.0, 100.0));
                p.bytes_total = total_bytes;
            }
            p.files_total = total_files;
            p.files_done = files_done + files_restored + files_skipped;
            p.bytes_done = bytes_done + bytes_restored + bytes_skipped;
            p.current = current_files;
        }
        Message::Error { error, item } => {
            p.errors += 1;
            let text = format!("{item}: {}", error.message);
            log(&format!("ERROR {text}"));
            if messages.len() < MAX_MESSAGES {
                messages.push(text.clone());
            }
            *last_error = Some(text);
        }
        Message::ExitError { message } => {
            log(&message);
            *last_error = Some(message);
        }
        Message::Summary(v) => log(&format!("Summary {v}")),
        Message::Other => {}
    }
}

fn summary_line(p: &Progress) -> String {
    let gb = |b: u64| b as f64 / 1e9;
    match p.percent {
        Some(pc) => format!(
            "{pc:.2}%  {} of {} files  {:.1} of {:.1} GB  {:.1} MB/s  {} errors",
            p.files_done,
            p.files_total,
            gb(p.bytes_done),
            gb(p.bytes_total),
            p.bytes_per_second / 1e6,
            p.errors
        ),
        None => format!("read {:.1} GB  {:.1} MB/s", gb(p.io_read.unwrap_or(0)), p.io_read_per_second / 1e6),
    }
}

pub fn explain(code: i32, err: &str) -> String {
    match code {
        EXIT_NO_REPOSITORY => "There is no repository at this location.".into(),
        EXIT_LOCKED => "The repository is locked by another program.".into(),
        EXIT_WRONG_PASSWORD => "The encryption password is wrong.".into(),
        _ => format!("restic failed with code {code}: {}", err.lines().last().unwrap_or("no details")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_measures_the_window_and_the_stall() {
        let t = Instant::now();
        let mut m = Meter::new(t);
        for s in 1..=120 {
            m.add(t + Duration::from_secs(s), s.min(100) * 1000);
        }
        // 60 s window: from 60 000 to 100 000
        assert!((m.rate() - 666.6).abs() < 20.0, "{}", m.rate());
        assert_eq!(m.moved, t + Duration::from_secs(100));
    }

    #[test]
    fn a_command_that_ends_at_once_is_not_an_error() {
        let (exe, args) = if cfg!(windows) { ("cmd", ["/c", "exit 3"]) } else { ("sh", ["-c", "exit 3"]) };
        let r = Restic {
            exe: exe.into(),
            repository: String::new(),
            rclone: None,
            password: String::new(),
            cache: std::env::temp_dir(),
            options: vec![],
            remote: false,
        };
        for _ in 0..200 {
            assert_eq!(r.output(&args).unwrap().0, 3);
        }
        // The case that is otherwise a matter of luck
        let mut c = r.command().args(args).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let refused = Group::new(&c).is_err();
        assert!(!refused || ends_within(&mut c, Duration::from_secs(1)));
        println!("a group for an ended program is refused: {refused}");
        let _ = c.wait();
    }

    #[test]
    fn the_first_pass_tells_the_size_of_the_image() {
        let status = |done: u64| {
            serde_json::from_str(&format!(r#"{{"message_type":"status","total_files":1,"bytes_done":{done}}}"#))
                .unwrap()
        };
        let mut p = Progress { io_read: Some(700), ..Default::default() };
        estimate(&mut p, Some(800));
        assert!(!p.estimated && p.percent.is_none(), "still reading for the first time");
        apply(status(100), &mut p, &mut None, &mut vec![], &|_| {});
        estimate(&mut p, Some(1200));
        apply(status(500), &mut p, &mut None, &mut vec![], &|_| {});
        estimate(&mut p, None);
        assert_eq!((p.estimated, p.bytes_total, p.percent), (true, 1000, Some(50.0)));
        apply(status(1200), &mut p, &mut None, &mut vec![], &|_| {});
        estimate(&mut p, None);
        assert_eq!((p.bytes_total, p.percent), (1200, Some(99.0)));
    }

    #[test]
    fn unknown_messages_are_ignored() {
        assert!(matches!(serde_json::from_str(r#"{"message_type":"new","x":1}"#).unwrap(), Message::Other));
    }

    #[test]
    fn progress_and_errors_are_read() {
        let mut p = Progress::default();
        let mut e = None;
        let line = r#"{"message_type":"status","percent_done":0.25,"total_files":8,"files_done":2,"total_bytes":400,"bytes_done":100,"current_files":["/a"]}"#;
        apply(serde_json::from_str(line).unwrap(), &mut p, &mut e, &mut vec![], &|_| {});
        assert_eq!((p.percent, p.files_done, p.bytes_done), (Some(25.0), 2, 100));
        let line = r#"{"message_type":"error","error":{"message":"denied"},"during":"archival","item":"/b"}"#;
        apply(serde_json::from_str(line).unwrap(), &mut p, &mut e, &mut vec![], &|_| {});
        assert_eq!((p.errors, e.as_deref()), (1, Some("/b: denied")));
    }
}
