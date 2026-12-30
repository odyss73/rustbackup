use super::Disk;
use anyhow::{bail, Context, Result};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{offset_of, size_of, size_of_val};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Storage::FileSystem::{
    BusTypeUsb, DefineDosDeviceW, GetLogicalDrives, QueryDosDeviceW, DDD_EXACT_MATCH_ON_REMOVE, DDD_RAW_TARGET_PATH,
    DDD_REMOVE_DEFINITION, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Console::*;
use windows_sys::Win32::System::Ioctl::*;
use windows_sys::Win32::System::IO::DeviceIoControl;

/// Shows what is typed again when dropped.
pub struct Echo(Option<(HANDLE, CONSOLE_MODE)>);

pub fn hide_typing() -> Echo {
    // SAFETY: a console handle of this process and a live out value. It fails harmlessly
    // when the input is not a console.
    unsafe {
        let h = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode = 0;
        if GetConsoleMode(h, &mut mode) == 0 {
            return Echo(None);
        }
        SetConsoleMode(h, mode & !ENABLE_ECHO_INPUT);
        Echo(Some((h, mode)))
    }
}
impl Drop for Echo {
    fn drop(&mut self) {
        if let Some((h, mode)) = self.0 {
            // SAFETY: the handle and mode were read in `hide_typing`
            unsafe { SetConsoleMode(h, mode) };
        }
    }
}

pub fn use_utf8() {
    const UTF8: u32 = 65001;
    // SAFETY: takes a number only
    unsafe { SetConsoleOutputCP(UTF8) };
}

/// Opened without read or write access, which is enough to ask for properties.
fn device(path: &str) -> io::Result<File> {
    OpenOptions::new().access_mode(0).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(path)
}

fn query(f: &File, code: u32, input: &[u8], out: &mut [u64]) -> io::Result<usize> {
    let mut n = 0;
    // SAFETY: both buffers are live and their real sizes are passed
    let ok = unsafe {
        DeviceIoControl(
            f.as_raw_handle() as HANDLE,
            code,
            if input.is_empty() { null_mut() } else { input.as_ptr() as *const c_void },
            input.len() as u32,
            out.as_mut_ptr() as *mut c_void,
            size_of_val(out) as u32,
            &mut n,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(n as usize)
}

/// Asks for a plain C struct.
fn ask<T: Copy>(f: &File, code: u32) -> io::Result<T> {
    // u64 keeps the buffer aligned for every struct used here
    let mut buf = vec![0u64; size_of::<T>().div_ceil(8) + 32];
    query(f, code, &[], &mut buf)?;
    // SAFETY: large enough, aligned, zeroed where not filled, and T has only integer fields
    Ok(unsafe { *(buf.as_ptr() as *const T) })
}

fn disk(number: u32) -> io::Result<Disk> {
    let f = device(&format!(r"\\.\PhysicalDrive{number}"))?;
    let geometry: DISK_GEOMETRY_EX = ask(&f, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX)?;
    // STORAGE_PROPERTY_QUERY for the device descriptor is all zeros
    let mut buf = vec![0u64; 512];
    let input = [0u8; size_of::<STORAGE_PROPERTY_QUERY>()];
    let n = query(&f, IOCTL_STORAGE_QUERY_PROPERTY, &input, &mut buf)?;
    if n < offset_of!(STORAGE_DEVICE_DESCRIPTOR, RawDeviceProperties) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // SAFETY: aligned and long enough, as checked above
    let d = unsafe { *(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
    let bytes: Vec<u8> = buf.iter().flat_map(|w| w.to_ne_bytes()).take(n).collect();
    let text = |offset: u32| {
        let from = offset as usize;
        let raw = if from == 0 { &[][..] } else { bytes.get(from..).unwrap_or(&[]) };
        let raw = raw.split(|b| *b == 0).next().unwrap_or(&[]);
        String::from_utf8_lossy(raw).trim().to_string()
    };
    Ok(Disk {
        number,
        model: format!("{} {}", text(d.VendorIdOffset), text(d.ProductIdOffset)).trim().to_string(),
        serial: text(d.SerialNumberOffset),
        size: geometry.DiskSize as u64,
        usb: d.BusType == BusTypeUsb,
    })
}

pub fn disks() -> Vec<Disk> {
    (0..64).filter_map(|n| disk(n).ok()).filter(|d| d.size > 0).collect()
}

/// Number of the disk that holds a drive letter.
pub fn disk_of(letter: char) -> Option<u32> {
    const FILE_DEVICE_DISK: u32 = 7;
    let n: STORAGE_DEVICE_NUMBER =
        ask(&device(&format!(r"\\.\{letter}:")).ok()?, IOCTL_STORAGE_GET_DEVICE_NUMBER).ok()?;
    (n.DeviceType == FILE_DEVICE_DISK).then_some(n.DeviceNumber)
}

/// Identity of a GPT partition, in the byte order Windows stores it.
pub fn partition_id(letter: char) -> Result<[u8; 16]> {
    let f = device(&format!(r"\\.\{letter}:"))?;
    let p: PARTITION_INFORMATION_EX =
        ask(&f, IOCTL_DISK_GET_PARTITION_INFO_EX).with_context(|| format!("Reading the partition of {letter}:"))?;
    if p.PartitionStyle != PARTITION_STYLE_GPT {
        bail!("{letter}: is not a GPT partition.");
    }
    // SAFETY: the style says which member of the union is valid
    let g = unsafe { p.Anonymous.Gpt.PartitionId };
    let mut id = [0; 16];
    id[..4].copy_from_slice(&g.data1.to_le_bytes());
    id[4..6].copy_from_slice(&g.data2.to_le_bytes());
    id[6..8].copy_from_slice(&g.data3.to_le_bytes());
    id[8..].copy_from_slice(&g.data4);
    Ok(id)
}

pub fn letters_in_use() -> Vec<char> {
    // SAFETY: no arguments
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8).filter(|i| mask & (1 << i) != 0).map(|i| (b'A' + i) as char).collect()
}

/// What a drive letter stands for, such as `\Device\HarddiskVolume3`.
fn device_name(letter: char) -> Option<Vec<u16>> {
    let mut out = [0u16; 512];
    // SAFETY: a live string that ends with a zero, and a buffer with its real size
    let n = unsafe { QueryDosDeviceW(wide(&format!("{letter}:")).as_ptr(), out.as_mut_ptr(), out.len() as u32) };
    let end = out[..n as usize].iter().position(|c| *c == 0)?;
    (end > 0).then(|| out[..=end].to_vec())
}

/// Lets a letter stand for another drive too. What the letter meant before comes back when
/// this is dropped.
pub struct Alias(Vec<u16>, Vec<u16>);

pub fn alias(letter: char, of: char) -> Option<Alias> {
    let target = device_name(of)?;
    if device_name(letter).as_ref() == Some(&target) {
        return None;
    }
    let name = wide(&format!("{letter}:"));
    // SAFETY: two live strings that end with a zero
    let ok = unsafe { DefineDosDeviceW(DDD_RAW_TARGET_PATH, name.as_ptr(), target.as_ptr()) };
    (ok != 0).then_some(Alias(name, target))
}
impl Drop for Alias {
    fn drop(&mut self) {
        let what = DDD_RAW_TARGET_PATH | DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE;
        // SAFETY: the same two strings as in `alias`
        unsafe { DefineDosDeviceW(what, self.0.as_ptr(), self.1.as_ptr()) };
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_letter_can_stand_for_another_drive_for_a_while() {
        let free = ('F'..='Y').rev().find(|l| !letters_in_use().contains(l)).unwrap();
        let there = format!(r"{free}:\Windows\System32\ntdll.dll");
        let a = alias(free, 'C').unwrap();
        assert!(std::fs::metadata(&there).is_ok());
        assert!(alias(free, 'C').is_none(), "it already does");
        drop(a);
        assert!(std::fs::metadata(&there).is_err());
    }
}
