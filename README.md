# rustbackup

Backups for Windows that **continue after an interruption** instead of starting over.

A Windows service runs in the background and backs up your drives to a NAS or a
folder. A small control panel shows what it is doing and lets you pause it,
change its settings and restore files. The interface speaks English and Greek.

![The overview page, with demo data](docs/images/overview.png)

> **Early version.** Keep another backup until you have restored something from
> this one yourself.

## Why

Many image backup tools throw away everything when a full backup is cut off, so a
laptop that sleeps or leaves the network may never finish its first one. rustbackup
stores data in pieces that are recognised later, and after an interruption it sends
only what is missing, plus the few pieces that were on their way at that moment.

## What it does

- Waits for the NAS, and checks its hardware address (MAC), so that another network
  with the same IP address never receives your login.
- Encrypts everything before it leaves the PC. Unchanged data is stored once.
- Reads open files through Windows shadow copies (VSS).
- Runs one job at a time, at normal disk priority, and warns when a job stalls.
- Optionally saves Windows and the installed programs as a system image.
- Keeps daily, weekly and monthly backups and checks the repository regularly.
- Never writes over existing files during a restore.

rustbackup is written in Rust. The storage engine is
[restic](https://restic.net), and system images use [wimlib](https://wimlib.net).
Your backups are ordinary restic repositories, so you can open them without rustbackup.

## Install

1. Download the zip from [Releases](https://github.com/odyss73/rustbackup/releases) and extract it.
2. Run in PowerShell as administrator, in that folder:

   ```powershell
   powershell -ExecutionPolicy Bypass -File .\install.ps1
   ```
3. Open **rustbackup** from the Start menu and fill in the settings.

The installer downloads restic and wimlib and verifies their checksums.
`uninstall.ps1` removes the program and leaves your backups alone.

**Keep the encryption password outside the PC as well. Without it nobody can open the backups.**

## Limits

- One PC per repository. After an interruption, rustbackup removes the locks it finds there.
- The automatic tests cover file backups on Windows. NAS logins and system images are tested by hand only.
- Restoring a system image needs a bootable USB stick, which this repository does not build yet.
- On Modern Standby laptops Windows can slow everything down while the display is off.
  There is a setting that keeps the display on during a backup while the panel is open.
- Drives that Windows cannot read, such as Linux partitions, are shown but not backed up.

## Command line

`rustbackup-service.exe` controls the service without the panel:

```
rustbackup-service status
rustbackup-service backup
rustbackup-service snapshots
rustbackup-service restore latest C:\Users\me\Documents C:\Restore
```

## Develop

```
cargo run -p rustbackup -- --demo     # the panel with invented data, no service needed
cargo test
```

The engine and the panel also build on Linux. Set `RUSTBACKUP_TEST_RESTIC` to the path
of a restic binary to run the end-to-end tests. See [docs/architecture.md](docs/architecture.md)
for how the parts fit together, and [CONTRIBUTING.md](CONTRIBUTING.md).

## Roadmap

- Build the restore USB stick from the panel
- Browse the files inside a backup
- Notifications and a tray icon
- Back up partitions that Windows cannot read
- Several repositories

## License

[MIT](LICENSE). restic and wimlib are separate programs with their own licenses and are
downloaded during installation.
