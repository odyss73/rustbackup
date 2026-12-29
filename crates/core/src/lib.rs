//! Core of rustbackup: configuration, the backup engine that drives restic, and
//! the protocol spoken between the background service and its clients.

pub mod config;
pub mod engine;
pub mod ipc;
pub mod legacy;
pub mod logs;
pub mod paths;
pub mod platform;
pub mod proto;
pub mod remote;
pub mod restic;
pub mod restore_kit;
pub mod route;

pub const SERVICE_NAME: &str = "rustbackup";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
