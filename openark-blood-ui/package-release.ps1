#Requires -Version 5.1
<#
.SYNOPSIS
Reproducible public Windows release packager for OpenARK (Blood native D3D12 launcher).

.DESCRIPTION
Runs the full release verification gate from a clean mirrored build directory:
  1. Audits openark-blood-ui sources for personal paths or hardcoded private hosts.
  2. Runs `blood check`, `blood lint openark_ui` (must be 0 findings), `blood test`, and `blood build --release`.
  3. Verifies `OpenARK.exe --version` and scans the compiled binary for personal paths or servers.
  4. Stages `OpenARK.exe`, `OpenARK-<version>-win64.zip`, and `SHA256SUMS.txt` into the release directory.

Never modifies Steam or `~/.xwin/splat`.
#>
[CmdletBinding()]
param(
    # Empty means this script's folder: Windows PowerShell 5.1 has no $PSScriptRoot in param defaults under -File.
    [string]$SourceDir = "",
    [string]$BuildDir = (Join-Path $env:USERPROFILE ".cache\openark-blood-ui-build"),
    [string]$ReleaseDir = (Join-Path $env:USERPROFILE ".cache\openark-blood-ui-release"),
    # A verified openark-bundle-v<code>.zip to carry inside OpenARK.exe, so it installs offline.
    [string]$Bundle = "",
    [switch]$SkipTests
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Assert-ZeroPersonalLeaks {
    param(
        [string]$Label,
        [string]$Text
    )
    # An address inside a longer dotted run is a number table in the Blood runtime, not an address.
    $patterns = @(
        @{ Name = "Windows user profile path"; Regex = '(?i)[A-Z]:\\Users\\[A-Za-z0-9._-]+' },
        @{ Name = "Unix/macOS user home path"; Regex = '(?i)/(Users|home)/[A-Za-z0-9._-]+/' },
        @{ Name = "Private Tailscale/CGNAT IP"; Regex = '(?<![\d.])100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}(?!\.?\d)' },
        @{ Name = "Private RFC1918 192.168 IP"; Regex = '(?<![\d.])192\.168\.\d{1,3}\.\d{1,3}(?!\.?\d)' }
    )
    foreach ($p in $patterns) {
        $m = [regex]::Match($Text, $p.Regex)
        if ($m.Success) {
            throw "PRIVACY AUDIT FAILED ($Label): matched $($p.Name): '$($m.Value)'"
        }
    }
}

# A desktop app, not a console program: double-clicking OpenARK.exe must not open a terminal window.
# Blood's manifest refuses linker flags, so set the PE subsystem (2 = Windows GUI) on the linked exe.
function Set-GuiSubsystem {
    param([string]$Path)
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    $pe = [System.BitConverter]::ToInt32($bytes, 0x3C)
    # "PE\0\0" (4) + COFF header (20) + offset of Subsystem in the optional header (68).
    $at = $pe + 92
    if ([System.BitConverter]::ToUInt32($bytes, $pe) -ne 0x4550 -or $bytes[$at] -notin 2, 3) {
        throw "Not a Windows executable: $Path"
    }
    $bytes[$at] = 2
    [System.IO.File]::WriteAllBytes($Path, $bytes)
}

if (-not $SourceDir) { $SourceDir = $PSScriptRoot }
$SourceDir = (Resolve-Path $SourceDir).Path
if ($Bundle) { $Bundle = (Resolve-Path $Bundle).Path }
$backendPath = Join-Path $SourceDir "backend.blood"
if (-not (Test-Path $backendPath)) {
    throw "Cannot locate backend.blood in $SourceDir"
}

$backendText = Get-Content -Path $backendPath -Raw -Encoding UTF8
$verMatch = [regex]::Match($backendText, 'pub const APP_VERSION:\s*str\s*=\s*"([^"]+)"')
if (-not $verMatch.Success) {
    throw "Could not extract APP_VERSION from $backendPath"
}
$appVersion = $verMatch.Groups[1].Value
$zipName = "OpenARK-$appVersion-win64.zip"

Write-Host "==> OpenARK Public Release Packager ($appVersion)" -ForegroundColor Cyan

# 1. Source privacy & hygiene audit (strictly zero personal paths/servers in shipped sources)
Write-Host "[1/7] Auditing sources for personal paths and hardcoded private hosts..."
$srcFiles = Get-ChildItem -Path $SourceDir -Recurse -File | Where-Object {
    $_.FullName -notmatch '\\\.blood\\' -and ($_.Extension -in @('.blood', '.c', '.h'))
}
foreach ($f in $srcFiles) {
    $content = Get-Content -Path $f.FullName -Raw -Encoding UTF8
    Assert-ZeroPersonalLeaks -Label $f.Name -Text $content
}
Write-Host "      OK: $($srcFiles.Count) source files clean."

# 2. Configure Blood + LLVM + read-only MSVC/WinSDK headers & libs
$bloodBin = Join-Path $env:LOCALAPPDATA "Programs\Blood\bin"
$llvmBin = Join-Path $env:LOCALAPPDATA "Programs\LLVM\bin"
# A blood already on PATH (CI's pinned download, or the version manager) wins over an old installed copy.
if (-not (Get-Command blood -ErrorAction SilentlyContinue) -and (Test-Path $bloodBin)) { $env:PATH = "$bloodBin;$env:PATH" }
if (Test-Path $llvmBin)  { $env:PATH = "$llvmBin;$env:PATH" }

$clangExe = Join-Path $llvmBin "clang.exe"
if ((Test-Path $clangExe) -and -not $env:BLOOD_CC) {
    $env:BLOOD_CC = $clangExe
}

$splatCandidates = @(
    (Join-Path $env:USERPROFILE ".xwin\splat-desktop"),
    (Join-Path $env:USERPROFILE ".xwin\splat")
)
$splat = $splatCandidates | Where-Object { Test-Path (Join-Path $_ "sdk\include\um\Windows.h") } | Select-Object -First 1
if (-not $splat) {
    $splat = $splatCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if ($splat -and (-not $env:INCLUDE -or -not $env:LIB)) {
    $inc = "$splat\crt\include;$splat\sdk\include\ucrt;$splat\sdk\include\um;$splat\sdk\include\shared;$splat\sdk\include\winrt"
    $lib = "$splat\crt\lib\x86_64;$splat\sdk\lib\ucrt\x86_64;$splat\sdk\lib\um\x86_64"
    $env:INCLUDE = $inc
    $env:CPATH = $inc
    $env:LIB = $lib
    $env:LIBRARY_PATH = $lib
}

$bloodCmd = Get-Command blood -ErrorAction SilentlyContinue
if (-not $bloodCmd) {
    throw "blood CLI not found on PATH (checked $bloodBin)."
}
Write-Host "      Toolchain: $(& blood --version)"

# 3. Mirror sources into clean build directory (preserving .blood store cache)
Write-Host "[2/7] Syncing sources into build workspace: $BuildDir"
New-Item -ItemType Directory -Force -Path $BuildDir | Out-Null
& robocopy $SourceDir $BuildDir /MIR /XD .blood /XF *.exe *.pdb *.png *.zip *.sha256 /NFL /NDL /NJH /NJS | Out-Null
if ($LASTEXITCODE -ge 8) {
    throw "robocopy failed with exit code $LASTEXITCODE"
}

$origLoc = Get-Location
try {
    Set-Location $BuildDir

    # The client ships with the app: build it first, and pin its hashes into the app's build mirror.
    Write-Host "      Building blood-ark-client.exe and staging wgpu_native.dll..."
    & (Join-Path $SourceDir "package-client.ps1") -BuildDir "$BuildDir-client" -ReleaseDir $ReleaseDir
    $pinsPath = Join-Path $BuildDir "client_pins.blood"
    $pins = Get-Content -Path $pinsPath -Raw -Encoding UTF8
    foreach ($pin in @(@{ Name = "CLIENT_EXE_SHA256"; File = "blood-ark-client.exe" }, @{ Name = "CLIENT_WGPU_SHA256"; File = "wgpu_native.dll" })) {
        $hash = (Get-FileHash (Join-Path $ReleaseDir $pin.File) -Algorithm SHA256).Hash.ToLowerInvariant()
        $empty = "$($pin.Name): str = `"`""
        if (-not $pins.Contains($empty)) { throw "client_pins.blood has no empty $($pin.Name) to fill" }
        $pins = $pins.Replace($empty, "$($pin.Name): str = `"$hash`"")
    }
    [System.IO.File]::WriteAllText($pinsPath, $pins, [System.Text.UTF8Encoding]::new($false))
    $clientAscii = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes((Join-Path $ReleaseDir "blood-ark-client.exe")))
    Assert-ZeroPersonalLeaks -Label "blood-ark-client.exe binary" -Text $clientAscii

    & blood pkg fetch
    if ($LASTEXITCODE -ne 0) {
        throw "blood pkg fetch failed with exit code $LASTEXITCODE"
    }

    # 4. blood check --all-errors
    Write-Host "[3/7] Running blood check --all-errors..."
    & blood check --all-errors
    if ($LASTEXITCODE -ne 0) {
        throw "blood check --all-errors failed with exit code $LASTEXITCODE"
    }

    # 5. blood lint (strict 0 findings on openark_ui)
    Write-Host "[4/7] Running blood lint openark_ui (must report 0 findings)..."
    $lintOut = (& blood lint openark_ui 2>&1 | Out-String)
    $lintExit = $LASTEXITCODE
    Write-Host $lintOut.Trim()
    if ($lintExit -ne 0 -or $lintOut -notmatch 'ok:\s*0\s+lint\s+findings') {
        throw "blood lint openark_ui failed or reported findings (exit=$lintExit)"
    }

    # 6. blood test --release (with BLOOD_RT_SCRUB=1)
    if (-not $SkipTests) {
        Write-Host "[5/7] Running BLOOD_RT_SCRUB=1 blood test --release..."
        $env:BLOOD_RT_SCRUB = "1"
        & blood test --release
        if ($LASTEXITCODE -ne 0) {
            throw "blood test --release failed with exit code $LASTEXITCODE"
        }
    } else {
        Write-Host "[5/7] Skipping blood test (-SkipTests specified)."
    }

    # 7. blood build --release
    Write-Host "[6/7] Building release binary (blood build --release -o OpenARK.exe)..."
    $builtExe = Join-Path $BuildDir "OpenARK.exe"
    if (Test-Path $builtExe) { Remove-Item -Force $builtExe }
    & blood build --release -o OpenARK.exe
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $builtExe)) {
        throw "blood build --release failed (exit=$LASTEXITCODE)"
    }
    Set-GuiSubsystem -Path $builtExe

    # Verify --version, --help, --dry-run-launch, and --dry-run-host CLI gates
    $gotVersion = (& $builtExe --version | Out-String).Trim()
    $expectedVersion = "OpenARK $appVersion"
    if ($gotVersion -ne $expectedVersion) {
        throw "Version mismatch: expected '$expectedVersion', got '$gotVersion'"
    }
    Write-Host "      Verified CLI: $gotVersion"

    $helpOut = (& $builtExe --help | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or $helpOut -notmatch 'Usage:' -or $helpOut -notmatch '--verify-live-host') {
        throw "--help verification failed (exit=$LASTEXITCODE): $helpOut"
    }
    $dryLaunch = (& $builtExe --dry-run-launch --server "127.0.0.1:7777" --map Fjordur --engine blood-client | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or $dryLaunch -notmatch '"ok":true' -or $dryLaunch -notmatch '"engine":"blood-client"' -or $dryLaunch -notmatch '"blood_client":\{') {
        throw "--dry-run-launch verification failed (exit=$LASTEXITCODE): $dryLaunch"
    }
    $dryHost = (& $builtExe --dry-run-host --map Fjordur --mods "731604991" | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or $dryHost -notmatch '"ok":true' -or $dryHost -notmatch '"map":"Fjordur"') {
        throw "--dry-run-host verification failed (exit=$LASTEXITCODE): $dryHost"
    }
    $rconSmoke = (& $builtExe --rcon-test | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or $rconSmoke -notmatch '"ok":true' -or $rconSmoke -notmatch '"rcon_test":true' -or $rconSmoke -notmatch '"multipacket_count":3') {
        throw "--rcon-test loopback Source RCON verification failed (exit=$LASTEXITCODE): $rconSmoke"
    }
    Write-Host "      Verified CLI gates: --help, --dry-run-launch, --dry-run-host & --rcon-test OK."
    # The command API and the MCP server through the built exe, against a folder with no ARK in it.
    $apiRoot = Join-Path $BuildDir "api-gate"
    $apiDirs = @("--steam-root", "$apiRoot\steam", "--game-dir", "$apiRoot\ARK", "--stream-dir", "$apiRoot\tiny")
    $apiStatus = (& $builtExe --game ase status --json @apiDirs | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or (ConvertFrom-Json $apiStatus).game_dir_valid -ne $false) {
        throw "status --json verification failed (exit=$LASTEXITCODE): $apiStatus"
    }
    $mcpIn = '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}', '{"jsonrpc":"2.0","id":2,"method":"tools/list"}', '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"verify","arguments":{}}}'
    # A windowed exe is only waited for and captured when something is downstream of it.
    $mcpOut = @($mcpIn | & $builtExe mcp @apiDirs | ForEach-Object { $_ })
    if ($LASTEXITCODE -ne 0 -or $mcpOut.Count -ne 3 -or (ConvertFrom-Json $mcpOut[1]).result.tools.Count -ne 48 -or (ConvertFrom-Json $mcpOut[2]).result.isError) {
        throw "mcp verification failed (exit=$LASTEXITCODE, $($mcpOut.Count) replies): $mcpOut"
    }
    & $builtExe join --json @apiDirs 2>$null | Out-Null
    if ($LASTEXITCODE -ne 2) { throw "join with no server must exit 2, got $LASTEXITCODE" }
    Write-Host "      Verified command API gates: status --json, mcp (48 tools) & usage exit code OK."

    # Run end-to-end live lifecycle check against staged blood-ark-server.exe when present
    $stagedServerExe = Join-Path $env:USERPROFILE ".cache\blood-bins\blood-ark-server.exe"
    if (Test-Path $stagedServerExe) {
        $liveHost = (& $builtExe --verify-live-host | Out-String).Trim()
        if ($LASTEXITCODE -ne 0 -or $liveHost -notmatch '"ok":true' -or $liveHost -notmatch '"verify_live_host":true' -or $liveHost -notmatch '"process_alive_after":false' -or $liveHost -notmatch '"temp_dir_cleaned":true') {
            throw "--verify-live-host verification failed (exit=$LASTEXITCODE): $liveHost"
        }
        Write-Host "      Verified live E2E host lifecycle: --verify-live-host OK (A2S + RCON + clean exit)."
    }

    # Run end-to-end live mod-pack conflict audit check against staged openark-blood-studio.exe when present
    $stagedStudioExe = Join-Path $env:USERPROFILE ".cache\blood-bins\openark-blood-studio.exe"
    if (Test-Path $stagedStudioExe) {
        $auditPack = (& $builtExe --verify-audit-pack | Out-String).Trim()
        if ($LASTEXITCODE -ne 0 -or $auditPack -notmatch '"ok":true' -or $auditPack -notmatch '"verify_audit_pack":true' -or $auditPack -notmatch '"status":"(CLEAN|CONFLICTS)"') {
            throw "--verify-audit-pack verification failed (exit=$LASTEXITCODE): $auditPack"
        }
        Write-Host "      Verified live E2E Studio mod audit: --verify-audit-pack OK."
    }

    # Scan compiled binary strings for personal paths or private IPs
    $binBytes = [System.IO.File]::ReadAllBytes($builtExe)
    $binAscii = [System.Text.Encoding]::ASCII.GetString($binBytes)
    Assert-ZeroPersonalLeaks -Label "OpenARK.exe binary" -Text $binAscii
    Write-Host "      Verified binary privacy scan: CLEAN (zero personal paths/servers)."

    # The offline bundle goes after the PE image: exe ++ zip ++ u64 length ++ u64 payload code ++ mark.
    if ($Bundle) {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $zipFile = [System.IO.Compression.ZipFile]::OpenRead($Bundle)
        try {
            $codes = @($zipFile.Entries | ForEach-Object { if ($_.FullName -match '^payload-v(\d+)\.manifest\.json$') { $Matches[1] } })
        } finally { $zipFile.Dispose() }
        if ($codes.Count -ne 1) { throw "Expected one signed payload in $Bundle" }
        $zipData = [System.IO.File]::ReadAllBytes($Bundle)
        $out = [System.IO.File]::Open($builtExe, [System.IO.FileMode]::Append)
        try {
            $out.Write($zipData, 0, $zipData.Length)
            $out.Write([System.BitConverter]::GetBytes([uint64]$zipData.Length), 0, 8)
            $out.Write([System.BitConverter]::GetBytes([uint64]$codes[0]), 0, 8)
            $out.Write([System.Text.Encoding]::ASCII.GetBytes("OARKBNDL"), 0, 8)
        } finally { $out.Dispose() }
        $held = (& $builtExe --bundled-fixes | Out-String).Trim()
        if ($LASTEXITCODE -ne 0 -or $held -ne "{`"ok`":true,`"code`":$($codes[0])}") {
            throw "The embedded bundle did not verify (exit=$LASTEXITCODE): $held"
        }
        Write-Host "      Embedded offline bundle: payload code $($codes[0]), signature verified by the built exe."
    }

    # 8. Stage release artifacts: OpenARK.exe, OpenARK-<version>-win64.zip, SHA256SUMS.txt
    Write-Host "[7/7] Staging release artifacts into $ReleaseDir..."
    New-Item -ItemType Directory -Force -Path $ReleaseDir | Out-Null

    $stagedExe = Join-Path $ReleaseDir "OpenARK.exe"
    $stagedZip = Join-Path $ReleaseDir $zipName
    $stagedSums = Join-Path $ReleaseDir "SHA256SUMS.txt"

    Copy-Item -Path $builtExe -Destination $stagedExe -Force

    $zipStageDir = Join-Path $BuildDir "_zip_stage"
    if (Test-Path $zipStageDir) { Remove-Item -Recurse -Force $zipStageDir }
    New-Item -ItemType Directory -Force -Path $zipStageDir | Out-Null
    Copy-Item -Path $stagedExe -Destination (Join-Path $zipStageDir "OpenARK.exe") -Force

    if (Test-Path $stagedZip) { Remove-Item -Force $stagedZip }
    Compress-Archive -Path (Join-Path $zipStageDir "OpenARK.exe") -DestinationPath $stagedZip -CompressionLevel Optimal
    Remove-Item -Recurse -Force $zipStageDir

    $exeHash = (Get-FileHash -Path $stagedExe -Algorithm SHA256).Hash.ToLowerInvariant()
    $zipHash = (Get-FileHash -Path $stagedZip -Algorithm SHA256).Hash.ToLowerInvariant()
    $sumsContent = @(
        "$exeHash  OpenARK.exe"
        "$zipHash  $zipName"
    ) -join "`n"
    [System.IO.File]::WriteAllText($stagedSums, "$sumsContent`n", [System.Text.UTF8Encoding]::new($false))

    $exeSize = (Get-Item $stagedExe).Length
    $zipSize = (Get-Item $stagedZip).Length

    Write-Host ""
    Write-Host "RELEASE PACKAGED SUCCESSFULLY ($appVersion)" -ForegroundColor Green
    Write-Host "  OpenARK.exe : $exeSize bytes  sha256=$exeHash"
    Write-Host "  $zipName : $zipSize bytes  sha256=$zipHash"
    Write-Host "  SHA256SUMS  : $stagedSums"
}
finally {
    Set-Location $origLoc
}
