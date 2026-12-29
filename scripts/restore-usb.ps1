#requires -Version 5.1
#requires -RunAsAdministrator
# Creates the USB stick that restores any PC of this storage (-Disk, -Id), saves the drivers
# of this PC for it (-ExportDrivers) or lists the sticks (-ListSticks). The panel runs it
# without a window: it asks nothing and reports in lines of JSON, see crates/gui/src/usb.rs.
# ASCII only: Windows PowerShell 5.1 misreads other characters without a BOM.
param(
    [switch]$ExportDrivers,
    [switch]$ListSticks,
    # The stick to erase, as -ListSticks showed it
    [int]$Disk = -1,
    [string]$Id = '',
    # For the automatic tests: write to this virtual disk instead of a USB stick
    [int]$TestDisk = -1,
    # For the automatic tests: only look for the recovery system
    [switch]$TestRecovery
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$App   = $PSScriptRoot
$Svc   = Join-Path $App 'rustbackup-service.exe'
$Work  = Join-Path $env:ProgramData 'rustbackup\usb'
$Mount = Join-Path $Work 'mount'
$Wim   = Join-Path $Work 'boot.wim'

function Report($Values) {
    $json = ConvertTo-Json $Values -Compress -Depth 4
    # Plain ASCII, so that the code page of the console does not matter
    $json = [regex]::Replace($json, '[^ -~]', { param($c) '\u{0:x4}' -f [int]$c.Value[0] })
    # What happened stays readable after the window is closed
    if ($json -notmatch '"percent"' -and (Test-Path -LiteralPath $Work)) {
        try { Add-Content -LiteralPath (Join-Path $Work 'usb.log') -Value "$(Get-Date -Format s) $json" -Encoding ASCII } catch { }
    }
    # When the panel is gone, the work still has to end properly
    try { [Console]::Out.WriteLine($json) } catch { }
}

$StepCount = if ($ExportDrivers) { 4 } else { 12 }
$StepNumber = 0
$Clock = [Diagnostics.Stopwatch]::StartNew()

function Start-Step([string]$Name) {
    $script:StepNumber++
    Report @{ step = $Name; number = $script:StepNumber; of = $StepCount }
}

function Show-Percent([long]$Done, [long]$Total) {
    if ($Clock.ElapsedMilliseconds -lt 300 -and $Done -lt $Total) { return }
    $Clock.Restart()
    Report @{ percent = [int](100 * $Done / [Math]::Max($Total, 1)) }
}

function Invoke-Checked([string]$Exe, [string[]]$Arguments) {
    # Tools may write to stderr; that must not become a terminating error
    $ErrorActionPreference = 'Continue'
    $out = & $Exe $Arguments 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) { throw "$(Split-Path $Exe -Leaf) failed: $out" }
    return $out
}

function Copy-Tree([string]$From, [string]$To, [switch]$Mirror) {
    $mode = if ($Mirror) { '/MIR' } else { '/E' }
    for ($try = 1; ; $try++) {
        # Without the attributes: a stick with FAT32 cannot keep all of them
        $said = @(& robocopy.exe $From $To $mode /COPY:DT /DCOPY:D /R:2 /W:2 /NFL /NDL /NJH /NJS /NP | ForEach-Object { "$_".Trim() } | Where-Object { $_ })
        if ($LASTEXITCODE -lt 8) { return }
        if ($try -eq 3) { break }
        # A stick or a network that was away for a moment gets time to come back
        Start-Sleep -Seconds 5
    }
    # "2026/12/29 18:20:01 ERROR 21 (0x00000015) Copying File ...", and the next line explains the number
    $at = -1
    for ($i = 0; $i -lt $said.Count; $i++) { if ($said[$i] -match '\(0x[0-9A-Fa-f]{8}\)') { $at = $i } }
    $cause = if ($at -ge 0) { ($said[$at..[Math]::Min($at + 1, $said.Count - 1)] -join ' ') -replace '^[\d/]+ [\d:]+ ', '' } else { ($said | Select-Object -Last 2) -join ' ' }
    throw "Copying $From to $To failed. $cause"
}

