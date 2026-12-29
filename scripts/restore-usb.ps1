#requires -Version 5.1
#requires -RunAsAdministrator
# Creates the USB stick that restores any PC of this storage, or saves the drivers of
# this PC for it (-ExportDrivers). Runs from the folder rustbackup is installed in.
# ASCII only: Windows PowerShell 5.1 misreads other characters without a BOM.
param(
    [switch]$ExportDrivers,
    # Keep the window open at the end
    [switch]$Pause,
    # For the automatic tests: write to this virtual disk instead of a USB stick
    [int]$TestDisk = -1
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$App   = $PSScriptRoot
$Svc   = Join-Path $App 'rustbackup-service.exe'
$Work  = Join-Path $env:ProgramData 'rustbackup\usb'
$Mount = Join-Path $Work 'mount'
$Wim   = Join-Path $Work 'boot.wim'

function Invoke-Checked([string]$Exe, [string[]]$Arguments) {
    # Tools may write to stderr; that must not become a terminating error
    $ErrorActionPreference = 'Continue'
    $out = & $Exe $Arguments 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) { throw "$(Split-Path $Exe -Leaf) failed: $out" }
    return $out
}

function Copy-Tree([string]$From, [string]$To, [switch]$Mirror) {
    $mode = if ($Mirror) { '/MIR' } else { '/E' }
    & robocopy.exe $From $To $mode /R:2 /W:2 /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "Copying $From to $To failed." }
}

function Open-Storage {
    # The service program connects this session to the share, so no password comes here
    return Invoke-Checked $Svc @('open-storage') | ConvertFrom-Json
}

function Save-Drivers($Storage) {
    Write-Host '--- Saving the drivers of this PC ---'
    $tmp = Join-Path $Work 'export'
    if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Recurse -Force }
    New-Item -ItemType Directory -Path $tmp -Force | Out-Null
    Export-WindowsDriver -Online -Destination $tmp | Out-Null
    # Network drivers that came with Windows itself are not part of that export
    $inbox = Get-CimInstance Win32_PnPSignedDriver | Where-Object {
        $_.DeviceClass -eq 'NET' -and $_.InfName -and $_.InfName -notlike 'oem*' -and $_.DeviceID -match '^(PCI|USB)'
    }
    foreach ($d in $inbox) {
        Get-ChildItem (Join-Path $env:SystemRoot 'System32\DriverStore\FileRepository') -Directory -Filter ($d.InfName + '_amd64_*') |
            ForEach-Object { Copy-Item -LiteralPath $_.FullName -Destination $tmp -Recurse -Force }
    }
    # The same value the USB stick reads, to recognise this model
    $model = "$((Get-ItemProperty 'HKLM:\HARDWARE\DESCRIPTION\System\BIOS').SystemProductName)".Trim()
    [ordered]@{ computer = $env:COMPUTERNAME; model = $model } | ConvertTo-Json |
        Set-Content -LiteralPath (Join-Path $tmp 'computer.json') -Encoding UTF8
    $n = @(Get-ChildItem -LiteralPath $tmp -Recurse -File -Filter *.inf).Count
    if ($Storage.root) {
        $dest = Join-Path $Storage.root "restore-kit\drivers\$env:COMPUTERNAME"
        New-Item -ItemType Directory -Path $dest -Force | Out-Null
        Copy-Tree $tmp $dest -Mirror
    } else { Invoke-Checked $Svc @('drivers', 'push', $tmp) | Out-Null }
    Remove-Item -LiteralPath $tmp -Recurse -Force
    Write-Host "DRIVERS SAVED for $env:COMPUTERNAME ($model): $n"
}

