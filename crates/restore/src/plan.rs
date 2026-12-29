//! Decisions that need no hardware, kept apart so that they can be tested anywhere.

use rustbackup_core::config::Nas;
use rustbackup_core::proto::Snapshot;
#[cfg(test)]
use rustbackup_core::restore_kit::COMPUTERS;
use rustbackup_core::restore_kit::{Computer, Storage, DRIVERS, KIT};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Lies next to this program on the stick. It never contains a password.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StickConfig {
    pub nas: Option<Nas>,
}

/// Lies on the restored drive until all files are back, so that an interrupted
/// restore can go on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Unfinished {
    pub computer: String,
    /// Folder of the repository, relative to the storage it was found in.
    pub repository: String,
    pub files: String,
}
pub const UNFINISHED: &str = "rustbackup-unfinished.json";

#[derive(Clone, Debug, PartialEq)]
pub struct Repository {
    /// Relative to the storage.
    pub folder: String,
    pub name: String,
}

fn is_repository(inside: &[(String, bool)]) -> bool {
    let has = |name: &str, folder| inside.iter().any(|(n, d)| n == name && *d == folder);
    has("config", false) && ["data", "keys", "snapshots"].iter().all(|d| has(d, true))
}

fn folders(p: &Path) -> Vec<PathBuf> {
    let Ok(dir) = std::fs::read_dir(p) else { return vec![] };
    let mut v: Vec<_> = dir.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect();
    v.sort();
    v
}

fn json<T: serde::de::DeserializeOwned>(p: &Path) -> Option<T> {
    let t = std::fs::read_to_string(p).ok()?;
    serde_json::from_str(t.trim_start_matches('\u{feff}')).ok()
}

/// Every repository in the first two levels of folders, one per computer. The name comes
/// from the note that the service of that computer leaves, or else from the folder.
pub fn find_repositories(at: &Storage) -> Vec<Repository> {
    // What cannot be read is not a repository
    let inside = |dir: &str| at.list(dir).unwrap_or_default();
    let folders = |list: Vec<(String, bool)>| list.into_iter().filter(|(n, d)| *d && n != KIT).map(|(n, _)| n);
    let mut found = Vec::new();
    for a in folders(inside("")) {
        let list = inside(&a);
        if is_repository(&list) {
            found.push(a);
        } else {
            found.extend(folders(list).map(|b| format!("{a}/{b}")).filter(|b| is_repository(&inside(b))));
        }
    }
    let notes = at.computers().unwrap_or_default();
    let key = |s: &str| s.replace('\\', "/").trim_matches('/').to_lowercase();
    found
        .into_iter()
        .map(|folder| {
            let mine = notes.iter().filter(|(_, n)| key(&n.repository) == key(&folder));
            let names: Vec<_> = mine.map(|(_, n)| n.computer.as_str()).collect();
            let name =
                if names.is_empty() { folder.clone() } else { format!("{} (folder {folder})", names.join(", ")) };
            Repository { folder, name }
        })
        .collect()
}

/// Backups with this tag, newest first.
pub fn tagged(all: &[Snapshot], tag: &str) -> Vec<Snapshot> {
    let mut v: Vec<_> = all.iter().filter(|s| s.tags.iter().any(|t| t == tag)).cloned().collect();
    v.sort_by_key(|s| std::cmp::Reverse(s.time));
    v
}

pub fn bytes(s: &Snapshot) -> u64 {
    s.summary.as_ref().map_or(0, |s| s.total_bytes_processed)
}

/// Drive letters in a file backup.
pub fn letters(s: &Snapshot) -> Vec<char> {
    let mut v: Vec<char> = s
        .paths
        .iter()
        .filter_map(|p| match p.as_bytes() {
            [c, b':', ..] if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase() as char),
            _ => None,
        })
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The system image holds these folders as they were together with the registry it
/// contains, so the file backup must not mix in versions from another day.
const FROM_IMAGE: [&str; 7] = [
    "/Windows",
    "/Program Files",
    "/Program Files (x86)",
    "/ProgramData",
    "/Users/Default",
    "/Users/Public",
    "/System Volume Information",
];

