//! Runs from the restore USB stick, in Windows PE. It asks which computer's backup to
//! restore and onto which disk, and rebuilds a PC that starts by itself.
//!
//! Nothing is written to any disk before the user types ERASE and the disk's number.

mod os;
mod plan;
mod ui;

use anyhow::{anyhow, bail, Context, Result};
use os::Disk;
use plan::{Repository, StickConfig, Unfinished, UNFINISHED};
use rustbackup_core::config::{Nas, Protocol};
use rustbackup_core::engine::{TAG_FILES, TAG_IMAGE};
use rustbackup_core::platform::{self, ShareError};
use rustbackup_core::proto::{JobKind, Progress, Snapshot};
use rustbackup_core::remote::Remote;
use rustbackup_core::restic::Restic;
use rustbackup_core::restore_kit::Storage;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const MARK: &str = "rustbackup-usb.tag";
const CACHE: &str = "rustbackup-cache";
const LOGS: &str = "rustbackup-restore-logs";
const NOT_RESTORED: &str = "not-restored.txt";

fn main() {
    os::use_utf8();
    let here = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
    // Windows PE always runs from drive X
    let pe = std::env::var("SystemDrive").is_ok_and(|d| d.eq_ignore_ascii_case("X:"));
    println!("rustbackup {} - restore a whole PC", rustbackup_core::VERSION);
    println!("No disk is changed before you type ERASE and its number.");
    if pe {
        println!("\nStarting the network ...");
        let _ = quiet("wpeinit", &[] as &[&str]);
    }
    let app = App { here, pe };
    loop {
        let e = match app.session() {
            Ok(()) => {
                let _ = ui::ask("\nRemove the USB stick and press Enter to restart");
                if pe {
                    let _ = quiet("wpeutil", &["reboot"]);
                }
                return;
            }
            Err(e) => e,
        };
        println!("\nSTOPPED: {e:#}");
        if !e.is::<ui::Closed>() {
            match ui::ask("\nEnter = start again, C = command prompt, Q = quit") {
                Ok(a) if a.eq_ignore_ascii_case("c") => drop(Command::new("cmd.exe").status()),
                Ok(a) if a.eq_ignore_ascii_case("q") => std::process::exit(1),
                Ok(_) => {}
                Err(_) => std::process::exit(1),
            }
        } else {
            std::process::exit(1);
        }
    }
}

/// Runs a Windows tool and returns what it printed. Its text is in the language of
/// Windows, so only the exit code is judged.
fn quiet<S: AsRef<OsStr>>(exe: &str, args: &[S]) -> Result<String> {
    let o = Command::new(exe).args(args).stdin(Stdio::null()).output().with_context(|| format!("Starting {exe}"))?;
    let text = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    if !o.status.success() {
        bail!("{exe} failed ({}): {}", o.status, text.trim());
    }
    Ok(text)
}

fn root(letter: char) -> PathBuf {
    format!("{letter}:\\").into()
}

fn date(s: &Snapshot) -> String {
    s.time.format("%d/%m/%Y %H:%M").to_string()
}

struct App {
    here: PathBuf,
    pe: bool,
}

/// An opened repository with the backups in it.
struct Opened {
    restic: Restic,
    snapshots: Vec<Snapshot>,
}

