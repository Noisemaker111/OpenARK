#Requires -Version 5.1
# Finish the exact image that passed package-release.ps1. CI runs the two
# desktop checks separately because each needs its own Windows registry.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$BuildDir,
    [Parameter(Mandatory)][string]$ReleaseDir,
    [Parameter(Mandatory)][string]$AppVersion,
    [string]$Bundle = "",
    [switch]$ForPlayerCheck
)
Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"
$builtExe = Join-Path $BuildDir "OpenARK.exe"
$zipName = "OpenARK-$appVersion-win64.zip"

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

if ($ForPlayerCheck) { return }

# The app stays open while people play: more than this is a bug, whatever the feature.
$idle = & (Join-Path $PSScriptRoot "measure-idle.ps1") -Exe $builtExe | Select-Object -Last 1
Write-Host "      Beside a running game: $idle"
$cost = ConvertFrom-Json $idle
if ($cost.read_mb_per_s + $cost.write_mb_per_s -gt 0.1) { throw "OpenARK.exe keeps the disk busy while ARK runs: $idle" }
if ($cost.cpu_percent_of_pc -gt 0.1) { throw "OpenARK.exe keeps the CPU busy while ARK runs: $idle" }

# 6. Stage release artifacts: OpenARK.exe, OpenARK-<version>-win64.zip, SHA256SUMS.txt
Write-Host "[5/5] Staging release artifacts into $ReleaseDir..."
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
