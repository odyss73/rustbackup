//! Talks to the service on background threads, so the window never freezes.

use rustbackup_core::ipc;
use rustbackup_core::proto::*;
use rustbackup_core::route::Route;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

pub enum Event {
    Status(Result<Box<Status>, String>),
    Reply(Response),
    Failed(String),
    Route(RouteEvent),
    /// The user declined the question from Windows.
    Declined,
    /// The elevated copy has shown why.
    Refused,
    PasswordSaved(Result<PathBuf, String>),
    Usb(crate::usb::UsbEvent),
    /// The service was asked to start. `None` when the user declined.
    Started(Option<u32>),
}

/// How an action on the route to the NAS ended.
#[derive(Debug, PartialEq)]
pub enum RouteEvent {
    /// The user chose no file.
    Nothing,
    /// The user declined the question from Windows.
    Declined,
    Works,
    Removed,
    /// Nothing was changed.
    Refused(String),
    /// The route is loaded, but the repository did not open through it.
    TestFailed(String),
}

#[derive(Clone, Copy)]
pub enum RouteAction {
    Import,
    Test,
    Remove,
}

/// What the service is asked to do. An unprivileged window hands it to an elevated copy
/// of this program as an argument, so that the file is read only once and with the rights
/// of the user, who may keep it on a network drive that administrators do not see.
#[derive(Debug, PartialEq)]
enum RouteJob {
    Import(Box<Route>),
    Test,
    Remove,
}

impl RouteJob {
    fn to_arg(&self) -> Result<String, String> {
        Ok(match self {
            Self::Import(r) => {
                let json = r.to_json().map_err(|e| format!("{e:#}"))?;
                json.bytes().map(|b| format!("{b:02x}")).collect()
            }
            Self::Test => "test".into(),
            Self::Remove => "remove".into(),
        })
    }

    fn from_arg(arg: &str) -> Option<Self> {
        Some(match arg {
            "test" => Self::Test,
            "remove" => Self::Remove,
            hex => {
                let byte = |c: &[u8]| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok();
                let json: Option<Vec<u8>> = hex.as_bytes().chunks(2).map(byte).collect();
                Self::Import(Box::new(Route::parse(&String::from_utf8(json?).ok()?).ok()?))
            }
        })
    }

    /// `None` when the service asks for administrator rights.
    fn run(&self) -> Option<RouteEvent> {
        let ask = |r: &Request| match ipc::call(r) {
            Ok(Response::NeedsAdmin) => Err(None),
            Ok(Response::Error(e)) => Err(Some(e)),
            Ok(_) => Ok(()),
            Err(e) => Err(Some(format!("{e:#}"))),
        };
        let set = |route| ask(&Request::SetRoute { route });
        let changed = match self {
            Self::Import(r) => set(Some(r.clone())),
            Self::Remove => set(None),
            Self::Test => Ok(()),
        };
        if let Err(e) = changed {
            return e.map(RouteEvent::Refused);
        }
        if *self == Self::Remove {
            return Some(RouteEvent::Removed);
        }
        match ask(&Request::TestRoute) {
            Ok(()) => Some(RouteEvent::Works),
            Err(e) => e.map(RouteEvent::TestFailed),
        }
    }
}

const DONE: u32 = 0;
const REFUSED: u32 = 10;
const TEST_FAILED: u32 = 11;

/// The elevated copy: does one job without a window and returns its exit code. The
/// reason of a failure is shown here, because only the code reaches the first window.
pub fn elevated_route(arg: &str) -> u32 {
    let end = match RouteJob::from_arg(arg) {
        Some(job) => job.run().unwrap_or_else(|| RouteEvent::Refused("Administrator rights are needed.".into())),
        None => RouteEvent::Refused("Unknown argument".into()),
    };
    match end {
        RouteEvent::Refused(e) => {
            crate::os::show_error(&e);
            REFUSED
        }
        RouteEvent::TestFailed(e) => {
            crate::os::show_error(&e);
            TEST_FAILED
        }
        _ => DONE,
    }
}

