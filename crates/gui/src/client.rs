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
pub enum RouteEvent {
    /// The user chose no file.
    Nothing,
    NeedsAdmin,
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

fn route_action(action: RouteAction, title: &str) -> RouteEvent {
    let ask = |r: &Request| match ipc::call(r) {
        Ok(Response::NeedsAdmin) => Err(None),
        Ok(Response::Error(e)) => Err(Some(e)),
        Ok(_) => Ok(()),
        Err(e) => Err(Some(format!("{e:#}"))),
    };
    let failed = |e: Option<String>, wrap: fn(String) -> RouteEvent| e.map_or(RouteEvent::NeedsAdmin, wrap);
    match action {
        RouteAction::Import => {
            // Reading the log needs the same rights: ask before the user looks for the file
            if let Err(e) = ask(&Request::Log { kind: JobKind::Files, lines: 0 }) {
                return failed(e, RouteEvent::Refused);
            }
            let Some(file) = crate::os::choose_json(title) else { return RouteEvent::Nothing };
            let route = match Route::read(&file) {
                Ok(r) => Some(Box::new(r)),
                Err(e) => return RouteEvent::Refused(format!("{e:#}")),
            };
            if let Err(e) = ask(&Request::SetRoute { route }) {
                return failed(e, RouteEvent::Refused);
            }
        }
        RouteAction::Test => {}
        RouteAction::Remove => {
            return match ask(&Request::SetRoute { route: None }) {
                Ok(()) => RouteEvent::Removed,
                Err(e) => failed(e, RouteEvent::Refused),
            }
        }
    }
    match ask(&Request::TestRoute) {
        Ok(()) => RouteEvent::Works,
        Err(e) => failed(e, RouteEvent::TestFailed),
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
        std::thread::spawn(move || {
            let e = if demo { RouteEvent::Works } else { route_action(action, title) };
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
