$wim = 'C:\m\wimlib\wimlib-imagex.exe'; $restic = 'C:\m\restic.exe'; $src = 'C:\Windows'
$temp = 'C:\m\image.wim'
$env:RESTIC_PASSWORD = 'measure'
$work = if (Test-Path D:\) { 'D:\m' } else { 'C:\m\w' }
New-Item -ItemType Directory $work -Force | Out-Null
$rows = @()
function Free { [math]::Round((Get-PSDrive C).Free / 1GB, 1) }
function Run([string]$Line) {
    $t = [Diagnostics.Stopwatch]::StartNew()
    cmd /c "$Line 2>&1" | Select-Object -Last 6 | Out-Host
    if ($LASTEXITCODE -ne 0) { Write-Host "EXIT $LASTEXITCODE : $Line" }
    [math]::Round($t.Elapsed.TotalSeconds)
}
function New-Repo([string]$Name) {
    $env:RESTIC_REPOSITORY = "$work\$Name"
    & $restic init --quiet
}
$in = "$restic backup --quiet --tag system --stdin-filename system.wim --stdin-from-command --"
function Today([string]$What) {
    $s = Run "$in $wim capture $src - System --snapshot --compress=none --quiet"
    Write-Host "RESULT today, ${What}: $s s"
}
function Once([string]$What, [string]$Compress) {
    $before = Free
    $a = Run "$wim capture $src $temp System --snapshot --compress=$Compress --quiet"
    $size = [math]::Round((Get-Item $temp).Length / 1GB, 1)
    $b = Run "$in $wim export $temp 1 - --pipable --compress=none --quiet"
    Write-Host "RESULT once ($Compress), ${What}: $($a + $b) s = capture $a s + send $b s, temporary file $size GB, free before $before GB"
    Remove-Item $temp
}
New-Repo a; Today 'empty repository'
New-Repo b; Once 'empty repository' 'none'
$env:RESTIC_REPOSITORY = "$work\a"; Today 'second time'
$env:RESTIC_REPOSITORY = "$work\b"; Once 'second time' 'none'
Remove-Item "$work\a", "$work\b" -Recurse -Force
New-Repo c; Once 'empty repository' 'fast'
Remove-Item "$work\c" -Recurse -Force

# The stream has to be restored like today's: dump | apply on a smaller tree
$src = 'C:\Windows\System32\WindowsPowerShell'
New-Repo d; Today 'small'; Once 'small' 'none'
$ids = @((& $restic snapshots --json | ConvertFrom-Json) | ForEach-Object { $_ } | ForEach-Object { $_.short_id })
foreach ($i in 0, 1) {
    New-Item -ItemType Directory "$work\out$i" | Out-Null
    cmd /c "$restic dump --quiet $($ids[$i]) system.wim | $wim apply - 1 $work\out$i --quiet 2>&1" | Out-Host
    Write-Host "RESULT apply $i : exit $LASTEXITCODE"
}
$list = foreach ($i in 0, 1) {
    , @(Get-ChildItem "$work\out$i" -Recurse -Force | ForEach-Object {
        $h = if ($_.PSIsContainer) { '' } else { (Get-FileHash -LiteralPath $_.FullName).Hash }
        "$($_.FullName.Substring("$work\out$i".Length))|$($_.Attributes)|$($_.LastWriteTimeUtc.Ticks)|$h|$((Get-Acl -LiteralPath $_.FullName).Sddl)"
    })
}
$diff = @(Compare-Object $list[0] $list[1])
Write-Host "RESULT restored: $($list[0].Count) and $($list[1].Count) entries, $($diff.Count) differences"
