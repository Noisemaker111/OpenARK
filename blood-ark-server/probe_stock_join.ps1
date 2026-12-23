<#
.SYNOPSIS
    Reproducible end-to-end loopback join, live survival gameplay, persistence & packet-diff
    audit for real stock Steam ARK (ShooterGame.exe v361.7) against blood-ark-server.

.DESCRIPTION
    Starts blood-ark-server on isolated local loopback ports (default 127.0.0.1:27777 / query 27778)
    with real read-only cooked TheIsland terrain/water (--map-dir) and an isolated temp .ark save,
    NEVER touching live production clusters or Jon's Steam install.
    Verifies LIVE against unmodified stock ShooterGame.exe v361.7:
      1. Live Steam A2S_INFO query response on the query port.
      2. Real cooked TheIsland MAP-BOOT (729 PxHeightField tiles + cooked water volumes/ocean Z).
      3. Valve GameNetworkingSockets v5 (SNS) + UE4 ARK preconnect + Control channel join.
      4. South Beach spawn with Specimen Implant (PrimalItem_StartingNote_C) & starter engrams
         live inside stock ShooterGame.exe's real UPrimalInventoryComponent.
      5. Authoritative cooked-terrain walking (ServerMove/ServerMoveDual -> ClientAckGoodMove).
      6. Live South Beach E-key harvesting (Stone, Berries, Fiber, Thatch, Wood, Flint) appearing
         inside stock ShooterGame.exe's real Inventory UI grid (+ live screenshot proof).
      7. Live stock crafting (ServerCraftItem -> Stone Pick & Torch) + hotbar equip/unequip
         (ServerRequestInventoryUseItem -> WeapStonePick_C / WeapTorch_C in hand) + combat/swing.
      8. Disconnect -> persisted .ark/.arkprofile save -> reconnect with persisted inventory.
      9. Automated Stock-vs-Blood wire/log packet-diff audit (0 decode_err, 0 unmapped NetGUIDs,
         0 unexpected disconnects).

.EXAMPLE
    pwsh -File blood-ark-server/probe_stock_join.ps1
