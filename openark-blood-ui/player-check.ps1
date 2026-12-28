# Puts a built OpenARK.exe through what goes wrong on players' PCs, in its real window with a real mouse: updating from
# v0.1.20, downloads that fail, no internet, a full disk, folders it may not write, two copies. ARK is never started:
# ShooterGame.exe is a stand-in. Nothing leaves the machine: github.com answers from player-feed.mjs.
param([Parameter(Mandatory)][string]$Exe, [Parameter(Mandatory)][string]$Client, [string]$Out = 'player-check', [string]$Only = '')
$ErrorActionPreference = 'Stop'
if (-not $env:GITHUB_ACTIONS) { throw 'player-check.ps1 runs on a GitHub runner only: it changes hosts, certificates and the registry.' }
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Drawing, System.Windows.Forms
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class Win {
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, uint d, UIntPtr e);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int c, uint f);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  public struct POINT { public int X, Y; } public struct RECT { public int L, T, R, B; }
}
'@
[void][Win]::SetProcessDPIAware()
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path; $Exe = (Resolve-Path $Exe).Path; $Client = (Resolve-Path $Client).Path
$work = Join-Path $env:RUNNER_TEMP 'player'; $feed = Join-Path $work 'feed'
New-Item -ItemType Directory -Force $feed | Out-Null
$repo = 'Noisemaker111/OpenARK'; $dl = "https://github.com/$repo/releases/download"
$tag = [regex]::Match((& $Exe --version | Out-String), 'v[\d.]+').Value
$next = 'v' + ([int]$tag.Substring(1).Split('.')[0]) + '.' + $tag.Split('.')[1] + '.' + ([int]$tag.Split('.')[2] + 1)

# ---------- what the feed offers ----------
Push-Location $feed
gh release download v0.1.20 -R $repo -p OpenARK.exe -O old.exe --clobber
$all = gh api "repos/$repo/releases?per_page=30" | ConvertFrom-Json
$payload = $all | Where-Object { $_.tag_name -like 'payload-v*' -and -not $_.draft } | Select-Object -First 1
gh release download $payload.tag_name -R $repo -D payload --clobber
Pop-Location
Copy-Item $Exe "$feed\new.exe" -Force
# The release after this one: the same build with its version text moved on.
$bytes = [IO.File]::ReadAllBytes($Exe); $text = [Text.Encoding]::GetEncoding(28591).GetString($bytes)
[IO.File]::WriteAllBytes("$feed\next.exe", [Text.Encoding]::GetEncoding(28591).GetBytes($text.Replace($tag, $next)))
function Release($t, $files) {
  $assets = foreach ($n in $files.Keys) { $f = Get-Item $files[$n]; [ordered]@{ name = $n; size = $f.Length; digest = 'sha256:' + (Get-FileHash $f).Hash.ToLower(); browser_download_url = "$dl/$t/$n" } }
  [ordered]@{ tag_name = $t; draft = $false; prerelease = $false; body = ''; assets = @($assets) }
}
$routes = @{}
foreach ($a in $payload.assets) { $routes[$a.browser_download_url] = "$feed\payload\$($a.name)" }
foreach ($n in 'blood-ark-client.exe', 'wgpu_native.dll') { $routes["$dl/$tag/$n"] = Join-Path $Client $n }
$routes["$dl/$tag/OpenARK.exe"] = "$feed\new.exe"; $routes["$dl/$next/OpenARK.exe"] = "$feed\next.exe"
function Offer($newest) {
  $list = @($payload); if ($newest) { $list += Release $newest @{ 'OpenARK.exe' = $(if ($newest -eq $tag) { "$feed\new.exe" } else { "$feed\next.exe" }) } }
  ConvertTo-Json @($list) -Depth 8 | Set-Content "$feed\releases.json" -Encoding utf8NoBOM
  $r = $routes.Clone(); foreach ($q in 'per_page=30', 'per_page=100', '') { $r["https://api.github.com/repos/$repo/releases$(if ($q) { "?$q" })"] = "$feed\releases.json" }
  ConvertTo-Json $r | Set-Content "$feed\routes.json" -Encoding utf8NoBOM
}
function Fault($match, $kind) { if ($match) { ConvertTo-Json @{ match = $match; kind = $kind } | Set-Content "$feed\fault.json" -Encoding utf8NoBOM } else { Remove-Item "$feed\fault.json" -ErrorAction Ignore } }
Offer $null
$names = 'api.github.com', 'github.com', 'openark.noisemakerjon.com'
$cert = New-SelfSignedCertificate -DnsName $names -CertStoreLocation Cert:\LocalMachine\My
Export-PfxCertificate -Cert $cert -FilePath "$feed\feed.pfx" -Password (ConvertTo-SecureString feed -AsPlainText -Force) | Out-Null
Export-Certificate -Cert $cert -FilePath "$feed\feed.cer" | Out-Null
Import-Certificate "$feed\feed.cer" -CertStoreLocation Cert:\LocalMachine\Root | Out-Null
$hosts = "$env:SystemRoot\System32\drivers\etc\hosts"; $hostsBefore = [IO.File]::ReadAllText($hosts)
$names | ForEach-Object { Add-Content $hosts "127.0.0.1 $_" }
ipconfig /flushdns | Out-Null
$server = Start-Process node -ArgumentList "`"$PSScriptRoot\player-feed.mjs`"", "`"$feed`"" -PassThru -NoNewWindow -RedirectStandardError "$Out\feed-errors.txt"