function Copy-WinRe {
    # The recovery system that belongs to this Windows. Nothing has to be downloaded.
    $direct = Join-Path $env:SystemRoot 'System32\Recovery\Winre.wim'
    if (Test-Path -LiteralPath $direct) { Copy-Item -LiteralPath $direct -Destination $Wim -Force }
    else {
        $info = (& reagentc.exe /info) -join "`n"
        if ($info -notmatch 'harddisk(\d+)\\partition(\d+)(\\[^\r\n]+)') { throw 'Windows RE was not found on this PC (reagentc /info).' }
        $disk = [int]$Matches[1]; $number = [int]$Matches[2]; $dir = $Matches[3].Trim()
        $part = Get-Partition -DiskNumber $disk -PartitionNumber $number
        if ([int][char]$part.DriveLetter) {
            Copy-Item -LiteralPath ('{0}:{1}\Winre.wim' -f $part.DriveLetter, $dir) -Destination $Wim -Force
        } else {
            $mnt = Join-Path $Work 'winre-partition'
            New-Item -ItemType Directory -Path $mnt -Force | Out-Null
            $part | Add-PartitionAccessPath -AccessPath $mnt
            try { Copy-Item -LiteralPath ($mnt + $dir + '\Winre.wim') -Destination $Wim -Force }
            finally { $part | Remove-PartitionAccessPath -AccessPath $mnt }
        }
    }
    (Get-Item -LiteralPath $Wim -Force).Attributes = 'Normal'
}

function Test-StartDriver([string]$Inf) {
    # Only network and storage drivers are needed to start and to reach the NAS
    Select-String -LiteralPath $Inf -Pattern '^\s*Class\s*=\s*"?(Net|SCSIAdapter|HDC)"?\s*(;.*)?$' -Quiet
}

function New-BootImage($Storage, [string]$Drivers) {
    Write-Host '--- Building the boot image (several minutes) ---'
    if (Get-WindowsImage -Mounted | Where-Object { $_.Path -eq $Mount }) { Dismount-WindowsImage -Path $Mount -Discard | Out-Null }
    New-Item -ItemType Directory -Path $Mount -Force | Out-Null
    Copy-WinRe
    Mount-WindowsImage -ImagePath $Wim -Index 1 -Path $Mount | Out-Null
    $saved = $false
    try {
        $sys = Join-Path $Mount 'Windows\System32'
        # Wi-Fi needs these, and Windows RE does not always have them
        foreach ($dll in 'dmcmnutils.dll', 'mdmpostprocessevaluator.dll', 'mdmregistration.dll') {
            $from = Join-Path $env:SystemRoot "System32\$dll"
            if ((Test-Path -LiteralPath $from) -and -not (Test-Path -LiteralPath (Join-Path $sys $dll))) { Copy-Item -LiteralPath $from -Destination $sys }
        }
        Invoke-Checked dism.exe @("/Image:$Mount", '/Set-ScratchSpace:512') | Out-Null
        # -File, because the names of driver folders can end in .inf too
        foreach ($inf in Get-ChildItem -LiteralPath $Drivers -Recurse -File -Filter *.inf | Where-Object { Test-StartDriver $_.FullName }) {
            try { Add-WindowsDriver -Path $Mount -Driver $inf.FullName | Out-Null; Write-Host "  driver OK: $($inf.Name)" }
            catch { Write-Host "  driver skipped: $($inf.Name) ($($_.Exception.Message))" }
        }
        $dir = Join-Path $Mount 'rustbackup'
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
        Copy-Item -LiteralPath (Join-Path $App 'rustbackup-restore.exe'), (Join-Path $App 'tools\restic.exe') -Destination $dir -Force
        Copy-Item -LiteralPath (Join-Path $App 'tools\wimlib') -Destination $dir -Recurse -Force
        # Everything on the stick is loaded into memory, so this large program goes only where it is needed
        if ($Storage.nas -and $Storage.nas.protocol -ne 'smb') { Copy-Item -LiteralPath (Join-Path $App 'tools\rclone.exe') -Destination $dir -Force }
        [ordered]@{ nas = $Storage.nas } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $dir 'config.json') -Encoding UTF8
        $shell = Join-Path $sys 'winpeshl.ini'
        if (Test-Path -LiteralPath $shell) {
            Invoke-Checked icacls.exe @($shell, '/setowner', '*S-1-5-32-544', '/Q') | Out-Null
            Invoke-Checked icacls.exe @($shell, '/grant', '*S-1-5-32-544:F', '/Q') | Out-Null
            (Get-Item -LiteralPath $shell -Force).Attributes = 'Normal'
        }
        Set-Content -LiteralPath $shell -Value '[LaunchApps]', '%SYSTEMDRIVE%\rustbackup\rustbackup-restore.exe' -Encoding ASCII
        Dismount-WindowsImage -Path $Mount -Save | Out-Null
        $saved = $true
    } finally {
        if (-not $saved) { Dismount-WindowsImage -Path $Mount -Discard -ErrorAction SilentlyContinue | Out-Null }
    }
    Write-Host ('Boot image ready: {0:N0} MB' -f ((Get-Item -LiteralPath $Wim).Length / 1e6))
}

