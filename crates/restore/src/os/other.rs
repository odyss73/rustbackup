use super::Disk;
use anyhow::{bail, Result};

pub struct Echo;
pub fn hide_typing() -> Echo {
    Echo
}
pub fn disks() -> Vec<Disk> {
    vec![]
}
pub fn disk_of(_: char) -> Option<u32> {
    None
}
pub fn partition_id(_: char) -> Result<[u8; 16]> {
    bail!("Only Windows can do this.")
}
pub fn letters_in_use() -> Vec<char> {
    vec![]
}
pub fn use_utf8() {}

pub struct Alias;

pub fn alias(_: char, _: char) -> Option<Alias> {
    None
}
