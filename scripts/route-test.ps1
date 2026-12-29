#requires -RunAsAdministrator
# For CI: the NAS of the settings does not exist on this network, and the installed
# service reaches the repository at a Tailscale address, which this computer plays.
$ErrorActionPreference = 'Stop'
$app = Join-Path $env:ProgramFiles 'rustbackup'
$svc = Join-Path $app 'rustbackup-service.exe'
$restic = Join-Path $app 'tools\restic.exe'
$root = 'C:\rb-route-test'
$ip = '100.64.0.10'

function Assert($Ok, [string]$What) { if (-not $Ok) { & $svc log | Out-Host; throw "FAILED: $What" }; Write-Host "ok: $What" }
function Invoke-Svc([string[]]$Arguments) {
    & $svc $Arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { & $svc log | Out-Host; throw "Failed: $Arguments" }
}
function Wait-For([string]$What, [scriptblock]$Test) {
    for ($i = 0; $i -lt 90; $i++) {
        $s = ((& $svc status) -join "`n") | ConvertFrom-Json
        if (& $Test $s) { Write-Host "ok: $What"; return $s }
        Start-Sleep -Seconds 1
    }
    Assert $false "$What. Last error: $($s.history.last_error)"
}
function Save-Route($Route, [string]$File) {
    # With a byte order mark, as Windows PowerShell writes it
    $Route | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $File -Encoding UTF8
}

# --- a NAS and a Tailscale address ---
New-Item -ItemType Directory -Path "$root\share", "$root\src" -Force | Out-Null
Set-Content -LiteralPath "$root\src\a.txt" -Value 'one' -Encoding ASCII
$password = 'Nas-Test-4712!'
New-LocalUser rbroute -Password (ConvertTo-SecureString $password -AsPlainText -Force) | Out-Null
icacls "$root\share" /grant 'rbroute:(OI)(CI)F' | Out-Null
New-SmbShare -Name RBROUTE -Path "$root\share" -FullAccess rbroute | Out-Null
# On the loopback interface: a fixed address on the real one would end its DHCP lease
New-NetIPAddress -InterfaceAlias 'Loopback Pseudo-Interface 1' -IPAddress $ip -PrefixLength 32 -PolicyStore ActiveStore | Out-Null
Start-Sleep -Seconds 5

$env:RUSTBACKUP_REPO_PASSWORD = 'route-test-password'
$env:RUSTBACKUP_NAS_PASSWORD = $password
$ErrorActionPreference = 'Continue'
& $svc configure --repository restic --source "$root\src" --nas 192.0.2.10 RBROUTE rbroute 2>&1 | Out-Host
$refused = $LASTEXITCODE -ne 0
$ErrorActionPreference = 'Stop'
Assert $refused 'settings with a NAS that does not answer are refused'
Invoke-Svc @('configure', '--repository', 'restic', '--source', "$root\src", '--nas', '127.0.0.1', 'RBROUTE', 'rbroute')
Wait-For 'waits for the user' { param($s) $s.phase -eq 'ready' -and $s.nas_online } | Out-Null
# Away from the NAS no repository is created, so make it now
$env:RESTIC_PASSWORD = 'route-test-password'
& $restic init --quiet -r "$root\share\restic"
if ($LASTEXITCODE -ne 0) { throw 'restic init failed' }
# The computer leaves the network of the NAS
Stop-Service rustbackup
$config = "$env:ProgramData\rustbackup\config.json"
$c = Get-Content $config -Raw | ConvertFrom-Json
$c.nas.host = '192.0.2.10'; $c.nas.mac = $null
[IO.File]::WriteAllText($config, ($c | ConvertTo-Json -Depth 5))
Start-Service rustbackup
Start-Sleep -Seconds 3
Invoke-Svc @('backup')
Wait-For 'waits without a route' { param($s) $s.phase -eq 'waiting_for_nas' } | Out-Null

# --- Tailscale ---
$common = @{ upload_limit_kib = 0; system_image = $false; maintenance = $false }
Save-Route ($common + @{ name = 'Tailscale'; tailscale = $ip }) "$root\tailscale.json"
Invoke-Svc @('route', 'import', "$root\tailscale.json")
$s = Wait-For 'backup through Tailscale' { param($s) $s.history.files_ok -and -not $s.job }
Assert ($s.route -eq 'Tailscale' -and -not $s.nas_online) 'the status names the route'
Assert ($s.storage_free -gt 0) 'the free space is read through the route'
Invoke-Svc @('restore', 'latest', "$root\src", "$root\out1")
Wait-For 'restore through Tailscale' { param($s) -not $s.job -and (Test-Path "$root\out1\a.txt") } | Out-Null

