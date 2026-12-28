//! Talks to the service on background threads, so the window never freezes.

use rustbackup_core::ipc;
use rustbackup_core::proto::*;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

pub enum Event {
    Status(Result<Box<Status>, String>),
    Reply(Response),
    Failed(String),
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