/// The elevated copy: sends one request that needs administrator rights. The request comes
/// in a file, because other programs can read the command line and it holds passwords.
pub fn elevated_request(file: &str) -> u32 {
    let read = || -> Result<Request, String> {
        let text = std::fs::read(file).map_err(|e| e.to_string())?;
        let r = serde_json::from_slice(&text).map_err(|_| "Unknown request".to_string())?;
        let _ = std::fs::remove_file(file);
        Ok(r)
    };
    let error = match read().map(|r| ipc::call(&r)) {
        Ok(Ok(Response::Ok)) => return DONE,
        Ok(Ok(Response::Error(e))) | Err(e) => e,
        Ok(Ok(_)) => "Administrator rights are needed.".into(),
        Ok(Err(e)) => format!("{e:#}"),
    };
    crate::os::show_error(&error);
    REFUSED
}

/// The elevated copy: starts the service, and registers it first if it is missing.
pub fn elevated_start() -> u32 {
    let exe = std::env::current_exe().unwrap_or_default().with_file_name("rustbackup-service.exe");
    let mut c = std::process::Command::new(exe);
    rustbackup_core::platform::prepare(&mut c);
    let error = match c.arg("setup").output() {
        Ok(o) if o.status.success() => return DONE,
        Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
        Err(e) => e.to_string(),
    };
    crate::os::show_error(&error);
    REFUSED
}

/// Only changes: their answer is nothing more than yes or no.
fn can_elevate(r: &Request) -> bool {
    matches!(r, Request::Configure { .. } | Request::ChangePassword { .. })
}

/// Hands a request to an elevated copy, so that nothing that was typed is lost.
fn elevate(r: &Request, owner: isize) -> Result<Event, String> {
    use std::io::Write;
    let text = serde_json::to_vec(r).map_err(|e| e.to_string())?;
    // The temporary folder of the user is closed to other users
    let file = std::env::temp_dir().join(format!("rustbackup-{}.json", random_password()?));
    let mut o = std::fs::OpenOptions::new();
    let written = o.write(true).create_new(true).open(&file).and_then(|mut f| f.write_all(&text));
    let end = match written {
        Ok(()) => Ok(match crate::os::run_as_admin(&format!("--request \"{}\"", file.display()), owner) {
            None => Event::Declined,
            Some(DONE) => Event::Reply(Response::Ok),
            Some(_) => Event::Refused,
        }),
        Err(e) => Err(e.to_string()),
    };
    let _ = std::fs::remove_file(&file);
    end
}

/// Without characters that look alike on paper.
const LETTERS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";

/// About 124 bits from the random source of the system, in groups that are easy to copy by hand.
pub fn random_password() -> Result<String, String> {
    let mut p = String::new();
    let mut n = 0;
    while n < 25 {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).map_err(|e| e.to_string())?;
        // Values past the end are thrown away, so that every letter is equally likely
        for c in b.iter().filter_map(|b| LETTERS.get(usize::from(b & 31))).take(25 - n) {
            if n > 0 && n % 5 == 0 {
                p.push('-');
            }
            p.push(char::from(*c));
            n += 1;
        }
    }
    Ok(p)
}

/// Whether the file would be lost together with this Windows.
pub fn on_system_drive(file: &Path) -> bool {
    let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    file.to_string_lossy().to_lowercase().starts_with(&system.to_lowercase())
}

fn route_action(action: RouteAction, title: &str, owner: isize) -> RouteEvent {
    let job = match action {
        RouteAction::Import => {
            let Some(file) = crate::os::choose_json(title, owner) else { return RouteEvent::Nothing };
            match Route::read(&file) {
                Ok(r) => RouteJob::Import(Box::new(r)),
                Err(e) => return RouteEvent::Refused(format!("{e:#}")),
            }
        }
        RouteAction::Test => RouteJob::Test,
        RouteAction::Remove => RouteJob::Remove,
    };
    if let Some(end) = job.run() {
        return end;
    }
    let arg = match job.to_arg() {
        Ok(a) => a,
        Err(e) => return RouteEvent::Refused(e),
    };
    match crate::os::run_as_admin(&format!("--route {arg}"), owner) {
        None => RouteEvent::Declined,
        Some(DONE) if job == RouteJob::Remove => RouteEvent::Removed,
        Some(DONE) => RouteEvent::Works,
        Some(TEST_FAILED) => RouteEvent::TestFailed(String::new()),
        Some(_) => RouteEvent::Refused(String::new()),
    }
}

pub struct Client {
    tx: Sender<Event>,
    pub rx: Receiver<Event>,
    ctx: eframe::egui::Context,
    demo: bool,
}

