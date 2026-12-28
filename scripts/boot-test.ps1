#requires -RunAsAdministrator
# For CI, after usb-test.ps1: starts a virtual PC from the restore stick and rebuilds an
# empty disk through the network, with typed keys. Screenshots go to the log as base64.
param([string]$Accel = 'tcg')
$ErrorActionPreference = 'Stop'
$root = 'C:\rb-restore-test'
$ProgressPreference = 'SilentlyContinue'
# The runner has MSYS2, whose servers are much faster than those of the Windows installer
$ErrorActionPreference = 'Continue'
C:\msys64\usr\bin\bash.exe -lc 'pacman -Sy --noconfirm --needed mingw-w64-ucrt-x86_64-qemu' 2>&1 | Select-Object -Last 3 | Out-Host
$ErrorActionPreference = 'Stop'
$qemu = 'C:\msys64\ucrt64\bin'
$firmware = 'C:\msys64\ucrt64\share\qemu'
$env:PATH = "$qemu;$env:PATH"
Get-ChildItem "$firmware\edk2-x86_64*" | ForEach-Object { Write-Host $_.Name $_.Length }
& "$qemu\qemu-img.exe" create -f qcow2 "$root\pc.qcow2" 20G | Out-Host
# Empty UEFI variables: erased flash (FF) with the two headers that the firmware expects
$vars = [byte[]](,0xFF * 540672)
$headers = @{
    0       = '000000000000000000000000000000008d2bf1ff96768b4ca9852747075b4f5000400800000000005f465648fffe04004800afb80000000284000000001000000000000000000000782cf3aa7b949a43a1802e144ec37792b8ff03005afe000000000000'
    0x41000 = '2b29589e687c7d49a0ce6500fd9f1b952caf2c64feffffffe00f000000000000'
}
foreach ($at in $headers.Keys) {
    for ($i = 0; $i -lt $headers[$at].Length / 2; $i++) { $vars[$at + $i] = [Convert]::ToByte($headers[$at].Substring(2 * $i, 2), 16) }
}
[IO.File]::WriteAllBytes("$root\vars.fd", $vars)

$options = @('-machine', 'q35', '-accel', $(if ($Accel -eq 'whpx') { 'whpx,kernel-irqchip=off' } else { 'tcg,thread=multi,tb-size=1024' }), '-cpu', 'Nehalem', '-smp', '4', '-m', '4096',
    '-drive', "if=pflash,format=raw,readonly=on,file=`"$firmware\edk2-x86_64-code.fd`"",
    '-drive', "if=pflash,format=raw,file=$root\vars.fd",
    '-drive', "if=none,id=stick,format=vpc,snapshot=on,file=$root\stick.vhd", '-device', 'qemu-xhci', '-device', 'usb-storage,drive=stick,removable=on,bootindex=0',
    '-drive', "if=none,id=pc,format=qcow2,file=$root\pc.qcow2", '-device', 'nvme,drive=pc,serial=rbtest',
    '-netdev', 'user,id=n', '-device', 'e1000e,netdev=n', '-display', 'none', '-vga', 'std',
    '-monitor', 'tcp:127.0.0.1:4444,server,nowait')
$p = Start-Process "$qemu\qemu-system-x86_64.exe" -ArgumentList $options -PassThru -RedirectStandardError "$root\qemu.txt" -WindowStyle Hidden
Start-Sleep -Seconds 5
if ($p.HasExited) { Get-Content "$root\qemu.txt" | Out-Host; throw 'The virtual PC did not start.' }
$tcp = New-Object Net.Sockets.TcpClient('127.0.0.1', 4444)
$w = New-Object IO.StreamWriter($tcp.GetStream()); $w.AutoFlush = $true
function Send-Monitor([string]$Text) { $w.Write("$Text`n"); Start-Sleep -Milliseconds 120 }

$script:last = ''
function Show-Screen([string]$Name) {
    $f = "$root\screen.png"
    Remove-Item $f -ErrorAction SilentlyContinue
    Send-Monitor ('screendump {0} -f png' -f $f.Replace('\', '/'))
    Start-Sleep -Seconds 2
    if (-not (Test-Path $f)) { return }
    $b = [Convert]::ToBase64String([IO.File]::ReadAllBytes($f))
    if ($b -eq $script:last) { Write-Host "SCREEN $Name same"; return }
    $script:last = $b
    Write-Host "SCREEN $Name $b"
}
$keys = @{ ' ' = 'spc'; '-' = 'minus'; '!' = 'shift-1'; '.' = 'dot' }
function Send-Line([string]$Text) {
    foreach ($c in $Text.ToCharArray()) {
        $k = "$c"
        if ($keys.ContainsKey($k)) { $k = $keys[$k] } elseif ($k -cmatch '[A-Z]') { $k = "shift-$($k.ToLower())" }
        Send-Monitor "sendkey $k"
    }
    Send-Monitor 'sendkey ret'
}
try {
    # 127.0.0.1 does not answer inside the virtual PC, so the program asks what to do
    for ($i = 1; $i -le 24; $i++) { Start-Sleep -Seconds 15; Show-Screen "start-$i" }
    foreach ($a in 'a', '10.0.2.2', 'Nas-Test-4711!', '1', 'second computer password', '', '') { Send-Line $a; Start-Sleep -Seconds 4 }
    for ($i = 1; $i -le 3; $i++) { Start-Sleep -Seconds 15; Show-Screen "chosen-$i" }
    foreach ($a in '0', '1', 'ERASE 0') { Send-Line $a; Start-Sleep -Seconds 5; Show-Screen "disk-$a" }
    for ($i = 1; $i -le 10; $i++) { Start-Sleep -Seconds 20; Show-Screen "restore-$i" }
} finally {
    if (-not $p.HasExited) { $p.Kill() }
    Get-Content "$root\qemu.txt" | Out-Host
}
