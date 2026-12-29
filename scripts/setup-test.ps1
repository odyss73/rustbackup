#requires -RunAsAdministrator
# For CI: installs, updates and removes rustbackup with rustbackup-setup.exe.
param([switch]$Update, [switch]$Uninstall)
$ErrorActionPreference = 'Stop'
$app = Join-Path $env:ProgramFiles 'rustbackup'
$svc = Join-Path $app 'rustbackup-service.exe'
$data = Join-Path $env:ProgramData 'rustbackup'
$log = "$env:TEMP\rustbackup-setup.log"
function Assert($Ok, [string]$What) { if (-not $Ok) { throw "FAILED: $What" }; Write-Host "ok: $What" }
function Get-Entry {
    Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\rustbackup_is1' -ErrorAction SilentlyContinue
}
function Invoke-Silent([string]$Exe) {
    $p = Start-Process $Exe -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=$log" -PassThru
    $null = $p.Handle
    if (-not $p.WaitForExit(180000)) { Get-Content $log; throw "$Exe does not end." }
    if ($p.ExitCode -ne 0) { Get-Content $log; throw "$Exe ended with $($p.ExitCode)." }
}

if ($Uninstall) {
    Invoke-Silent ((Get-Entry).UninstallString.Trim('"'))
    for ($i = 0; $i -lt 30 -and (Test-Path $app); $i++) { Start-Sleep -Seconds 1 }
    Assert (-not (Get-Service rustbackup -ErrorAction SilentlyContinue)) 'the service is gone'
    Assert (-not (Test-Path $app)) 'the program folder is gone'
    Assert (Test-Path "$data\config.json") 'the settings are still there'
    return
}
if ($Update) {
    $config = (Get-FileHash "$data\config.json").Hash
    $before = ((& $svc status) -join "`n" | ConvertFrom-Json).history
    $start = (Get-CimInstance Win32_Service -Filter "Name='rustbackup'").ProcessId
}
Invoke-Silent (Resolve-Path rustbackup-setup.exe).Path
for ($i = 0; $i -lt 20 -and (Get-Service rustbackup).Status -ne 'Running'; $i++) { Start-Sleep -Seconds 1 }
Assert ((Get-Service rustbackup).Status -eq 'Running') 'the service runs'
Start-Sleep -Seconds 2
$s = (& $svc status) -join "`n" | ConvertFrom-Json
Assert ((Get-Entry).DisplayVersion -eq $s.version) "Windows lists version $($s.version)"
foreach ($f in 'rustbackup.exe', 'rustbackup-restore.exe', 'restore-usb.ps1', 'tools\restic.exe', 'tools\rclone.exe', 'tools\wimlib\wimlib-imagex.exe') {
    Assert (Test-Path "$app\$f") $f
}
Assert (Test-Path "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\rustbackup.lnk") 'the Start menu entry'
if ($Update) {
    Assert ((Get-CimInstance Win32_Service -Filter "Name='rustbackup'").ProcessId -ne $start) 'the service was restarted'
    Assert ((Get-FileHash "$data\config.json").Hash -eq $config) 'the settings stayed'
    Assert ($s.history.files_ok -eq $before.files_ok) 'the history stayed'
}
if ($Update) {
    # The button of the panel. The runner is an administrator already
    Stop-Service rustbackup
    $p = Start-Process "$app\rustbackup.exe" -ArgumentList '--start-service' -PassThru
    $null = $p.Handle
    Assert ($p.WaitForExit(30000) -and $p.ExitCode -eq 0) 'the panel starts the service'
    Assert ((Get-Service rustbackup).Status -in 'Running', 'StartPending') 'it runs again'
}
