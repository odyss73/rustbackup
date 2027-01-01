#requires -RunAsAdministrator
# For CI: two computers back up to one share, and the restore program rebuilds the
# second one on an empty virtual disk. The "Windows" in it is only the part that the
# boot files and the registry step need.
$ErrorActionPreference = 'Stop'
$app = Join-Path $env:ProgramFiles 'rustbackup'
$restic = Join-Path $app 'tools\restic.exe'
$wimlib = Join-Path $app 'tools\wimlib\wimlib-imagex.exe'
$root = 'C:\rb-restore-test'
$share = "$root\share"
$nasPassword = 'Nas-Test-4711!'

function Invoke-Native([scriptblock]$Command) {
    $ErrorActionPreference = 'Continue'
    & $Command 2>&1 | ForEach-Object { "$_" } | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Failed with code ${LASTEXITCODE}: $Command" }
}
function Assert($Ok, [string]$What) { if (-not $Ok) { throw "FAILED: $What" }; Write-Host "ok: $What" }

# --- a NAS ---
New-Item -ItemType Directory -Path $share -Force | Out-Null
New-LocalUser rbnas -Password (ConvertTo-SecureString $nasPassword -AsPlainText -Force) | Out-Null
Invoke-Native { icacls $share /grant 'rbnas:(OI)(CI)F' }
New-SmbShare -Name RBTEST -Path $share -FullAccess rbnas | Out-Null

# --- what the two computers saved ---
$fake = "$root\windows"
New-Item -ItemType Directory -Path "$fake\Windows\System32\config", "$fake\Program Files\App" -Force | Out-Null
Copy-Item C:\Windows\Boot "$fake\Windows" -Recurse
Copy-Item C:\Windows\System32\bcdboot.exe, C:\Windows\System32\bootstr.dll "$fake\Windows\System32"
foreach ($d in Get-ChildItem C:\Windows\System32\*-*\bootstr.dll.mui) {
    $to = New-Item -ItemType Directory -Path "$fake\Windows\System32\$($d.Directory.Name)" -Force
    Copy-Item $d.FullName, "$($d.DirectoryName)\bcdboot.exe.mui" $to.FullName -ErrorAction SilentlyContinue
}
Copy-Item C:\Windows\System32\config\BCD-Template "$fake\Windows\System32\config"
Invoke-Native { reg save HKLM\SYSTEM "$fake\Windows\System32\config\SYSTEM" }
Set-Content "$fake\Program Files\App\app.txt" 'from the image'
# Windows has very many files, and an image ends with an index of them. wimlib does not read that
# index, so it closes the pipe before the end. With few files nobody notices
foreach ($i in 0..39) {
    $dir = New-Item -ItemType Directory "$fake\Program Files\Many\$i" -Force
    foreach ($n in 0..999) { [IO.File]::WriteAllText("$dir\$n.txt", "$i $n") }
}

New-Item -ItemType Directory -Path 'C:\rb-files\me', 'C:\Program Files\rb-app' -Force | Out-Null
Set-Content -LiteralPath 'C:\rb-files\me\letter.txt' 'my letter'
Set-Content -LiteralPath 'C:\Program Files\rb-app\app.txt' 'from the file backup'
# Links, as programs and their caches make them: to a folder, and to nothing any more
New-Item -ItemType SymbolicLink -Path 'C:\rb-files\to-folder' -Target 'C:\rb-files\me' | Out-Null
cmd /c 'mklink C:\rb-files\to-nothing C:\rb-files\gone' | Out-Null

$passwords = @{ 'restic' = 'first computer password'; 'laptop2' = 'second computer password' }
foreach ($pc in $passwords.Keys) {
    $env:RESTIC_REPOSITORY = "$share\$pc"; $env:RESTIC_PASSWORD = $passwords[$pc]
    Invoke-Native { & $restic init --quiet }
    if ($pc -ne 'laptop2') { continue }
    Invoke-Native { & $restic backup --quiet --tag system --stdin-filename system.wim --stdin-from-command -- $wimlib capture $fake - System --compress=none --quiet }
    Invoke-Native { & $restic backup --quiet --tag laptop 'C:\rb-files' 'C:\Program Files\rb-app' }
}
Remove-Item Env:RESTIC_REPOSITORY, Env:RESTIC_PASSWORD
New-Item -ItemType Directory -Path "$share\restore-kit\computers" -Force | Out-Null
Set-Content "$share\restore-kit\computers\TOWER.json" '{"computer":"TOWER","repository":"laptop2"}'

# --- an empty disk ---
$vhd = "$root\target.vhdx"
Set-Content "$root\vhd.txt" "create vdisk file=$vhd maximum=20000 type=expandable", 'attach vdisk'
Invoke-Native { diskpart /s "$root\vhd.txt" }
Start-Sleep -Seconds 3
$disk = (Get-DiskImage -ImagePath $vhd | Get-Disk).Number
Assert ($null -ne $disk) "virtual disk $disk"

# --- the program as it lies in the boot image ---
$usb = "$root\usb"
New-Item -ItemType Directory -Path $usb | Out-Null
Copy-Item "$app\rustbackup-restore.exe", $restic $usb
Copy-Item "$app\tools\wimlib" $usb -Recurse
Set-Content "$usb\config.json" '{"nas":{"host":"127.0.0.1","share":"RBTEST","user":"rbnas","mac":null}}'

