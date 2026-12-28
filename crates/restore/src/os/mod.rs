//! Disks and the console. Real use is Windows PE; the Unix half only lets the rest be
//! developed and tested anywhere.

#[cfg(not(windows))]
mod other;
#[cfg(windows)]
mod windows;
#[cfg(not(windows))]
pub use other::*;
#[cfg(windows)]
pub use windows::*;

#[derive(Clone, Debug, PartialEq)]
pub struct Disk {
    pub number: u32,
    pub model: String,
    pub serial: String,
    pub size: u64,
    pub usb: bool,
}