Set-Content -LiteralPath "$root\src\b.txt" -Value 'two' -Encoding ASCII
$before = Get-Date
Invoke-Svc @('backup')
Wait-For 'second backup' { param($s) -not $s.job -and [datetime]$s.history.files_ok -gt $before } | Out-Null
Wait-For 'maintenance waits for the local network' { param($s) $s.phase -eq 'waiting_for_nas' -and -not $s.history.maintenance_ok } | Out-Null
$n = @(((& $svc snapshots) -join "`n") | ConvertFrom-Json | ForEach-Object { $_ }).Count
Assert ($n -eq 2) "both backups are in the same repository ($n)"

# --- the same through the panel's own helper, which starts elevated from the settings page ---
function Invoke-Panel([string]$Job, [string]$Flag = '--route') {
    $p = Start-Process (Join-Path $app 'rustbackup.exe') -ArgumentList $Flag, $Job -PassThru
    $null = $p.Handle
    if (-not $p.WaitForExit(60000)) { $p.Kill(); throw "FAILED: panel $Flag $Job shows an error" }
    $p.ExitCode
}
Assert ((Invoke-Panel 'remove') -eq 0) 'the panel removes the route'
Wait-For 'no route' { param($s) -not $s.route } | Out-Null
$json = $common + @{ name = 'Panel'; tailscale = $ip } | ConvertTo-Json -Compress
$hex = -join ([Text.Encoding]::UTF8.GetBytes($json) | ForEach-Object { $_.ToString('x2') })
Assert ((Invoke-Panel $hex) -eq 0) 'the panel loads and tests a route'
Wait-For 'the route of the panel' { param($s) $s.route -eq 'Panel' } | Out-Null
Assert ((Invoke-Panel 'test') -eq 0) 'the panel tests the route'
Invoke-Svc @('route', 'remove')

# --- the NAS on this network, without a folder in the settings ---
$pc = $env:COMPUTERNAME
Remove-Item "$root\share\restore-kit" -Recurse -Force -ErrorAction SilentlyContinue
function Get-Folder {
    (Get-Content "$env:ProgramData\rustbackup\config.json" -Raw | ConvertFrom-Json).repository
}
Invoke-Svc @('configure', '--repository', '""', '--source', "$root\src", '--nas', '127.0.0.1', 'RBROUTE', 'rbroute')
Assert ((Get-Folder) -eq $pc) "the folder is named after the computer ($(Get-Folder))"
Assert (Test-Path "$root\share\$pc" -PathType Container) 'saving makes the folder'
Wait-For 'ready, without a backup' { param($s) $s.phase -eq 'ready' -and -not $s.job } | Out-Null
Assert (-not (Test-Path "$root\share\$pc\config")) 'nothing is stored before the user starts it'
Invoke-Svc @('backup')
Wait-For 'backup into it' { param($s) $s.history.files_ok -and $s.history.maintenance_ok -and -not $s.job } | Out-Null
Assert (Test-Path "$root\share\$pc\config") 'the repository is in that folder'
$note = "$root\share\restore-kit\computers\$pc.json"
Assert ((Get-Content $note -Raw | ConvertFrom-Json).repository -eq $pc) 'the restore USB can name it'
Write-Host "id: $((Get-Content $note -Raw | ConvertFrom-Json).id)"

# --- the encryption password is safe from accidents, and the panel's own helper changes it ---
function Test-Password([string]$Password) {
    # Windows PowerShell stops at any line on stderr otherwise
    $ErrorActionPreference = 'Continue'
    $env:RESTIC_PASSWORD = $Password
    & $restic cat config --no-lock --quiet -r "$root\share\$pc" 2>$null | Out-Null
    $LASTEXITCODE -eq 0
}
$ErrorActionPreference = 'Continue'
$env:RUSTBACKUP_REPO_PASSWORD = 'typed by accident'
$answer = (& $svc configure --repository $pc 2>&1) -join ' '
$refused = $LASTEXITCODE -ne 0
$ErrorActionPreference = 'Stop'
Assert ($refused -and $answer -match 'does not open them') 'a wrong password is refused'
$new = 'k7m2x-9qwer-tyupa-sdfgh-jkzxc'
$request = "$root\share\request 1.json"
@{ cmd = 'change_password'; new = $new } | ConvertTo-Json -Compress | Set-Content -LiteralPath $request -Encoding ASCII
Assert ((Invoke-Panel "`"$request`"" '--request') -eq 0) 'the panel changes the password'
Assert (-not (Test-Path $request)) 'the request is deleted'
Assert (Test-Password $new) 'the new password opens the backups'
Assert (-not (Test-Password 'route-test-password')) 'the old password does not'
Assert (-not (Test-Path "$env:ProgramData\rustbackup\new-password.txt")) 'no password file stays behind'
$before = Get-Date
Invoke-Svc @('backup')
Wait-For 'a backup with the new password' { param($s) -not $s.job -and [datetime]$s.history.files_ok -gt $before } | Out-Null
Remove-NetIPAddress -IPAddress $ip -Confirm:$false
Write-Host 'Route test OK'