impl App {
    fn session(&self) -> Result<()> {
        let unfinished = self.find_unfinished()?;
        let store = self.storage()?;
        if let Some((letter, u)) = unfinished {
            let repo = Repository { folder: u.repository.clone(), name: u.computer.clone() };
            let mut opened = self.open(&store, &repo)?;
            opened.restic.cache = root(letter).join(CACHE);
            self.files(&store, &opened.restic, &u, letter)?;
            finished(&[]);
            return Ok(());
        }

        let repo = self.pick_computer(&store)?;
        let opened = self.open(&store, &repo)?;
        let image = pick_backup("Windows and programs", &plan::tagged(&opened.snapshots, TAG_IMAGE))?;
        let Some(image) = image else {
            bail!(
                "{} has no backup of Windows and programs, so a whole PC cannot be rebuilt from it. \
                 Install Windows as usual, then rustbackup, and restore the files there.",
                repo.name
            );
        };
        let files = pick_backup("personal files", &plan::tagged(&opened.snapshots, TAG_FILES))?;
        if files.is_none() && !ui::yes("There is no backup of personal files. Continue with Windows only?", false)? {
            bail!("Cancelled. Nothing was changed.");
        }
        let needed = plan::bytes(&image) + files.as_ref().map_or(0, plan::bytes);
        let disk = self.pick_disk(plan::bytes(&image), needed)?;
        let drivers = self.pick_drivers(&store)?;

        ui::title("Check before anything is erased");
        println!("Computer : {}", repo.name);
        println!("Windows  : backup of {}", date(&image));
        println!("Files    : {}", files.as_ref().map_or("none".into(), |f| format!("backup of {}", date(f))));
        println!("Onto     : disk {}, {}, {}", disk.number, disk.model, ui::size(disk.size));
        println!("Drivers  : {}", drivers.as_ref().map_or("those in the backup", |d| d.name.as_str()));
        println!("\nEVERYTHING on this disk will be PERMANENTLY ERASED:");
        contents(disk.number);
        let word = format!("ERASE {}", disk.number);
        if ui::ask(&format!("\nType {word} to continue"))? != word {
            bail!("Cancelled. Nothing was changed.");
        }
        if !os::disks().contains(&disk) {
            bail!("The disks changed meanwhile. Nothing was erased.");
        }

        let (efi, windows) = free_letters()?;
        loop {
            match self.image(&opened.restic, &image, &disk, efi, windows) {
                Ok(()) => break,
                Err(e) => {
                    println!("\nWindows was not restored: {e:#}");
                    if !ui::yes("Try again? The disk is empty now", true)? {
                        bail!("The disk has no working Windows on it.");
                    }
                    if let Err(e) = self.storage_again(&store) {
                        println!("{e:#}");
                    }
                }
            }
        }
        self.make_bootable(efi, windows)?;
        if let Some(d) = drivers {
            add_drivers(&d, windows);
        }

        let Some(files) = files else {
            finished(&[]);
            return Ok(());
        };
        let u = Unfinished { computer: repo.name.clone(), repository: repo.folder.clone(), files: files.id.clone() };
        std::fs::write(root(windows).join(UNFINISHED), serde_json::to_vec_pretty(&u)?)?;
        let mut restic = opened.restic;
        restic.cache = root(windows).join(CACHE);
        self.files(&store, &restic, &u, windows)?;
        let other: Vec<_> = plan::letters(&files).into_iter().filter(|c| *c != 'C').collect();
        finished(&other);
        Ok(())
    }

    fn tool(&self, name: &str) -> PathBuf {
        self.here.join(if cfg!(windows) { format!("{name}.exe") } else { name.into() })
    }

    // ---------- finding the backups ----------

    fn find_unfinished(&self) -> Result<Option<(char, Unfinished)>> {
        for l in os::letters_in_use() {
            let Ok(t) = std::fs::read(root(l).join(UNFINISHED)) else { continue };
            let Ok(u) = serde_json::from_slice::<Unfinished>(&t) else { continue };
            ui::title("Unfinished restore");
            println!("Windows of \"{}\" is back on {l}:, but its files are not complete.", u.computer);
            if ui::yes("Continue from where it stopped?", true)? {
                return Ok(Some((l, u)));
            }
        }
        Ok(None)
    }

    fn stick_config(&self) -> StickConfig {
        std::fs::read_to_string(self.here.join("config.json"))
            .ok()
            .and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default()
    }

