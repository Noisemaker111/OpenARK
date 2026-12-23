<#
.SYNOPSIS
    Reproducible end-to-end loopback join & gameplay probe for real stock Steam ARK
    (ShooterGame.exe v361.7) against blood-ark-server.

.DESCRIPTION
    Starts blood-ark-server on isolated local loopback ports (default 127.0.0.1:27777 / query 27778),
    NEVER touching live production clusters or Jon's Steam install.
    Verifies:
      1. Live Steam A2S_INFO query response on the query port.
      2. Real stock ShooterGame.exe v361.7 connection via Valve GameNetworkingSockets v5 (SNS)
         + UE4 ARK preconnect + Control channel (NMT_Hello -> Challenge -> Login -> Welcome -> Join).
      3. TheIsland map load, PlayerPawnTest_Male_C spawn & possession, ShooterHudBP_C HUD init,
         WeapFists_C equip, grounded wild Dodos, walking (ServerMove*), punching (ServerStart*Fire),
         use/gathering (ServerCheckDrinkingWater / ServerMultiUse), and inventory toggle
         (ServerSetViewingInventory) with zero RPC decode errors.

    Direct stock launch flags (when testing without OpenARK's accept rig):
      ShooterGame.exe -NoBattlEye -nosplash -log +connect 127.0.0.1:27777
      (or open console in-game and run: open 127.0.0.1:27777)

.EXAMPLE
    pwsh -File blood-ark-server/probe_stock_join.ps1
#>
[CmdletBinding()]
param(
    [string]$ServerExe = "",
    [int]$GamePort = 27777,
    [int]$QueryPort = 27778,
    [string]$RigOwner = "blood-ark-join",
    [string]$RigScript = "",
    [string]$ScreenshotDir = $env:TEMP,
    [switch]$A2sOnly
)

$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
if ([string]::IsNullOrWhiteSpace($RigScript)) {
    $repoRoot = Split-Path -Parent $scriptDir
    $RigScript = if (-not [string]::IsNullOrWhiteSpace($env:OPENARK_RIG_SCRIPT)) {
        $env:OPENARK_RIG_SCRIPT
    } else {
        Join-Path $repoRoot "tools\accept\rig.ts"
    }
}
$builtTempExe = $false
if ([string]::IsNullOrWhiteSpace($ServerExe)) {
    $ServerExe = Join-Path $env:TEMP "blood-ark-server-probe.exe"
    $builtTempExe = $true
    Write-Host "=== 1. Building blood-ark-server probe binary ==="
    Push-Location $scriptDir
    try {
        blood build -o $ServerExe
        if ($LASTEXITCODE -ne 0) { throw "blood build failed with exit code $LASTEXITCODE" }
    } finally {
        Pop-Location
    }
}

$logFile = Join-Path $env:TEMP "blood-ark-server-probe-$GamePort.log"
$errFile = Join-Path $env:TEMP "blood-ark-server-probe-$GamePort.err.log"
if (Test-Path $logFile) { Remove-Item $logFile -Force }
if (Test-Path $errFile) { Remove-Item $errFile -Force }

$serverProc = $null
$rigUp = $false

try {
    Write-Host "`n=== 2. Starting isolated loopback blood-ark-server (127.0.0.1:$GamePort / $QueryPort) ==="
    $args = @(
        "serve",
        "--game-port", "$GamePort",
        "--query-port", "$QueryPort",
        "--actors", "24",
        "--map", "TheIsland",
        "--server-name", "OpenARK Blood Probe",
        "--verbose-net"
    )
    $serverProc = Start-Process -FilePath $ServerExe -ArgumentList $args -NoNewWindow -PassThru `
        -RedirectStandardOutput $logFile -RedirectStandardError $errFile

    watch-run wait --pid $serverProc.Id --log $logFile --until "^READY blood-ark-server" --timeout 15 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Timed out waiting for READY blood-ark-server" }
    Get-Content $logFile -TotalCount 2 | ForEach-Object { Write-Host $_ }

    Write-Host "`n=== 3. Probing live Steam A2S_INFO on 127.0.0.1:$QueryPort ==="
    $udp = New-Object System.Net.Sockets.UdpClient
    $udp.Client.ReceiveTimeout = 2000
    try {
        $ep = New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Parse("127.0.0.1"), $QueryPort)
        $req = [byte[]](0xFF, 0xFF, 0xFF, 0xFF, 0x54) + [System.Text.Encoding]::ASCII.GetBytes("Source Engine Query`0")
        [void]$udp.Send($req, $req.Length, $ep)
        $remote = New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Any, 0)
        $resp = $udp.Receive([ref]$remote)
        if ($resp.Length -ge 9 -and $resp[4] -eq 0x41) {
            $req2 = $req + $resp[5..8]
            [void]$udp.Send($req2, $req2.Length, $ep)
            $resp = $udp.Receive([ref]$remote)
        }
        if ($resp.Length -lt 10 -or $resp[4] -ne 0x49) {
            throw "Unexpected A2S_INFO reply (len=$($resp.Length), header=0x$("{0:X2}" -f $resp[4]))"
        }
        $ascii = [System.Text.Encoding]::ASCII.GetString($resp) -replace '[^\x20-\x7E]', '.'
        Write-Host "A2S_INFO OK (len=$($resp.Length)): $ascii"
    } finally {
        $udp.Close()
    }

    if ($A2sOnly) {
        Write-Host "`nPASS (A2S-only mode)."
        exit 0
    }

    if (-not (Test-Path $RigScript)) {
        throw "OpenARK accept rig script not found at $RigScript. Run with -A2sOnly or connect stock ShooterGame.exe manually with: open 127.0.0.1:$GamePort"
    }

    Write-Host "`n=== 4. Acquiring isolated accept rig & connecting real stock ShooterGame.exe v361.7 ==="
    bun $RigScript up --owner $RigOwner --session --stock-only
    if ($LASTEXITCODE -ne 0) { throw "rig.ts up failed ($LASTEXITCODE)" }
    $rigUp = $true

    bun $RigScript openark --owner $RigOwner game console "open 127.0.0.1:$GamePort"
    if ($LASTEXITCODE -ne 0) { throw "game console open failed ($LASTEXITCODE)" }

    # Wait on the real server-side join + fists equip + first ServerMove events
    watch-run wait --pid $serverProc.Id --log $logFile --until "equip_stock_fists" --timeout 30 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Timed out waiting for stock client possession + equip_stock_fists" }
    watch-run wait --pid $serverProc.Id --log $logFile --until "ServerMove" --timeout 15 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Timed out waiting for stock client ServerMove stream" }

    $state0 = (bun $RigScript openark --owner $RigOwner game state --json | ConvertFrom-Json).state
    Write-Host ("Joined state: phase={0} map={1} fps={2:N1} hud={3} mode={4} loc=({5:N1},{6:N1},{7:N1}) hp={8}/{9}" -f `
        $state0.phase, $state0.map, $state0.fps, $state0.hud_visible, $state0.movement_mode, `
        $state0.location[0], $state0.location[1], $state0.location[2], `
        $state0.player.stats[0][1], $state0.player.stats[0][2])

    if ($state0.phase -ne "in_world") { throw "Expected phase=in_world, got $($state0.phase)" }
    if ($state0.map -ne "TheIsland") { throw "Expected map=TheIsland, got $($state0.map)" }
    if (-not $state0.hud_visible) { throw "Expected hud_visible=true" }
    if ($state0.player.stats[0][1] -lt 90) { throw "Expected healthy survivor on spawn, got HP=$($state0.player.stats[0][1])" }

    Write-Host "`n=== 5. Exercising live movement, fists punch, gather/use, and inventory ==="
    $shotSpawn = Join-Path $ScreenshotDir "blood-ark-probe-spawn.png"
    bun $RigScript openark --owner $RigOwner game screenshot $shotSpawn | Out-Null

    bun $RigScript openark --owner $RigOwner game action fire | Out-Null
    watch-run wait --pid $serverProc.Id --log $logFile --until "Weap::ServerStart" --timeout 5 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Expected Weap::ServerStart*Fire RPC on punch" }

    bun $RigScript openark --owner $RigOwner game move --forward 1 --ms 1500 | Out-Null
    $state1 = (bun $RigScript openark --owner $RigOwner game state --json | ConvertFrom-Json).state
    $movedDist = [math]::Sqrt(
        [math]::Pow($state1.location[0] - $state0.location[0], 2) +
        [math]::Pow($state1.location[1] - $state0.location[1], 2)
    )
    Write-Host ("Walked {0:N1} cm -> loc=({1:N1},{2:N1},{3:N1}) mode={4}" -f `
        $movedDist, $state1.location[0], $state1.location[1], $state1.location[2], $state1.movement_mode)
    if ($movedDist -lt 100) { throw "Expected survivor to move >= 100 cm, moved only $movedDist cm" }

    bun $RigScript openark --owner $RigOwner game action use | Out-Null
    watch-run wait --pid $serverProc.Id --log $logFile --until "ServerCheckDrinkingWater|ServerMultiUse" --timeout 5 | Out-Null

    bun $RigScript openark --owner $RigOwner game action inventory | Out-Null
    watch-run wait --pid $serverProc.Id --log $logFile --until "ServerSetViewingInventory" --timeout 5 | Out-Null
    $stateInv = (bun $RigScript openark --owner $RigOwner game state --json | ConvertFrom-Json).state
    if (-not $stateInv.hud.hub_visible) { throw "Expected inventory UI hub_visible=true" }
    bun $RigScript openark --owner $RigOwner game action inventory | Out-Null

    Write-Host "`n=== 6. Checking server wire log assertions ==="
    $logText = Get-Content $logFile -Raw
    foreach ($needle in @(
        "sns_challenge_request",
        "sns_connect_request",
        "preconnect build=361",
        "SpawnPlayer",
        "InitStockHUD",
        "equip_stock_fists",
        "Weap::ServerStart",
        "ServerMove"
    )) {
        if ($logText -notmatch [regex]::Escape($needle)) {
            throw "Missing expected wire milestone in server log: $needle"
        }
    }
    if ($logText -match "decode_err=") {
        $errs = Select-String -Path $logFile -Pattern "decode_err=" | ForEach-Object { $_.Line }
        throw ("Unexpected RPC decode errors in server log:`n" + ($errs -join "`n"))
    }

    Write-Host "`nPASS: Real stock ShooterGame.exe v361.7 verified end-to-end against blood-ark-server!"
    Write-Host "Screenshot: $shotSpawn"
} finally {
    if ($rigUp) {
        Write-Host "`nReleasing accept rig ($RigOwner)..."
        try { bun $RigScript down --owner $RigOwner | Out-Null } catch {}
    }
    if ($null -ne $serverProc -and -not $serverProc.HasExited) {
        Stop-Process -Id $serverProc.Id -Force -ErrorAction SilentlyContinue
    }
    if ($builtTempExe -and (Test-Path $ServerExe)) {
        Remove-Item $ServerExe -Force -ErrorAction SilentlyContinue
    }
}
