# Puts a built OpenARK.exe through what once broke on players' PCs, in its real window with a real mouse: updating from
# v0.1.20, closing it at a bad moment, starting it twice. ARK is never started: ShooterGame.exe is a stand-in. The
# releases come from player-feed.mjs on this machine, so nothing is published or needed online.
param([Parameter(Mandatory)][string]$Exe, [string]$Out = 'player-check')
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
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int c, uint f);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  public struct POINT { public int X, Y; }
  public struct CURSORINFO { public int size, flags; public IntPtr cursor; public POINT pos; }
  [DllImport("user32.dll")] public static extern bool GetCursorInfo(ref CURSORINFO info);
  [DllImport("user32.dll")] public static extern IntPtr LoadCursorW(IntPtr instance, IntPtr id); public struct RECT { public int L, T, R, B; }
}
'@
[void][Win]::SetProcessDPIAware()
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path; $Exe = (Resolve-Path $Exe).Path
$work = Join-Path $env:RUNNER_TEMP 'player'; $feed = Join-Path $work 'feed'
New-Item -ItemType Directory -Force $feed | Out-Null
$repo = 'Noisemaker111/OpenARK'; $dl = "https://github.com/$repo/releases/download"
$tag = [regex]::Match((& $Exe --version | Out-String), 'v[\d.]+').Value
# As long as $tag, because it is written over it in the exe.
$next = 'v9' + $tag.Substring(2)

# ---------- what the feed offers ----------
Push-Location $feed
gh release download v0.1.20 -R $repo -p OpenARK.exe -O old.exe --clobber
$payload = gh api "repos/$repo/releases/tags/payload-v0.1.26" | ConvertFrom-Json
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
function Apps { @(Get-Process -Name 'OpenARK*' -ErrorAction Ignore | Where-Object { $_.Path -and $_.Path.StartsWith($work) -and $_.Name -like 'OpenARK*' }) }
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

$results = [ordered]@{}
function Scenario($name, [scriptblock]$body) {
  $t = [Diagnostics.Stopwatch]::StartNew(); $slug = $name -replace '\W+', '-'
  try { New-PC $slug; $said = (& $body | Out-String).Trim(); $ok = $true } catch { $said = "$_ (line $($_.InvocationInfo.ScriptLineNumber))"; $ok = $false }
  try { Shot $slug } catch {}
  Apps | Stop-Process -Force -ErrorAction Ignore
  Copy-Item "$pc\local\OpenARK\app.log" "$Out\$slug.log" -ErrorAction Ignore
  $results[$name] = $ok
  Write-Host ("{0} {1}  [{2:n0} s]`n       {3}" -f $(if ($ok) { 'ok  ' } else { 'FAIL' }), $name, $t.Elapsed.TotalSeconds, ($said -replace "`r?`n", "`n       "))
}

