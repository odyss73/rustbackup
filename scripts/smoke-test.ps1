#requires -RunAsAdministrator
# For CI: backs up and restores a small folder through the installed service.
$ErrorActionPreference = 'Stop'
$svc = Join-Path $env:ProgramFiles 'rustbackup\rustbackup-service.exe'
$root = 'C:\rustbackup-smoke'
New-Item -ItemType Directory -Path "$root\src\sub" -Force | Out-Null
Set-Content -LiteralPath "$root\src\sub\a.txt" -Value 'hello' -Encoding ASCII

function Get-State {
    $s = & $svc status
    if ($LASTEXITCODE -ne 0) { throw 'No answer from the service.' }
    ($s -join "`n") | ConvertFrom-Json
}
function Wait-For([string]$What, [scriptblock]$Test) {
    for ($i = 0; $i -lt 120; $i++) {
        $s = Get-State
        if (& $Test $s) { return $s }
        Start-Sleep -Seconds 1
    }
    & $svc log
    throw "Timed out: $What. Last error: $($s.history.last_error)"
}

# An open file: only a shadow copy can read it
$open = [IO.File]::Open("$root\src\locked.txt", 'Create', 'ReadWrite', 'None')
$open.Write([byte[]](1..100), 0, 100); $open.Flush($true)

$env:RUSTBACKUP_REPO_PASSWORD = 'smoke-test-password'
& $svc configure --repository "$root\repo" --source "$root\src"
if ($LASTEXITCODE -ne 0) { throw 'configure failed' }
Wait-For 'ready' { param($s) $s.phase -eq 'ready' } | Out-Null
Start-Sleep -Seconds 5
if ((Get-State).phase -ne 'ready' -or (Test-Path "$root\repo")) { throw 'It started without the user.' }
& $svc backup
$s = Wait-For 'backup' { param($s) $s.history.maintenance_ok -and -not $s.job }
if ($s.history.last_warnings -ne 0) { & $svc log; throw 'Some files were not read.' }
$open.Close()

& $svc restore latest "$root\src" "$root\out"
if ($LASTEXITCODE -ne 0) { throw 'restore failed' }
Wait-For 'restore' { param($s) -not $s.job -and (Test-Path "$root\out\sub\a.txt") -and (Test-Path "$root\out\locked.txt") } | Out-Null
if ((Get-Content "$root\out\sub\a.txt") -ne 'hello') { throw 'Wrong content.' }
if ((Get-Item "$root\out\locked.txt").Length -ne 100) { throw 'The open file is incomplete.' }

# Pause holds the job in place, with its shadow copy, and Resume goes on from there
$rng = [Security.Cryptography.RandomNumberGenerator]::Create()
$block = New-Object byte[] (64MB)
foreach ($f in 1..6) {
    $w = [IO.File]::Create("$root\src\big$f.bin")
    foreach ($i in 1..10) { $rng.GetBytes($block); $w.Write($block, 0, $block.Length) }
    $w.Close()
}
$open = [IO.File]::Open("$root\src\zz-locked.txt", 'Create', 'ReadWrite', 'None')
$open.Write([byte[]](1..100), 0, 100); $open.Flush($true)
$before = [datetime](Get-State).history.files_ok
& $svc backup
do { $s = Get-State } until ($s.job.progress.files_total -gt 0 -or [datetime]$s.history.files_ok -gt $before)
& $svc pause
$s = Wait-For 'pause' { param($s) $s.phase -eq 'paused' }
if (-not $s.job.progress.held) { & $svc log; throw 'The job was not held.' }
# The installer asks before it stops a job, and finds it like this
function Test-Job {
    $p = Start-Process cmd.exe -ArgumentList "/C `"`"$svc`" status | findstr /R /C:`"job.: {`"`"" -PassThru -Wait -WindowStyle Hidden
    $p.ExitCode -eq 0
}
if (-not (Test-Job)) { throw 'The installer would not see the running job.' }
$started = $s.job.started; $done = $s.job.progress.bytes_done; $read = $s.job.progress.io_read
Start-Sleep -Seconds 20
$s = Get-State
if ($s.job.progress.bytes_done -ne $done -or $s.job.progress.io_read -ne $read) { throw 'It did not stop.' }
& $svc resume
$s = Wait-For 'resume' { param($s) $s.phase -eq 'running' -or [datetime]$s.history.files_ok -gt $before }
if ($s.job -and $s.job.started -ne $started) { throw 'It started again.' }
$s = Wait-For 'backup after the pause' { param($s) [datetime]$s.history.files_ok -gt $before -and -not $s.job }
if ($s.history.last_warnings -ne 0 -or $s.history.last_error) { & $svc log; throw 'The pause broke the backup.' }
if (Test-Job) { throw 'The installer sees a job that has ended.' }
$open.Close()
Write-Host "ok: held at $done bytes and continued"

$users = (Get-Acl "$env:ProgramData\rustbackup").Access | Where-Object { $_.IdentityReference -match 'Users|Everyone' }
if ($users) { throw 'Normal users can open the settings folder.' }

Restart-Service rustbackup
$s = Get-State
if (-not $s.history.files_ok) { throw 'The history was lost after a restart.' }
Write-Host 'Smoke test OK'