    /// The share or drive that holds the repositories of all computers.
    fn storage(&self) -> Result<Storage> {
        ui::title("Where the backups are");
        let Some(mut nas) = self.stick_config().nas else { return self.local_storage() };
        loop {
            let p = nas.protocol;
            println!("NAS: {} ({})   folder: {}   user: {}", nas.host, p.name(), nas.share, nas.user);
            if !ui::busy("Looking for the NAS", || reachable(&nas)) {
                self.load_network_drivers();
            }
            while !ui::busy("Looking for the NAS", || reachable(&nas)) {
                println!("\nThe NAS does not answer. Is the network cable connected?");
                let a = ui::ask("Enter = try again, W = Wi-Fi, A = other NAS address, D = a connected drive")?;
                match a.to_ascii_lowercase().as_str() {
                    "w" => match wifi() {
                        Ok(()) => println!("Connected to the Wi-Fi."),
                        Err(e) => println!("Wi-Fi: {e:#}"),
                    },
                    "a" => {
                        let host = ui::ask("NAS address")?;
                        if !host.is_empty() && !host.contains(['\\', '/']) {
                            nas.host = host;
                        }
                    }
                    "d" => return self.local_storage(),
                    _ => {}
                }
            }
            println!("The NAS answers.");
            if let Some(p) = self.login(&mut nas)? {
                return Ok(p);
            }
        }
    }

    /// `None` asks for the address again. Three wrong passwords in a row could make a NAS
    /// block this PC, so the user decides about each further try.
    fn login(&self, nas: &mut Nas) -> Result<Option<Storage>> {
        let mut show = false;
        loop {
            let password = ui::ask_hidden(&format!("Password of NAS user {}", nas.user), show)?;
            let tried = if nas.protocol.is_folder() {
                platform::connect_share(nas, &password).map(|()| Storage::Folder(nas.root().into()))
            } else {
                if nas.protocol == Protocol::Sftp && nas.host_key.is_none() {
                    nas.host_key = Some(rustbackup_core::remote::host_key(&nas.host, nas.port())?);
                }
                let r = Remote::new(self.tool("rclone"), nas, &password, &std::env::temp_dir())?;
                r.check().map(|()| Storage::Remote(r))
            };
            match tried {
                Ok(s) => return Ok(Some(s)),
                Err(ShareError::Login(e)) => {
                    println!("{e}");
                    println!("Many wrong passwords can make the NAS block this PC for a while.");
                    let user = ui::ask(&format!("NAS user (Enter = {})", nas.user))?;
                    if !user.is_empty() {
                        nas.user = user;
                    }
                    println!("The keyboard may use another language here than in Windows.");
                    show = ui::yes("Show the password while you type?", true)?;
                }
                Err(ShareError::Other(e)) => {
                    println!("{e}");
                    return Ok(None);
                }
            }
        }
    }

    /// After a cut connection Windows usually reconnects by itself; this only waits for it.
    fn storage_again(&self, store: &Storage) -> Result<()> {
        for _ in 0..12 {
            let answers = match store {
                Storage::Folder(p) => std::fs::read_dir(p).is_ok(),
                Storage::Remote(r) => r.check().is_ok(),
            };
            if answers {
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(5));
        }
        bail!("The storage still does not answer.")
    }

    fn local_storage(&self) -> Result<Storage> {
        let drive = |l| Storage::Folder(root(l));
        let found: Vec<_> =
            os::letters_in_use().into_iter().filter(|l| !plan::find_repositories(&drive(*l)).is_empty()).collect();
        match found[..] {
            [] => bail!("No backup was found on the connected drives."),
            [one] => {
                println!("Backups found on drive {one}:");
                Ok(drive(one))
            }
            _ => {
                for (i, l) in found.iter().enumerate() {
                    println!("  {}. drive {l}:", i + 1);
                }
                Ok(drive(found[ui::choose("Which drive holds the backups?", found.len(), None)?]))
            }
        }
    }

    fn pick_computer(&self, store: &Storage) -> Result<Repository> {
        ui::title("Which computer do you want to restore?");
        let mut list = plan::find_repositories(store);
        if list.is_empty() {
            bail!("No backups were found there.");
        }
        for (i, r) in list.iter().enumerate() {
            println!("  {}. {}", i + 1, r.name);
        }
        let n = list.len();
        Ok(list.swap_remove(ui::choose("Computer", n, (n == 1).then_some(1))?))
    }

