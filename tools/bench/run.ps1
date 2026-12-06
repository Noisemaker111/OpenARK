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
  tools\bench\run.ps1 base -Renderer headless -Join    # the client joins a local dedicated server

-Renderer headless runs the whole client (game, animation, every draw the renderer
issues) with GPU calls going to Unreal's null renderer (-arkheadless), at idle priority.
It reports CPU per frame per thread (gt_cpu_ms,
rt_cpu_ms) and the frame rate the CPU alone allows (cpu_fps); GPU time needs a real run.

-Join starts a dedicated server from the same install first (no join password,
random name, idle priority) and has the client join it instead of hosting the map itself, as a
player on the VPS would: the client then runs no server work (wild creature spawning,
structure decay, AI). The script's cheats go to that server: the client is made admin
first. The server's log is kept as ark-render-server.log next to the client's results.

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
    [switch]$Join,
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
    # `-Renderer headless` uses Unreal's null RHI (0% GPU, 0 MB VRAM), launches hidden with
    # `-nosound`, runs at Idle priority pinned to the top 4 logical cores, and reports
    # per-thread CPU cycles (`QueryThreadCycleTime`) + deterministic RHI counters, so it can
    # safely run alongside games or busy GPUs without disturbing them or skewing metrics.
    if ($Renderer -ne "headless" -and -not $Server) {
        $busy = Get-Process | Where-Object { $_.ProcessName -match '-Win64-Shipping$|^Subnautica|^ROB' }
        if ($busy) { throw "another game is running: $($busy.ProcessName -join ', ') (use -Force to run anyway)" }
        $picker = Join-Path $env:USERPROFILE "4thwall\tools\compute.mjs"
        if (Test-Path $picker) {
            $pick = & node $picker pick local-gpu 2>&1
            if ($LASTEXITCODE) { throw "the GPU is not free (use -Force to run anyway):`n$($pick -join "`n")" }
        } else {
            $util = & nvidia-smi --query-gpu=utilization.gpu --format=csv,noheader,nounits 2>$null
            if ($util -and [int]$util -gt 20) { throw "GPU is $util% busy (use -Force to run anyway)" }
        }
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
$made = @("d3d11.dll", "ark-bench.txt", "ark-bench-results.txt", "ark-render.log", "ark-render-server.log", "ark-render-profile.txt")
$host_ = $null
$saveName = "ArkBench-$stamp"
# A dedicated server on Windows saves into Saved\SavedArks and its settings into
# Saved\Config\WindowsServer whatever -AltSaveDirectoryName says (seen 2026-12-06). A
# server run here may only make them fresh and removes them after; if they exist, they
# are some real server's, so the run stops.
$serverState = @("SavedArks", "Config\WindowsServer") | ForEach-Object { Join-Path $game "ShooterGame\Saved\$_" }
if ($Join -or $Server) {
    $found = $serverState | Where-Object { Test-Path $_ }
    if ($found) { throw "a server's save or settings are already here ($($found -join ', ')); a bench server would overwrite them" }
}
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
            $target = "$Map`?listen"
            if ($Join) {
                $adminPw = Secret
                # No join password: the client's `open` doesn't pass one on (the server
                # answers "Empty Password Field"), nor a Steam login ticket, which the
                # server checks at login ("Invalid authentication token") unless
                # -UseOldAuthenticaionTiming (the exe's own spelling; UShooterEngine::Init
                # clears GUseInlineLoginAuthentication on it). It runs only for the bench,
                # under a random name, behind the router.
                # ${} because `?` is allowed in PowerShell variable names.
                $url = "$Map`?listen?SessionName=arkbench-$(Secret)?ServerAdminPassword=${adminPw}?RCONEnabled=True?RCONPort=32330?MaxPlayers=10"
                Write-Host "[$r] local server for the client to join"
                $host_ = Start-Process (Join-Path $bin "ShooterGameServer.exe") -ArgumentList "$url -server -NoBattlEye -UseOldAuthenticaionTiming -AltSaveDirectoryName=$saveName -arkbench -arkbenchwatch" -WorkingDirectory $bin -PassThru
                $host_.PriorityClass = "Idle"
                # Up when RCON answers, which the server opens once the map is loaded.
                # The same -TimeoutMinutes as the client bounds it.
                $up = $false
                $shownS = 0
                $slog = Join-Path $bin "ark-render-server.log"
                while (-not $up -and -not $host_.WaitForExit(2000)) {
                    if ((Get-Date) - $host_.StartTime -gt [TimeSpan]::FromMinutes($TimeoutMinutes)) { break }
                    $t = New-Object Net.Sockets.TcpClient
                    try { $t.Connect("127.0.0.1", 32330); $up = $true } catch {} finally { $t.Dispose() }
                    if (Test-Path $slog) {
                        $sl = @(Get-Content $slog)
                        $sl | Select-Object -Skip $shownS | Where-Object { $_ -notlike "  *" } | ForEach-Object { Write-Host "[server] $_" }
                        $shownS = $sl.Count
                    }
                }
                if (-not $up) {
                    $why = if ($host_.HasExited) { "exited (code $($host_.ExitCode))" } else { "did not open RCON within $TimeoutMinutes min" }
                    throw "the local server $why; see ark-render-server.log"
                }
                Write-Host "[server] up after $([int]((Get-Date) - $host_.StartTime).TotalSeconds) s"
                # The client reads no server address from its command line; it starts in
                # the main menu and the script joins from there.
                $target = ""
                $lines = @("join 127.0.0.1:7777", "cmd EnableCheats ${adminPw}") + (Get-Content $scriptPath)
                Set-Content (Join-Path $bin "ark-bench.txt") $lines
            }
            # The engine's Vulkan renderer builds each pipeline the first time it draws
            # with it and keeps them in Saved/ on exit with this switch, so the second
            # Vulkan run is the one without first-use stalls.
            $mode = switch ($r) {
                "vulkan" { "-vulkan -savevulkanpsocacheonexit" }
                "headless" { "-arkheadless -unattended -nosound -ResX=320 -ResY=180 -windowed" }
                default { "" }
            }
            $launch = "$target -arkbench -nosplash -NoBattlEye $mode $Extra".Trim()
        }
        Write-Host "[$r] $exe $($launch -replace 'Password=\w+', 'Password=***')"
        $startParams = @{
            FilePath         = (Join-Path $bin $exe)
            ArgumentList     = $launch
            WorkingDirectory = $bin
            PassThru         = $true
        }
        if ($r -eq "headless") { $startParams.WindowStyle = "Hidden" }
        $p = Start-Process @startParams
        # Headless runs at Idle priority pinned to the top 4 logical cores (leaving primary
        # cores + 100% of the GPU for whatever else is running). Metrics are per-thread CPU
        # cycles (`QueryThreadCycleTime`) + deterministic RHI counters, invariant to load.
        if ($r -eq "headless") {
            $p.PriorityClass = "Idle"
            $nCores = [Environment]::ProcessorCount
            if ($nCores -ge 8) {
                $mask = 0L
                for ($c = $nCores - 4; $c -lt $nCores; $c++) { $mask = $mask -bor (1L -shl $c) }
                try { $p.ProcessorAffinity = [IntPtr]$mask } catch {}
            }
        }
        $log = Join-Path $bin $(if ($r -eq "server") { "ark-render-server.log" } else { "ark-render.log" })
        $shown = 0
        while (-not $p.WaitForExit(30000)) {
            if ((Get-Date) - $p.StartTime -gt [TimeSpan]::FromMinutes($TimeoutMinutes)) {
                Write-Warning "[$r] still running after $TimeoutMinutes min; closing it"
                Add-Content (Join-Path $bin "ark-bench-results.txt") "failed still running after $TimeoutMinutes min (see ark-render.log for the last step)"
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
        if ($host_) { Stop-Process -Id $host_.Id -Force -ErrorAction SilentlyContinue; $host_.WaitForExit(); $host_ = $null }
        foreach ($f in "ark-bench-results.txt", "ark-render.log", "ark-render-server.log", "ark-render-profile.txt") {
            Copy-Item (Join-Path $bin $f) $dir -ErrorAction SilentlyContinue
        }
        Copy-Item (Join-Path $game "ShooterGame\Saved\Logs\ShooterGame.log") $dir -ErrorAction SilentlyContinue
        # A crash ends the game without the bench's own result or `failed` line: name it
        # from the crash stack the engine writes, and take the stack and dump with the run.
        $results = Join-Path $dir "ark-bench-results.txt"
        $ended = (Test-Path $results) -and (Select-String -Path $results -Pattern '^(result|failed) ' -Quiet)
        $crashes = @(Get-ChildItem (Join-Path $game "ShooterGame\Saved\Logs") -File -ErrorAction SilentlyContinue |
            Where-Object { $_.Extension -in ".crashstack", ".dmp" -and $_.LastWriteTime -ge $p.StartTime })
        $stack = $crashes | Where-Object Extension -eq ".crashstack" | Select-Object -First 1
        if ($stack) {
            # UTF-16 with no byte order mark.
            $frames = [Text.Encoding]::Unicode.GetString([IO.File]::ReadAllBytes($stack.FullName)) -split "`r?`n" |
                Where-Object { $_ -match '\.(exe|dll)!' } | ForEach-Object { ($_ -split '\(')[0].Trim() } | Select-Object -First 4
            Add-Content $results "failed the game crashed: $($frames -join ' < ')"
        } elseif (-not $ended -and $p.HasExited) {
            Add-Content $results "failed the game exited (code $($p.ExitCode)) without a result"
        }
        $crashes | Move-Item -Destination $dir -Force -ErrorAction SilentlyContinue
    }
}
finally {
    if ($host_) { Stop-Process -Id $host_.Id -Force -ErrorAction SilentlyContinue; $host_.WaitForExit() }
    foreach ($f in $made) { Remove-Item (Join-Path $bin $f) -ErrorAction SilentlyContinue }
    # This run's server made them fresh (checked above).
    if ($Join -or $Server) { $serverState | Where-Object { Test-Path $_ } | Remove-Item -Recurse -Force }
}

# The bench stops itself with a `failed <reason>` line when the game reports a failed
# join or map change, or a step stops making progress.
$failed = @(Get-ChildItem $outRoot -Recurse -Filter ark-bench-results.txt | Get-Content | Where-Object { $_ -like "failed *" } | ForEach-Object { $_ -replace '^failed ', '' })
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
    $rows | Format-Table name, renderer, gt_mcycles, rt_mcycles, gt_cpu_ms, rt_cpu_ms, cpu_fps, draws, queries, rhi_calls, ram_mb -AutoSize
} else {
    $rows | Format-Table name, renderer, fps_median, ms_p95, ms_p99, game_ms, render_ms, gpu_ms, draws, inst_batches, draws_saved, cpu_cores -AutoSize
}
Write-Host "results: $outRoot"
if ($failed) {
    foreach ($f in $failed) { Write-Host "FAILED: $f" -ForegroundColor Red }
    exit 1
}