function Invoke-Dism([string[]]$Arguments) {
    $ErrorActionPreference = 'Continue'
    $said = New-Object Collections.Generic.List[string]
    & dism.exe /English $Arguments 2>&1 | ForEach-Object {
        if ("$_" -match '(\d+)[.,]\d+%') { Show-Percent $Matches[1] 100 } elseif ("$_".Trim()) { $said.Add("$_".Trim()) }
    }
    if ($LASTEXITCODE -ne 0) { throw "DISM failed: $(($said | Select-Object -Last 4) -join ' ')" }
}

# Copies the given folders one by one and shows how much of them is done. With $Drive, one that
# cannot be copied is left out, as long as that drive is still there
function Copy-Folders($Folders, [scriptblock]$Target, [string]$Drive) {
    $list = @($Folders | ForEach-Object {
        @{ path = $_; bytes = [long](Get-ChildItem -LiteralPath $_ -Recurse -File -Force | Measure-Object Length -Sum).Sum }
    })
    $total = [long]0
    foreach ($f in $list) { $total += $f.bytes }
    $i = 0; $bytes = [long]0
    foreach ($f in $list) {
        # "name.inf_amd64_0123456789abcdef"
        $name = (Split-Path $f.path -Leaf) -replace '_amd64_.*$', ''
        Report @{ item = $name; done = $i; total = $list.Count; bytes = $bytes; bytes_total = $total }
        try { Copy-Tree $f.path (& $Target $f.path) }
        catch {
            if (-not $Drive) { throw }
            if (-not (Test-Path -LiteralPath "${Drive}rustbackup-usb.tag")) { throw "The USB stick disconnected while it was written. $($_.Exception.Message)" }
            Report @{ skipped = $name; reason = "$($_.Exception.Message)" }
            # Half a driver is of no use
            Remove-Item -LiteralPath (& $Target $f.path) -Recurse -Force -ErrorAction SilentlyContinue
        }
        $i++; $bytes += $f.bytes
    }
}

function Get-Class([string]$Folder) {
    foreach ($inf in Get-ChildItem -LiteralPath $Folder -File -Filter *.inf) {
        $m = Select-String -LiteralPath $inf.FullName -Pattern '^\s*Class\s*=\s*"?(\w+)' | Select-Object -First 1
        if ($m) { return $m.Matches[0].Groups[1].Value }
    }
}

# Large, and not needed to start a PC. Windows finds them itself afterwards
$TooLarge = 'Display', 'MEDIA', 'AudioProcessingObject', 'ComputeAccelerator', 'Extension', 'SoftwareComponent', 'Printer', 'PrintQueue', 'Camera', 'Image'
function Get-NeededFolders([string]$Root) {
    @(Get-ChildItem -LiteralPath $Root -Directory | Where-Object { $TooLarge -notcontains (Get-Class $_.FullName) } | ForEach-Object { $_.FullName })
}

function Open-Storage {
    # The service program connects this session to the share, so no password comes here
    return Invoke-Checked $Svc @('open-storage') | ConvertFrom-Json
}