function Invoke-Restore([string[]]$Answers) {
    [IO.File]::WriteAllText("$root\answers.txt", ($Answers -join "`r`n") + "`r`n")
    $ErrorActionPreference = 'Continue'
    $out = cmd /c "`"$usb\rustbackup-restore.exe`" < `"$root\answers.txt`" 2>&1"
    $code = $LASTEXITCODE
    $out | Out-Host
    return [pscustomobject]@{ Code = $code; Text = $out -join "`n" }
}

# TOWER is the first in the list, by folder name. A wrong password comes first.
$start = $nasPassword, '1', 'not the password', 'y', $passwords['laptop2'], '', ''
$r = Invoke-Restore ($start + @("$disk", 'erase', 'q'))
Assert ($r.Text -match 'Cancelled') 'a wrong confirmation stops it'
Assert ((Get-Disk -Number $disk).PartitionStyle -eq 'RAW') 'and leaves the disk untouched'

$r = Invoke-Restore ($start + @("$disk", "ERASE $disk", ''))
Assert ($r.Code -eq 0 -and $r.Text -match 'The restore is complete') 'the restore ends well'
Assert ($r.Text -match 'All files are back' -and $r.Text -match 'to-nothing') 'a dead link is named and does not stop the restore'
Assert ($r.Text -match '1\. TOWER') 'the list shows the name of the computer'

$parts = Get-Partition -DiskNumber $disk
$w = ($parts | Where-Object { $_.Type -eq 'Basic' }).DriveLetter
# PowerShell hides the letter of an EFI partition. The program takes the two last free ones.
$s = 'V'
Assert ((Get-Content "${w}:\rb-files\me\letter.txt") -eq 'my letter') 'personal files are back'
Assert ((Get-Content "${w}:\Program Files\App\app.txt") -eq 'from the image') 'programs are back'
Assert (@(Get-ChildItem "${w}:\Program Files\Many" -Recurse -File).Count -eq 40000 -and (Get-Content "${w}:\Program Files\Many\39\999.txt") -eq '39 999') 'an image with very many files is complete'
Assert (-not (Test-Path "${w}:\Program Files\rb-app")) 'programs come from the image only'
Assert (-not (Test-Path "${w}:\rustbackup-unfinished.json")) 'nothing is left unfinished'
Assert (Test-Path "${s}:\EFI\Microsoft\Boot\BCD") 'the disk has a boot menu'
Assert (Test-Path "${s}:\EFI\Boot\bootx64.efi") 'any PC finds the boot loader'

Invoke-Native { reg load HKLM\RBCHECK "${w}:\Windows\System32\config\SYSTEM" }
$dev = Get-Item HKLM:\RBCHECK\MountedDevices
$value = $dev.GetValue('\DosDevices\C:')
$names = $dev.GetValueNames()
$dev.Close(); [GC]::Collect(); [GC]::WaitForPendingFinalizers()
Invoke-Native { reg unload HKLM\RBCHECK }
$guid = [Guid][byte[]]$value[8..23]
Assert ($guid -eq [Guid]($parts | Where-Object { $_.Type -eq 'Basic' }).Guid) 'the new partition is drive C'
Assert ($names.Count -eq 1) 'no old disk claims a letter'

# --- an interrupted restore goes on ---
$env:RESTIC_REPOSITORY = "$share\laptop2"; $env:RESTIC_PASSWORD = $passwords['laptop2']
$id = (& $restic snapshots --json --tag laptop | ConvertFrom-Json)[0].id
Remove-Item Env:RESTIC_REPOSITORY, Env:RESTIC_PASSWORD
Remove-Item "${w}:\rb-files\me\letter.txt"
@{ computer = 'TOWER'; repository = 'laptop2'; files = $id } | ConvertTo-Json | Set-Content "${w}:\rustbackup-unfinished.json" -Encoding ASCII
$r = Invoke-Restore @('y', $nasPassword, $passwords['laptop2'], '')
Assert ($r.Code -eq 0) 'the interrupted restore goes on'
Assert (Test-Path "${w}:\rb-files\me\letter.txt") 'and brings back what was missing'
Assert (-not (Test-Path "${w}:\rustbackup-unfinished.json")) 'and is finished now'

# --- the same storage through SFTP ---
$rclone = Join-Path $app 'tools\rclone.exe'
Copy-Item $rclone $usb
$server = Start-Process $rclone -PassThru -WindowStyle Hidden -ArgumentList 'serve', 'sftp', $share, '--addr', '127.0.0.1:2022', '--user', 'rbnas', '--pass', $nasPassword
Start-Sleep -Seconds 3
Set-Content "$usb\config.json" '{"nas":{"protocol":"sftp","host":"127.0.0.1","port":2022,"share":"","user":"rbnas","mac":null}}'
$r = Invoke-Restore @($nasPassword, '1', $passwords['laptop2'], '', '', "$disk", 'no', 'q')
Assert ($r.Text -match '1\. TOWER' -and $r.Text -match 'Cancelled') 'SFTP: the computers and their backups are listed'
Remove-Item "${w}:\rb-files\me\letter.txt"
@{ computer = 'TOWER'; repository = 'laptop2'; files = $id } | ConvertTo-Json | Set-Content "${w}:\rustbackup-unfinished.json" -Encoding ASCII
$r = Invoke-Restore @('y', $nasPassword, $passwords['laptop2'], '')
Assert ($r.Code -eq 0 -and (Test-Path "${w}:\rb-files\me\letter.txt")) 'SFTP: files are restored'
Stop-Process -Id $server.Id

Dismount-DiskImage -ImagePath $vhd | Out-Null
Write-Host 'Restore test OK'