pub fn files_args(snapshot: &str, target: &Path) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["restore", "--json", "--no-lock", "--target"].map(Into::into).to_vec();
    a.push(target.into());
    for f in FROM_IMAGE {
        a.extend(["--iexclude".into(), f.into()]);
    }
    a.extend(["--".into(), format!("{snapshot}:/C").into()]);
    a
}

/// True when the content is back and only a date, an attribute or a permission is not. restic
/// says so for every link whose target does not exist, for example.
pub fn only_details(error: &str) -> bool {
    const DETAILS: [&str; 5] = [
        "error restoring creation time for",
        "error restoring file attributes for",
        "error restoring security descriptor for",
        "set EA failed",
        "failed to restore timestamp",
    ];
    DETAILS.iter().any(|d| error.contains(d))
}

pub fn partition_script(disk: u32, efi: char, windows: char) -> String {
    [
        &format!("select disk {disk}"),
        "online disk noerr",
        "attributes disk clear readonly noerr",
        "clean",
        "convert gpt",
        "create partition efi size=300",
        "format quick fs=fat32 label=SYSTEM",
        &format!("assign letter={efi}"),
        "create partition msr size=16",
        "create partition primary",
        "format quick fs=ntfs label=Windows",
        &format!("assign letter={windows}"),
        "exit",
        "",
    ]
    .join("\r\n")
}

/// How Windows remembers that a GPT partition is drive C.
pub fn mounted_device(partition: &[u8; 16]) -> String {
    b"DMIO:ID:".iter().chain(partition).map(|b| format!("{b:02X}")).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct DriverSet {
    pub dir: PathBuf,
    pub name: String,
    pub model: Option<String>,
}

pub fn driver_sets(kit_parent: &Path) -> Vec<DriverSet> {
    folders(&kit_parent.join(KIT).join(DRIVERS))
        .into_iter()
        .map(|dir| {
            let c: Option<Computer> = json(&dir.join("computer.json"));
            let folder = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let (name, model) = c.map_or((folder, None), |c| (c.computer, Some(c.model)));
            DriverSet { dir, name, model: model.filter(|m| !m.trim().is_empty()) }
        })
        .collect()
}

pub fn same_model(a: &str, b: &str) -> bool {
    !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim())
}

