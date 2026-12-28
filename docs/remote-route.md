# Backing up away from the NAS

rustbackup normally waits until the NAS is on the local network. For one PC you can load another
way to the **same repository** from a JSON file. It is an advanced option without a page in the panel.

- The local network always comes first. The route is used only when the NAS is not there.
- Files are backed up and restored through it. The system image and the maintenance wait for the
  local network, unless `system_image` or `maintenance` is `true`.
- It never creates a repository, so the first backup has to be made at home.
- `upload_limit_kib` limits the upload in KiB per second. 0 means no limit.

Load it in PowerShell as administrator:

```
& "$env:ProgramFiles\rustbackup\rustbackup-service.exe" route import C:\path\route.json
```

This also tests the connection. At home it checks that both ways lead to the same repository.
`route test` repeats the test and `route remove` deletes the route. Changing the NAS or the
repository in the settings deletes it too.

## Through Tailscale

[Example](remote-route.tailscale.example.json). The PC and the NAS are both in the same tailnet, and
`tailscale` is the 100.x.y.z address of the NAS. Share, user and passwords stay as they are.
Turn on *Run unattended* in Tailscale, so that it stays connected when nobody is signed in.

The login is sent only if the connection really leaves through a Tailscale address of this PC.

## Through a server with SSH

[Example](remote-route.ssh.example.json). For a PC that cannot join the network of the NAS. The PC
opens an encrypted SFTP connection to the NAS and the server (`jump`) passes it on. The server sees
neither the backups nor any password.

- The NAS needs SFTP, and `nas.host` is its address **as the server sees it**.
- `repository` is the folder of the repository as SFTP shows it.
- `private_key` is an OpenSSH key without a passphrase. Both accounts must accept its public half.
  Use a key that is made only for this, and restrict it on the server to forwarding to the NAS:
  `restrict,port-forwarding,permitopen="192.0.2.10:22" ssh-ed25519 AAAA...`
- `host_key` is the public key of each server, from `ssh-keyscan -t ed25519 HOST`. Compare it with
  the server itself. A server with another key is refused.

The JSON file contains the private key, so delete it after loading or keep it somewhere safe. The
service keeps its copy in `%ProgramData%\rustbackup`, which only SYSTEM and administrators can open.
