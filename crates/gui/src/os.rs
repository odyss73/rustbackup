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

/// The window of the calling thread, or 0.
#[cfg(windows)]
pub fn window() -> isize {
    // SAFETY: takes nothing
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow() as isize }
}

/// The shell needs COM on the thread that calls it.
#[cfg(windows)]
fn start_com() {
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    // SAFETY: the threads that call this end soon after, which also ends COM on them
    unsafe { CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
}

/// Runs this program with administrator rights, waits for it and returns its exit code.
/// `None` when it did not start, normally because the user declined.
#[cfg(windows)]
pub fn run_as_admin(args: &str, owner: isize) -> Option<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    start_com();
    let exe: Vec<u16> = std::env::current_exe().ok()?.as_os_str().encode_wide().chain([0]).collect();
    let verb: Vec<u16> = "runas\0".encode_utf16().collect();
    let args: Vec<u16> = args.encode_utf16().chain([0]).collect();
    // SAFETY: all strings end with a zero and outlive the call. The handle is closed once
    unsafe {
        let mut i: SHELLEXECUTEINFOW = std::mem::zeroed();
        i.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        i.fMask = SEE_MASK_NOCLOSEPROCESS;
        i.hwnd = owner as _;
        i.lpVerb = verb.as_ptr();
        i.lpFile = exe.as_ptr();
        i.lpParameters = args.as_ptr();
        i.nShow = SW_SHOWNORMAL;
        if ShellExecuteExW(&mut i) == 0 || i.hProcess.is_null() {
            return None;
        }
        let mut code = u32::MAX;
        WaitForSingleObject(i.hProcess, INFINITE);
        GetExitCodeProcess(i.hProcess, &mut code);
        CloseHandle(i.hProcess);
        Some(code)
    }
}

#[cfg(windows)]
pub fn show_error(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_SETFOREGROUND};
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let title: Vec<u16> = "rustbackup\0".encode_utf16().collect();
    // SAFETY: both strings end with a zero and outlive the call
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_ICONERROR | MB_SETFOREGROUND) };
}

/// Lets the user choose a JSON file. Blocks, so call it from a background thread.
#[cfg(windows)]
pub fn choose_json(title: &str, owner: isize) -> Option<std::path::PathBuf> {
    file_window(title, "JSON\0*.json\0\0", "", false, owner)
}

/// Lets the user choose where a new text file goes. Blocks like `choose_json`.
#[cfg(windows)]
pub fn choose_new_text(title: &str, name: &str, owner: isize) -> Option<std::path::PathBuf> {
    file_window(title, "TXT\0*.txt\0\0", name, true, owner)
}

#[cfg(windows)]
fn file_window(title: &str, filter: &str, name: &str, save: bool, owner: isize) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
        OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    start_com();
    let filter: Vec<u16> = filter.encode_utf16().collect();
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let extension: Vec<u16> = "txt\0".encode_utf16().collect();
    let mut file: Vec<u16> = name.encode_utf16().collect();
    file.resize(4096, 0);
    // SAFETY: all buffers outlive the call and the size matches the buffer
    let ok = unsafe {
        let mut o: OPENFILENAMEW = std::mem::zeroed();
        o.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        o.hwndOwner = owner as _;
        o.lpstrFilter = filter.as_ptr();
        o.lpstrTitle = title.as_ptr();
        o.lpstrFile = file.as_mut_ptr();
        o.nMaxFile = file.len() as u32;
        o.Flags = OFN_HIDEREADONLY | OFN_NOCHANGEDIR;
        if save {
            o.lpstrDefExt = extension.as_ptr();
            o.Flags |= OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT;
            GetSaveFileNameW(&mut o) != 0
        } else {
            o.Flags |= OFN_FILEMUSTEXIST;
            GetOpenFileNameW(&mut o) != 0
        }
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
pub fn choose_json(_: &str, _: isize) -> Option<std::path::PathBuf> {
    None
}
#[cfg(not(windows))]
pub fn choose_new_text(_: &str, _: &str, _: isize) -> Option<std::path::PathBuf> {
    None
}
#[cfg(not(windows))]
pub fn window() -> isize {
    0
}
#[cfg(not(windows))]
pub fn run_as_admin(_: &str, _: isize) -> Option<u32> {
    None
}
#[cfg(not(windows))]
pub fn show_error(_: &str) {}