# ---------- a player's PC ----------
$steam = Join-Path $work 'Steam'; $ark = Join-Path $steam 'steamapps\common\ARK'; $win64 = Join-Path $ark 'ShooterGame\Binaries\Win64'
function New-PC($name) {
  $script:pc = Join-Path $work $name; Remove-Item $script:pc, $steam -Recurse -Force -ErrorAction Ignore
  New-Item -ItemType Directory -Force $win64, "$ark\ShooterGame\Content", "$steam\config", "$pc\local", "$pc\roaming", "$pc\app" | Out-Null
  Copy-Item "$env:SystemRoot\System32\PING.EXE" "$win64\ShooterGame.exe"
  '"AppState" { "appid" "346110" "installdir" "ARK" "StateFlags" "4" }' | Set-Content "$steam\steamapps\appmanifest_346110.acf"
  New-Item -Force 'HKCU:\Software\Valve\Steam' | Out-Null
  Set-ItemProperty 'HKCU:\Software\Valve\Steam' SteamPath ($steam -replace '\\', '/')
  $env:LOCALAPPDATA = "$pc\local"; $env:APPDATA = "$pc\roaming"; $env:OPENARK_DIAG_URL = 'http://127.0.0.1:9/none'
  Fault $null; Offer $null
}
function Put-App($from = $Exe) { Copy-Item $from "$pc\app\OpenARK.exe" -Force; "$pc\app\OpenARK.exe" }
function Apps { @(Get-Process | Where-Object { $_.Path -and ($_.Path.StartsWith($work) -or $_.Path -like 'Q:\*') -and $_.Name -like 'OpenARK*' }) }
# The apps a player sees; each has a small helper that watches for a crash.
function Copies { @(Get-CimInstance Win32_Process -Filter "Name = 'OpenARK.exe'" | Where-Object { $_.CommandLine -notmatch '--crash-watch' }) }
function Until($what, [int]$seconds, [scriptblock]$test) {
  $end = (Get-Date).AddSeconds($seconds)
  while ((Get-Date) -lt $end) { $got = & $test; if ($got) { return $got }; Start-Sleep -Milliseconds 200 }
  throw "$what did not happen in $seconds s"
}
function Window($p, $seconds = 20) { Until 'The window' $seconds { $p.Refresh(); if ($p.HasExited) { throw "OpenARK.exe closed with code $($p.ExitCode)" }; if ($p.MainWindowHandle -ne 0) { $p.MainWindowHandle } } }
function Start-App($path = "$pc\app\OpenARK.exe", $arguments) {
  $p = if ($arguments) { Start-Process $path -ArgumentList $arguments -PassThru } else { Start-Process $path -PassThru }
  $h = Window $p; [void][Win]::SetWindowPos($h, 0, 0, 0, 0, 0, 1); [void][Win]::SetForegroundWindow($h); $p
}
function Texts($p) {
  $el = [Windows.Automation.AutomationElement]::FromHandle((Window $p))
  foreach ($e in $el.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition)) { try { $c = $e.Current; if ($c.Name) { [pscustomobject]@{ Name = $c.Name; Rect = $c.BoundingRectangle; Type = $c.ControlType.ProgrammaticName } } } catch {} }
}
function See($p, $like, $seconds = 15) { Until "'$like' on screen" $seconds { Texts $p | Where-Object { $_.Name -like $like } | Select-Object -First 1 } }
function Click-At($x, $y) { [void][Win]::SetCursorPos($x, $y); Start-Sleep -Milliseconds 80; [Win]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 60; [Win]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 250 }
function Press($p, $like, $seconds = 15) {
  # A message arriving moves the page down; press where the button came to rest.
  $t = See $p $like $seconds; for ($i = 0; $i -lt 20; $i++) { $was = $t.Rect; Start-Sleep -Milliseconds 250; $t = See $p $like $seconds; if ($t.Rect -eq $was) { break } }
  [void][Win]::SetForegroundWindow((Window $p))
  Click-At ([int]($t.Rect.X + $t.Rect.Width / 2)) ([int]($t.Rect.Y + $t.Rect.Height / 2))
}
function Shot($name) {
  $b = [Windows.Forms.SystemInformation]::VirtualScreen; $bmp = New-Object Drawing.Bitmap $b.Width, $b.Height
  $g = [Drawing.Graphics]::FromImage($bmp); $g.CopyFromScreen($b.Location, [Drawing.Point]::Empty, $b.Size); $bmp.Save("$Out\$name.png"); $g.Dispose(); $bmp.Dispose()
}
function Errors { @(Get-Content "$env:LOCALAPPDATA\OpenARK\app.log" -ErrorAction Ignore | Where-Object { $_ -match ' ERROR | FREEZE | tiny step failed' } | ForEach-Object { $_ -replace '^\d+ (ERROR \[ui\] )?', '' }) }
function Said($like, $seconds = 20) { Until "The message '$like'" $seconds { Errors | Where-Object { $_ -like $like } | Select-Object -Last 1 } }
function Close-App($p, $seconds = 5) {
  $t = [Diagnostics.Stopwatch]::StartNew(); [void][Win]::PostMessageW((Window $p), 0x10, 0, 0)
  if (-not $p.WaitForExit($seconds * 1000)) { throw "still running $seconds s after its window was closed" }
  "closed in $([math]::Round($t.Elapsed.TotalSeconds, 1)) s"
}
function Same($a, $b) { (Get-FileHash $a).Hash -eq (Get-FileHash $b).Hash }
function Check($ok, $what) { if (-not $ok) { throw $what } }
function Leftovers($dir) { @(Get-ChildItem $dir -Recurse -File -ErrorAction Ignore | Where-Object { $_.Name -match '\.(part|tmp|arktmp|new\.exe)$' } | ForEach-Object { $_.FullName.Substring($dir.Length) }) }
function Deny($dir) { icacls $dir /deny "$($env:USERNAME):(OI)(CI)(WD,AD,DE,DC)" | Out-Null }
function Allow($dir) { icacls $dir /remove:d $env:USERNAME | Out-Null }

