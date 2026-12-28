#requires -RunAsAdministrator
# For CI: the NAS of the settings does not exist on this network, and the installed
# service reaches the repository through a Tailscale address and through SSH. This
# computer plays all the other parts.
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

# --- a NAS with a repository, and a Tailscale address ---
New-Item -ItemType Directory -Path "$root\share", "$root\src" -Force | Out-Null
Set-Content -LiteralPath "$root\src\a.txt" -Value 'one' -Encoding ASCII
$password = 'Nas-Test-4712!'
New-LocalUser rbroute -Password (ConvertTo-SecureString $password -AsPlainText -Force) | Out-Null
icacls "$root\share" /grant 'rbroute:(OI)(CI)F' | Out-Null
New-SmbShare -Name RBROUTE -Path "$root\share" -FullAccess rbroute | Out-Null
$env:RESTIC_PASSWORD = 'route-test-password'
& $restic init --quiet -r "$root\share\restic"
if ($LASTEXITCODE -ne 0) { throw 'restic init failed' }
$nic = (Get-NetRoute -DestinationPrefix '0.0.0.0/0' | Sort-Object RouteMetric | Select-Object -First 1).InterfaceIndex
New-NetIPAddress -InterfaceIndex $nic -IPAddress $ip -PrefixLength 32 -SkipAsSource $true | Out-Null
Start-Sleep -Seconds 5

$env:RUSTBACKUP_REPO_PASSWORD = 'route-test-password'
$env:RUSTBACKUP_NAS_PASSWORD = $password
Invoke-Svc @('configure', '--repository', 'restic', '--source', "$root\src", '--nas', '192.0.2.10', 'RBROUTE', 'rbroute')
Wait-For 'waits without a route' { param($s) $s.phase -eq 'waiting_for_nas' } | Out-Null

# --- Tailscale ---
$common = @{ upload_limit_kib = 0; system_image = $false; maintenance = $false }
Save-Route ($common + @{ name = 'Tailscale'; tailscale = $ip }) "$root\tailscale.json"
Invoke-Svc @('route', 'import', "$root\tailscale.json")
$s = Wait-For 'backup through Tailscale' { param($s) $s.history.files_ok -and -not $s.job }
Assert ($s.route -eq 'Tailscale' -and -not $s.nas_online) 'the status names the route'
Invoke-Svc @('restore', 'latest', "$root\src", "$root\out1")
Wait-For 'restore through Tailscale' { param($s) -not $s.job -and (Test-Path "$root\out1\a.txt") } | Out-Null

# --- SSH, with this computer as the server in the middle and as the NAS ---
if (-not (Get-Service sshd -ErrorAction SilentlyContinue)) {
    Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0 | Out-Null
}
Start-Service sshd
$ssh = 'C:\ProgramData\ssh'
& ssh-keygen -q -t ed25519 -N '""' -C rb -f "$root\key"
if (-not (Test-Path "$root\key")) { throw 'ssh-keygen failed' }
Copy-Item "$root\key.pub" "$ssh\administrators_authorized_keys" -Force
icacls "$ssh\administrators_authorized_keys" /inheritance:r /grant 'SYSTEM:F' 'BUILTIN\Administrators:F' | Out-Null
$hostKey = ((Get-Content "$ssh\ssh_host_ed25519_key.pub") -split ' ')[0..1] -join ' '
$hop = @{ host = '127.0.0.1'; port = 22; user = $env:USERNAME; host_key = $hostKey }
$route = $common + @{ name = 'VPS'; ssh = @{
    jump = $hop; nas = $hop; repository = '/C:/rb-route-test/share/restic'
    private_key = [IO.File]::ReadAllText("$root\key") } }
Save-Route $route "$root\ssh.json"
Invoke-Svc @('route', 'import', "$root\ssh.json")
Invoke-Svc @('restore', 'latest', "$root\src", "$root\out2")
Wait-For 'restore through SSH' { param($s) -not $s.job -and (Test-Path "$root\out2\a.txt") } | Out-Null
Set-Content -LiteralPath "$root\src\b.txt" -Value 'two' -Encoding ASCII
$before = Get-Date
Invoke-Svc @('backup')
Wait-For 'backup through SSH' { param($s) -not $s.job -and [datetime]$s.history.files_ok -gt $before } | Out-Null
$n = @(((& $svc snapshots) -join "`n") | ConvertFrom-Json | ForEach-Object { $_ }).Count
Assert ($n -eq 2) "both backups are in the same repository ($n)"

$users = (Get-Acl "$env:ProgramData\rustbackup\route-key").Access | Where-Object { $_.IdentityReference -match 'Users|Everyone' }
Assert (-not $users) 'normal users cannot read the key'
Invoke-Svc @('route', 'remove')
Assert (-not (Test-Path "$env:ProgramData\rustbackup\route-key")) 'the key is gone after removing the route'
Remove-NetIPAddress -IPAddress $ip -Confirm:$false
Write-Host 'Route test OK'