impl Client {
    pub fn new(ctx: eframe::egui::Context, demo: bool) -> Self {
        let (tx, rx) = channel();
        let (t, c) = (tx.clone(), ctx.clone());
        std::thread::spawn(move || loop {
            let s = if demo {
                Ok(Box::new(crate::demo::status()))
            } else {
                match ipc::call(&Request::Status) {
                    Ok(Response::Status(s)) => Ok(s),
                    Ok(_) => Err("Unexpected answer".into()),
                    Err(e) => Err(format!("{e:#}")),
                }
            };
            if t.send(Event::Status(s)).is_err() {
                return;
            }
            c.request_repaint();
            std::thread::sleep(Duration::from_secs(1));
        });
        Self { tx, rx, ctx, demo }
    }

    pub fn start_service(&self) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let owner = crate::os::window();
        std::thread::spawn(move || {
            let code = crate::os::run_as_admin(crate::START_SERVICE, owner);
            if code == Some(DONE) {
                // Until it answers
                std::thread::sleep(Duration::from_secs(3));
            }
            let _ = tx.send(Event::Started(code));
            ctx.request_repaint();
        });
    }

    pub fn is_demo(&self) -> bool {
        self.demo
    }

    pub fn usb(&self, task: crate::usb::Task, stop: Arc<AtomicBool>) {
        let (tx, ctx, demo) = (self.tx.clone(), self.ctx.clone(), self.demo);
        std::thread::spawn(move || {
            let send = |e| {
                let _ = tx.send(e);
                ctx.request_repaint();
            };
            if demo {
                crate::usb::demo(&task, &stop, send)
            } else {
                crate::usb::work(&task, &stop, send)
            }
        });
    }

    pub fn route(&self, action: RouteAction, title: &'static str) {
        let (tx, ctx, demo) = (self.tx.clone(), self.ctx.clone(), self.demo);
        let owner = crate::os::window();
        std::thread::spawn(move || {
            let e = if demo { RouteEvent::Works } else { route_action(action, title, owner) };
            let _ = tx.send(Event::Route(e));
            ctx.request_repaint();
        });
    }

    pub fn save_password(&self, title: &'static str, text: String) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let owner = crate::os::window();
        std::thread::spawn(move || {
            let name = format!("rustbackup-{}.txt", rustbackup_core::restore_kit::computer_name());
            let Some(file) = crate::os::choose_new_text(title, &name, owner) else { return };
            let saved = std::fs::write(&file, text).map(|()| file).map_err(|e| e.to_string());
            let _ = tx.send(Event::PasswordSaved(saved));
            ctx.request_repaint();
        });
    }

    pub fn send(&self, r: Request) {
        let (tx, ctx, demo) = (self.tx.clone(), self.ctx.clone(), self.demo);
        let owner = crate::os::window();
        std::thread::spawn(move || {
            let e = if demo {
                Event::Reply(crate::demo::reply(&r))
            } else {
                match ipc::call(&r) {
                    Ok(Response::NeedsAdmin) if can_elevate(&r) => elevate(&r, owner).unwrap_or_else(Event::Failed),
                    Ok(r) => Event::Reply(r),
                    Err(e) => Event::Failed(format!("{e:#}")),
                }
            };
            let _ = tx.send(e);
            ctx.request_repaint();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_passwords_are_long_and_different() {
        let all: std::collections::HashSet<_> = (0..500).map(|_| random_password().unwrap()).collect();
        assert_eq!(all.len(), 500);
        for p in &all {
            assert_eq!(p.len(), 29, "{p}");
            assert!(p.split('-').all(|g| g.len() == 5 && g.bytes().all(|b| LETTERS.contains(&b))), "{p}");
        }
        let used: std::collections::HashSet<_> = all.iter().flat_map(|p| p.bytes()).collect();
        assert_eq!(used.len(), LETTERS.len() + 1);
    }

    #[test]
    fn a_job_survives_the_way_to_the_elevated_copy() {
        let json = r#"{"name":"Σπίτι \"2\" \\","tailscale":"100.64.0.10","upload_limit_kib":0,"system_image":false,"maintenance":false}"#;
        let route = RouteJob::Import(Box::new(Route::parse(json).unwrap()));
        for job in [route, RouteJob::Test, RouteJob::Remove] {
            let arg = job.to_arg().unwrap();
            assert!(arg.bytes().all(|b| b.is_ascii_alphanumeric()));
            assert_eq!(RouteJob::from_arg(&arg), Some(job));
        }
        for bad in ["", "7b", "7", "zz", "Σπίτι"] {
            assert_eq!(RouteJob::from_arg(bad), None);
        }
    }
}
