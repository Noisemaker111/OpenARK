<#
Compares benchmark runs already on disk: every run's result row, each side's mean, and
per recording the game-thread functions whose ms per frame changed most (B - A). ab.ps1
calls it after its runs; it also compares any two sets of earlier runs, e.g. a hosting
client against a joined one:

  tools\bench\compare.ps1 -A target\bench\2026-12-06-112719-spawn-point -B target\bench\2026-12-06-120000-spawn-point
#>
param(
    [Parameter(Mandatory)][string[]]$A,
    [Parameter(Mandatory)][string[]]$B,
    [string]$ALabel = "A",
    [string]$BLabel = "B"
)
$ErrorActionPreference = "Stop"
# `powershell -File` passes "a,b" as one string.
$A = $A -split ','; $B = $B -split ','
$rows = @()
$funcs = @()
foreach ($side in @(@{ n = "A"; d = $A }, @{ n = "B"; d = $B })) {
    $i = 0
    foreach ($dir in $side.d) {
        $i++
        # Each recording's block ends with its `result` line; the game thread's function
        # shares in the block before it become ms per frame (share x gt_cpu_ms).
        $block = @()
        Get-ChildItem $dir -Recurse -Filter ark-bench-results.txt | Get-Content | ForEach-Object {
            if ($_ -notlike "result *") { $block += $_; return }
            $h = [ordered]@{ side = $side.n; round = $i }
            foreach ($kv in ($_ -replace '^result ', '' -split ' ')) { $k, $v = $kv -split '=', 2; $h[$k] = $v }
            $rows += [pscustomobject]$h
            $kind = $null
            foreach ($l in $block) {
                if ($l -like "game thread, * samples, time inside*") { $kind = "incl" } elseif ($l -like "game thread, * samples, time in the function itself*") { $kind = "self" } elseif ($l -notmatch '^\s*[\d.]+%') { $kind = $null }
                if ($kind -and $l -match '^\s*([\d.]+)%\s+(.+)$') {
                    $funcs += [pscustomobject]@{ side = $side.n; name = $h.name; kind = $kind; fn = $Matches[2]; ms = [double]$Matches[1] / 100 * [double]$h.gt_cpu_ms }
                }
            }
            $block = @()
        }
    }
}
$cols = "side", "round", "name", "cpu_fps", "gt_mcycles", "rt_mcycles", "gt_cpu_ms", "rt_cpu_ms", "fps_median", "game_ms", "render_ms", "gpu_ms", "draws", "queries", "tick_hz"
$rows | Format-Table ($cols | Where-Object { $rows -and $rows[0].PSObject.Properties.Name -contains $_ }) -AutoSize | Out-Host
foreach ($s in "A", "B") {
    $r = $rows | Where-Object side -eq $s
    if (-not $r) { continue }
    $mean = { param($k) ($r | ForEach-Object { [double]$_.$k } | Measure-Object -Average).Average }
    $opts = if ($s -eq "A") { $ALabel } else { $BLabel }
    Write-Host ("{0} ({1}): gt_cpu_ms {2:N2}  rt_cpu_ms {3:N2}  cpu_fps {4:N0}  draws {5:N0}  over {6} runs" -f $s, $opts, (& $mean gt_cpu_ms), (& $mean rt_cpu_ms), (& $mean cpu_fps), (& $mean draws), $r.Count)
}

# Where the game thread's time moved: per recording, the functions whose ms per frame
# changed most between the sides (mean over runs). Only functions in both sides' top 30
# lists: one missing from a list is under its cutoff, not gone.
foreach ($name in ($funcs.name | Select-Object -Unique)) {
    foreach ($kind in "incl", "self") {
        $f = $funcs | Where-Object { $_.name -eq $name -and $_.kind -eq $kind }
        $runs = @{ A = @($rows | Where-Object { $_.side -eq "A" -and $_.name -eq $name }).Count; B = @($rows | Where-Object { $_.side -eq "B" -and $_.name -eq $name }).Count }
        $diff = $f | Group-Object fn | ForEach-Object {
            # Not $a/$b: PowerShell names are case-insensitive, and those are the -A/-B lists.
            $inA = $_.Group | Where-Object side -eq "A"; $inB = $_.Group | Where-Object side -eq "B"
            $ma = if ($inA) { ($inA | Measure-Object ms -Sum).Sum / [math]::Max(1, $runs.A) } else { $null }
            $mb = if ($inB) { ($inB | Measure-Object ms -Sum).Sum / [math]::Max(1, $runs.B) } else { $null }
            [pscustomobject]@{ A_ms = $ma; B_ms = $mb; d = [double]$mb - [double]$ma; fn = $_.Name }
        } | Where-Object { $null -ne $_.A_ms -and $null -ne $_.B_ms } | Sort-Object { [math]::Abs($_.d) } -Descending | Select-Object -First 12
        $label = if ($kind -eq "incl") { "including what it calls" } else { "in the function itself" }
        Write-Host "`n$name, game thread ms per frame, $label (B - A):"
        foreach ($d in $diff) {
            Write-Host ("  {0,5:N2}  {1,5:N2}  {2,6:+0.00;-0.00}  {3}" -f $d.A_ms, $d.B_ms, $d.d, $d.fn)
        }
    }
}
