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
$large = 'Display', 'MEDIA', 'AudioProcessingObject', 'ComputeAccelerator', 'Extension', 'SoftwareComponent', 'Printer', 'PrintQueue', 'Camera', 'Image'
$there = (Get-ChildItem "$root\share\restore-kit\drivers" -Recurse -Filter *.inf).Name
foreach ($d in Get-WindowsDriver -Online) {
    $name = Split-Path $d.OriginalFileName -Leaf
    if ($large -notcontains $d.ClassName) { Assert ($there -contains $name) "driver $name ($($d.ClassName))" }
}

# --- a PC whose recovery system is not where Windows says ---
$wimlib = "$app\tools\wimlib\wimlib-imagex.exe"
$found = "$env:ProgramData\rustbackup\usb\boot.wim"
$first = Invoke-Script '-TestRecovery'
Assert ($first.code -eq 0) 'the recovery system is found'
$keep = "$root\keep.wim"
Move-Item $found $keep
$sum = (Get-FileHash $keep).Hash
$real = "$env:SystemRoot\System32\Recovery\Winre.wim"
$had = Test-Path $real
if ($had) { takeown /f $real | Out-Null; icacls $real /grant '*S-1-5-32-544:F' | Out-Null; attrib -s -h -r $real; Move-Item $real "$root\real.wim" }
reagentc /disable | Out-Host
if (Test-Path $real) { attrib -s -h -r $real; Move-Item $real "$root\off.wim" }
$none = Invoke-Script '-TestRecovery'
Assert ($none.code -eq 1 -and $none.reports[-1].error -eq 'no-recovery-system') 'a missing recovery system is said'
$none = Invoke-Script '-TestDisk', "$disk"
Assert ($none.reports[-1].error -eq 'no-recovery-system' -and @($none.reports | Where-Object { $_.step }).Count -eq 1) 'it is said in the first step'

$other = "$root\recovery.vhdx"
Set-Content "$root\recovery.txt" "create vdisk file=$other maximum=4000 type=expandable", 'attach vdisk', 'convert gpt',
    'create partition primary', 'format quick fs=ntfs', 'assign letter=R'
diskpart /s "$root\recovery.txt" | Out-Host
New-Item -ItemType Directory 'R:\Recovery\WindowsRE' -Force | Out-Null
Set-Content 'R:\Recovery\WindowsRE\Winre.wim' 'damaged'
$none = Invoke-Script '-TestRecovery'
Assert ($none.code -eq 1) 'a damaged recovery system is not used'
Copy-Item $keep 'R:\Recovery\WindowsRE\Winre.wim' -Force
$number = (Get-DiskImage -ImagePath $other | Get-Disk).Number
$part = Get-Partition -DriveLetter R
Set-Content "$root\hide.txt" "select disk $number", "select partition $($part.PartitionNumber)", 'remove letter=R',
    'set id=de94bba4-06d1-4d40-a16a-bfd50179d6ac', 'gpt attributes=0x8000000000000001'
diskpart /s "$root\hide.txt" | Out-Host
$hidden = Invoke-Script '-TestRecovery'
Assert ($hidden.code -eq 0 -and (Get-FileHash $found).Hash -eq $sum) 'it is found on a hidden partition'
$now = Get-Partition -DiskNumber $number -PartitionNumber $part.PartitionNumber
Assert (-not ($now.AccessPaths -match 'winre-partition')) 'the hidden partition is hidden again'
Dismount-DiskImage -ImagePath $other | Out-Null

$setup = "$root\setup"
New-Item -ItemType Directory "$setup\Windows\System32\Recovery" -Force | Out-Null
Copy-Item $keep "$setup\Windows\System32\Recovery\Winre.wim"
New-Item -ItemType Directory "$root\iso\sources" -Force | Out-Null
subst S: "$root\iso"
& $wimlib capture $setup "$root\iso\sources\install.esd" Setup --solid --compress=LZMS:20 --quiet
if ($LASTEXITCODE -ne 0) { throw 'capture failed' }
$iso = Invoke-Script '-TestRecovery'
Assert ($iso.code -eq 0 -and (Get-FileHash $found).Hash -eq $sum) 'it is found in an opened Windows ISO'

# Drivers of another PC: one that FAT32 cannot hold, a good one and one for sound
$old = "$root\share\restore-kit\drivers\OLDPC"
foreach ($d in @('big', 'System'), @('good', 'System'), @('sound', 'AudioProcessingObject')) {
    $dir = New-Item -ItemType Directory "$old\$($d[0]).inf_amd64_0123456789abcdef" -Force
    Set-Content "$dir\$($d[0]).inf" '[Version]', "Class = $($d[1])"
}
Set-Content "$old\computer.json" '{"computer":"OLDPC","model":"Old"}'
$big = "$old\big.inf_amd64_0123456789abcdef\big.sys"
Set-Content $big ''
fsutil sparse setflag $big | Out-Null
$f = [IO.File]::OpenWrite($big); $f.SetLength(4200MB); $f.Dispose()

# The stick itself is made from that one
$made = Invoke-Script '-TestDisk', "$disk"
Assert-Steps $made 12
Assert (@($made.reports | Where-Object { $null -ne $_.percent }).Count -ge 6) 'the long steps show a percentage'
subst S: /d
if ($had) { Move-Item "$root\real.wim" $real }
$u = (Get-Partition -DiskNumber $disk | Where-Object { [int][char]$_.DriveLetter }).DriveLetter
$skipped = @($made.reports | Where-Object { $_.skipped -eq 'big.inf' })
Assert ($skipped.Count -eq 1 -and $skipped[0].reason -match '\(0x[0-9A-F]{8}\)') 'a driver that cannot be copied is left out, with the cause'
$kit = "${u}:\restore-kit\drivers\OLDPC"
Assert ((Test-Path "$kit\good.inf_amd64_0123456789abcdef\good.inf") -and (Test-Path "$kit\computer.json")) 'the next driver is there'
Assert (-not (Test-Path "$kit\sound.inf_amd64_0123456789abcdef")) 'sound is left out'
Assert (Select-String "$env:ProgramData\rustbackup\usb\usb.log" -Pattern 'big.inf' -Quiet) 'the log keeps the cause'
foreach ($f in 'EFI\Boot\bootx64.efi', 'EFI\Microsoft\Boot\BCD', 'boot\boot.sdi', 'sources\boot.wim', 'rustbackup-usb.tag', "restore-kit\drivers\$env:COMPUTERNAME\computer.json") {
    Assert (Test-Path "${u}:\$f") $f
}
$files = & "$app\tools\wimlib\wimlib-imagex.exe" dir "${u}:\sources\boot.wim" 1 --path=/rustbackup
Assert ($files -match 'rustbackup-restore.exe') 'the boot image has the restore program'
Dismount-DiskImage -ImagePath $vhd | Out-Null
Write-Host 'USB test OK'