    fn open(&self, store: &Storage, repo: &Repository) -> Result<Opened> {
        let mut show = false;
        loop {
            let password = ui::ask_hidden(&format!("\nEncryption password of {}", repo.name), show)?;
            if password.is_empty() {
                bail!("No password was given.");
            }
            let restic = Restic {
                exe: self.tool("restic"),
                repository: store.repository(&repo.folder),
                rclone: store.remote().cloned(),
                password,
                cache: std::env::temp_dir().join(CACHE),
                options: vec![],
                remote: false,
            };
            match ui::busy("Reading the list of backups", || restic.snapshots()) {
                Ok(snapshots) => return Ok(Opened { restic, snapshots }),
                Err(e) => println!("{e:#}"),
            }
            println!("The keyboard may use another language here than in Windows.");
            show = ui::yes("Show the password while you type?", true)?;
        }
    }

    // ---------- the target ----------

    fn pick_disk(&self, image: u64, needed: u64) -> Result<Disk> {
        ui::title("Which disk will be erased and rebuilt?");
        let stick = os::letters_in_use().into_iter().find(|l| root(*l).join(MARK).is_file()).and_then(os::disk_of);
        let list: Vec<_> = os::disks()
            .into_iter()
            // Without a drive letter the stick cannot be told apart, so every USB disk is left out
            .filter(|d| Some(d.number) != stick && !(self.pe && stick.is_none() && d.usb))
            .collect();
        if list.is_empty() {
            bail!("No disk was found. Its storage driver may be missing on the USB stick.");
        }
        for d in &list {
            println!("  Disk {}: {}, {}{}", d.number, d.model, ui::size(d.size), if d.usb { ", USB" } else { "" });
            contents(d.number);
        }
        loop {
            let a = ui::ask("\nNumber of the disk")?;
            let Some(d) = list.iter().find(|d| d.number.to_string() == a) else {
                println!("Type a disk number from the list.");
                continue;
            };
            // The image is stored without compression, so this is close to what it fills
            if d.size < image + (2 << 30) {
                println!("Too small: Windows and the programs alone need {}.", ui::size(image));
                continue;
            }
            if d.size < needed {
                println!(
                    "The backup holds up to {}, which includes other drives. The files may not all fit.",
                    ui::size(needed)
                );
                if !ui::yes("Use this disk anyway?", false)? {
                    continue;
                }
            }
            return Ok(d.clone());
        }
    }

    /// Drivers matter only when Windows moves to other hardware than it was saved on.
    /// Those on the stick are used where Windows cannot read the storage as a folder.
    fn pick_drivers(&self, store: &Storage) -> Result<Option<plan::DriverSet>> {
        let mut sets = match store {
            Storage::Folder(p) => plan::driver_sets(p),
            Storage::Remote(_) => vec![],
        };
        if sets.is_empty() {
            sets = os::letters_in_use()
                .into_iter()
                .filter(|l| root(*l).join(MARK).is_file())
                .flat_map(|l| plan::driver_sets(&root(l)))
                .collect();
        }
        if sets.is_empty() {
            return Ok(None);
        }
        let model = this_model();
        if let Some(i) = sets.iter().position(|s| s.model.as_deref().is_some_and(|m| plan::same_model(m, &model))) {
            return Ok(Some(sets.swap_remove(i)));
        }
        ui::title("Drivers for this PC");
        println!("This PC is: {}", if model.is_empty() { "unknown model" } else { &model });
        println!("  1. Only the drivers in the backup");
        for (i, s) in sets.iter().enumerate() {
            println!("  {}. Also those of {}", i + 2, s.name);
        }
        let i = ui::choose("Drivers", sets.len() + 1, Some(1))?;
        Ok((i > 0).then(|| sets.swap_remove(i - 1)))
    }

    // ---------- writing ----------

