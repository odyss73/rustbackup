# For CI: the panel really opens and paints. The runner has no graphics card and no OpenGL
# driver, like a virtual machine or a PC without its drivers.
$ErrorActionPreference = 'Stop'
$exe = Join-Path $env:ProgramFiles 'rustbackup\rustbackup.exe'
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class Win {
    public struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
}
'@
Start-Process $exe
$w = $null
for ($i = 0; $i -lt 40 -and -not $w; $i++) {
    Start-Sleep -Seconds 1
    $w = Get-Process rustbackup -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
}
if (-not $w) { throw 'FAILED: no window appeared.' }
Start-Sleep -Seconds 8
$w.Refresh()
if ($w.HasExited) { throw 'FAILED: the window closed by itself.' }
$line = (Get-CimInstance Win32_Process -Filter "ProcessId=$($w.Id)").CommandLine
$r = New-Object Win+Rect
[void][Win]::SetForegroundWindow($w.MainWindowHandle)
[void][Win]::GetWindowRect($w.MainWindowHandle, [ref]$r)
$size = "$($r.Right - $r.Left) x $($r.Bottom - $r.Top)"
Write-Host "window: '$($w.MainWindowTitle)', $size, $line"
if (($r.Right - $r.Left) -lt 700) { throw 'FAILED: this is an error message and not the panel.' }
$b = New-Object Drawing.Bitmap ($r.Right - $r.Left), ($r.Bottom - $r.Top)
$g = [Drawing.Graphics]::FromImage($b)
$g.CopyFromScreen($r.Left, $r.Top, 0, 0, $b.Size)
$colors = @{}
for ($x = 20; $x -lt $b.Width - 20; $x += 3) { for ($y = 40; $y -lt $b.Height - 20; $y += 3) { $colors[$b.GetPixel($x, $y).ToArgb()] = 1 } }
Write-Host "colors: $($colors.Count)"
$accent = [Drawing.Color]::FromArgb(140, 70, 32).ToArgb()
if (-not $colors.ContainsKey($accent)) { throw 'FAILED: the panel was not painted.' }
Get-Process rustbackup | Stop-Process -Force
Write-Host 'Panel test OK'