/// A profile for `netsh wlan add profile`.
pub fn wifi_profile(name: &str, password: &str, authentication: &str) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
    };
    let security = if password.is_empty() {
        "<authEncryption><authentication>open</authentication><encryption>none</encryption>\
         <useOneX>false</useOneX></authEncryption>"
            .to_string()
    } else {
        format!(
            "<authEncryption><authentication>{authentication}</authentication><encryption>AES</encryption>\
             <useOneX>false</useOneX></authEncryption><sharedKey><keyType>passPhrase</keyType>\
             <protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>",
            esc(password)
        )
    };
    format!(
        "<?xml version=\"1.0\"?><WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">\
         <name>rustbackup</name><SSIDConfig><SSID><name>{}</name></SSID></SSIDConfig>\
         <connectionType>ESS</connectionType><connectionMode>manual</connectionMode>\
         <MSM><security>{security}</security></MSM></WLANProfile>",
        esc(name)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repo(p: PathBuf) {
        for d in ["data", "keys", "snapshots"] {
            fs::create_dir_all(p.join(d)).unwrap();
        }
        fs::write(p.join("config"), "x").unwrap();
    }

    #[test]
    fn lists_the_repository_of_every_computer() {
        let d = tempfile::tempdir().unwrap();
        repo(d.path().join("restic"));
        repo(d.path().join("office/desktop"));
        fs::create_dir_all(d.path().join("photos/data")).unwrap();
        let notes = d.path().join(KIT).join(COMPUTERS);
        fs::create_dir_all(&notes).unwrap();
        fs::write(notes.join("a.json"), r#"{"computer":"TOWER","model":"M","repository":"Office\\Desktop"}"#).unwrap();
        fs::write(notes.join("b.json"), "damaged").unwrap();
        let r = find_repositories(&Storage::Folder(d.path().into()));
        assert_eq!(r.len(), 2);
        assert!(r[0].name.starts_with("TOWER (folder office"), "{}", r[0].name);
        assert_eq!(r[1].name, "restic");
        assert_eq!(r[0].folder, "office/desktop");
    }

    fn snapshot(id: &str, day: u32, tag: &str, paths: &[&str]) -> Snapshot {
        serde_json::from_value(serde_json::json!({
            "id": id, "time": format!("2026-01-{day:02}T10:00:00+02:00"), "tags": [tag], "paths": paths
        }))
        .unwrap()
    }

    #[test]
    fn newest_backup_of_the_right_kind_comes_first() {
        let all = [
            snapshot("a", 1, "system", &["/system.wim"]),
            snapshot("b", 3, "system", &["/system.wim"]),
            snapshot("c", 4, "laptop", &[r"d:\", r"C:\", r"C:\x"]),
        ];
        assert_eq!(tagged(&all, "system").iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        assert_eq!(letters(&all[2]), ['C', 'D']);
        assert!(letters(&all[0]).is_empty());
    }

    #[test]
    fn a_lost_date_is_not_a_lost_file() {
        assert!(only_details(r"\Users\me\link: error restoring creation time for: W:\Users\me\link : not found"));
        assert!(!only_details(r"\Users\me\a.txt: Access is denied."));
        assert!(!only_details(r"\Users\me\link: symlink D:\x W:\Users\me\link: A privilege is not held."));
    }

    #[test]
    fn only_the_chosen_disk_is_erased() {
        let s = partition_script(3, 'S', 'W');
        assert_eq!(s.matches("select disk").count(), 1);
        assert!(s.starts_with("select disk 3\r\n"));
        assert_eq!(s.matches("clean").count(), 1);
    }

    #[test]
    fn drive_c_is_stored_the_way_windows_does() {
        let v = mounted_device(&[0xAB; 16]);
        assert_eq!(v, format!("444D494F3A49443A{}", "AB".repeat(16)));
    }

    #[test]
    fn drivers_are_found_with_and_without_a_description() {
        let d = tempfile::tempdir().unwrap();
        let k = d.path().join(KIT).join(DRIVERS);
        fs::create_dir_all(k.join("OLD")).unwrap();
        fs::create_dir_all(k.join("NEW")).unwrap();
        // Windows PowerShell writes a byte order mark
        fs::write(k.join("NEW/computer.json"), "\u{feff}{\"computer\":\"NEW\",\"model\":\"Model 5\"}").unwrap();
        let v = driver_sets(d.path());
        assert_eq!(v[0].model.as_deref(), Some("Model 5"));
        assert_eq!((v[1].name.as_str(), &v[1].model), ("OLD", &None));
        assert!(same_model("model 5 ", "Model 5") && !same_model("", ""));
    }

    #[test]
    fn wifi_names_and_passwords_are_escaped() {
        let x = wifi_profile("a<b", "p&\"q", "WPA2PSK");
        assert!(x.contains("<name>a&lt;b</name>") && x.contains("p&amp;&quot;q"));
        assert!(wifi_profile("x", "", "WPA2PSK").contains("open"));
    }

    /// The exclusions are relative to drive C inside the backup, which only restic can confirm.
    #[test]
    fn files_come_back_without_what_the_image_holds() {
        let Some(exe) = std::env::var_os("RUSTBACKUP_TEST_RESTIC") else {
            eprintln!("skipped: RUSTBACKUP_TEST_RESTIC is not set");
            return;
        };
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src/C");
        for f in
            ["Users/me/a.txt", "Users/me/Program Files/b.txt", "Users/Public/c.txt", "Program Files/d.txt", "e.txt"]
        {
            fs::create_dir_all(src.join(f).parent().unwrap()).unwrap();
            fs::write(src.join(f), f).unwrap();
        }
        let run = |args: &[OsString]| {
            let o = std::process::Command::new(&exe)
                .current_dir(d.path().join("src"))
                .env("RESTIC_REPOSITORY", d.path().join("repo"))
                .env("RESTIC_PASSWORD", "x")
                .env("RESTIC_CACHE_DIR", d.path().join("cache"))
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        run(&["init".into()]);
        run(&["backup".into(), "C".into()]);
        let out = d.path().join("out");
        run(&files_args("latest", &out));
        for (f, there) in [
            ("Users/me/a.txt", true),
            ("Users/me/Program Files/b.txt", true),
            ("e.txt", true),
            ("Users/Public/c.txt", false),
            ("Program Files/d.txt", false),
        ] {
            assert_eq!(out.join(f).exists(), there, "{f}");
        }
    }
}