    fn image(&self, restic: &Restic, image: &Snapshot, disk: &Disk, efi: char, windows: char) -> Result<()> {
        let script = std::env::temp_dir().join("rustbackup-disk.txt");
        std::fs::write(&script, plan::partition_script(disk.number, efi, windows))?;
        ui::busy(&format!("\nPreparing disk {}", disk.number), || {
            quiet("diskpart", &[OsStr::new("/s"), script.as_os_str()])
        })?;
        let _ = std::fs::remove_file(&script);
        if os::disk_of(windows) != Some(disk.number) {
            bail!("Drive {windows}: did not appear on disk {}.", disk.number);
        }

        println!("Restoring Windows and programs ...");
        let logs = root(windows).join(LOGS);
        std::fs::create_dir_all(&logs)?;
        let log = |n: &str| std::fs::File::create(logs.join(n));
        let mut dump = restic.command();
        // A stream needs no local space for the image itself
        dump.args(["dump", "--no-lock", "--no-cache", "--quiet", "--", &image.id, "/system.wim"]);
        let mut source = dump.stdout(Stdio::piped()).stderr(log("restic.log")?).spawn().context("Starting restic")?;
        let apply = Command::new(self.here.join("wimlib").join("wimlib-imagex.exe"))
            .args(["apply", "-", "1"])
            .arg(root(windows))
            .stdin(Stdio::piped())
            .stdout(log("wimlib.log")?)
            .stderr(log("wimlib-errors.log")?)
            .spawn();
        let mut apply = match apply {
            Ok(a) => a,
            Err(e) => {
                let _ = source.kill();
                let _ = source.wait();
                return Err(e).context("Starting wimlib");
            }
        };
        let (total, moved, all) = (plan::bytes(image), AtomicU64::new(0), AtomicBool::new(false));
        let line = |t: Duration| describe_image(moved.load(Ordering::Relaxed), total, all.load(Ordering::Relaxed), t);
        let (copied, a, b) = ui::watch(line, || {
            let copied = copy(source.stdout.take().unwrap(), apply.stdin.take().unwrap(), &moved);
            if copied.is_err() {
                let _ = source.kill();
            }
            all.store(true, Ordering::Relaxed);
            (copied, apply.wait(), source.wait())
        });
        let (a, b) = (a?, b?);
        // wimlib checks every file against its checksum. It ends as soon as it has them all and
        // leaves the index behind them unread: a pipe that it closed is then not an error
        if a.success() {
            return Ok(());
        }
        let tail = |n: &str| {
            let t = std::fs::read_to_string(logs.join(n)).unwrap_or_default();
            t.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no details").to_string()
        };
        if !b.success() && copied.is_ok() {
            bail!("Reading the backup: {}", tail("restic.log"));
        }
        let said = tail("wimlib-errors.log");
        match copied {
            Err(e) if format!("{e}") == READING => Err(e),
            _ => bail!("Writing Windows: {said} ({a})"),
        }
    }

    fn make_bootable(&self, efi: char, windows: char) -> Result<()> {
        ui::busy("Making the disk start by itself", || self.boot_files(efi, windows))
    }

    fn boot_files(&self, efi: char, windows: char) -> Result<()> {
        let win = root(windows).join("Windows");
        let target = format!("{efi}:");
        let args = [win.as_os_str(), "/s".as_ref(), target.as_ref(), "/f".as_ref(), "UEFI".as_ref()];
        // The tool of the restored Windows knows its own boot files best
        let own = win.join(r"System32\bcdboot.exe").to_string_lossy().into_owned();
        quiet(&own, &args).or_else(|_| quiet("bcdboot", &args))?;

        const HIVE: &str = r"HKLM\RUSTBACKUP_SYSTEM";
        let file = win.join(r"System32\config\SYSTEM");
        quiet("reg", &["load".as_ref(), HIVE.as_ref(), file.as_os_str()])?;
        let r = fix_registry(HIVE, windows);
        // An open handle can delay this for a moment
        for i in 0.. {
            match quiet("reg", &["unload", HIVE]) {
                Ok(_) => break,
                Err(e) if i == 10 => return Err(e),
                Err(_) => std::thread::sleep(Duration::from_secs(1)),
            }
        }
        r
    }

