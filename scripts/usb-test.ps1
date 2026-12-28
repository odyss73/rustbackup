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
powershell -ExecutionPolicy Bypass -File "$app\restore-usb.ps1" -TestDisk $disk
if ($LASTEXITCODE -ne 0) { throw 'restore-usb.ps1 failed' }
$u = (Get-Partition -DiskNumber $disk | Where-Object { [int][char]$_.DriveLetter }).DriveLetter
foreach ($f in 'EFI\Boot\bootx64.efi', 'EFI\Microsoft\Boot\BCD', 'boot\boot.sdi', 'sources\boot.wim', 'rustbackup-usb.tag', "restore-kit\drivers\$env:COMPUTERNAME\computer.json") {
    Assert (Test-Path "${u}:\$f") $f
}
$files = & "$app\tools\wimlib\wimlib-imagex.exe" dir "${u}:\sources\boot.wim" 1 --path=/rustbackup
Assert ($files -match 'rustbackup-restore.exe') 'the boot image has the restore program'
Dismount-DiskImage -ImagePath $vhd | Out-Null
Write-Host 'USB test OK'