$results = [ordered]@{}
function Scenario($name, [scriptblock]$body) {
  if ($Only -and $name -notmatch $Only) { return }
  $t = [Diagnostics.Stopwatch]::StartNew(); $slug = $name -replace '\W+', '-'
  try { New-PC $slug; $said = (& $body | Out-String).Trim(); $ok = $true } catch { $said = "$_ (line $($_.InvocationInfo.ScriptLineNumber))"; $ok = $false }
  try { Shot $slug } catch {}
  $errors = Errors
  Apps | Stop-Process -Force -ErrorAction Ignore; Get-Process blood-ark-client -ErrorAction Ignore | Stop-Process -Force
  Copy-Item "$pc\local\OpenARK\app.log" "$Out\$slug.log" -ErrorAction Ignore
  $results[$name] = $ok
  Write-Host ("{0} {1}  [{2:n0} s]`n       {3}" -f $(if ($ok) { 'ok  ' } else { 'FAIL' }), $name, $t.Elapsed.TotalSeconds, ($said -replace "`r?`n", "`n       "))
  if ($errors) { Write-Host "       the app said: $($errors -join ' | ')" }
}

try {
  Until 'The feed' 15 { try { (Invoke-WebRequest "https://api.github.com/repos/$repo/releases?per_page=30" -TimeoutSec 3).StatusCode -eq 200 } catch { $false } } | Out-Null
  . "$PSScriptRoot\player-scenarios.ps1"
} finally {
  Stop-Process $server -Force -ErrorAction Ignore
  [IO.File]::WriteAllText($hosts, $hostsBefore); ipconfig /flushdns | Out-Null
  Copy-Item "$feed\requests.log" $Out -ErrorAction Ignore
}
$bad = @($results.Keys | Where-Object { -not $results[$_] })
if ($bad) { Write-Host "$($bad.Count) of $($results.Count) failed"; exit 1 }
Write-Host "all $($results.Count) passed"; exit 0