    fn files(&self, store: &Storage, restic: &Restic, u: &Unfinished, windows: char) -> Result<()> {
        let target = root(windows);
        let args = plan::files_args(&u.files, &target);
        let logs = target.join(LOGS);
        // Links in the files point to C:, and here that is no drive or the USB stick. restic could
        // not tell a link to a folder from one to a file then, and would make the wrong kind
        let mut restic = restic.clone();
        let mut letters = Vec::new();
        if self.pe {
            // The backups themselves can be on the drive that has the letter now
            if restic.repository.get(..2).is_some_and(|d| d.eq_ignore_ascii_case("C:")) && windows != 'C' {
                let used = os::letters_in_use();
                if let Some(l) = ('F'..='W').rev().find(|l| !used.contains(l)) {
                    if let Some(a) = os::alias(l, 'C') {
                        letters.push(a);
                        restic.repository.replace_range(..1, &l.to_string());
                    }
                }
            }
            letters.extend(os::alias('C', windows));
        }
        loop {
            let _ = std::fs::remove_file(logs.join(NOT_RESTORED));
            println!("\nRestoring the files. After an interruption, start from the USB stick again to continue.");
            let start = Instant::now();
            let mut last = start - Duration::from_secs(1);
            let r = restic.run(JobKind::Restore, &args, &logs, &AtomicBool::new(false), &AtomicBool::new(false), |p| {
                if last.elapsed() >= Duration::from_millis(900) {
                    last = Instant::now();
                    ui::progress(&describe(p, start.elapsed()));
                }
            });
            println!();
            match r {
                Ok(o) if o.code == 0 => break,
                Ok(o) => {
                    let (details, missing): (Vec<_>, Vec<_>) = o.messages.iter().partition(|e| plan::only_details(e));
                    if missing.is_empty() && !details.is_empty() && details.len() as u64 == o.errors {
                        println!("All files are back. A date or a permission could not be set on {}:", details.len());
                        list_errors(&logs, &details);
                        break;
                    }
                    if missing.is_empty() {
                        println!("{}", o.last_error.unwrap_or_else(|| format!("restic ended with code {}.", o.code)));
                    } else {
                        println!("These {} were not restored:", missing.len());
                        list_errors(&logs, &missing);
                    }
                }
                Err(e) => println!("{e:#}"),
            }
            println!("Trying again keeps what is already back and fetches only the rest.");
            match ui::ask("Enter = try again, F = finish without the missing files")?.to_ascii_lowercase().as_str() {
                "f" => break,
                _ => {
                    if let Err(e) = self.storage_again(store) {
                        println!("{e:#}");
                    }
                }
            }
        }
        std::fs::remove_file(target.join(UNFINISHED)).context("Removing the mark of an unfinished restore")?;
        let _ = std::fs::remove_dir_all(target.join(CACHE));
        Ok(())
    }

    /// The boot image has the drivers known when the stick was made. The folder on the
    /// stick can hold newer ones.
    fn load_network_drivers(&self) {
        if !self.pe {
            return;
        }
        let Some(stick) = os::letters_in_use().into_iter().find(|l| root(*l).join(MARK).is_file()) else { return };
        println!("Loading network drivers from the USB stick ...");
        for set in plan::driver_sets(&root(stick)) {
            for inf in network_infs(&set.dir) {
                // Fails for every driver of other hardware
                let _ = quiet("drvload", &[inf.as_os_str()]);
            }
        }
        let _ = quiet("ipconfig", &["/renew"]);
    }
}

fn network_infs(dir: &Path) -> Vec<PathBuf> {
    let Ok(d) = std::fs::read_dir(dir) else { return vec![] };
    let mut out = Vec::new();
    for p in d.flatten().map(|e| e.path()) {
        if p.is_dir() {
            out.extend(network_infs(&p));
        } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("inf")) {
            // Many are UTF-16: without the zero bytes both kinds read the same
            let t: Vec<u8> = std::fs::read(&p).unwrap_or_default().into_iter().filter(|b| *b != 0).collect();
            let net = String::from_utf8_lossy(&t).lines().any(|l| {
                let l: String = l.split(';').next().unwrap_or("").split_whitespace().collect();
                l.replace('"', "").eq_ignore_ascii_case("class=net")
            });
            if net {
                out.push(p);
            }
        }
    }
    out
}

