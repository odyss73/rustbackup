//! The rustbackup service, and a command line to install and control it.

use anyhow::{bail, Context, Result};
use rustbackup_core::config::{Config, Nas, Settings};
use rustbackup_core::engine::Engine;
use rustbackup_core::proto::{JobKind, Request, Response};
use rustbackup_core::route::Route;
use rustbackup_core::{ipc, legacy, paths::Paths, platform, restore_kit};
use std::sync::Arc;

#[cfg(windows)]
mod winsvc;

const HELP: &str = "\
rustbackup-service - background backup service

  install                  register and start the service (administrator)
  uninstall                stop and remove the service (administrator)
  import-laptopbackup      take over the settings of the LaptopBackup script
  foreground               run in this window, for development

  status                   show what the service is doing (JSON)
  backup [files|image|maintenance]
  pause | resume
  snapshots                list the stored backups (JSON)
  restore SNAPSHOT FOLDER TARGET
  log [files|image|maintenance|restore]
  configure OPTIONS        passwords come from RUSTBACKUP_REPO_PASSWORD
                           and RUSTBACKUP_NAS_PASSWORD
      --repository PATH    local folder, or folder inside the NAS share
      --source PATH        repeat for each folder or drive
      --nas HOST SHARE USER
      --image              also back up Windows and the programs

  route import FILE        another way to the same NAS repository from other networks,
                           see docs/remote-route.md (administrator)
  route test | remove

  open-storage             connect this session to the storage with the saved login
                           and print where it is (JSON, administrator)
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = dispatch(&args) {
        eprintln!("Error: {e:#}");
        std::process::exit(1);
    }
}

fn kind(s: Option<&String>) -> Result<JobKind> {
    Ok(match s.map(String::as_str) {
        None | Some("files") => JobKind::Files,
        Some("image") => JobKind::Image,
        Some("maintenance") => JobKind::Maintenance,
        Some("restore") => JobKind::Restore,
        Some(o) => bail!("Unknown job: {o}"),
    })
}

fn dispatch(a: &[String]) -> Result<()> {
    match a.first().map(String::as_str) {
        #[cfg(windows)]
        Some("service") => winsvc::dispatch(),
        #[cfg(windows)]
        Some("install") => winsvc::install(),
        #[cfg(windows)]
        Some("uninstall") => winsvc::uninstall(),
        Some("import-laptopbackup") => {
            Engine::import_legacy(&Paths::system(), &legacy::dir())?;
            println!("Settings imported.");
            Ok(())
        }
        Some("foreground") => serve(Engine::new(Paths::system())?),
        Some("status") => send(Request::Status),
        Some("backup") => send(Request::BackupNow { kind: kind(a.get(1))? }),
        Some("pause") => send(Request::Pause),
        Some("resume") => send(Request::Resume),
        Some("snapshots") => send(Request::Snapshots),
        Some("log") => send(Request::Log { kind: kind(a.get(1))?, lines: 100 }),
        Some("restore") => match a {
            [_, snapshot, folder, target] => {
                send(Request::Restore { snapshot: snapshot.clone(), folder: folder.clone(), target: target.clone() })
            }
            _ => bail!("Usage: restore SNAPSHOT FOLDER TARGET"),
        },
        Some("configure") => configure(&a[1..]),
        Some("route") => route(&a[1..]),
        Some("open-storage") => open_storage(),
        _ => {
            print!("{HELP}");
            Ok(())
        }
    }
}

/// Runs the control channel and the job loop until the engine is told to stop.
fn serve(engine: Arc<Engine>) -> Result<()> {
    platform::normal_priority();
    let e = engine.clone();
    std::thread::spawn(move || {
        if let Err(err) = ipc::serve(Arc::new(move |r, _| e.handle(r))) {
            // Without its control channel the service would run blind: let Windows restart it
            eprintln!("Control channel: {err:#}");
            std::process::exit(2);
        }
    });
    engine.run();
    Ok(())
}

fn send(r: Request) -> Result<()> {
    match ipc::call(&r)? {
        Response::Ok => println!("OK"),
        Response::Status(s) => println!("{}", serde_json::to_string_pretty(&s)?),
        Response::Settings(s) => println!("{}", serde_json::to_string_pretty(&s)?),
        Response::Drives(d) => println!("{}", serde_json::to_string_pretty(&d)?),
        Response::Snapshots(s) => println!("{}", serde_json::to_string_pretty(&s)?),
        Response::Log(l) => l.iter().for_each(|l| println!("{l}")),
        Response::NeedsAdmin => bail!("Run this as administrator."),
        Response::Error(e) => bail!("{e}"),
    }
    Ok(())
}

fn route(a: &[String]) -> Result<()> {
    let a: Vec<&str> = a.iter().map(String::as_str).collect();
    match a[..] {
        ["import", file] => {
            let text = std::fs::read_to_string(file).with_context(|| format!("Reading {file}"))?;
            // Windows PowerShell 5.1 starts UTF-8 files with a mark that is not JSON
            let route: Route =
                serde_json::from_str(text.trim_start_matches('\u{feff}')).with_context(|| format!("Reading {file}"))?;
            route.validate()?;
            send(Request::SetRoute { route: Some(Box::new(route)) })?;
            println!("Loaded. Testing the connection...");
            send(Request::TestRoute)?;
            println!("{file} contains the private key. Delete it or keep it somewhere safe.");
            Ok(())
        }
        ["test"] => send(Request::TestRoute),
        ["remove"] => send(Request::SetRoute { route: None }),
        _ => bail!("Usage: route import FILE | test | remove"),
    }
}

/// For restore-usb.ps1, which writes to the share but should not handle passwords.
fn open_storage() -> Result<()> {
    let c = Config::load(&Paths::system())?.context("rustbackup is not configured yet.")?;
    if let Some(n) = &c.settings.nas {
        // The same check as before a backup: another network never receives the login
        if let Some(want) = &n.mac {
            if !platform::mac_of(&n.host).is_some_and(|got| platform::same_mac(want, &got)) {
                bail!("The NAS is not on this network.");
            }
        }
        platform::connect_share(n, &c.nas_password_plain()?)?;
    }
    let root = restore_kit::storage_root(&c.settings).context("The repository is not on a share or in a folder.")?;
    println!("{}", serde_json::json!({ "root": root, "nas": c.settings.nas }));
    Ok(())
}

fn configure(a: &[String]) -> Result<()> {
    let mut s = match ipc::call(&Request::Settings)? {
        Response::Settings(Some(s)) => *s,
        _ => Settings::default(),
    };
    let mut sources = Vec::new();
    let mut it = a.iter();
    while let Some(o) = it.next() {
        let mut next = || it.next().cloned().with_context(|| format!("{o} needs a value"));
        match o.as_str() {
            "--repository" => s.repository = next()?,
            "--source" => sources.push(next()?),
            "--nas" => {
                let (host, share, user) = (next()?, next()?, next()?);
                let mac = platform::mac_of(&host);
                s.nas = Some(Nas { host, share, user, mac });
            }
            "--image" => s.system_image = true,
            _ => bail!("Unknown option: {o}"),
        }
    }
    if !sources.is_empty() {
        s.sources = sources;
    }
    let secret = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
    send(Request::Configure {
        settings: s,
        nas_password: secret("RUSTBACKUP_NAS_PASSWORD"),
        repository_password: secret("RUSTBACKUP_REPO_PASSWORD"),
    })
}
