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
pub fn restart_as_admin() -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let verb: Vec<u16> = "runas\0".encode_utf16().collect();
    let null = std::ptr::null();
    // SAFETY: both strings end with a zero and outlive the call
    unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), exe.as_ptr(), null, null, SW_SHOWNORMAL) as isize > 32 }
}

#[cfg(not(windows))]
pub fn keep_display_on(_: bool) {}
#[cfg(not(windows))]
pub fn restart_as_admin() -> bool {
    false
}
