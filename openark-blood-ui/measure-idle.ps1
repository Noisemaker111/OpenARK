# What OpenARK.exe costs the PC while its window is open beside a running game: a patched install, diagnostics on,
# and a stand-in process called ShooterGame.exe (ARK itself is never started). Prints one JSON line.
param([Parameter(Mandatory)][string]$Exe, [int]$SettleSeconds = 40, [int]$Seconds = 60, [string]$Install = "install --perf --game-dir {game} --steam-root {steam} --json")
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ("idle-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
$steam = Join-Path $root 'Steam'
$game = Join-Path $steam 'steamapps\common\ARK'
$win64 = Join-Path $game 'ShooterGame\Binaries\Win64'
New-Item -ItemType Directory -Force $win64, (Join-Path $steam 'config'), (Join-Path $root 'local') | Out-Null
Copy-Item "$env:SystemRoot\System32\PING.EXE" (Join-Path $win64 'ShooterGame.exe')
'"AppState" { "appid" "346110" "installdir" "ARK" "StateFlags" "4" }' | Set-Content (Join-Path $steam 'steamapps\appmanifest_346110.acf')
# The app finds Steam through the registry, so this only runs on a machine without Steam.
if (-not $env:GITHUB_ACTIONS) { throw 'measure-idle.ps1 runs on a GitHub runner only: it stands in for Steam in the registry.' }
New-Item -Force 'HKCU:\Software\Valve\Steam' | Out-Null
Set-ItemProperty 'HKCU:\Software\Valve\Steam' SteamPath ($steam -replace '\\', '/')
$env:LOCALAPPDATA = Join-Path $root 'local'
$env:OPENARK_DIAG_URL = 'http://127.0.0.1:9/none'   # nothing measured here reaches the real server
Copy-Item $Exe (Join-Path $root 'OpenARK.exe')
$app = Join-Path $root 'OpenARK.exe'
Start-Process $app -ArgumentList $Install.Replace('{game}', "`"$game`"").Replace('{steam}', "`"$steam`"") -Wait -NoNewWindow
New-Item -ItemType Directory -Force (Join-Path $root 'local\OpenARK') | Out-Null
[IO.File]::WriteAllText((Join-Path $root 'local\OpenARK\diagnostics.json'), '{"enabled":true,"install_id":"dr-0123456789abcdef"}')
if (-not (Test-Path (Join-Path $win64 'd3d11.dll'))) { throw 'The game fixes were not installed.' }
$managed = (Get-ChildItem $win64 -Recurse -File | Measure-Object Length -Sum).Sum
# The log ARK's fixes write while someone plays: an hour of it, then a line a second.
$log = Join-Path $win64 'ark-render-diag.jsonl'
$beat = '{"kind":"heartbeat","map":"TheIsland","frame_ms":16.4,"loading":false,"in_body":true,"pad":"' + ('x' * 160) + '"}'
[IO.File]::WriteAllText($log, (($beat + "`n") * 16000))
$backlog = (Get-Item $log).Length
$ark = Start-Process (Join-Path $win64 'ShooterGame.exe') -ArgumentList '-n 600 127.0.0.1' -PassThru -WindowStyle Hidden
$writer = Start-Job { param($log, $beat) while ($true) { [IO.File]::AppendAllText($log, $beat + "`n"); Start-Sleep 1 } } -ArgumentList $log, $beat
$p = Start-Process $app -PassThru
function Counters { $c = Get-CimInstance Win32_Process -Filter "ProcessId=$($p.Id)"; if (-not $c) { throw 'OpenARK.exe closed' }; $c }
# Start the full observation as soon as the window responds, the writer
# is adding heartbeats and diagnostics has consumed the seeded log. Never
# condition readiness on low CPU or low disk usage.
$setup = [Diagnostics.Stopwatch]::StartNew()
do {
  $p.Refresh()
  if ($p.HasExited -or $ark.HasExited -or $writer.State -eq 'Failed') { throw 'Idle fixture exited during startup' }
  $state = Get-Content "$root\local\OpenARK\diagnostics.json" -Raw | ConvertFrom-Json
  $ready = $p.MainWindowHandle -ne 0 -and $p.Responding -and (Get-Item $log).Length -gt $backlog -and
    $state.enabled -and $state.cursors -and ($state.cursors.PSObject.Properties | Where-Object { $_.Value -ge $backlog })
  if ($ready) { break }
  if ($setup.Elapsed.TotalSeconds -ge $SettleSeconds) { throw 'Window, heartbeat writer or diagnostics never became ready' }
  Start-Sleep -Milliseconds 200
} while ($true)
Write-Host "Idle proof ready in $($setup.ElapsedMilliseconds) ms"
$a = Counters; $t = [Diagnostics.Stopwatch]::StartNew()
Start-Sleep $Seconds
$b = Counters; $s = $t.Elapsed.TotalSeconds
if ($ark.HasExited -or $writer.State -ne 'Running') { throw 'Idle workload ended during measurement' }
$cpu = (($b.KernelModeTime + $b.UserModeTime) - ($a.KernelModeTime + $a.UserModeTime)) / 1e7
[ordered]@{
  exe = (Split-Path $Exe -Leaf); seconds = [math]::Round($s, 1); managed_files_mb = [math]::Round($managed / 1MB, 1)
  read_mb_per_s = [math]::Round(($b.ReadTransferCount - $a.ReadTransferCount) / 1MB / $s, 4)
  write_mb_per_s = [math]::Round(($b.WriteTransferCount - $a.WriteTransferCount) / 1MB / $s, 4)
  read_calls_per_s = [math]::Round(($b.ReadOperationCount - $a.ReadOperationCount) / $s, 1)
  cpu_percent_of_pc = [math]::Round(100 * $cpu / $s / [Environment]::ProcessorCount, 3)
  cpu_percent_of_one_core = [math]::Round(100 * $cpu / $s, 3)
  memory_mb = [math]::Round($b.WorkingSetSize / 1MB, 1)
} | ConvertTo-Json -Compress
Remove-Job $writer -Force
Stop-Process -Id $p.Id, $ark.Id -Force -ErrorAction SilentlyContinue