function Select-Stick {
    if ($TestDisk -ge 0) {
        $d = Get-Disk -Number $TestDisk
        if ($d.BusType -ne 'File Backed Virtual') { throw '-TestDisk accepts virtual disks only.' }
        return $d
    }
    Write-Host ''
    Write-Host '--- USB sticks connected now ---'
    $usb = @(Get-Disk | Where-Object { $_.BusType -eq 'USB' -and $_.Size -ge 7e9 -and -not $_.IsBoot -and -not $_.IsSystem })
    if ($usb.Count -eq 0) { throw 'No USB stick of 8 GB or more. Connect it and start again.' }
    $sizeCol = @{ n = 'SizeGB'; e = { [int]($_.Size / 1e9) } }
    $letterCol = @{ n = 'Letters'; e = { ($_ | Get-Partition -ErrorAction SilentlyContinue | Where-Object { [int][char]$_.DriveLetter } | ForEach-Object { $_.DriveLetter }) -join ' ' } }
    $usb | Format-Table -AutoSize -Property @('Number', 'FriendlyName', $sizeCol, $letterCol) | Out-Host
    $n = Read-Host 'Number of the USB stick to use'
    $stick = $usb | Where-Object { "$($_.Number)" -eq $n } | Select-Object -First 1
    if (-not $stick) { throw 'That number is not in the list. Nothing was erased.' }
    Write-Host ('EVERYTHING on {0} ({1} GB) will be PERMANENTLY ERASED.' -f $stick.FriendlyName, [int]($stick.Size / 1e9))
    if ((Read-Host "Type ERASE $n to continue") -cne "ERASE $n") { throw 'Cancelled. Nothing was erased.' }
    return $stick
}

function New-BootMenu([string]$File) {
    Get-ChildItem -LiteralPath $Work -Filter 'BCD*' -Force | Remove-Item -Force
    $b = Join-Path $env:SystemRoot 'System32\bcdedit.exe'
    Invoke-Checked $b @('/createstore', $File) | Out-Null
    $store = '/store', $File
    Invoke-Checked $b ($store + @('/create', '{bootmgr}', '/d', 'Boot Manager')) | Out-Null
    Invoke-Checked $b ($store + @('/create', '{ramdiskoptions}', '/d', 'Ramdisk')) | Out-Null
    Invoke-Checked $b ($store + @('/set', '{ramdiskoptions}', 'ramdisksdidevice', 'boot')) | Out-Null
    Invoke-Checked $b ($store + @('/set', '{ramdiskoptions}', 'ramdisksdipath', '\boot\boot.sdi')) | Out-Null
    $made = Invoke-Checked $b ($store + @('/create', '/d', 'rustbackup restore', '/application', 'osloader'))
    if ($made -notmatch '\{[0-9a-fA-F-]{36}\}') { throw 'bcdedit gave no loader id.' }
    $id = $Matches[0]
    $ram = 'ramdisk=[boot]\sources\boot.wim,{ramdiskoptions}'
    $values = @('device', $ram), @('osdevice', $ram), @('path', '\windows\system32\boot\winload.efi'),
        @('systemroot', '\windows'), @('winpe', 'yes'), @('detecthal', 'yes')
    foreach ($v in $values) { Invoke-Checked $b ($store + @('/set', $id, $v[0], $v[1])) | Out-Null }
    foreach ($v in @('default', $id), @('displayorder', $id), @('timeout', '0')) {
        Invoke-Checked $b ($store + @('/set', '{bootmgr}', $v[0], $v[1])) | Out-Null
    }
}

