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
$s = Wait-For 'backup' { param($s) $s.history.maintenance_ok -and -not $s.job }
if ($s.history.last_warnings -ne 0) { & $svc log; throw 'Some files were not read.' }
$open.Close()

& $svc restore latest "$root\src" "$root\out"
if ($LASTEXITCODE -ne 0) { throw 'restore failed' }
Wait-For 'restore' { param($s) -not $s.job -and (Test-Path "$root\out\sub\a.txt") -and (Test-Path "$root\out\locked.txt") } | Out-Null
if ((Get-Content "$root\out\sub\a.txt") -ne 'hello') { throw 'Wrong content.' }
if ((Get-Item "$root\out\locked.txt").Length -ne 100) { throw 'The open file is incomplete.' }

$users = (Get-Acl "$env:ProgramData\rustbackup").Access | Where-Object { $_.IdentityReference -match 'Users|Everyone' }
if ($users) { throw 'Normal users can open the settings folder.' }

Restart-Service rustbackup
$s = Get-State
if (-not $s.history.files_ok) { throw 'The history was lost after a restart.' }
Write-Host 'Smoke test OK'
