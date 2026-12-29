use super::{base64, unbase64, GroupIo, ShareError};
use crate::config::{Nas, Protocol};
use crate::proto::Drive;
use anyhow::{bail, Context, Result};
use std::ffi::c_void;
use std::io;
use std::mem::{size_of, zeroed};
use std::net::{IpAddr, ToSocketAddrs};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessIoPriority};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::NetworkManagement::IpHelper::SendARP;
use windows_sys::Win32::NetworkManagement::WNet::{
    WNetAddConnection2W, WNetCancelConnection2W, CONNECT_TEMPORARY, NETRESOURCEW, RESOURCETYPE_DISK,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows_sys::Win32::Security::{
    GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
use windows_sys::Win32::System::Threading::*;

#[link(name = "ntdll")]
extern "system" {
    fn NtSuspendProcess(process: HANDLE) -> i32;
    fn NtResumeProcess(process: HANDLE) -> i32;
}

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub(crate) struct Handle(pub HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value and closed once
        unsafe { CloseHandle(self.0) };
    }
}
// SAFETY: kernel handles can be used from any thread
unsafe impl Send for Handle {}

// ---------- secrets ----------

fn dpapi(data: &[u8], encrypt: bool) -> io::Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    let flags = CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN;
    // SAFETY: the blobs outlive the calls; the output is copied and then freed with LocalFree
    unsafe {
        let ok = if encrypt {
            CryptProtectData(&input, null(), null(), null(), null(), flags, &mut out)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        LocalFree(out.pbData as _);
        Ok(v)
    }
}

/// Machine scope: any account on this PC could decrypt the text, so what protects it
/// is the access list of the folder it is stored in.
pub fn protect(plain: &str) -> Result<String> {
    Ok(base64(&dpapi(plain.as_bytes(), true)?))
}
pub fn unprotect(stored: &str) -> Result<String> {
    Ok(String::from_utf8(dpapi(&unbase64(stored).context("Not base64")?, false)?)?)
}

pub(crate) struct Sd(pub PSECURITY_DESCRIPTOR);
impl Sd {
    pub fn new(sddl: &str) -> io::Result<Self> {
        let mut sd = null_mut();
        // SAFETY: valid string and out pointer; freed in Drop
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(sddl).as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(sd))
    }
}
impl Drop for Sd {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW
        unsafe { LocalFree(self.0 as _) };
    }
}

/// Creates a folder that only SYSTEM and administrators can open.
pub fn create_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let sd = Sd::new("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")?;
    let (mut present, mut defaulted, mut acl) = (0, 0, null_mut::<ACL>());
    let mut name = wide(&dir.to_string_lossy());
    // SAFETY: `acl` points into `sd`, which lives until the end of the function
    unsafe {
        if GetSecurityDescriptorDacl(sd.0, &mut present, &mut acl, &mut defaulted) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let info = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
        let rc = SetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT, info, null_mut(), null_mut(), acl, null());
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32))
                .with_context(|| format!("Protecting {}", dir.display()));
        }
    }
    Ok(())
}

// ---------- processes ----------

// Missing from windows-sys, although the documentation of ntdll describes it
#[link(name = "ntdll")]
extern "system" {
    fn NtSetInformationProcess(process: HANDLE, class: i32, info: *const c_void, len: u32) -> NTSTATUS;
}

const IO_PRIORITY_NORMAL: u32 = 2;

fn set_io_priority(process: HANDLE) {
    let v = IO_PRIORITY_NORMAL;
    // SAFETY: the class takes a u32
    unsafe { NtSetInformationProcess(process, ProcessIoPriority, &v as *const u32 as *const c_void, 4) };
}

pub fn prepare(c: &mut Command) {
    c.creation_flags(CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS);
}

/// Low disk priority makes Windows starve the backup whenever anything else reads
/// the same disk, so the service asks for the normal level.
pub fn normal_priority() {
    // SAFETY: pseudo handle of this process
    unsafe {
        SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS);
        set_io_priority(GetCurrentProcess());
    }
}

/// A job object: closing it ends restic and everything it started, even if the
/// service itself is killed.
pub struct Group(Handle);

