<#
One command from build to numbers: builds the DLL, drops it and a benchmark script next
to ShooterGame.exe, starts single-player on the given map once per renderer with
-arkbench, waits for the script to close the game, collects the logs, takes the DLL back
out, and prints one row per measured stretch.

  tools\bench\run.ps1                          # spawn-point, D3D11 then Vulkan
  tools\bench\run.ps1 base -Renderer vulkan    # one renderer
  tools\bench\run.ps1 tames -Extra "-usehyperthreading"

Refuses to start while another game is using the GPU or ARK is already open, unless -Force.
#>
param(
    [string]$Script = "spawn-point",
    [ValidateSet("both", "d3d11", "vulkan")][string]$Renderer = "both",
    [string]$Map = "TheIsland",
    [string]$Extra = "",
    [int]$TimeoutMinutes = 20,
    [switch]$NoBuild,
    [switch]$Force
)
$ErrorActionPreference = "Stop"
$repo = Resolve-Path "$PSScriptRoot\..\.."
$game = if ($env:ARK_DIR) { $env:ARK_DIR } else { "C:\Program Files (x86)\Steam\steamapps\common\ARK" }
$bin = Join-Path $game "ShooterGame\Binaries\Win64"
$scriptPath = if (Test-Path $Script) { Resolve-Path $Script } else { Join-Path $PSScriptRoot "$Script.txt" }
if (-not (Test-Path $scriptPath)) { throw "no script $Script (looked for $scriptPath)" }

if (-not $Force) {
    if (Get-Process ShooterGame -ErrorAction SilentlyContinue) { throw "ARK is already running" }
    $busy = Get-Process | Where-Object { $_.ProcessName -match '-Win64-Shipping$|^Subnautica|^ROB' }
    if ($busy) { throw "another game is running: $($busy.ProcessName -join ', ') (use -Force to run anyway)" }
    $util = & nvidia-smi --query-gpu=utilization.gpu --format=csv,noheader,nounits 2>$null
    if ($util -and [int]$util -gt 20) { throw "GPU is $util% busy (use -Force to run anyway)" }
}
if (-not (Get-Process steam -ErrorAction SilentlyContinue)) { Write-Warning "Steam is not running; ARK needs it to start" }

if (-not $NoBuild) {
    Push-Location $repo
    try { cargo build --release -p ark-render; if ($LASTEXITCODE) { throw "build failed" } } finally { Pop-Location }
}
$dll = Join-Path $repo "target\release\d3d11.dll"
$stamp = Get-Date -Format "yyyy-MM-dd-HHmmss"
$outRoot = Join-Path $repo "target\bench\$stamp-$([IO.Path]::GetFileNameWithoutExtension($scriptPath))"
New-Item -ItemType Directory -Force $outRoot | Out-Null

$renderers = if ($Renderer -eq "both") { @("d3d11", "vulkan") } else { @($Renderer) }
$made = @("d3d11.dll", "ark-bench.txt", "ark-bench-results.txt", "ark-render.log", "ark-render-profile.txt")
try {
    foreach ($r in $renderers) {
        foreach ($f in $made) { Remove-Item (Join-Path $bin $f) -ErrorAction SilentlyContinue }
        Copy-Item $dll $bin
        Copy-Item $scriptPath (Join-Path $bin "ark-bench.txt")
        # The engine's Vulkan renderer builds each pipeline the first time it draws with
        # it and keeps them in Saved/ on exit with this switch, so the second Vulkan run
        # is the one without first-use stalls.
        $launch = "$Map`?listen -arkbench -nosplash $(if ($r -eq 'vulkan') { '-vulkan -savevulkanpsocacheonexit' }) $Extra".Trim()
        Write-Host "[$r] ShooterGame.exe $launch"
        $p = Start-Process (Join-Path $bin "ShooterGame.exe") -ArgumentList $launch -WorkingDirectory $bin -PassThru
        $log = Join-Path $bin "ark-render.log"
        $shown = 0
        while (-not $p.WaitForExit(30000)) {
            if ((Get-Date) - $p.StartTime -gt [TimeSpan]::FromMinutes($TimeoutMinutes)) {
                Write-Warning "[$r] still running after $TimeoutMinutes min; closing it"
                Stop-Process -Id $p.Id -Force
                break
            }
            if (Test-Path $log) {
                $lines = @(Get-Content $log)
                $lines | Select-Object -Skip $shown | Where-Object { $_ -like "bench:*" } | ForEach-Object { Write-Host "[$r] $_" }
                $shown = $lines.Count
            }
        }
        $dir = Join-Path $outRoot $r
        New-Item -ItemType Directory -Force $dir | Out-Null
        foreach ($f in "ark-bench-results.txt", "ark-render.log", "ark-render-profile.txt") {
            Copy-Item (Join-Path $bin $f) $dir -ErrorAction SilentlyContinue
        }
        Copy-Item (Join-Path $game "ShooterGame\Saved\Logs\ShooterGame.log") $dir -ErrorAction SilentlyContinue
    }
}
finally {
    foreach ($f in $made) { Remove-Item (Join-Path $bin $f) -ErrorAction SilentlyContinue }
}

$rows = Get-ChildItem $outRoot -Recurse -Filter ark-bench-results.txt | Get-Content | Where-Object { $_ -like "result *" } | ForEach-Object {
    $h = [ordered]@{}
    foreach ($kv in ($_ -replace '^result ', '' -split ' ')) { $k, $v = $kv -split '=', 2; $h[$k] = $v }
    [pscustomobject]$h
}
if ($rows) {
    $rows | Format-Table name, renderer, fps_median, ms_p95, ms_p99, game_ms, render_ms, gpu_ms, draws, mergeable -AutoSize
} else {
    Write-Warning "no measurements; see ark-render.log in $outRoot"
}
Write-Host "results: $outRoot"
