<#
One command from build to numbers. Builds the DLL, drops it and a benchmark script next
to the exe, starts the game (or the dedicated server) with -arkbench, waits for the
script to close it, collects the logs into target\bench\, takes the DLL back out, and
prints one row per recorded stretch.

  tools\bench\run.ps1                                   # client: spawn-point, D3D11 then Vulkan
  tools\bench\run.ps1 base -Renderer vulkan             # client, one renderer
  tools\bench\run.ps1 tames -Extra "-usehyperthreading"
  tools\bench\run.ps1 server-idle -Server               # dedicated server, nobody connected
  tools\bench\run.ps1 server-idle -Server -Extra "-nitradotest2"
  tools\bench\run.ps1 base -Renderer headless          # client on the null renderer: no GPU, idle priority

-Renderer headless runs the whole client (game, animation, every draw the renderer
issues) with GPU calls going to Unreal's null renderer (-arkheadless), at idle priority.
It reports CPU per frame per thread (gt_cpu_ms,
rt_cpu_ms) and the frame rate the CPU alone allows (cpu_fps); GPU time needs a real run.

The server runs private (random server password), with RCON on for the script's admin
commands (random admin password), and saves into its own folder (-AltSaveDirectoryName=
ArkBench) so a real server's save in the same install is never touched.

Refuses to start while another game is running, ARK is already open, or the PC's
compute picker (~/4thwall/tools/compute.mjs pick local-gpu) says the GPU is held by
another session's job, unless -Force.
#>
param(
    [string]$Script = "spawn-point",
    [ValidateSet("both", "d3d11", "vulkan", "headless")][string]$Renderer = "both",
    [switch]$Server,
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
    if (Get-Process ShooterGame, ShooterGameServer -ErrorAction SilentlyContinue) { throw "ARK or its server is already running" }
    $busy = Get-Process | Where-Object { $_.ProcessName -match '-Win64-Shipping$|^Subnautica|^ROB' }
    if ($busy) { throw "another game is running: $($busy.ProcessName -join ', ') (use -Force to run anyway)" }
    # The PC's shared compute picker sees GPU jobs from every session, including model
    # runs that hold VRAM between batches. Headless runs are gated too: other sessions'
    # GPU guards still see ARK's window and the Steam overlay on the GPU.
    $picker = Join-Path $env:USERPROFILE "4thwall\tools\compute.mjs"
    if (Test-Path $picker) {
        $pick = & node $picker pick local-gpu 2>&1
        if ($LASTEXITCODE) { throw "the GPU is not free (use -Force to run anyway):`n$($pick -join "`n")" }
    } else {
        $util = & nvidia-smi --query-gpu=utilization.gpu --format=csv,noheader,nounits 2>$null
        if ($util -and [int]$util -gt 20) { throw "GPU is $util% busy (use -Force to run anyway)" }
    }
}
if (-not $Server -and -not (Get-Process steam -ErrorAction SilentlyContinue)) { Write-Warning "Steam is not running; ARK needs it to start" }

if (-not $NoBuild) {
    # rustup installs into ~/.cargo/bin, which shells started by agents don't always have on PATH.
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH" }
    Push-Location $repo
    try { cargo build --release -p ark-render; if ($LASTEXITCODE) { throw "build failed" } } finally { Pop-Location }
}
$dll = Join-Path $repo "target\release\d3d11.dll"
$stamp = Get-Date -Format "yyyy-MM-dd-HHmmss"
$outRoot = Join-Path $repo "target\bench\$stamp-$([IO.Path]::GetFileNameWithoutExtension($scriptPath))"
New-Item -ItemType Directory -Force $outRoot | Out-Null

function Secret { -join ((48..57) + (97..122) | Get-Random -Count 16 | ForEach-Object { [char]$_ }) }

$runs = if ($Server) { @("server") } elseif ($Renderer -eq "both") { @("d3d11", "vulkan") } else { @($Renderer) }
$made = @("d3d11.dll", "ark-bench.txt", "ark-bench-results.txt", "ark-render.log", "ark-render-profile.txt")
try {
    foreach ($r in $runs) {
        foreach ($f in $made) { Remove-Item (Join-Path $bin $f) -ErrorAction SilentlyContinue }
        Copy-Item $dll $bin
        Copy-Item $scriptPath (Join-Path $bin "ark-bench.txt")
        if ($r -eq "server") {
            $exe = "ShooterGameServer.exe"
            $url = "$Map`?listen?SessionName=arkbench-$(Secret)?ServerPassword=$(Secret)?ServerAdminPassword=$(Secret)?RCONEnabled=True?RCONPort=32330?MaxPlayers=10"
            $launch = "$url -server -log -NoBattlEye -AltSaveDirectoryName=ArkBench -arkbench $Extra".Trim()
        } else {
            $exe = "ShooterGame.exe"
            # The engine's Vulkan renderer builds each pipeline the first time it draws
            # with it and keeps them in Saved/ on exit with this switch, so the second
            # Vulkan run is the one without first-use stalls.
            $mode = switch ($r) { "vulkan" { "-vulkan -savevulkanpsocacheonexit" } "headless" { "-arkheadless -unattended" } default { "" } }
            $launch = "$Map`?listen -arkbench -nosplash -NoBattlEye $mode $Extra".Trim()
        }
        Write-Host "[$r] $exe $($launch -replace 'Password=\w+', 'Password=***')"
        $p = Start-Process (Join-Path $bin $exe) -ArgumentList $launch -WorkingDirectory $bin -PassThru
        # Headless numbers are CPU time per thread, which priority doesn't change, so it
        # never takes CPU from whatever else the PC is doing.
        if ($r -eq "headless") { $p.PriorityClass = "Idle" }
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
if (-not $rows) {
    Write-Warning "no measurements; see ark-render.log in $outRoot"
} elseif ($Server) {
    $rows | Format-Table name, tick_hz, tick_ms_mean, tick_ms_p99, tick_ms_max, cpu_cores, ram_mb, private_mb -AutoSize
} elseif ($Renderer -eq "headless") {
    $rows | Format-Table name, renderer, cpu_fps, gt_cpu_ms, rt_cpu_ms, draws, tick_hz, cpu_cores, ram_mb -AutoSize
} else {
    $rows | Format-Table name, renderer, fps_median, ms_p95, ms_p99, game_ms, render_ms, gpu_ms, draws, inst_batches, draws_saved, cpu_cores -AutoSize
}
Write-Host "results: $outRoot"
