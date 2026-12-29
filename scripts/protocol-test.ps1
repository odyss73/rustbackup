#requires -RunAsAdministrator
# For CI: the installed service backs up to storage that is not a Windows share.
param([switch]$Nfs)
$ErrorActionPreference = 'Stop'
$app = Join-Path $env:ProgramFiles 'rustbackup'
$svc = Join-Path $app 'rustbackup-service.exe'
$rclone = Join-Path $app 'tools\rclone.exe'
$root = 'C:\rb-protocol-test'
$pc = $env:COMPUTERNAME

function Assert($Ok, [string]$What) { if (-not $Ok) { & $svc log | Out-Host; throw "FAILED: $What" }; Write-Host "ok: $What" }
function Invoke-Svc([string[]]$Arguments) {
    & $svc $Arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { & $svc log | Out-Host; throw "Failed: $Arguments" }
}
function Wait-For([string]$What, [scriptblock]$Test) {
    for ($i = 0; $i -lt 120; $i++) {
        $s = ((& $svc status) -join "`n") | ConvertFrom-Json
        if (& $Test $s) { Write-Host "ok: $What"; return $s }
        Start-Sleep -Seconds 1
    }
    Assert $false "$What. Last error: $($s.history.last_error)"
}
function Test-Everything([string]$Name, [string]$Folder) {
    Wait-For "${Name}: ready" { param($s) $s.phase -eq 'ready' -and $s.nas_online } | Out-Null
    Assert (Test-Path "$Folder\$pc" -PathType Container) "${Name}: saving makes the folder of this PC"
    Invoke-Svc @('backup')
    $s = Wait-For "${Name}: backup and maintenance" { param($s) $s.history.files_ok -and $s.history.maintenance_ok -and -not $s.job }
    Assert (-not $s.history.last_error -and -not $s.history.last_warnings) "${Name}: without errors"
    Assert (Test-Path "$Folder\$pc\config") "${Name}: the repository is in that folder"
    Assert (Test-Path "$Folder\restore-kit\computers\$pc.json") "${Name}: the restore USB can name it"
    Invoke-Svc @('restore', 'latest', "$root\src", "$root\out-$Name")
    Wait-For "${Name}: restore" { param($s) -not $s.job -and (Test-Path "$root\out-$Name\a.txt") } | Out-Null
}

New-Item -ItemType Directory -Path "$root\sftp\Backup", "$root\nfs", "$root\src", "$root\drivers" -Force | Out-Null
Set-Content -LiteralPath "$root\src\a.txt" -Value 'one' -Encoding ASCII
Set-Content -LiteralPath "$root\drivers\a.inf" -Value 'driver' -Encoding ASCII
$env:RUSTBACKUP_REPO_PASSWORD = 'k7m2x-9qwer-tyupa-sdfgh-jkzxc'
$env:RUSTBACKUP_NAS_PASSWORD = 'Nas-Test-4713!'

if (-not $Nfs) {
# --- SFTP ---
$server = Start-Process $rclone -PassThru -WindowStyle Hidden -ArgumentList 'serve', 'sftp', "$root\sftp", '--addr', '127.0.0.1:2023', '--user', 'rbsftp', '--pass', $env:RUSTBACKUP_NAS_PASSWORD
Start-Sleep -Seconds 3
Invoke-Svc @('configure', '--repository', '""', '--source', "$root\src", '--nas', '127.0.0.1', 'Backup', 'rbsftp', '--protocol', 'sftp', '--port', '2023')
Test-Everything 'sftp' "$root\sftp\Backup"
Invoke-Svc @('open-storage')
Invoke-Svc @('drivers', 'push', "$root\drivers")
Invoke-Svc @('drivers', 'pull', "$root\pulled")
Assert (Test-Path "$root\pulled\$pc\a.inf") 'sftp: drivers for the restore USB go there and back'
Stop-Process -Id $server.Id
Write-Host 'SFTP test OK'
return
}

# --- NFS, next to a Windows share of the same name that this PC may not open ---
Install-WindowsFeature FS-NFS-Service | Out-Host
New-NfsShare -Name RBNFS -Path "$root\nfs" -Authentication sys -EnableAnonymousAccess $true -AnonymousUid -2 -AnonymousGid -2 -Permission readwrite | Out-Host
icacls "$root\nfs" /grant '*S-1-1-0:(OI)(CI)F' '*S-1-5-7:(OI)(CI)F' | Out-Null
New-SmbShare -Name RBNFS -Path "$root\sftp" -NoAccess Everyone | Out-Null
Invoke-Svc @('configure', '--repository', '""', '--source', "$root\src", '--nas', '127.0.0.1', 'RBNFS', '""', '--protocol', 'nfs')
Test-Everything 'nfs' "$root\nfs"
Write-Host 'NFS test OK'
