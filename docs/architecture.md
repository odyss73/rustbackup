# Architecture

```
 rustbackup.exe (panel, normal user)
        |  named pipe \\.\pipe\rustbackup, one JSON line each way
 rustbackup-service.exe (LocalSystem)
        |  child processes in a job object, JSON on stdout
 restic.exe  <---- wimlib-imagex.exe (system image, streamed)
        |
 repository on a NAS share or in a folder
```

| Crate | Contents |
|---|---|
| `crates/core` | Settings, engine, restic runner, pipe protocol, Windows layer |
| `crates/service` | Service entry point and command line |
| `crates/gui` | Panel, built with egui |

## Jobs

`engine.rs` has one loop on one thread. Each turn it picks the first job that is due:
files, then system image, then maintenance. Two jobs therefore never compete for the disk.

## Continuing after an interruption

restic stores data in packs and writes its index every few minutes. If it is killed,
the newest packs are in the repository but not in the index, and a plain new run would
send them again. The engine records in `history.json` that a run is incomplete. The next
run first removes leftover locks, runs `restic repair index`, and then backs up as usual.
Only the few packs that were being written at that moment (64 MB each) are sent again.
`an_interrupted_backup_continues` in `crates/core/tests/e2e.rs` measures this.

## Rules that protect data

- Retention groups snapshots by host **and tag**. Grouping by host alone would let a system
  image replace the file backup of the same day.
- A missing repository is created only before the first successful backup. Later it is an error,
  because a new empty one would hide the loss.
- A rejected NAS login stops the schedule until it is corrected, so the NAS does not block the PC.

## Security

- The service runs as LocalSystem, since it reads the files of all users.
- `%ProgramData%\rustbackup` is open to SYSTEM and administrators only. Passwords in it are
  also encrypted with DPAPI. That encryption is tied to the machine, not to a user, so the
  access list is what keeps other accounts out.
- Passwords reach restic through its environment, never through its command line, and the
  service never sends them back to a client.
- The pipe refuses remote clients. Signed-in users can see the status and start or pause
  backups. Changing settings, restoring and reading logs need an elevated client.
- Clients check that the pipe belongs to the installed service before they send anything.