try {
  Until 'The feed' 15 { try { (Invoke-WebRequest "https://api.github.com/repos/$repo/releases?per_page=30" -TimeoutSec 3).StatusCode -eq 200 } catch { $false } } | Out-Null

  Scenario 'v0.1.20 updates itself to this app' {
    $old = Put-App "$feed\old.exe"
    & $old install --perf --game-dir $ark --steam-root $steam --json | Out-Null
    Offer $tag
    $p = Start-App $old
    $h = Window $p; $r = New-Object Win+RECT; [void][Win]::GetClientRect($h, [ref]$r); $o = New-Object Win+POINT; [void][Win]::ClientToScreen($h, [ref]$o)
    # v0.1.20 paints its own controls. WM_SETCURSOR switches to IDC_HAND
    # when the UpdateInstall button is live. Moving a pixel refreshes hover.
    $x = $o.X + 92; $y = $o.Y + $r.B - 82
    $hand = [Win]::LoadCursorW([IntPtr]::Zero, [IntPtr]32649)
    $cursor = New-Object Win+CURSORINFO
    $cursor.size = [Runtime.InteropServices.Marshal]::SizeOf($cursor)
    Until 'The old update button becoming clickable' 12 {
      [void][Win]::SetCursorPos($x + 1, $y)
      [void][Win]::SetCursorPos($x, $y)
      [Win]::GetCursorInfo([ref]$cursor) -and $cursor.cursor -eq $hand -and $hand -ne [IntPtr]::Zero
    } | Out-Null
    Shot 'upgrade-1-offered'
    Click-At $x $y
    $new = Until 'The new app' 60 { Apps | Where-Object { $_.Id -ne $p.Id -and $_.MainWindowHandle -ne 0 } | Select-Object -First 1 }
    Check (Same $old "$feed\new.exe") 'the file was not replaced by the release'
    Until 'The old copy closing' 10 { $p.HasExited } | Out-Null
    See $new 'Play' | Out-Null
    See $new "*Updated to $tag*" 10 | ForEach-Object Name
    Check (Test-Path "$win64\d3d11.dll") 'the game fixes were lost'
    $wanted = [int]$payload.tag_name.Split('.')[2] + 1000
    Until 'The game fixes updating' 20 { (Get-Content "$win64\ark-payload\state.json" -Raw | ConvertFrom-Json).active_version -ge $wanted } | Out-Null
    [void][Win]::SetForegroundWindow((Window $new)); See $new '*Updated to*Game fixes*installed*' 5 | ForEach-Object Name
  }

  Scenario 'closing and reopening during an app update' {
    $app = Put-App; Offer $next; Fault 'OpenARK.exe' 'slow'; $p = Start-App
    Press $p "Update to $next" 25
    Until 'The slow download reaching the socket' 15 { Test-Path "$feed\slow.ready" } | Out-Null
    Close-App $p
    Check (Same $app $Exe) 'the app was changed'
    Fault $null; $p = Start-App; Press $p "Update to $next" 25
    Until 'The update' 40 { Same $app "$feed\next.exe" } | Out-Null
    Until 'The updater cleaning its staging files' 4 { $p.HasExited -and !(Leftovers "$pc\app") } | Out-Null
    $left = Leftovers "$pc\app"; Check (-not $left) "left behind: $left"; 'the update works after reopening'
  }

  Scenario 'closing when a download has stopped moving' {
    Put-App | Out-Null; Offer $next; Fault 'OpenARK.exe' 'stall'; $p = Start-App
    Press $p "Update to $next" 25
    Until 'The stall download reaching the socket' 15 { Test-Path "$feed\stall.ready" } | Out-Null
    Close-App $p
  }

  function Dialog($p) { Until 'The folder dialog' 15 { [Windows.Automation.AutomationElement]::RootElement.FindAll('Descendants', (New-Object Windows.Automation.PropertyCondition ([Windows.Automation.AutomationElement]::ClassNameProperty, '#32770'))) | Where-Object { $_.Current.ProcessId -eq $p.Id } | Select-Object -First 1 } }
  Scenario 'closing while the folder picker is open' {
    Put-App | Out-Null; $p = Start-App; $h = Window $p; Press $p 'Settings'; Press $p 'Choose*'; [void](Dialog $p); Start-Sleep 1; $p.Refresh()
    Check $p.Responding 'the window froze behind the picker'
    [void][Win]::PostMessageW($h, 0x10, 0, 0); Check ($p.WaitForExit(5000)) 'still running 5 s after its window was closed'
  }

  Scenario 'two copies started at once' {
    $app = Put-App; $a = Start-Process $app -PassThru; $b = Start-Process $app -PassThru
    Until 'One instance winning startup' 6 {
      $a.Refresh(); $b.Refresh()
      ($a.HasExited -and !$b.HasExited -and $b.MainWindowHandle -ne 0) -or ($b.HasExited -and !$a.HasExited -and $a.MainWindowHandle -ne 0)
    } | Out-Null
    $open = @(Apps | Where-Object MainWindowHandle -ne 0); Check ($open.Count -eq 1) "$($open.Count) windows are open"
    $one = $open[0]; [void][Win]::ShowWindow($one.MainWindowHandle, 6)
    Until 'The first window minimizing' 3 { [Win]::IsIconic($one.MainWindowHandle) } | Out-Null
    $third = Start-Process $app -PassThru
    Until 'The third copy handing off to the first' 3 {
      $third.HasExited -and ![Win]::IsIconic($one.MainWindowHandle) -and [Win]::GetForegroundWindow() -eq $one.MainWindowHandle
    } | Out-Null
    $one.Refresh(); Check (@(Copies).Count -eq 1) 'a third copy stayed'
    Check ([Win]::GetForegroundWindow() -eq $one.MainWindowHandle) 'the open window did not come forward'; 'one window, brought forward'
  }
} finally {
  Stop-Process $server -Force -ErrorAction Ignore
  [IO.File]::WriteAllText($hosts, $hostsBefore); ipconfig /flushdns | Out-Null
  Copy-Item "$feed\requests.log" $Out -ErrorAction Ignore
}
$bad = @($results.Keys | Where-Object { -not $results[$_] })
if ($bad) { Write-Host "$($bad.Count) of $($results.Count) failed"; exit 1 }
Write-Host "all $($results.Count) passed"; exit 0
