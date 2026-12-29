#requires -RunAsAdministrator
# For CI, after restore-test.ps1: creates the restore stick on a virtual disk.
$ErrorActionPreference = 'Stop'
$app = Join-Path $env:ProgramFiles 'rustbackup'
$root = 'C:\rb-restore-test'
function Assert($Ok, [string]$What) { if (-not $Ok) { throw "FAILED: $What" }; Write-Host "ok: $What" }

& "$app\rustbackup-service.exe" pause
$env:RUSTBACKUP_NAS_PASSWORD = 'Nas-Test-4711!'
$env:RUSTBACKUP_REPO_PASSWORD = 'third computer password'
& "$app\rustbackup-service.exe" configure --nas 127.0.0.1 RBTEST rbnas --repository runner --source $root\usb
if ($LASTEXITCODE -ne 0) { throw 'configure failed' }

$vhd = "$root\stick.vhd"
Set-Content "$root\stick.txt" "create vdisk file=$vhd maximum=8000 type=expandable", 'attach vdisk'
diskpart /s "$root\stick.txt" | Out-Host
Start-Sleep -Seconds 3
$disk = (Get-DiskImage -ImagePath $vhd | Get-Disk).Number
function Invoke-Script([string[]]$Arguments) {
    # Every line has to be a report: the panel shows nothing else
    $lines = @(powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$app\restore-usb.ps1" @Arguments)
    $code = $LASTEXITCODE
    $lines | ForEach-Object { Write-Host "  $_" }
    return @{ code = $code; reports = @($lines | ForEach-Object { $_ | ConvertFrom-Json }) }
}
function Assert-Steps($Run, [int]$Count) {
    if ($Run.code -ne 0) { throw 'restore-usb.ps1 failed' }
    $steps = @($Run.reports | Where-Object { $_.step })
    Assert ($steps.Count -eq $Count -and $steps[-1].number -eq $Count -and $steps[-1].of -eq $Count) "$Count steps were shown"
    Assert (@($Run.reports)[-1].finished) 'the last report says that it is done'
}
$list = Invoke-Script '-ListSticks'
Assert ($list.code -eq 0 -and $null -ne $list.reports[0].sticks) 'the sticks are listed'
$no = Invoke-Script '-Disk', "$disk", '-Id', 'ab'
Assert ($no.code -eq 1 -and $no.reports[-1].error -match 'Nothing was erased') 'a disk that is not a listed stick is refused'
$saved = Invoke-Script '-ExportDrivers'
Assert-Steps $saved 4
Assert ($saved.reports[-1].drivers -gt 0) 'drivers were saved'
$large = 'Display', 'MEDIA', 'Extension', 'SoftwareComponent', 'Printer', 'PrintQueue', 'Camera', 'Image'
$there = (Get-ChildItem "$root\share\restore-kit\drivers" -Recurse -Filter *.inf).Name
foreach ($d in Get-WindowsDriver -Online) {
    $name = Split-Path $d.OriginalFileName -Leaf
    if ($large -notcontains $d.ClassName) { Assert ($there -contains $name) "driver $name ($($d.ClassName))" }
}
$made = Invoke-Script '-TestDisk', "$disk"
Assert-Steps $made 11
Assert (@($made.reports | Where-Object { $null -ne $_.percent }).Count -ge 6) 'the long steps show a percentage'
$u = (Get-Partition -DiskNumber $disk | Where-Object { [int][char]$_.DriveLetter }).DriveLetter
foreach ($f in 'EFI\Boot\bootx64.efi', 'EFI\Microsoft\Boot\BCD', 'boot\boot.sdi', 'sources\boot.wim', 'rustbackup-usb.tag', "restore-kit\drivers\$env:COMPUTERNAME\computer.json") {
    Assert (Test-Path "${u}:\$f") $f
}
$files = & "$app\tools\wimlib\wimlib-imagex.exe" dir "${u}:\sources\boot.wim" 1 --path=/rustbackup
Assert ($files -match 'rustbackup-restore.exe') 'the boot image has the restore program'
Dismount-DiskImage -ImagePath $vhd | Out-Null
Write-Host 'USB test OK'