impl Group {
    pub fn new(child: &Child) -> Result<Self> {
        // SAFETY: all pointers refer to live locals of the documented types
        unsafe {
            let job = CreateJobObjectW(null(), null());
            if job.is_null() {
                return Err(io::Error::last_os_error().into());
            }
            let job = Handle(job);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
            let process = child.as_raw_handle() as HANDLE;
            if SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, &info as *const _ as _, size) == 0
                || AssignProcessToJobObject(job.0, process) == 0
            {
                return Err(io::Error::last_os_error().into());
            }
            set_io_priority(process);
            Ok(Self(job))
        }
    }

    pub fn io(&self) -> Option<GroupIo> {
        // SAFETY: the buffer matches the requested information class
        unsafe {
            let mut i: JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION = zeroed();
            let size = size_of::<JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION>() as u32;
            let class = JobObjectBasicAndIoAccountingInformation;
            (QueryInformationJobObject(self.0 .0, class, &mut i as *mut _ as _, size, null_mut()) != 0)
                .then_some(GroupIo { read: i.IoInfo.ReadTransferCount, written: i.IoInfo.WriteTransferCount })
        }
    }

    pub fn disk_priority(&self, child: &Child) -> Option<u32> {
        let mut v = 0u32;
        // SAFETY: the class returns a u32
        let rc = unsafe {
            NtQueryInformationProcess(
                child.as_raw_handle() as HANDLE,
                ProcessIoPriority,
                &mut v as *mut u32 as *mut c_void,
                4,
                null_mut(),
            )
        };
        (rc >= 0).then_some(v)
    }

    fn each_process(&self, f: unsafe extern "system" fn(HANDLE) -> i32) -> bool {
        #[repr(C)]
        struct Ids {
            assigned: u32,
            listed: u32,
            ids: [usize; 64],
        }
        // SAFETY: the buffer has the documented layout, and each handle is closed once
        unsafe {
            let mut l: Ids = zeroed();
            let size = size_of::<Ids>() as u32;
            let class = JobObjectBasicProcessIdList;
            if QueryInformationJobObject(self.0 .0, class, &mut l as *mut _ as _, size, null_mut()) == 0 {
                return false;
            }
            let mut all = l.listed > 0;
            for id in &l.ids[..(l.listed as usize).min(l.ids.len())] {
                let h = OpenProcess(PROCESS_SUSPEND_RESUME, 0, *id as u32);
                if h.is_null() {
                    all = false;
                    continue;
                }
                let h = Handle(h);
                all &= f(h.0) >= 0;
            }
            all
        }
    }

    /// Freezes all processes of the group where they are.
    pub fn suspend(&self) -> bool {
        let ok = self.each_process(NtSuspendProcess);
        if !ok {
            self.resume();
        }
        ok
    }
    pub fn resume(&self) {
        self.each_process(NtResumeProcess);
    }

    pub fn kill(&self, _: &mut Child) {
        // SAFETY: owned job handle
        unsafe { TerminateJobObject(self.0 .0, 1) };
    }
}

/// See `smbios_uuid`.
pub fn machine_id() -> Option<String> {
    use windows_sys::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};
    // SAFETY: the first call asks for the size, the second one fills a buffer of that size
    let data = unsafe {
        let n = GetSystemFirmwareTable(RSMB, 0, null_mut(), 0);
        let mut v = vec![0u8; n as usize];
        let got = GetSystemFirmwareTable(RSMB, 0, v.as_mut_ptr() as _, n);
        v.truncate(if got <= n { got as usize } else { 0 });
        v
    };
    // A header of 8 bytes comes first
    super::smbios_uuid(data.get(8..)?)
}

