#Requires -Version 5.1
<#
.SYNOPSIS
Builds blood-ark-client.exe, the one renderer Mod Studio and native play run on, and stages it beside the
pinned wgpu_native.dll it loads at run time.

.DESCRIPTION
Stages `blood-ark-client.exe`, `wgpu_native.dll` and `CLIENT-SHA256SUMS.txt` into the release directory.
OpenARK.exe looks for both in its own folder first. The wgpu library is the official gfx-rs build for the
header version the client's C bridge is written against (blood-ark-client/c/wgpu_ffi.c), verified by hash.
#>
[CmdletBinding()]
param(
    [string]$BuildDir = (Join-Path $env:USERPROFILE ".cache\blood-ark-client-build"),
    [string]$ReleaseDir = (Join-Path $env:USERPROFILE ".cache\openark-blood-ui-release")
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$wgpuUrl = "https://github.com/gfx-rs/wgpu-native/releases/download/v29.0.1.1/wgpu-windows-x86_64-msvc-release.zip"
$wgpuZipSha256 = "7e67d7445c42aeb85e30f88930fd8d7d83ee769e3390aeb1ada75ebf3cf78132"

$repo = (Resolve-Path (Split-Path $PSScriptRoot -Parent)).Path
# The client, what runs ARK's own scripts in it, and their path dependencies.
$packages = @("blood-ark-client", "blood-ark-bpvm", "blood-ark-core", "blood-ark-frame")

$llvmBin = Join-Path $env:LOCALAPPDATA "Programs\LLVM\bin"
if (Test-Path $llvmBin) { $env:PATH = "$llvmBin;$env:PATH" }
$clangExe = Join-Path $llvmBin "clang.exe"
if ((Test-Path $clangExe) -and -not $env:BLOOD_CC) { $env:BLOOD_CC = $clangExe }
$splat = @("splat-desktop", "splat") |
    ForEach-Object { Join-Path $env:USERPROFILE ".xwin\$_" } |
    Where-Object { Test-Path (Join-Path $_ "sdk\include\um\Windows.h") } | Select-Object -First 1
if ($splat -and (-not $env:INCLUDE -or -not $env:LIB)) {
    $env:INCLUDE = "$splat\crt\include;$splat\sdk\include\ucrt;$splat\sdk\include\um;$splat\sdk\include\shared;$splat\sdk\include\winrt"
    $env:CPATH = $env:INCLUDE
    $env:LIB = "$splat\crt\lib\x86_64;$splat\sdk\lib\ucrt\x86_64;$splat\sdk\lib\um\x86_64"
    $env:LIBRARY_PATH = $env:LIB
}

New-Item -ItemType Directory -Force -Path $BuildDir, $ReleaseDir | Out-Null
foreach ($package in $packages) {
    & robocopy (Join-Path $repo $package) (Join-Path $BuildDir $package) /MIR /XD .blood /XF *.exe *.pdb *.png *.zip *.dll /NFL /NDL /NJH /NJS | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "robocopy of $package failed with exit code $LASTEXITCODE" }
}
[System.IO.File]::WriteAllText((Join-Path $BuildDir "workspace.blood"), "Workspace {`n    members: [""blood-ark-client"", ""blood-ark-client/mod-host"", ""blood-ark-client/functions"", ""blood-ark-client/functions/anim_move_cam_net"", ""blood-ark-client/functions/answering"", ""blood-ark-client/functions/core"", ""blood-ark-client/functions/drawing"", ""blood-ark-client/functions/fx_sky"", ""blood-ark-client/functions/lifted_fresh_0"", ""blood-ark-client/functions/lifted_fresh_1"", ""blood-ark-client/functions/lifted_fresh_2"", ""blood-ark-client/functions/lifted_split_0"", ""blood-ark-client/functions/lifted_split_1"", ""blood-ark-client/functions/lifted_wave2"", ""blood-ark-client/functions/player_base"", ""blood-ark-client/functions/player_lifted"", ""blood-ark-client/functions/reading"", ""blood-ark-client/functions/screen"", ""blood-ark-client/functions/shared_base"", ""blood-ark-client/functions/shared_lifted"", ""blood-ark-client/functions/sound_calls"", ""blood-ark-client/functions/ui_widgets"", ""blood-ark-client/compare"", ""blood-ark-bpvm"", ""blood-ark-core"", ""blood-ark-frame""]`n}`n", [System.Text.UTF8Encoding]::new($false))

$origLoc = Get-Location
try {
    Set-Location (Join-Path $BuildDir "blood-ark-client")
    Write-Host "==> blood-ark-client with $(& blood --version)"
    # The client's lock can trail the compiler: 0.0.19 has no Windows release, and a newer compiler refuses its
    # lock. Take the official libraries to the compiler's own tag, in this build mirror only.
    & blood pkg update
    if ($LASTEXITCODE -ne 0) { throw "blood pkg update failed with exit code $LASTEXITCODE" }
    $built = Join-Path $BuildDir "blood-ark-client\blood-ark-client.exe"
    if (Test-Path $built) { Remove-Item -Force $built }
    & blood build --release -o blood-ark-client.exe
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $built)) { throw "blood build --release failed (exit=$LASTEXITCODE)" }
}
finally {
    Set-Location $origLoc
}

$zip = Join-Path $BuildDir "wgpu-native.zip"
if (-not (Test-Path $zip) -or (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant() -ne $wgpuZipSha256) {
    Invoke-WebRequest -Uri $wgpuUrl -OutFile $zip -UseBasicParsing
}
$actual = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
if ($actual -ne $wgpuZipSha256) { throw "wgpu-native checksum $actual != pinned $wgpuZipSha256" }
$unpacked = Join-Path $BuildDir "_wgpu"
Expand-Archive -Path $zip -DestinationPath $unpacked -Force

Copy-Item $built (Join-Path $ReleaseDir "blood-ark-client.exe") -Force
Copy-Item (Join-Path $unpacked "lib\wgpu_native.dll") (Join-Path $ReleaseDir "wgpu_native.dll") -Force
$sums = @("blood-ark-client.exe", "wgpu_native.dll") | ForEach-Object {
    "$((Get-FileHash (Join-Path $ReleaseDir $_) -Algorithm SHA256).Hash.ToLowerInvariant())  $_"
}
[System.IO.File]::WriteAllText((Join-Path $ReleaseDir "CLIENT-SHA256SUMS.txt"), (($sums -join "`n") + "`n"), [System.Text.UTF8Encoding]::new($false))
$sums | ForEach-Object { Write-Host "  $_" }
