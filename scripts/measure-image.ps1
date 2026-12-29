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
# The disk of a new runner is slow the first time it is read, which has nothing to do with the program
Write-Host "RESULT warm-up: $(Run "$wim capture $src $temp System --snapshot --compress=fast --quiet") s"
Remove-Item $temp
foreach ($round in 1, 2) {
    foreach ($excluded in $true, $false) {
        # Only files that this program opens are left out of the scan, on this CI machine only
        if ($excluded) { Add-MpPreference -ExclusionProcess $wim } else { Remove-MpPreference -ExclusionProcess $wim }
        Start-Sleep 10
        Write-Host "RESULT excluded: $(@((Get-MpPreference).ExclusionProcess) -join ','), real time: $((Get-MpComputerStatus).RealTimeProtectionEnabled)"
        New-Repo a; Today "empty repository, round $round, excluded $excluded"
        Remove-Item "$work\a" -Recurse -Force
    }
}
exit 0

# The stream has to be restored like today's: dump | apply on a smaller tree
$src = 'C:\Windows\System32\WindowsPowerShell'
New-Repo d; Today 'small'; Once 'small' 'fast'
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