/// Keeps Windows from sleeping while it exists.
pub struct KeepAwake(Handle);
impl KeepAwake {
    pub fn new() -> Option<Self> {
        let mut text = wide("rustbackup is backing up");
        // SAFETY: the context and its string outlive the call, which copies them
        unsafe {
            let mut ctx: REASON_CONTEXT = zeroed();
            ctx.Version = POWER_REQUEST_CONTEXT_VERSION;
            ctx.Flags = POWER_REQUEST_CONTEXT_SIMPLE_STRING;
            ctx.Reason.SimpleReasonString = text.as_mut_ptr();
            let h = PowerCreateRequest(&ctx);
            if h.is_null() || h == INVALID_HANDLE_VALUE {
                return None;
            }
            let h = Handle(h);
            PowerSetRequest(h.0, PowerRequestSystemRequired);
            PowerSetRequest(h.0, PowerRequestExecutionRequired);
            Some(Self(h))
        }
    }
}
impl Drop for KeepAwake {
    fn drop(&mut self) {
        // SAFETY: the request is still open here
        unsafe {
            PowerClearRequest(self.0 .0, PowerRequestExecutionRequired);
            PowerClearRequest(self.0 .0, PowerRequestSystemRequired);
        }
    }
}

/// A named mutex shared with other programs. Must be dropped on the thread that locked it.
pub struct SystemMutex(Handle, std::marker::PhantomData<*const ()>);
impl SystemMutex {
    pub fn try_lock(name: &str) -> Result<Option<Self>> {
        // SAFETY: valid name; the handle is owned by the returned value
        unsafe {
            let h = CreateMutexW(null(), 0, wide(name).as_ptr());
            if h.is_null() {
                return Err(io::Error::last_os_error()).with_context(|| format!("Opening {name}"));
            }
            let h = Handle(h);
            match WaitForSingleObject(h.0, 0) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Some(Self(h, std::marker::PhantomData))),
                WAIT_TIMEOUT => Ok(None),
                _ => Err(io::Error::last_os_error().into()),
            }
        }
    }
}
impl Drop for SystemMutex {
    fn drop(&mut self) {
        // SAFETY: locked by this thread, which the !Send marker guarantees
        unsafe { ReleaseMutex(self.0 .0) };
    }
}

// ---------- network ----------

/// Hardware address of a host on the local network.
pub fn mac_of(host: &str) -> Option<String> {
    let ip = (host, 445).to_socket_addrs().ok()?.find_map(|a| match a.ip() {
        IpAddr::V4(v) => Some(v),
        IpAddr::V6(_) => None,
    })?;
    let (mut mac, mut len) = ([0u8; 8], 6u32);
    // SAFETY: the buffer holds the 8 bytes the function may write
    let rc = unsafe { SendARP(u32::from_ne_bytes(ip.octets()), 0, mac.as_mut_ptr() as *mut c_void, &mut len) };
    (rc == 0 && len == 6).then(|| mac[..6].iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join("-"))
}

/// Windows allows one user for each server, so the old login has to go before another one is used.
pub fn disconnect_share(nas: &Nas) {
    // SAFETY: valid string
    unsafe { WNetCancelConnection2W(wide(&nas.root()).as_ptr(), 0, 1) };
}

pub fn connect_share(nas: &Nas, password: &str) -> Result<(), ShareError> {
    let root = wide(&nas.root());
    // Naming the server makes Windows treat the user as an account of the NAS
    let user = wide(&if nas.user.contains('\\') { nas.user.clone() } else { format!(r"{}\{}", nas.host, nas.user) });
    let password = wide(password);
    let nfs = nas.protocol == Protocol::Nfs;
    // Named, because a Windows share of the same name may exist too
    let provider = wide("NFS Network");
    let connect = || {
        // SAFETY: the strings outlive the call and unused members are null
        unsafe {
            let mut r: NETRESOURCEW = zeroed();
            r.dwType = RESOURCETYPE_DISK;
            r.lpRemoteName = root.as_ptr() as *mut u16;
            if nfs {
                r.lpProvider = provider.as_ptr() as *mut u16;
                return WNetAddConnection2W(&r, null(), null(), CONNECT_TEMPORARY);
            }
            WNetAddConnection2W(&r, password.as_ptr(), user.as_ptr(), CONNECT_TEMPORARY)
        }
    };
    let mut rc = connect();
    for _ in 0..5 {
        if rc != ERROR_SESSION_CREDENTIAL_CONFLICT {
            break;
        }
        disconnect_share(nas);
        // Windows may keep the old session for a moment
        std::thread::sleep(std::time::Duration::from_secs(1));
        rc = connect();
    }
    if rc == 0 {
        return Ok(());
    }
    let text = format!("{}: {}", nas.root(), io::Error::from_raw_os_error(rc as i32));
    Err(match rc {
        ERROR_INVALID_PASSWORD
        | ERROR_LOGON_FAILURE
        | ERROR_ACCOUNT_RESTRICTION
        | ERROR_PASSWORD_EXPIRED
        | ERROR_ACCOUNT_DISABLED
        | ERROR_PASSWORD_MUST_CHANGE
        | ERROR_ACCOUNT_LOCKED_OUT => ShareError::Login(text),
        _ => ShareError::Other(text),
    })
}

