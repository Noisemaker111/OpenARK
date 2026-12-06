<#
A/B in one command: runs the same script with two sets of launch options, alternating
(A, B, A, B, ...) so drift (disk cache, other load) hits both sides equally, then prints
every run and the mean of each side.

  tools\bench\ab.ps1 spawn-point -B "-noarkcpufix"                  # our CPU fixes on (A) vs off (B), headless
  tools\bench\ab.ps1 base -A "" -B "-noarkinstancing" -Renderer vulkan -Rounds 3

Each run goes through run.ps1 (same refusals, cleanup and result files).
#>
param(
    [string]$Script = "spawn-point",
    [string]$A = "",
    [string]$B = "",
    [ValidateSet("d3d11", "vulkan", "headless")][string]$Renderer = "headless",
    [int]$Rounds = 2,
    [int]$TimeoutMinutes = 15
)
$ErrorActionPreference = "Stop"
$run = Join-Path $PSScriptRoot "run.ps1"
$repo = Resolve-Path "$PSScriptRoot\..\.."
$rows = @()
$built = $false
for ($i = 1; $i -le $Rounds; $i++) {
    foreach ($side in @(@{ n = "A"; x = $A }, @{ n = "B"; x = $B })) {
        $before = @(Get-ChildItem (Join-Path $repo "target\bench") -Directory -ErrorAction SilentlyContinue).Name
        $opts2 = @{ Script = $Script; Renderer = $Renderer; Extra = $side.x; TimeoutMinutes = $TimeoutMinutes }
        if ($built) { $opts2.NoBuild = $true }
        & $run @opts2 | Out-Host
        $built = $true
        $new = Get-ChildItem (Join-Path $repo "target\bench") -Directory | Where-Object { $before -notcontains $_.Name } | Sort-Object Name | Select-Object -Last 1
        if (-not $new) { continue }
        Get-ChildItem $new.FullName -Recurse -Filter ark-bench-results.txt | Get-Content | Where-Object { $_ -like "result *" } | ForEach-Object {
            $h = [ordered]@{ side = $side.n; round = $i }
            foreach ($kv in ($_ -replace '^result ', '' -split ' ')) { $k, $v = $kv -split '=', 2; $h[$k] = $v }
            $rows += [pscustomobject]$h
        }
    }
}
$cols = "side", "round", "name", "cpu_fps", "gt_cpu_ms", "rt_cpu_ms", "fps_median", "game_ms", "render_ms", "gpu_ms", "draws", "tick_hz"
$rows | Format-Table ($cols | Where-Object { $rows -and $rows[0].PSObject.Properties.Name -contains $_ }) -AutoSize | Out-Host
foreach ($s in "A", "B") {
    $r = $rows | Where-Object side -eq $s
    if (-not $r) { continue }
    $mean = { param($k) ($r | ForEach-Object { [double]$_.$k } | Measure-Object -Average).Average }
    $opts = if ($s -eq "A") { $A } else { $B }
    Write-Host ("{0} ({1}): gt_cpu_ms {2:N2}  rt_cpu_ms {3:N2}  cpu_fps {4:N0}  draws {5:N0}  over {6} runs" -f $s, $(if ($opts) { $opts } else { "defaults" }), (& $mean gt_cpu_ms), (& $mean rt_cpu_ms), (& $mean cpu_fps), (& $mean draws), $r.Count)
}