function Save-Drivers($Storage) {
    Start-Step 'drivers-list'
    $tmp = Join-Path $Work 'export'
    if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Recurse -Force }
    New-Item -ItemType Directory -Path $tmp -Force | Out-Null
    # From the files and not from DISM or WMI: those can wait for minutes, for example while
    # Windows Update works, and say nothing. Windows keeps a copy of the .inf of each added
    # driver as oem1.inf, oem2.inf ...
    $store = Join-Path $env:SystemRoot 'System32\DriverStore\FileRepository'
    $added = @(Get-ChildItem (Join-Path $env:SystemRoot 'INF') -File -Filter 'oem*.inf')
    $sums = @{}
    foreach ($f in $added) { $sums[(Get-FileHash -LiteralPath $f.FullName).Hash] = $f.Length }
    $folders = @(Get-ChildItem (Join-Path $store '*_amd64_*\*.inf') -File |
        Where-Object { $sums.Values -contains $_.Length -and $sums.ContainsKey((Get-FileHash -LiteralPath $_.FullName).Hash) } |
        ForEach-Object { $_.DirectoryName })
    # Network drivers that came with Windows itself are not part of that list
    $folders += Get-ChildItem 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e972-e325-11ce-bfc1-08002be10318}' -ErrorAction SilentlyContinue |
        Where-Object { $_.GetValue('MatchingDeviceId') -match '^(PCI|USB)\\' } | ForEach-Object { $_.GetValue('InfPath') } |
        Where-Object { $_ -and $_ -notlike 'oem*' } | Sort-Object -Unique |
        ForEach-Object { Get-ChildItem (Join-Path $store "${_}_amd64_*") -Directory } | ForEach-Object { $_.FullName }
    $folders = @($folders | Sort-Object -Unique | Where-Object { $TooLarge -notcontains (Get-Class $_) })
    if ($added -and -not $folders) { throw 'The list of drivers could not be read.' }
    Start-Step 'drivers-copy'
    Copy-Folders $folders { param($p) Join-Path $tmp (Split-Path $p -Leaf) }
    # The same value the USB stick reads, to recognise this model
    $model = "$((Get-ItemProperty 'HKLM:\HARDWARE\DESCRIPTION\System\BIOS').SystemProductName)".Trim()
    [ordered]@{ computer = $env:COMPUTERNAME; model = $model } | ConvertTo-Json |
        Set-Content -LiteralPath (Join-Path $tmp 'computer.json') -Encoding UTF8
    $script:DriverCount = @(Get-ChildItem -LiteralPath $tmp -Recurse -File -Filter *.inf).Count
    Start-Step 'drivers-send'
    if ($Storage.root) {
        $dest = Join-Path $Storage.root "restore-kit\drivers\$env:COMPUTERNAME"
        New-Item -ItemType Directory -Path $dest -Force | Out-Null
        Copy-Folders @(Get-ChildItem -LiteralPath $tmp -Directory | ForEach-Object { $_.FullName }) { param($p) Join-Path $dest (Split-Path $p -Leaf) }
        Copy-Tree $tmp $dest -Mirror
    } else { Invoke-Checked $Svc @('drivers', 'push', $tmp) | Out-Null }
    Remove-Item -LiteralPath $tmp -Recurse -Force
}

# Copies this recovery system and says whether it can be used
function Copy-IfGood([string]$File) {
    try {
        if (-not (Test-Path -LiteralPath $File)) { return $false }
        Copy-Item -LiteralPath $File -Destination $Wim -Force
        (Get-Item -LiteralPath $Wim -Force).Attributes = 'Normal'
        # 9: 64-bit Intel and AMD
        return (Get-WindowsImage -ImagePath $Wim -Index 1).Architecture -eq 9
    } catch { return $false }
}

# Looks on one partition, which often has no letter. $Folder is where Windows says that it is
function Copy-FromPartition($Part, [string]$Folder) {
    $mnt = Join-Path $Work 'winre-partition'
    $hidden = -not [int][char]$Part.DriveLetter
    try {
        if ($hidden) {
            New-Item -ItemType Directory -Path $mnt -Force | Out-Null
            $Part | Add-PartitionAccessPath -AccessPath $mnt
            $top = $mnt
        } else { $top = "$($Part.DriveLetter):" }
        if ($Folder) { return Copy-IfGood "$top$Folder\Winre.wim" }
        $files = @("$top\Windows\System32\Recovery\Winre.wim")
        $files += Get-ChildItem -LiteralPath "$top\Recovery" -Recurse -File -Force -Filter Winre.wim -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | ForEach-Object { $_.FullName }
        foreach ($f in $files) { if (Copy-IfGood $f) { return $true } }
        return $false
    } catch { return $false }
    finally { if ($hidden) { $Part | Remove-PartitionAccessPath -AccessPath $mnt -ErrorAction SilentlyContinue } }
}

