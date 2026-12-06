<#
A/B in one command: runs the same script with two sets of launch options, alternating
(A, B, A, B, ...) so drift (disk cache, other load) hits both sides equally, then prints
every run, the mean of each side, and where the game thread's time moved (compare.ps1).

  tools\bench\ab.ps1 spawn-point -B "-noarkcpufix"                  # our CPU fixes on (A) vs off (B), headless
  tools\bench\ab.ps1 base -A "" -B "-noarkinstancing" -Renderer vulkan -Rounds 3
  tools\bench\ab.ps1 base -B "-noarkcpufix" -Join                    # client joined to a local server

Each run goes through run.ps1 (same refusals, cleanup and result files).
#>
param(
    [string]$Script = "spawn-point",
    [string]$A = "",
    [string]$B = "",
    [ValidateSet("d3d11", "vulkan", "headless")][string]$Renderer = "headless",
    [int]$Rounds = 2,
    [switch]$Join,
    [int]$TimeoutMinutes = 15
)
$ErrorActionPreference = "Stop"
$run = Join-Path $PSScriptRoot "run.ps1"
$repo = Resolve-Path "$PSScriptRoot\..\.."
$dirs = @{ A = @(); B = @() }
$built = $false
for ($i = 1; $i -le $Rounds; $i++) {
    foreach ($side in @(@{ n = "A"; x = $A }, @{ n = "B"; x = $B })) {
        $before = @(Get-ChildItem (Join-Path $repo "target\bench") -Directory -ErrorAction SilentlyContinue).Name
        $opts2 = @{ Script = $Script; Renderer = $Renderer; Extra = $side.x; TimeoutMinutes = $TimeoutMinutes }
        if ($built) { $opts2.NoBuild = $true }
        if ($Join) { $opts2.Join = $true }
        & $run @opts2 | Out-Host
        if ($LASTEXITCODE) { throw "run $i side $($side.n) failed; see the FAILED line above" }
        $built = $true
        $new = Get-ChildItem (Join-Path $repo "target\bench") -Directory | Where-Object { $before -notcontains $_.Name } | Sort-Object Name | Select-Object -Last 1
        if ($new) { $dirs[$side.n] += $new.FullName }
    }
}
& (Join-Path $PSScriptRoot "compare.ps1") -A $dirs.A -B $dirs.B -ALabel $(if ($A) { $A } else { "defaults" }) -BLabel $(if ($B) { $B } else { "defaults" })