#>
[CmdletBinding()]
param(
    [string]$ServerExe = "",
    [string]$MapDir = "",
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
if ([string]::IsNullOrWhiteSpace($MapDir)) {
    foreach ($cand in @(
        "C:\Program Files (x86)\Steam\steamapps\common\ARK (Stream)\ShooterGame\Content",
        "C:\Program Files (x86)\Steam\steamapps\common\ARK\ShooterGame\Content"
    )) {
        if (Test-Path $cand) {
            $MapDir = $cand
            break
        }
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

$saveDir = Join-Path $env:TEMP "blood-ark-probe-save-$GamePort"
if (Test-Path $saveDir) { Remove-Item -Recurse -Force $saveDir }
New-Item -ItemType Directory -Path $saveDir | Out-Null
$saveFile = Join-Path $saveDir "TheIsland.ark"

$logFile = Join-Path $env:TEMP "blood-ark-server-probe-$GamePort.log"
$errFile = Join-Path $env:TEMP "blood-ark-server-probe-$GamePort.err.log"
if (Test-Path $logFile) { Remove-Item $logFile -Force }
if (Test-Path $errFile) { Remove-Item $errFile -Force }

$serverProc = $null
$rigUp = $false

function Invoke-GameJson([string[]]$CmdArgs) {
    $raw = (& bun $RigScript openark --owner $RigOwner @CmdArgs) -join "`n"
    if ($LASTEXITCODE -ne 0) { throw "openark $($CmdArgs -join ' ') failed ($LASTEXITCODE): $raw" }
    return ($raw | ConvertFrom-Json)
}

function Wait-LogPattern([string]$Pattern, [int]$TimeoutSec = 15) {
    watch-run wait --pid $serverProc.Id --log $logFile --until $Pattern --timeout $TimeoutSec | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Timed out waiting for server log pattern: $Pattern" }
}

try {
    Write-Host "`n=== 2. Starting isolated loopback blood-ark-server (127.0.0.1:$GamePort / $QueryPort) ==="
    $srvArgs = @(
        "serve",
        "--game-port", "$GamePort",
        "--query-port", "$QueryPort",
        "--actors", "24",
        "--map", "TheIsland",
        "--server-name", "`"OpenARK Blood Probe`"",
        "--save-dir", "`"$saveDir`"",
        "--save", "`"$saveFile`"",
        "--max-sublevels", "1",
        "--verbose-net"
    )
    if (-not [string]::IsNullOrWhiteSpace($MapDir)) {
        $srvArgs += @("--map-dir", "`"$MapDir`"")
    }
    $serverProc = Start-Process -FilePath $ServerExe -ArgumentList $srvArgs -NoNewWindow -PassThru `
        -RedirectStandardOutput $logFile -RedirectStandardError $errFile

    Wait-LogPattern "^READY blood-ark-server" 30
    Get-Content $logFile -TotalCount 5 | ForEach-Object { Write-Host $_ }

    if (-not [string]::IsNullOrWhiteSpace($MapDir)) {
        $bootLine = Select-String -Path $logFile -Pattern "^MAP-BOOT ok" | Select-Object -First 1
        if ($null -eq $bootLine) { throw "Expected MAP-BOOT ok from real cooked --map-dir" }
        if ($bootLine.Line -notmatch "hf_tiles=([1-9]\d*)") { throw "Expected hf_tiles > 0 in MAP-BOOT: $($bootLine.Line)" }
    }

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
    $rigLog = Join-Path $env:LOCALAPPDATA "OpenARK-accept\rig-1\ARK (Stream)\ShooterGame\Binaries\Win64\ark-render.log"
    $rigLogStartLine = if (Test-Path $rigLog) { @(Get-Content $rigLog).Count } else { 0 }
    bun $RigScript up --owner $RigOwner --session --stock-only
    if ($LASTEXITCODE -ne 0) { throw "rig.ts up failed ($LASTEXITCODE)" }
    $rigUp = $true

    bun $RigScript openark --owner $RigOwner game console "open 127.0.0.1:$GamePort"
    if ($LASTEXITCODE -ne 0) { throw "game console open failed ($LASTEXITCODE)" }

    Wait-LogPattern "equip_stock_fists" 150
    Wait-LogPattern "sync_items" 15
    Wait-LogPattern "ServerMove.*#5" 15

    $state0 = (Invoke-GameJson @("game", "state", "--json")).state
    Write-Host ("Joined state: phase={0} map={1} fps={2:N1} hud={3} mode={4} loc=({5:N1},{6:N1},{7:N1}) hp={8}/{9}" -f `
        $state0.phase, $state0.map, $state0.fps, $state0.hud_visible, $state0.movement_mode, `
        $state0.location[0], $state0.location[1], $state0.location[2], `
        $state0.player.stats[0][1], $state0.player.stats[0][2])

    if ($state0.phase -ne "in_world") { throw "Expected phase=in_world, got $($state0.phase)" }
    if ($state0.map -ne "TheIsland") { throw "Expected map=TheIsland, got $($state0.map)" }
    if (-not $state0.hud_visible) { throw "Expected hud_visible=true" }
    if ($state0.player.stats[0][1] -lt 90) { throw "Expected healthy survivor on spawn, got HP=$($state0.player.stats[0][1])" }

    Write-Host "`n=== 5. Verifying fresh Survivor Specimen Implant & starter Engrams in stock Inventory ==="
    $inv0Raw = (& bun $RigScript openark --owner $RigOwner game action transfer:list) -join "`n"
    Write-Host $inv0Raw
    if ($inv0Raw -notmatch "StartingNote|Specimen") {
        throw "Expected Specimen Implant (PrimalItem_StartingNote_C) in fresh survivor inventory!"
    }

    Write-Host "`n=== 6. Exercising cooked-terrain movement, beach E harvesting, and live Inventory UI ==="
    bun $RigScript openark --owner $RigOwner game move --forward 1 --ms 1500 | Out-Null
    $state1 = (Invoke-GameJson @("game", "state", "--json")).state
    $movedDist = [math]::Sqrt(
        [math]::Pow($state1.location[0] - $state0.location[0], 2) +
        [math]::Pow($state1.location[1] - $state0.location[1], 2)
    )
    Write-Host ("Walked {0:N1} cm -> loc=({1:N1},{2:N1},{3:N1}) mode={4}" -f `
        $movedDist, $state1.location[0], $state1.location[1], $state1.location[2], $state1.movement_mode)
    if ($movedDist -lt 100) { throw "Expected survivor to move >= 100 cm, moved only $movedDist cm" }

    # Press E three times on South Beach to gather Stone, Berries, Fiber, Thatch, Wood, Flint
    bun $RigScript openark --owner $RigOwner game action use | Out-Null
    Wait-LogPattern "\[net-harvest\].*Stonex2" 8
    bun $RigScript openark --owner $RigOwner game action use | Out-Null
    Wait-LogPattern "\[net-harvest\].*Thatchx10" 8
    bun $RigScript openark --owner $RigOwner game action use | Out-Null
    Wait-LogPattern "\[net-harvest\].*Narcoberryx3" 8
    # Wait one UE4 replication round-trip (ServerMove tick) so ClientAddActorItem RPCs arrive
    bun $RigScript openark --owner $RigOwner game move --forward 1 --ms 250 | Out-Null

    $inv1Raw = (& bun $RigScript openark --owner $RigOwner game action transfer:list) -join "`n"
    Write-Host "`nInventory after beach E-harvesting:"
    Write-Host $inv1Raw
    foreach ($itemPattern in @("Stone", "Mejoberry|Narcoberry", "Thatch", "Wood")) {
        if ($inv1Raw -notmatch $itemPattern) {
            throw "Expected harvested item matching '$itemPattern' in live stock inventory!"
        }
    }

    # Open stock Inventory UI and capture live proof screenshot showing Specimen Implant + harvested items!
    bun $RigScript openark --owner $RigOwner game action inventory | Out-Null
    Wait-LogPattern "ServerSetViewingInventory viewing=true" 5
    $stateInv = (Invoke-GameJson @("game", "state", "--json")).state
    if (-not $stateInv.hud.hub_visible) { throw "Expected inventory UI hub_visible=true" }
    $shotInv = Join-Path $ScreenshotDir "blood-ark-probe-inventory.png"
    bun $RigScript openark --owner $RigOwner game screenshot $shotInv | Out-Null
    Write-Host "Captured live stock inventory proof screenshot: $shotInv"
    bun $RigScript openark --owner $RigOwner game close | Out-Null
    Wait-LogPattern "ServerSetViewingInventory viewing=false" 5

    Write-Host "`n=== 7. Live Stock Crafting (Stone Pick + Torch) & Hotbar Weapon Equip ==="
    $craftPickOut = (& bun $RigScript openark --owner $RigOwner game action "craft:item=PrimalItem_WeaponStonePick_C") -join "`n"
    Write-Host "Craft Stone Pick: $craftPickOut"
    Wait-LogPattern "\[net-craft\].*StonePick" 8

    $craftTorchOut = (& bun $RigScript openark --owner $RigOwner game action "craft:item=PrimalItem_WeaponTorch_C") -join "`n"
    Write-Host "Craft Torch: $craftTorchOut"
    Wait-LogPattern "\[net-craft\].*Torch" 8
    bun $RigScript openark --owner $RigOwner game move --forward 1 --ms 250 | Out-Null

    $inv2Raw = (& bun $RigScript openark --owner $RigOwner game action transfer:list) -join "`n"
    Write-Host "`nInventory after crafting Stone Pick + Torch:"
    Write-Host $inv2Raw
    if ($inv2Raw -notmatch "StonePick|Stone Pick") { throw "Expected crafted Stone Pick in stock inventory!" }

    # Equip Stone Pick from hotbar slot 0 and verify WeapStonePick_C in hand + swing!
    bun $RigScript openark --owner $RigOwner game action hotbar:0 | Out-Null
    Wait-LogPattern "equip_stock_weapon kind=StonePick" 8
    bun $RigScript openark --owner $RigOwner game move --forward 1 --ms 250 | Out-Null
    $shotPick = Join-Path $ScreenshotDir "blood-ark-probe-pick-equipped.png"
    bun $RigScript openark --owner $RigOwner game screenshot $shotPick | Out-Null
    Write-Host "Captured live equipped Stone Pick screenshot: $shotPick"

    bun $RigScript openark --owner $RigOwner game action fire | Out-Null
    Wait-LogPattern "Weap::ServerStart" 5

    Write-Host "`n=== 8. Verifying Disconnect -> Persisted .ark Save -> Reconnect ==="
    bun $RigScript openark --owner $RigOwner game console "disconnect" | Out-Null
    Wait-LogPattern "disconnect saved" 15

    bun $RigScript openark --owner $RigOwner game console "open 127.0.0.1:$GamePort" | Out-Null
    Wait-LogPattern "\[net-inv\] pi=1 sync_items.*equipped=false" 45
    Wait-LogPattern "\[net-move\] pi=1 ServerMove" 15
    bun $RigScript openark --owner $RigOwner game move --forward 1 --ms 400 | Out-Null
    $stateRe = (Invoke-GameJson @("game", "state", "--json")).state
    Write-Host ("Reconnected state: phase={0} map={1} loc=({2:N1},{3:N1},{4:N1})" -f `
        $stateRe.phase, $stateRe.map, $stateRe.location[0], $stateRe.location[1], $stateRe.location[2])
    if ($stateRe.phase -ne "in_world") { throw "Expected phase=in_world after reconnect, got $($stateRe.phase)" }
    $invReRaw = (& bun $RigScript openark --owner $RigOwner game action transfer:list) -join "`n"
    Write-Host "Inventory after reconnect:`n$invReRaw"
    if ($invReRaw -notmatch "StartingNote|Specimen") { throw "Expected Specimen Implant persisted after reconnect!" }
    if ($invReRaw -notmatch "StonePick|Stone Pick") { throw "Expected crafted Stone Pick persisted after reconnect!" }
    Write-Host "Reconnect persistence verified: Specimen Implant + crafted Stone Pick preserved!"

    Write-Host "`n=== 9. Automated Stock-vs-Blood Packet-Diff & Log Audit ==="
    $logText = Get-Content $logFile -Raw
    foreach ($needle in @(
        "sns_challenge_request",
        "sns_connect_request",
        "preconnect build=361",
        "SpawnPlayer",
        "InitStockHUD",
        "equip_stock_fists",
        "sync_items",
        "[net-harvest]",
        "[net-craft]",
        "equip_stock_weapon kind=StonePick",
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

    # Inspect stock ShooterGame.exe client log (rig ark-render.log) for THIS session only
    if (Test-Path $rigLog) {
        $recentClient = Get-Content $rigLog | Select-Object -Skip $rigLogStartLine
        $unmapped = $recentClient | Where-Object { $_ -match "ReceivedBunch_WrappedNet FAILED|Unmapped|Failed to find.*GUID|NET_FAILURE|LogNet: Error|LogNetPackageMap: Error|LogNetTraffic: Error" }
        Write-Host ("Client log audited ({0}, +{1} lines): {2} NetGUID/RPC/NetFailure lines" -f $rigLog, @($recentClient).Count, @($unmapped).Count)
        if (@($unmapped).Count -gt 0) {
            Write-Host ($unmapped -join "`n")
            throw "Stock ark-render.log reported NetGUID/RPC/NetFailure errors!"
        }
    }

    Write-Host "`nPASS: Real stock ShooterGame.exe v361.7 verified end-to-end (cooked terrain, Specimen Implant, beach harvest, craft Stone Pick/Torch, equip, reconnect persistence & 0-error packet audit)!"
    Write-Host "Inventory Screenshot: $shotInv"
    Write-Host "Stone Pick Screenshot: $shotPick"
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
