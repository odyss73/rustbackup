# Backing up away from the NAS

rustbackup normally waits until the NAS is on the local network. If the PC and the NAS are both in
the same [Tailscale](https://tailscale.com) network, you can load a second way to the **same
repository** from a JSON file.

[Example](remote-route.example.json). `tailscale` is the 100.x.y.z address of the NAS. Share, user
and passwords stay those of the settings, so the file contains no secrets.

- The local network always comes first. The route is used only when the NAS is not there.
- Files are backed up and restored through it. The system image and the maintenance wait for the
  local network, unless `system_image` or `maintenance` is `true`.
- It never creates a repository, so the first backup has to be made at home.
- `upload_limit_kib` limits the upload in KiB per second. 0 means no limit.
- `tailscale` can also be a device that relays port 445 to the NAS, when the NAS itself is not in the
  network.
- The login is sent only if the connection really leaves from a Tailscale address of this PC.

Turn on *Run unattended* in Tailscale on the PC, so that it stays connected when nobody is signed
in. Then open **Settings** in the panel as administrator and choose **Import JSON** under *Away from
the NAS*. The same from PowerShell as administrator:

```
& "$env:ProgramFiles\rustbackup\rustbackup-service.exe" route import C:\path\route.json
```

Both also test the connection. At home it checks that both ways lead to the same repository.
`route test` repeats the test and `route remove` deletes the route. Changing the NAS or the
repository in the settings deletes it too.