function Write-Stick($Stick, [string]$Drivers) {
    # Building the image took minutes, so the stick is checked again right before it is erased
    $now = Get-Disk -Number $Stick.Number -ErrorAction SilentlyContinue
    if (-not $now -or $now.BusType -ne $Stick.BusType -or $now.UniqueId -ne $Stick.UniqueId -or $now.Size -ne $Stick.Size) {
        throw 'The USB stick changed meanwhile. Nothing was erased.'
    }
    $size = [int][Math]::Min(30000, [Math]::Floor($Stick.Size / 1MB) - 16)
    $script = Join-Path $Work 'diskpart.txt'
    Set-Content -LiteralPath $script -Encoding ASCII -Value "select disk $($Stick.Number)", 'online disk noerr',
        'attributes disk clear readonly noerr', 'clean', 'convert mbr noerr', "create partition primary size=$size",
        'active', 'format quick fs=fat32 label=RESTORE', 'assign', 'exit'
    Invoke-Checked diskpart.exe @('/s', $script) | Out-Null
    $letter = $null
    for ($i = 0; $i -lt 15 -and -not $letter; $i++) {
        Start-Sleep -Seconds 1
        $letter = Get-Partition -DiskNumber $Stick.Number -ErrorAction SilentlyContinue |
            Where-Object { [int][char]$_.DriveLetter } | Select-Object -First 1 -ExpandProperty DriveLetter
    }
    if (-not $letter) { throw 'Windows gave no drive letter to the USB stick.' }
    $u = "${letter}:\"

    Write-Host "--- Writing the USB stick ($u) ---"
    New-Item -ItemType Directory -Path "${u}EFI\Boot", "${u}EFI\Microsoft\Boot", "${u}boot", "${u}sources" -Force | Out-Null
    $boot = Join-Path $env:SystemRoot 'Boot'
    Copy-Item -LiteralPath "$boot\EFI\bootmgfw.efi" -Destination "${u}EFI\Boot\bootx64.efi" -Force
    Copy-Item -LiteralPath "$boot\DVD\EFI\boot.sdi" -Destination "${u}boot\boot.sdi" -Force
    if (Test-Path -LiteralPath "$boot\Fonts") { Copy-Item -LiteralPath "$boot\Fonts" -Destination "${u}EFI\Microsoft\Boot" -Recurse -Force }
    Copy-Item -LiteralPath $Wim -Destination "${u}sources\boot.wim" -Force
    Copy-Tree $Drivers "${u}restore-kit\drivers"
    Set-Content -LiteralPath "${u}rustbackup-usb.tag" -Value 'rustbackup restore USB' -Encoding ASCII
    $bcd = Join-Path $Work 'BCD'
    New-BootMenu $bcd
    Copy-Item -LiteralPath $bcd -Destination "${u}EFI\Microsoft\Boot\BCD" -Force

    Write-Host 'Verifying ...'
    if ((Get-FileHash -LiteralPath $Wim).Hash -ne (Get-FileHash -LiteralPath "${u}sources\boot.wim").Hash) {
        throw 'The USB stick did not keep the data correctly. Use another one.'
    }
    Write-Host "USB READY ($u). It contains no passwords."
}

function New-Stick {
    if (-not (Test-Path -LiteralPath (Join-Path $App 'tools\wimlib\wimlib-imagex.exe'))) { throw 'wimlib is missing. Install rustbackup again.' }
    $storage = Open-Storage
    # Refreshes this PC every time, so that one forgotten step does not matter here
    Save-Drivers $storage
    $drivers = Join-Path $Work 'drivers'
    if (Test-Path -LiteralPath $drivers) { Remove-Item -LiteralPath $drivers -Recurse -Force }
    New-Item -ItemType Directory -Path $drivers -Force | Out-Null
    if ($storage.root) { Copy-Tree (Join-Path $storage.root 'restore-kit\drivers') $drivers -Mirror }
    else { Invoke-Checked $Svc @('drivers', 'pull', $drivers) | Out-Null }
    Write-Host 'The stick will know the hardware of:'
    Get-ChildItem -LiteralPath $drivers -Directory | ForEach-Object { Write-Host "  $($_.Name)" }
    $stick = Select-Stick
    New-BootImage $storage $drivers
    Write-Stick $stick $drivers
    Remove-Item -LiteralPath $Wim, $drivers -Recurse -Force -ErrorAction SilentlyContinue
}

$failed = $false
try {
    if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64') { throw 'Only 64-bit Intel and AMD PCs are supported.' }
    New-Item -ItemType Directory -Path $Work -Force | Out-Null
    if ($ExportDrivers) { Save-Drivers (Open-Storage) } else { New-Stick }
} catch {
    $failed = $true
    Write-Host ''
    Write-Host "STOPPED: $($_.Exception.Message)" -ForegroundColor Red
}
if ($Pause) { Read-Host 'Press Enter to close' | Out-Null }
if ($failed) { exit 1 }
