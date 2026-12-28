#requires -Version 5.1
#requires -RunAsAdministrator
# Installs or updates rustbackup from the folder this script is in.
# ASCII only: Windows PowerShell 5.1 misreads other characters without a BOM.
param(
    # Use this restic.exe instead of downloading the current release
    [string]$ResticExe,
    [switch]$NoWimlib
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$App    = Join-Path $env:ProgramFiles 'rustbackup'
$Tools  = Join-Path $App 'tools'
$Data   = Join-Path $env:ProgramData 'rustbackup'
$Legacy = Join-Path $env:ProgramData 'LaptopBackup'
$Svc    = Join-Path $App 'rustbackup-service.exe'

if (-not [Environment]::Is64BitOperatingSystem) { throw 'rustbackup needs 64-bit Windows.' }
$Files  = 'rustbackup.exe', 'rustbackup-service.exe', 'rustbackup-restore.exe', 'restore-usb.ps1'
foreach ($exe in $Files) {
    if (-not (Test-Path -LiteralPath (Join-Path $PSScriptRoot $exe))) { throw "$exe must be next to this script." }
}

function Invoke-Svc([string[]]$Arguments) {
    & $Svc $Arguments
    if ($LASTEXITCODE -ne 0) { throw "rustbackup-service $($Arguments[0]) failed." }
}

function Get-Verified([string]$Url, [string]$File, [string]$Sha256) {
    Invoke-WebRequest $Url -OutFile $File -UseBasicParsing
    if ((Get-FileHash -LiteralPath $File -Algorithm SHA256).Hash -ne $Sha256) { throw "Checksum mismatch: $Url" }
}

function Install-Restic([string]$Temp) {
    $target = Join-Path $Tools 'restic.exe'
    if ($ResticExe) { Copy-Item -LiteralPath $ResticExe -Destination $target -Force; return }
    $rel  = Invoke-RestMethod 'https://api.github.com/repos/restic/restic/releases/latest' -UseBasicParsing
    $zip  = $rel.assets | Where-Object { $_.name -like 'restic_*_windows_amd64.zip' } | Select-Object -First 1
    $sums = $rel.assets | Where-Object { $_.name -eq 'SHA256SUMS' } | Select-Object -First 1
    if (-not $zip -or -not $sums) { throw 'The restic release was not found on GitHub.' }
    $list = Join-Path $Temp 'SHA256SUMS'
    Invoke-WebRequest $sums.browser_download_url -OutFile $list -UseBasicParsing
    $line = Get-Content -LiteralPath $list | Where-Object { $_ -match ([regex]::Escape($zip.name) + '$') } | Select-Object -First 1
    if (-not $line) { throw 'The restic checksum is missing.' }
    $file = Join-Path $Temp $zip.name
    Get-Verified $zip.browser_download_url $file ($line -split '\s+')[0]
    Expand-Archive -LiteralPath $file -DestinationPath $Temp -Force
    $exe = Get-ChildItem -LiteralPath $Temp -Filter 'restic_*_windows_amd64.exe' | Select-Object -First 1
    Copy-Item -LiteralPath $exe.FullName -Destination $target -Force
    Write-Host "restic $($rel.tag_name): checksum OK"
}

function Install-Wimlib([string]$Temp) {
    $dir = Join-Path $Tools 'wimlib'
    if (Test-Path -LiteralPath (Join-Path $dir 'wimlib-imagex.exe')) { return }
    $file = Join-Path $Temp 'wimlib.zip'
    Get-Verified 'https://wimlib.net/downloads/wimlib-1.14.5-windows-x86_64-bin.zip' $file '2f446d6fa3866582175f1a22a7be198eeee0aec7aba5b4e04ad25c99eae2d265'
    Expand-Archive -LiteralPath $file -DestinationPath $dir -Force
    Write-Host 'wimlib 1.14.5: checksum OK'
}

$old = Get-Service rustbackup -ErrorAction SilentlyContinue
$temp = Join-Path $env:TEMP ('rustbackup-' + [Guid]::NewGuid())
New-Item -ItemType Directory -Path $Tools, $temp -Force | Out-Null
try {
    # A running job ends here and continues after the update
    if ($old) { Stop-Service rustbackup -Force }
    Get-Process rustbackup -ErrorAction SilentlyContinue | Stop-Process -Force
    foreach ($exe in $Files) {
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot $exe) -Destination $App -Force
    }
    Install-Restic $temp
    if (-not $NoWimlib) { Install-Wimlib $temp }
} finally {
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}

$hasConfig = Test-Path -LiteralPath (Join-Path $Data 'config.json')
if (-not $hasConfig -and (Test-Path -LiteralPath (Join-Path $Legacy 'config.json'))) {
    Invoke-Svc @('import-laptopbackup')
}
if (Get-ScheduledTask -TaskName LaptopBackup -ErrorAction SilentlyContinue) {
    # A job that runs right now is not stopped. rustbackup waits for it.
    Disable-ScheduledTask -TaskName LaptopBackup | Out-Null
    Write-Host 'The LaptopBackup task will not start again. rustbackup takes over.'
}

if ($old) { Start-Service rustbackup; Write-Host 'The service was updated and is running.' }
else { Invoke-Svc @('install') }

$link = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\rustbackup.lnk'
$shell = New-Object -ComObject WScript.Shell
$s = $shell.CreateShortcut($link)
$s.TargetPath = Join-Path $App 'rustbackup.exe'
$s.WorkingDirectory = $App
$s.Save()
Write-Host 'Done. Open "rustbackup" from the Start menu.'
