# Architecture

```
 rustbackup.exe (panel, normal user)
        |  named pipe \\.\pipe\rustbackup, one JSON line each way
 rustbackup-service.exe (LocalSystem)
        |  child processes in a job object, JSON on stdout
 restic.exe  <---- wimlib-imagex.exe (system image, streamed)
        |
 repository on a NAS share, in a folder, or behind rclone.exe on an SFTP, FTP or WebDAV server
```

| Crate | Contents |
|---|---|
| `crates/core` | Settings, engine, restic runner, pipe protocol, Windows layer |
| `crates/service` | Service entry point and command line |
| `crates/gui` | Panel, built with egui |
| `crates/restore` | Text program that runs from the restore USB stick |

## Jobs

In a new place nothing runs until the user starts the first backup (phase `ready`). Saving the
settings only tries the storage and makes the folder on the NAS. With `automatic` off, a job runs
only when the user starts it, and maintenance follows such a backup when it is due.

`engine.rs` has one loop on one thread. Each turn it picks the first job that is due:
files, then system image, then maintenance. Two jobs therefore never compete for the disk.

## Continuing after an interruption

restic stores data in packs and writes its index every few minutes. If it is killed,
the newest packs are in the repository but not in the index, and a plain new run would
send them again. The engine records in `history.json` that a run is incomplete. The next
run first removes leftover locks, runs `restic repair index`, and then backs up as usual.
Only the few packs that were being written at that moment (64 MB each) are sent again.
`an_interrupted_backup_continues` in `crates/core/tests/e2e.rs` measures this.

## Pause

Pause freezes the processes of the job (`Group::suspend`), so it continues from the same point.
restic treats this like a computer that slept and renews its lock. The job ends instead, and starts
again later as described above, when the shadow copy is still being made, after 8 hours, or when the
way to the NAS has changed at Resume. A job that ended early is listed in `history.json` as
unfinished and runs again without waiting for its usual time.

## Route from other networks

`route.rs` holds an optional second way to the same repository, loaded from a JSON file and described
in [remote-route.md](remote-route.md). `reach` in `engine.rs` decides before each job: local network,
route, or wait.

## Protocols

`Nas::protocol` in `config.rs` names the protocol. Windows opens a share as a folder. For the
others `remote.rs` starts rclone: restic talks to `rclone serve restic`, and `Storage` in
`restore_kit.rs` reads and writes the few files that rustbackup keeps next to the repositories.

- rclone gets everything through its environment and uses no configuration file.
- When the settings are saved, `host_key` asks an SFTP server for its public key. rclone then
  refuses any other server before it sends the password.
- The free space is read once for each job, and FTP does not tell it.

## Rules that protect data

- Retention groups snapshots by host **and tag**. Grouping by host alone would let a system
  image replace the file backup of the same day.
- A missing repository is created only before the first successful backup. Later it is an error,
  because a new empty one would hide the loss.
- A rejected NAS login stops the schedule until it is corrected, so the NAS does not block the PC.

## Restore USB

`scripts/restore-usb.ps1` takes the Windows RE image of the PC it runs on, adds the network and
storage drivers of all PCs, restic, wimlib and `rustbackup-restore.exe`, and writes it to a stick.

Windows RE is taken from where Windows says, else from any partition that still has it, else from
the `sources\install.wim` or `install.esd` of an opened Windows ISO. A PC without it stops in the
first step, before the stick is touched.

The panel runs the script as administrator, without a window, and shows the JSON lines it
prints (`crates/gui/src/usb.rs`). It ends the script when nothing was reported, read or written for
eight minutes. Drivers for graphics, sound and printers are left out: they are large, and Windows
finds them itself after a restore.

The storage holds one folder that no single PC owns:

```
restore-kit\drivers\NAME\      drivers of a PC, with its model in computer.json
restore-kit\computers\NAME.json which repository belongs to which PC, written before each job
```

The stick finds repositories by their structure in the first two folder levels, so a PC without
these notes is listed too, by its folder name. Names, models and drivers are stored unencrypted.

A restore has these steps:

1. `diskpart` creates an EFI, a reserved and a Windows partition.
2. `restic dump` streams the system image into `wimlib-imagex apply`, without local space.
3. `bcdboot` writes the boot files. In the offline registry the new partition becomes drive C
   and the common storage drivers are set to start.
4. If the model of the PC matches saved drivers, or the user picks some, `dism` adds them.
5. `restic restore` brings the personal files. Folders that the image holds are left out, because
   programs must match the registry they were saved with. `rustbackup-unfinished.json` on the
   disk marks this step, so that a restart continues it.

In CI, `scripts/restore-test.ps1` and `scripts/usb-test.ps1` run this against virtual disks, and
`scripts/boot-test.ps1` starts a virtual PC from the stick and restores through the network. The
system image in these tests is a small stand-in, so they do not prove that a full Windows starts
afterwards. Wi-Fi is not tested either.

## Security

- The service runs as LocalSystem, since it reads the files of all users.
- `%ProgramData%\rustbackup` is open to SYSTEM and administrators only. Passwords in it are
  also encrypted with DPAPI. That encryption is tied to the machine, not to a user, so the
  access list is what keeps other accounts out.
- Passwords reach restic through its environment, never through its command line, and the
  service never sends them back to a client.
- A stored encryption password is replaced only by one that opens the repository. A real change
  adds the new key, tries it, stores the new password and removes the old key last, so one of
  the two always works. It waits for running jobs. Meanwhile the new password is in a file in
  the private folder, because restic reads a new password only from there or from a console.
- When the panel has no administrator rights, it writes a change of the settings to a file in the
  temporary folder of the user and starts an elevated copy of itself with it. The command line
  would show the passwords to other programs. The file is deleted at once.
- The pipe refuses remote clients. Signed-in users can see the status and start or pause
  backups. Changing settings, restoring and reading logs need an elevated client.
- Clients check that the pipe belongs to the installed service before they send anything.