function Copy-WinRe {
    # The recovery system that belongs to this Windows. Nothing has to be downloaded.
    if (Copy-IfGood (Join-Path $env:SystemRoot 'System32\Recovery\Winre.wim')) { return }
    # Left behind when an earlier run was ended
    $mnt = Join-Path $Work 'winre-partition'
    $parts = @(Get-Partition -ErrorAction SilentlyContinue)
    $parts | Where-Object { $_.AccessPaths -contains "$mnt\" } | Remove-PartitionAccessPath -AccessPath $mnt -ErrorAction SilentlyContinue

    $info = try { (& reagentc.exe /info) -join "`n" } catch { '' }
    if ($info -match 'harddisk(\d+)\\partition(\d+)(\\[^\r\n]+)') {
        $number = [int]$Matches[1], [int]$Matches[2]; $folder = $Matches[3].Trim()
        $part = $parts | Where-Object { $_.DiskNumber -eq $number[0] -and $_.PartitionNumber -eq $number[1] } | Select-Object -First 1
        if ($part -and (Copy-FromPartition $part $folder)) { return }
    }
    # Turned off, or Windows lost track of it. The file is often still on a partition
    $usb = @(Get-Disk | Where-Object { $_.BusType -eq 'USB' } | ForEach-Object { $_.Number })
    foreach ($part in $parts | Where-Object { $usb -notcontains $_.DiskNumber -and 'System', 'Reserved' -notcontains $_.Type }) {
        if (Copy-FromPartition $part '') { return }
    }
    # An opened Windows ISO, DVD or installation stick has it inside its image of Windows
    $out = Join-Path $Work 'from-setup'
    foreach ($drive in [IO.DriveInfo]::GetDrives() | Where-Object { $_.IsReady }) {
        foreach ($name in 'install.wim', 'install.esd') {
            $image = Join-Path $drive.Name "sources\$name"
            if (-not (Test-Path -LiteralPath $image)) { continue }
            try {
                Invoke-Checked (Join-Path $App 'tools\wimlib\wimlib-imagex.exe') @('extract', $image, '1',
                    '/Windows/System32/Recovery/Winre.wim', "--dest-dir=$out", '--no-acls', '--no-attributes') | Out-Null
                if (Copy-IfGood (Join-Path $out 'Winre.wim')) { return }
            } catch { }
            finally { if (Test-Path -LiteralPath $out) { Remove-Item -LiteralPath $out -Recurse -Force } }
        }
    }
    # The panel explains this one
    throw 'no-recovery-system'
}

function Test-StartDriver([string]$Inf) {
    # Only network and storage drivers are needed to start and to reach the NAS
    Select-String -LiteralPath $Inf -Pattern '^\s*Class\s*=\s*"?(Net|SCSIAdapter|HDC)"?\s*(;.*)?$' -Quiet
}

function New-BootImage($Storage, [string]$Drivers) {
    Start-Step 'image-open'
    New-Item -ItemType Directory -Path $Mount -Force | Out-Null
    Invoke-Dism '/Mount-Image', "/ImageFile:$Wim", '/Index:1', "/MountDir:$Mount"
    $saved = $false
    try {
        $sys = Join-Path $Mount 'Windows\System32'
        # Wi-Fi needs these, and Windows RE does not always have them
        foreach ($dll in 'dmcmnutils.dll', 'mdmpostprocessevaluator.dll', 'mdmregistration.dll') {
            $from = Join-Path $env:SystemRoot "System32\$dll"
            if ((Test-Path -LiteralPath $from) -and -not (Test-Path -LiteralPath (Join-Path $sys $dll))) { Copy-Item -LiteralPath $from -Destination $sys }
        }
        Invoke-Checked dism.exe @("/Image:$Mount", '/Set-ScratchSpace:512') | Out-Null
        Start-Step 'image-drivers'
        # -File, because the names of driver folders can end in .inf too
        $infs = @(Get-ChildItem -LiteralPath $Drivers -Recurse -File -Filter *.inf | Where-Object { Test-StartDriver $_.FullName })
        $i = 0
        foreach ($inf in $infs) {
            Report @{ item = $inf.Name; done = $i; total = $infs.Count }
            try { Add-WindowsDriver -Path $Mount -Driver $inf.FullName | Out-Null }
            catch { Report @{ skipped = $inf.Name; reason = "$($_.Exception.Message)" } }
            $i++
        }
        Start-Step 'image-save'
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
        Invoke-Dism '/Unmount-Image', "/MountDir:$Mount", '/Commit'
        $saved = $true
    } finally {
        if (-not $saved) { Dismount-WindowsImage -Path $Mount -Discard -ErrorAction SilentlyContinue | Out-Null }
    }
}

function Get-StickId($d) {
    -join ([Text.Encoding]::UTF8.GetBytes("$($d.UniqueId)|$($d.SerialNumber)|$($d.Size)") | ForEach-Object { '{0:x2}' -f $_ })
}

function Get-Sticks {
    Get-Disk | Where-Object { $_.BusType -eq 'USB' -and $_.Size -ge 7e9 -and -not $_.IsBoot -and -not $_.IsSystem }
}

function Show-Sticks {
    $list = foreach ($d in Get-Sticks) {
        $volumes = @($d | Get-Partition -ErrorAction SilentlyContinue | Where-Object { [int][char]$_.DriveLetter } |
            ForEach-Object { "$($_.DriveLetter): $(($_ | Get-Volume -ErrorAction SilentlyContinue).FileSystemLabel)".Trim() })
        @{ disk = [int]$d.Number; id = (Get-StickId $d); name = "$($d.FriendlyName)".Trim(); size = [long]$d.Size; volumes = $volumes }
    }
    Report @{ sticks = @($list | Where-Object { $_ }) }
}

function Select-Stick {
    if ($TestDisk -ge 0) {
        $d = Get-Disk -Number $TestDisk
        if ($d.BusType -ne 'File Backed Virtual') { throw '-TestDisk accepts virtual disks only.' }
        return $d
    }
    $d = Get-Sticks | Where-Object { $_.Number -eq $Disk -and (Get-StickId $_) -eq $Id } | Select-Object -First 1
    if (-not $d) { throw 'The chosen USB stick is not connected any more. Nothing was erased.' }
    return $d
}

# Writes past the cache of Windows, so that the progress is that of the stick
function Copy-File([string]$From, [string]$To) {
    $in = [IO.File]::OpenRead($From)
    try {
        $out = New-Object IO.FileStream($To, [IO.FileMode]::Create, [IO.FileAccess]::Write, [IO.FileShare]::None, 4096, [IO.FileOptions]::WriteThrough)
        try {
            $buffer = New-Object byte[] 4MB
            while (($n = $in.Read($buffer, 0, $buffer.Length)) -gt 0) { $out.Write($buffer, 0, $n); Show-Percent $in.Position $in.Length }
        } finally { $out.Dispose() }
    } finally { $in.Dispose() }
}

function Get-Sum([string]$File) {
    $sha = [Security.Cryptography.SHA256]::Create()
    $in = [IO.File]::OpenRead($File)
    try {
        $buffer = New-Object byte[] 4MB
        while (($n = $in.Read($buffer, 0, $buffer.Length)) -gt 0) {
            [void]$sha.TransformBlock($buffer, 0, $n, $buffer, 0)
            Show-Percent $in.Position $in.Length
        }
        [void]$sha.TransformFinalBlock($buffer, 0, 0)
        return [BitConverter]::ToString($sha.Hash)
    } finally { $in.Dispose(); $sha.Dispose() }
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
    Start-Step 'stick-write'
    # Building the image took minutes, so the stick is checked again right before it is erased
    $now = Get-Disk -Number $Stick.Number -ErrorAction SilentlyContinue
    if (-not $now -or $now.BusType -ne $Stick.BusType -or $now.UniqueId -ne $Stick.UniqueId -or $now.Size -ne $Stick.Size) {
        throw 'The USB stick changed meanwhile. Nothing was erased.'
    }
    $need = (Get-Item -LiteralPath $Wim).Length + (Get-ChildItem -LiteralPath $Drivers -Recurse -File | Measure-Object Length -Sum).Sum
    $room = [Math]::Min(30000MB, $Stick.Size)
    if ($need + 300MB -gt $room) { throw ('The stick needs {0:N0} GB of space. Nothing was erased.' -f [Math]::Ceiling(($need + 300MB) / 1e9)) }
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

    New-Item -ItemType Directory -Path "${u}EFI\Boot", "${u}EFI\Microsoft\Boot", "${u}boot", "${u}sources" -Force | Out-Null
    $boot = Join-Path $env:SystemRoot 'Boot'
    Copy-Item -LiteralPath "$boot\EFI\bootmgfw.efi" -Destination "${u}EFI\Boot\bootx64.efi" -Force
    Copy-Item -LiteralPath "$boot\DVD\EFI\boot.sdi" -Destination "${u}boot\boot.sdi" -Force
    if (Test-Path -LiteralPath "$boot\Fonts") { Copy-Item -LiteralPath "$boot\Fonts" -Destination "${u}EFI\Microsoft\Boot" -Recurse -Force }
    Copy-File $Wim "${u}sources\boot.wim"
    Set-Content -LiteralPath "${u}rustbackup-usb.tag" -Value 'rustbackup restore USB' -Encoding ASCII
    $bcd = Join-Path $Work 'BCD'
    New-BootMenu $bcd
    Copy-Item -LiteralPath $bcd -Destination "${u}EFI\Microsoft\Boot\BCD" -Force
    # The stick can start a PC from here on. Its network and disk drivers are in boot.wim too
    Start-Step 'stick-drivers'
    Copy-Folders @(Get-ChildItem -LiteralPath $Drivers -Directory | Get-ChildItem -Directory | ForEach-Object { $_.FullName }) {
        param($p) "${u}restore-kit\drivers" + $p.Substring($Drivers.TrimEnd('\').Length)
    } $u
    foreach ($pc in Get-ChildItem -LiteralPath $Drivers -Directory) {
        $dest = "${u}restore-kit\drivers\$($pc.Name)"
        New-Item -ItemType Directory -Path $dest -Force | Out-Null
        Get-ChildItem -LiteralPath $pc.FullName -File | Copy-Item -Destination $dest -Force
    }

    Start-Step 'stick-check'
    if ((Get-Sum $Wim) -ne (Get-Sum "${u}sources\boot.wim")) {
        throw 'The USB stick did not keep the data correctly. Use another one.'
    }
}

function New-Stick {
    if (-not (Test-Path -LiteralPath (Join-Path $App 'tools\wimlib\wimlib-imagex.exe'))) { throw 'wimlib is missing. Install rustbackup again.' }
    # A wrong choice should show now and not after minutes
    $stick = Select-Stick
    # Not every PC has it, so this comes before the long work too
    Start-Step 'image-find'
    if (Get-WindowsImage -Mounted | Where-Object { $_.Path -eq $Mount }) { Dismount-WindowsImage -Path $Mount -Discard | Out-Null }
    Copy-WinRe
    Start-Step 'connect'
    $storage = Open-Storage
    # Refreshes this PC every time, so that one forgotten step does not matter here
    Save-Drivers $storage
    Start-Step 'drivers-fetch'
    $drivers = Join-Path $Work 'drivers'
    if (Test-Path -LiteralPath $drivers) { Remove-Item -LiteralPath $drivers -Recurse -Force }
    New-Item -ItemType Directory -Path $drivers -Force | Out-Null
    if ($storage.root) {
        $all = Join-Path $storage.root 'restore-kit\drivers'
        # An older version saved every driver, so the choice is made again here
        foreach ($pc in Get-ChildItem -LiteralPath $all -Directory) {
            $dest = Join-Path $drivers $pc.Name
            New-Item -ItemType Directory -Path $dest -Force | Out-Null
            Get-ChildItem -LiteralPath $pc.FullName -File -Filter computer.json | Copy-Item -Destination $dest
        }
        $needed = @(Get-ChildItem -LiteralPath $all -Directory | ForEach-Object { Get-NeededFolders $_.FullName })
        Copy-Folders $needed { param($p) Join-Path (Join-Path $drivers (Split-Path (Split-Path $p) -Leaf)) (Split-Path $p -Leaf) }
    } else { Invoke-Checked $Svc @('drivers', 'pull', $drivers) | Out-Null }
    $computers = @(Get-ChildItem -LiteralPath $drivers -Directory | ForEach-Object { $_.Name })
    New-BootImage $storage $drivers
    Write-Stick $stick $drivers
    Remove-Item -LiteralPath $Wim, $drivers -Recurse -Force -ErrorAction SilentlyContinue
    Report @{ finished = $true; computers = $computers }
}

$failed = $false
$lock = New-Object Threading.Mutex($false, 'Global\rustbackup-usb')
try {
    if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64') { throw 'Only 64-bit Intel and AMD PCs are supported.' }
    if ($ListSticks) { Show-Sticks }
    elseif ($TestRecovery) {
        New-Item -ItemType Directory -Path $Work -Force | Out-Null
        Copy-WinRe
        Report @{ finished = $true }
    }
    else {
        # A program that ended without giving the lock back does not hold it any more
        try { $mine = $lock.WaitOne(0) } catch [Threading.AbandonedMutexException] { $mine = $true }
        if (-not $mine) { throw 'This is already running in another window. Wait until it ends.' }
        Remove-Item -LiteralPath (Join-Path $Work 'usb.log') -Force -ErrorAction SilentlyContinue
        New-Item -ItemType Directory -Path $Work -Force | Out-Null
        if ($ExportDrivers) {
            Start-Step 'connect'
            Save-Drivers (Open-Storage)
            Report @{ finished = $true; drivers = $DriverCount }
        } else { New-Stick }
    }
} catch {
    $failed = $true
    Report @{ error = "$($_.Exception.Message)".Trim() }
}
if ($failed) { exit 1 }
