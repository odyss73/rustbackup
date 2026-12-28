//! Local transport: a named pipe on Windows, a Unix socket elsewhere.

use crate::proto::{Request, Response};
use anyhow::{Context, Result};
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::Arc;

const MAX_REQUEST: u64 = 256 * 1024;

pub type Handler = Arc<dyn Fn(Request, bool) -> Response + Send + Sync>;

pub fn call(req: &Request) -> Result<Response> {
    let mut s = imp::connect().context("The rustbackup service is not reachable")?;
    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');
    s.write_all(&line)?;
    let mut answer = String::new();
    BufReader::new(s).read_line(&mut answer)?;
    serde_json::from_str(&answer).context("Unexpected answer from the service")
}

fn answer(s: &mut (impl Read + Write), admin: impl FnOnce() -> bool, handler: &Handler) -> Result<()> {
    let mut line = String::new();
    BufReader::new((&mut *s).take(MAX_REQUEST)).read_line(&mut line)?;
    let reply = match serde_json::from_str::<Request>(&line) {
        Ok(r) => {
            let admin = admin();
            if r.needs_admin() && !admin {
                Response::NeedsAdmin
            } else {
                handler(r, admin)
            }
        }
        Err(e) => Response::Error(format!("Bad request: {e}")),
    };
    let mut out = serde_json::to_vec(&reply)?;
    out.push(b'\n');
    s.write_all(&out)?;
    s.flush()?;
    Ok(())
}

pub use imp::serve;

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;

    fn path() -> PathBuf {
        crate::paths::Paths::system().data.join("rustbackup.sock")
    }
    pub fn connect() -> std::io::Result<UnixStream> {
        UnixStream::connect(path())
    }
    pub fn serve(handler: Handler) -> Result<()> {
        let p = path();
        let _ = std::fs::remove_file(&p);
        for s in UnixListener::bind(p)?.incoming() {
            let (mut s, handler) = (s?, handler.clone());
            // The folder of the socket is private, so every client is the owner
            std::thread::spawn(move || answer(&mut s, || true, &handler));
        }
        Ok(())
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::platform::{wide, Handle, Sd};
    use std::fs::File;
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Security::{
        AllocateAndInitializeSid, CheckTokenMembership, FreeSid, RevertToSelf, PSID, SECURITY_ATTRIBUTES,
        SECURITY_NT_AUTHORITY, TOKEN_QUERY,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FlushFileBuffers, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::*;
    use windows_sys::Win32::System::Services::*;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

    const NAME: &str = r"\\.\pipe\rustbackup";
    /// Read and write, without the right to create more instances of the pipe.
    const CLIENT_ACCESS: u32 = 0x0012_019B;
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;

    /// The process behind the installed service, as the service manager reports it.
    fn service_pid() -> Option<u32> {
        // SAFETY: handles are closed on every path and the buffer matches the query
        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                return None;
            }
            let svc = OpenServiceW(scm, wide(crate::SERVICE_NAME).as_ptr(), SERVICE_QUERY_STATUS);
            let mut pid = None;
            if !svc.is_null() {
                let mut s: SERVICE_STATUS_PROCESS = std::mem::zeroed();
                let mut n = 0;
                let size = std::mem::size_of::<SERVICE_STATUS_PROCESS>() as u32;
                if QueryServiceStatusEx(svc, SC_STATUS_PROCESS_INFO, &mut s as *mut _ as *mut u8, size, &mut n) != 0 {
                    pid = (s.dwProcessId != 0).then_some(s.dwProcessId);
                }
                CloseServiceHandle(svc);
            }
            CloseServiceHandle(scm);
            pid
        }
    }

    pub fn connect() -> io::Result<File> {
        let mut o = std::fs::OpenOptions::new();
        o.read(true).write(true).access_mode(CLIENT_ACCESS).security_qos_flags(SECURITY_IDENTIFICATION);
        let mut tries = 0;
        let f = loop {
            match o.open(NAME) {
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && tries < 20 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                r => break r?,
            }
        };
        // Passwords go through this pipe: make sure the real service is at the other end
        let mut pid = 0;
        // SAFETY: open pipe handle and valid out pointer
        let ok = unsafe { GetNamedPipeServerProcessId(f.as_raw_handle() as HANDLE, &mut pid) };
        if ok == 0 || service_pid() != Some(pid) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the pipe does not belong to the service"));
        }
        Ok(f)
    }

    fn client_is_admin(pipe: HANDLE) -> bool {
        // SAFETY: the thread reverts to its own identity before returning
        unsafe {
            if ImpersonateNamedPipeClient(pipe) == 0 {
                return false;
            }
            let mut token = null_mut();
            let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) != 0;
            if RevertToSelf() == 0 {
                std::process::abort(); // never continue as somebody else
            }
            if !opened {
                return false;
            }
            let token = Handle(token);
            let mut sid: PSID = null_mut();
            let mut member = 0;
            // S-1-5-32-544, the local administrators
            if AllocateAndInitializeSid(&SECURITY_NT_AUTHORITY, 2, 32, 544, 0, 0, 0, 0, 0, 0, &mut sid) == 0 {
                return false;
            }
            let ok = CheckTokenMembership(token.0, sid, &mut member);
            FreeSid(sid);
            ok != 0 && member != 0
        }
    }

    pub fn serve(handler: Handler) -> Result<()> {
        // System and administrators: everything. People at this computer: use the pipe.
        let sd = Sd::new(&format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;{CLIENT_ACCESS:#x};;;IU)"))?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: 0,
        };
        let mut first = FILE_FLAG_FIRST_PIPE_INSTANCE;
        loop {
            // SAFETY: `sa` lives for the whole loop; ownership of the handle moves into `File`
            let file = unsafe {
                let h = CreateNamedPipeW(
                    wide(NAME).as_ptr(),
                    PIPE_ACCESS_DUPLEX | first,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    65536,
                    65536,
                    0,
                    &sa,
                );
                if h == INVALID_HANDLE_VALUE {
                    return Err(io::Error::last_os_error()).context("Creating the control pipe");
                }
                let file = File::from_raw_handle(h as _);
                if ConnectNamedPipe(h, null_mut()) == 0 && GetLastError() != ERROR_PIPE_CONNECTED {
                    continue;
                }
                file
            };
            first = 0;
            let handler = handler.clone();
            std::thread::spawn(move || {
                let mut file = file;
                let h = file.as_raw_handle() as HANDLE;
                let _ = answer(&mut file, || client_is_admin(h), &handler);
                // SAFETY: the handle belongs to `file`, which is still open
                unsafe {
                    FlushFileBuffers(h);
                    DisconnectNamedPipe(h);
                }
            });
        }
    }
}