fn reachable(nas: &Nas) -> bool {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let ok = (nas.host.as_str(), nas.port())
            .to_socket_addrs()
            .is_ok_and(|mut a| a.any(|a| TcpStream::connect_timeout(&a, Duration::from_secs(3)).is_ok()));
        if ok || Instant::now() > until {
            return ok;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn wifi() -> Result<()> {
    let _ = quiet("net", &["start", "wlansvc"]);
    match quiet("netsh", &["wlan", "show", "networks"]) {
        Ok(t) => {
            // "SSID 1 : name" in every language of Windows
            let names = t.lines().filter(|l| l.trim_start().starts_with("SSID")).filter_map(|l| l.split_once(':'));
            names.map(|(_, n)| n.trim()).filter(|n| !n.is_empty()).for_each(|n| println!("  {n}"));
        }
        Err(e) => bail!("No Wi-Fi adapter can be used here, so connect a cable. {e:#}"),
    }
    let name = ui::ask("Name of the Wi-Fi network")?;
    if name.is_empty() {
        bail!("Cancelled.");
    }
    let password = ui::ask_hidden("Wi-Fi password", ui::yes("Show the password while you type?", true)?)?;
    let file = std::env::temp_dir().join("rustbackup-wifi.xml");
    for authentication in ["WPA2PSK", "WPA3SAE"] {
        std::fs::write(&file, plan::wifi_profile(&name, &password, authentication))?;
        let added = quiet("netsh", &["wlan", "add", "profile", &format!("filename={}", file.display())]);
        let _ = std::fs::remove_file(&file);
        if added.is_err() || quiet("netsh", &["wlan", "connect", "name=rustbackup"]).is_err() {
            continue;
        }
        for _ in 0..20 {
            std::thread::sleep(Duration::from_secs(1));
            // A connected adapter reports the network it has joined
            let t = quiet("netsh", &["wlan", "show", "interfaces"]).unwrap_or_default();
            if t.lines().any(|l| l.contains("BSSID")) {
                return Ok(());
            }
        }
    }
    bail!("Could not join {name}. Check the password.")
}

fn pick_backup(what: &str, list: &[Snapshot]) -> Result<Option<Snapshot>> {
    if list.is_empty() {
        return Ok(None);
    }
    ui::title(&format!("Backups of {what}"));
    let shown = &list[..list.len().min(15)];
    for (i, s) in shown.iter().enumerate() {
        let newest = if i == 0 { "  (newest)" } else { "" };
        println!("  {:>2}. {}  {}  {}{newest}", i + 1, date(s), ui::size(plan::bytes(s)), s.hostname);
    }
    Ok(Some(shown[ui::choose("Backup", shown.len(), Some(1))?].clone()))
}

/// Shows what is on a disk, so that the right one can be recognised.
fn contents(disk: u32) {
    let on: Vec<_> = platform::drives(&[])
        .into_iter()
        .filter(|d| d.root.chars().next().and_then(os::disk_of) == Some(disk))
        .collect();
    if on.is_empty() {
        println!("      no drive that can be read here");
    }
    for d in on {
        if d.file_system.is_empty() {
            println!("      {}  cannot be read here (locked or not a Windows format)", d.root);
        } else {
            let used = ui::size(d.total.saturating_sub(d.free));
            println!("      {}  \"{}\", {used} used of {}", d.root, d.label, ui::size(d.total));
        }
    }
}

fn free_letters() -> Result<(char, char)> {
    let used = os::letters_in_use();
    let mut free = ('F'..='W').rev().filter(|c| !used.contains(c));
    free.next().zip(free.next()).map(|(w, e)| (e, w)).context("There are not enough free drive letters.")
}

/// The first few on the screen, and all of them in a file on the restored drive.
fn list_errors(logs: &Path, errors: &[&String]) {
    const SHOWN: usize = 12;
    for e in errors.iter().take(SHOWN) {
        println!("  {}", e.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    if errors.len() > SHOWN {
        println!("  and {} more", errors.len() - SHOWN);
    }
    let text: String = errors.iter().map(|e| format!("{e}\r\n")).collect();
    if std::fs::write(logs.join(NOT_RESTORED), text).is_ok() {
        println!("The whole list will be in C:\\{LOGS}\\{NOT_RESTORED} of the restored Windows.");
    }
}

const READING: &str = "Reading the backup";

fn copy(mut from: impl Read, mut to: impl Write, moved: &AtomicU64) -> Result<()> {
    let mut buf = vec![0; 1 << 20];
    loop {
        let n = from.read(&mut buf).context(READING)?;
        if n == 0 {
            return to.flush().context("Writing Windows");
        }
        to.write_all(&buf[..n]).context("Writing Windows")?;
        moved.fetch_add(n as u64, Ordering::Relaxed);
    }
}

fn describe_image(moved: u64, total: u64, all: bool, time: Duration) -> String {
    let time_text = ui::clock(time);
    if all {
        return format!("  100%  finishing the files, this can take minutes  {time_text}");
    }
    if moved == 0 {
        return format!("  waiting for the first data  {time_text}");
    }
    let part = if total > 0 { format!("{:.1}%  ", 100.0 * moved as f64 / total as f64) } else { String::new() };
    let speed = moved as f64 / time.as_secs_f64().max(1.0) / 1e6;
    format!("  {part}{} of {}  {speed:.0} MB/s  {time_text}", ui::size(moved), ui::size(total))
}

fn describe(p: &Progress, time: Duration) -> String {
    if p.bytes_total == 0 {
        return format!("  reading the backup  {}", ui::clock(time));
    }
    let left = p.eta_seconds.map_or(String::new(), |s| format!("  {}:{:02} h left", s / 3600, s % 3600 / 60));
    format!(
        "  {:.1}%  {} of {}  {:.0} MB/s{left}  {} errors  {}",
        p.percent.unwrap_or(0.0),
        ui::size(p.bytes_done),
        ui::size(p.bytes_total),
        p.bytes_per_second / 1e6,
        p.errors,
        ui::clock(time)
    )
}

fn this_model() -> String {
    // "    SystemProductName    REG_SZ    name"
    quiet("reg", &["query", r"HKLM\HARDWARE\DESCRIPTION\System\BIOS", "/v", "SystemProductName"])
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.split_once("REG_SZ").map(|(_, v)| v.trim().to_string())))
        .unwrap_or_default()
}

fn fix_registry(hive: &str, windows: char) -> Result<()> {
    // The old disk may still own the letter C there
    let key = format!(r"{hive}\MountedDevices");
    let _ = quiet("reg", &["delete", &key, "/va", "/f"]);
    let value = plan::mounted_device(&os::partition_id(windows)?);
    quiet("reg", &["add", &key, "/v", r"\DosDevices\C:", "/t", "REG_BINARY", "/d", &value, "/f"])?;

    // Windows switches off storage drivers that the old PC did not need to start
    let set = quiet("reg", &["query", &format!(r"{hive}\Select"), "/v", "Default"])?
        .split_whitespace()
        .last()
        .and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok())
        .ok_or_else(|| anyhow!("The registry of the restored Windows is not readable."))?;
    for driver in ["storahci", "stornvme", "iaStorVD", "iaStorAC", "iaStorAVC"] {
        let key = format!(r"{hive}\ControlSet{set:03}\Services\{driver}");
        if quiet("reg", &["query", &key]).is_ok() {
            quiet("reg", &["add", &key, "/v", "Start", "/t", "REG_DWORD", "/d", "0", "/f"])?;
            let _ = quiet("reg", &["delete", &format!(r"{key}\StartOverride"), "/f"]);
        }
    }
    Ok(())
}

fn add_drivers(d: &plan::DriverSet, windows: char) {
    let image = format!("/Image:{windows}:\\");
    let folder = format!("/Driver:{}", d.dir.display());
    let scratch = root(windows).join("rustbackup-scratch");
    let _ = std::fs::create_dir_all(&scratch);
    let temp = format!("/ScratchDir:{}", scratch.display());
    let add = || quiet("dism", &[&image, "/Add-Driver", &folder, "/Recurse", &temp]);
    if let Err(e) = ui::busy(&format!("Adding the drivers of {} (can take minutes)", d.name), add) {
        let text = format!("{e:#}");
        let _ = std::fs::write(root(windows).join(LOGS).join("drivers.log"), &text);
        println!("Some drivers were not added. Windows can usually still start and find them itself.");
    }
    let _ = std::fs::remove_dir_all(&scratch);
}

fn finished(other: &[char]) {
    ui::title("The restore is complete");
    for l in other {
        println!("Drive {l}: is also in the backup. Restore it from rustbackup once Windows runs.");
    }
    println!("After the restart, open rustbackup and enter its settings and passwords again.");
}
