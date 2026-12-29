# rustbackup

Backups for Windows that **continue after an interruption** instead of starting over.

A Windows service runs in the background and backs up your drives to a NAS, another
server or a folder. A small control panel shows what it is doing and lets you pause it,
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
[restic](https://restic.net), system images use [wimlib](https://wimlib.net), and
[rclone](https://rclone.org) talks to SFTP, FTP and WebDAV servers.
Your backups are ordinary restic repositories, so you can open them without rustbackup.

## Install

1. Download **[rustbackup-setup.exe](https://github.com/odyss73/rustbackup/releases/latest/download/rustbackup-setup.exe)**.
2. Double-click it and allow the changes when Windows asks.
3. Open **rustbackup** from the Start menu and fill in the settings. **Save** tries the
   connection to the NAS and makes a folder for this PC. No backup starts yet.
4. Press **Start the first backup** when it suits you. Later ones run by themselves, unless you
   choose **Only when I press the button** in the settings.

Run a newer `rustbackup-setup.exe` to update. Your settings, history and backups stay.
To remove the program, use **Settings > Apps** in Windows. The backups are left alone.

The installer is not signed, so Windows may say that it protected your PC. Choose
**More info**, then **Run anyway**. The checksum is on the
[release page](https://github.com/odyss73/rustbackup/releases/latest).

The green **Code** button on GitHub downloads the source code, which cannot be installed.

**Keep the encryption password outside the PC as well. Without it nobody can open the backups.**
The settings can create a random one for you and save it to a file, for example on a USB stick.
Once a password is set it is locked. **Change password** gives the backups you already have a new
one, and rustbackup refuses a password that does not open them.

## Protocols

Choose one in the settings. A Windows share is the default.

| Protocol | Notes |
|---|---|
| Samba / Windows share (SMB) | Every NAS has it |
| SFTP (SSH) | Encrypted. The password goes only to the server that you saved |
| FTPS, WebDAV over HTTPS | Encrypted. The settings can accept a certificate that the NAS made itself |
| FTP, WebDAV over HTTP | The NAS password travels unencrypted. The backups themselves are always encrypted |

NFS is left out: in the tests, the NFS client of Windows failed to write, and it opened a Windows
share of the same name instead of the NFS one. TFTP and the rsync protocol cannot hold these
backups: TFTP can neither list nor delete files, and rsync does not serve parts of files. A NAS with
rsync over SSH usually has SFTP too.

## Limits

- The JSON file with another way to the NAS works only with a Windows share.

- One PC per folder. On a NAS, every PC makes its own one, named after the PC, so all of them can
  use the same share and user. After an interruption, rustbackup removes the locks it finds there.
- The automatic tests on Windows use a small share and a small system image, not a full PC.
- The restore USB starts 64-bit Intel and AMD PCs with UEFI. It restores drive C. Other drives
  are restored from the panel afterwards.
- BitLocker is off on a restored disk until you turn it on again.
- On Modern Standby laptops Windows can slow everything down while the display is off.
  There is a setting that keeps the display on during a backup while the panel is open.
- Drives that Windows cannot read, such as Linux partitions, are shown but not backed up.

## Rebuild a whole PC

One USB stick serves all PCs that back up to the same share or drive. Each PC needs **Also Windows and the programs** turned on in its settings.

1. On every PC, open **Restore USB** in the panel and save its drivers. The stick needs them to
   find the network and the disk of that PC.
2. On one PC, connect a USB stick of 8 GB or more, choose it in the panel and create it.
   Everything on it is erased.
   Create it again after you add a PC.
   If the panel says that this PC has no Windows RE, use another PC, or double-click a Windows 11
   ISO file so that it opens as a drive, and try again.
3. To restore, start the PC from the stick. It asks for the NAS password, shows the computers
   that have a backup, and asks for the encryption password of the one you choose. Then you
   choose the backups and the disk, and type `ERASE` and the number of the disk.

The stick contains no passwords and no backups, only the address, the share and the user name
of the NAS. A restore that is cut off while it copies files continues from where it stopped when
you start from the stick again.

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

The engine and the panel also build on Linux. Set `RUSTBACKUP_TEST_RESTIC` and
`RUSTBACKUP_TEST_RCLONE` to the paths of the two programs to run the end-to-end tests. See [docs/architecture.md](docs/architecture.md)
for how the parts fit together, and [CONTRIBUTING.md](CONTRIBUTING.md).

## Roadmap

- Browse the files inside a backup
- Notifications and a tray icon
- Back up partitions that Windows cannot read
- Several repositories

## License

[MIT](LICENSE). restic, rclone and wimlib are separate programs with their own licenses and are
included in the installer.
