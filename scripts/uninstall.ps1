#requires -Version 5.1
#requires -RunAsAdministrator
# Removes the program. Settings, logs and backups stay unless -RemoveSettings is given.
param([switch]$RemoveSettings)
$ErrorActionPreference = 'Stop'
$App = Join-Path $env:ProgramFiles 'rustbackup'
Get-Process rustbackup -ErrorAction SilentlyContinue | Stop-Process -Force
if (Get-Service rustbackup -ErrorAction SilentlyContinue) {
    & (Join-Path $App 'rustbackup-service.exe') uninstall
    if ($LASTEXITCODE -ne 0) { throw 'The service could not be removed.' }
}
Start-Sleep -Seconds 1
Remove-Item -LiteralPath $App -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath (Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\rustbackup.lnk') -Force -ErrorAction SilentlyContinue
if ($RemoveSettings) { Remove-Item -LiteralPath (Join-Path $env:ProgramData 'rustbackup') -Recurse -Force }
Write-Host 'rustbackup was removed. The backups were not touched.'
