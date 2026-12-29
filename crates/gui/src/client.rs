//! Talks to the service on background threads, so the window never freezes.

use rustbackup_core::ipc;
use rustbackup_core::proto::*;
use rustbackup_core::route::Route;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

pub enum Event {
    Status(Result<Box<Status>, String>),
    Reply(Response),
    Failed(String),
    Route(RouteEvent),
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

    pub fn route(&self, action: RouteAction, title: &'static str) {
        let (tx, ctx, demo) = (self.tx.clone(), self.ctx.clone(), self.demo);
        let owner = crate::os::window();
        std::thread::spawn(move || {
            let e = if demo { RouteEvent::Works } else { route_action(action, title, owner) };
            let _ = tx.send(Event::Route(e));
            ctx.request_repaint();
        });
    }

    pub fn send(&self, r: Request) {
        let (tx, ctx, demo) = (self.tx.clone(), self.ctx.clone(), self.demo);
        std::thread::spawn(move || {
            let e = if demo {
                Event::Reply(crate::demo::reply(&r))
            } else {
                match ipc::call(&r) {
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