/// Turns on the NFS client of Windows, which is a part that is off at first.
pub fn enable_nfs() -> Result<()> {
    let system =
        std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), std::path::PathBuf::from).join("System32");
    if system.join("nfsclnt.exe").is_file() {
        return Ok(());
    }
    let mut c = Command::new(system.join("dism.exe"));
    c.args(["/online", "/enable-feature", "/all", "/norestart", "/quiet"]);
    // Its parent, which /all adds, has another name on Windows Server
    c.arg("/featurename:ClientForNFS-Infrastructure");
    prepare(&mut c);
    let code = c.output().context("Starting dism")?.status.code();
    if code == Some(3010) {
        bail!("Windows turned on its NFS client and needs a restart. Restart the PC and save again.");
    }
    if code != Some(0) || !system.join("nfsclnt.exe").is_file() {
        bail!(
            "Windows could not turn on its NFS client (dism: {}). Windows Home does not have it: choose SFTP or a Windows share.",
            code.unwrap_or(-1)
        );
    }
    Ok(())
}

// ---------- machine ----------

/// Free and total bytes.
pub fn space(path: &str) -> Option<(u64, u64)> {
    let p = wide(&format!("{}\\", path.trim_end_matches('\\')));
    let (mut free, mut total) = (0, 0);
    // SAFETY: valid string and out pointers
    (unsafe { GetDiskFreeSpaceExW(p.as_ptr(), &mut free, &mut total, null_mut()) } != 0).then_some((free, total))
}

pub fn on_ac_power() -> Option<bool> {
    // SAFETY: plain out struct
    unsafe {
        let mut s: SYSTEM_POWER_STATUS = zeroed();
        (GetSystemPowerStatus(&mut s) != 0 && s.ACLineStatus <= 1).then_some(s.ACLineStatus == 1)
    }
}

pub fn drives(sources: &[String]) -> Vec<Drive> {
    const FIXED: u32 = 3;
    const REMOVABLE: u32 = 2;
    // SAFETY: no arguments
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in (0..26).filter(|i| mask & (1 << i) != 0) {
        let root = format!("{}:\\", (b'A' + i as u8) as char);
        let w = wide(&root);
        // SAFETY: valid string
        if !matches!(unsafe { GetDriveTypeW(w.as_ptr()) }, FIXED | REMOVABLE) {
            continue;
        }
        let (mut label, mut fs) = ([0u16; 261], [0u16; 261]);
        // SAFETY: buffers and their lengths match
        let ok = unsafe {
            GetVolumeInformationW(
                w.as_ptr(),
                label.as_mut_ptr(),
                261,
                null_mut(),
                null_mut(),
                null_mut(),
                fs.as_mut_ptr(),
                261,
            )
        } != 0;
        let text = |b: &[u16]| String::from_utf16_lossy(b.split(|c| *c == 0).next().unwrap_or(&[]));
        let (free, total) = space(&root).unwrap_or_default();
        let included = sources.iter().any(|s| s.eq_ignore_ascii_case(&root));
        out.push(Drive {
            label: if ok { text(&label) } else { String::new() },
            file_system: if ok { text(&fs) } else { String::new() },
            root,
            total,
            free,
            included,
            backed_up: false,
        });
    }
    out
}

pub fn check(ok: i32, what: &str) -> Result<()> {
    if ok == 0 {
        bail!("{what}: {}", io::Error::last_os_error());
    }
    Ok(())
}
