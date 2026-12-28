//! The few things the window asks from Windows directly.

/// Keeps the display on while `on` is true. Call from one thread only.
#[cfg(windows)]
pub fn keep_display_on(on: bool) {
    use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED};
    // SAFETY: takes flags only
    unsafe { SetThreadExecutionState(if on { ES_CONTINUOUS | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS }) };
}

/// Starts this program again with administrator rights. False when the user declines.
#[cfg(windows)]
pub fn restart_as_admin(args: &str) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let verb: Vec<u16> = "runas\0".encode_utf16().collect();
    let args: Vec<u16> = args.encode_utf16().chain([0]).collect();
    let null = std::ptr::null();
    // SAFETY: all strings end with a zero and outlive the call
    unsafe {
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), exe.as_ptr(), args.as_ptr(), null, SW_SHOWNORMAL) as isize
            > 32
    }
}

/// Lets the user choose a JSON file. Blocks, so call it from a background thread.
#[cfg(windows)]
pub fn choose_json(title: &str) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OPENFILENAMEW,
    };
    let filter: Vec<u16> = "JSON\0*.json\0\0".encode_utf16().collect();
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let mut file = vec![0u16; 4096];
    // SAFETY: all buffers outlive the call and the size matches the buffer
    let ok = unsafe {
        let mut o: OPENFILENAMEW = std::mem::zeroed();
        o.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        o.lpstrFilter = filter.as_ptr();
        o.lpstrTitle = title.as_ptr();
        o.lpstrFile = file.as_mut_ptr();
        o.nMaxFile = file.len() as u32;
        o.Flags = OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR;
        GetOpenFileNameW(&mut o) != 0
    };
    let end = file.iter().position(|c| *c == 0)?;
    ok.then(|| std::ffi::OsString::from_wide(&file[..end]).into())
}

/// Opens restore-usb.ps1 in its own administrator window. False when the user declines.
#[cfg(windows)]
pub fn restore_usb(export_drivers: bool) -> bool {
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let Some(script) = std::env::current_exe().ok().map(|p| p.with_file_name("restore-usb.ps1")) else { return false };
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let exe = wide(&format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"));
    let mode = if export_drivers { " -ExportDrivers" } else { "" };
    let args = wide(&format!("-NoProfile -ExecutionPolicy Bypass -File \"{}\" -Pause{mode}", script.display()));
    let verb = wide("runas");
    let null = std::ptr::null();
    // SAFETY: all strings end with a zero and outlive the call
    unsafe {
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), exe.as_ptr(), args.as_ptr(), null, SW_SHOWNORMAL) as isize
            > 32
    }
}

#[cfg(not(windows))]
pub fn restore_usb(_: bool) -> bool {
    false
}
#[cfg(not(windows))]
pub fn keep_display_on(_: bool) {}
#[cfg(not(windows))]
pub fn restart_as_admin(_: &str) -> bool {
    false
}
#[cfg(not(windows))]
pub fn choose_json(_: &str) -> Option<std::path::PathBuf> {
    None
}
