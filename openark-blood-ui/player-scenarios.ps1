# The scenarios of player-check.ps1, which sources this file.

Scenario 'v0.1.20 updates itself to this app' {
  $old = Put-App "$feed\old.exe"
  & $old install --perf --game-dir $ark --steam-root $steam --json | Out-Null
  Offer $tag
  $p = Start-App $old
  Start-Sleep 12; Shot 'upgrade-1-offered'
  $h = Window $p; $r = New-Object Win+RECT; [void][Win]::GetClientRect($h, [ref]$r); $o = New-Object Win+POINT; [void][Win]::ClientToScreen($h, [ref]$o)
  Click-At ($o.X + 92) ($o.Y + $r.B - 82)
  $new = Until 'The new app' 60 { Apps | Where-Object { $_.Id -ne $p.Id -and $_.MainWindowHandle -ne 0 } | Select-Object -First 1 }
  Check (Same $old "$feed\new.exe") 'the file was not replaced by the release'
  Until 'The old copy closing' 10 { $p.HasExited } | Out-Null
  See $new 'Play' | Out-Null
  See $new "*Updated to $tag*" 10 | ForEach-Object Name
  Check (Test-Path "$win64\d3d11.dll") 'the game fixes were lost'
  See $new 'Synced*' 15 | ForEach-Object Name; Shot 'upgrade-2-done'
}

Scenario 'this app updates itself to the next' {
  $app = Put-App; Offer $next; $p = Start-App
  Press $p "Update to $next" 25
  $new = Until 'The new app' 60 { Apps | Where-Object { $_.Id -ne $p.Id -and $_.MainWindowHandle -ne 0 } | Select-Object -First 1 }
  Check (Same $app "$feed\next.exe") 'the file was not replaced by the release'
  See $new "*Updated to $next*" 15 | Out-Null
  Until 'The old copy closing' 10 { $p.HasExited } | Out-Null
  Close-App $new
}

foreach ($kind in 'cut', 'damaged', 'missing', 'busy') {
  Scenario "an app update that is $kind" {
    $app = Put-App; Offer $next; Fault 'OpenARK.exe' $kind; $p = Start-App
    Press $p "Update to $next" 25; Said '*' 30
    Check (Same $app $Exe) 'the app was changed'
    $left = Leftovers "$pc\app"; Check (-not $left) "left behind: $left"
    Fault $null; Press $p "Update to $next" 10
    Until 'Trying again' 40 { Same $app "$feed\next.exe" } | Out-Null; 'a second try works'
  }
}

Scenario 'an app update in a folder it may not write' {
  $app = Put-App; Offer $next; Deny "$pc\app"
  try { $p = Start-App; Press $p "Update to $next" 25; Said '*' 30; Check (Same $app $Exe) 'the app was changed'; Close-App $p } finally { Allow "$pc\app" }
}

Scenario 'closing and reopening during an app update' {
  $app = Put-App; Offer $next; Fault 'OpenARK.exe' 'slow'; $p = Start-App
  Press $p "Update to $next" 25; Start-Sleep 3; Close-App $p
  Check (Same $app $Exe) 'the app was changed'
  Fault $null; $p = Start-App; Press $p "Update to $next" 25
  Until 'The update' 40 { Same $app "$feed\next.exe" } | Out-Null
  Start-Sleep 4; $left = Leftovers "$pc\app"; Check (-not $left) "left behind: $left"; 'the update works after reopening'
}

Scenario 'closing when a download has stopped moving' {
  Put-App | Out-Null; Offer $next; Fault 'OpenARK.exe' 'stall'; $p = Start-App
  Press $p "Update to $next" 25; Start-Sleep 3; Close-App $p
}

$got = '$env:LOCALAPPDATA\OpenARK\client'
function Client-Files { @(Get-ChildItem "$env:LOCALAPPDATA\OpenARK\client" -Recurse -File -ErrorAction Ignore) }
function Launch-Slice($p) { Press $p 'Mod Studio'; Press $p '*LAUNCH WORLD SLICE*' }

Scenario 'the client downloads from the release' {
  Put-App | Out-Null; $p = Start-App; Launch-Slice $p
  Until 'The client' 60 { (Client-Files | Where-Object Name -eq 'blood-ark-client.exe') } | Out-Null
  Check (Same (Client-Files | Where-Object Name -eq 'blood-ark-client.exe').FullName "$Client\blood-ark-client.exe") 'another client arrived'
  Start-Sleep 3; Shot 'client-downloaded'; "$((Client-Files | ForEach-Object Name) -join ', ')"
}

foreach ($kind in 'cut', 'damaged', 'missing') {
  Scenario "a client download that is $kind" {
    Put-App | Out-Null; Fault 'blood-ark-client.exe' $kind; $p = Start-App; Launch-Slice $p
    Start-Sleep 6; Shot "client-$kind"
    Check (-not (Client-Files | Where-Object Name -eq 'blood-ark-client.exe')) 'a broken client was kept'
    $left = Leftovers "$pc\local"; Check (-not $left) "left behind: $left"
    (Texts $p | Where-Object { $_.Name -like '*download*' } | Select-Object -First 1).Name
    Fault $null; Launch-Slice $p; Until 'Trying again' 40 { Client-Files | Where-Object Name -eq 'blood-ark-client.exe' } | Out-Null; 'a second try works'
  }
}

Scenario 'closing and reopening during the client download' {
  Put-App | Out-Null; Fault 'wgpu_native.dll' 'slow'; $p = Start-App; Launch-Slice $p; Start-Sleep 3; Close-App $p
  Fault $null; $p = Start-App; Launch-Slice $p
  Until 'The client' 40 { Client-Files | Where-Object Name -eq 'blood-ark-client.exe' } | Out-Null; 'it downloads after reopening'
}

function Dialog($p) { Until 'The folder dialog' 15 { [Windows.Automation.AutomationElement]::RootElement.FindAll('Descendants', (New-Object Windows.Automation.PropertyCondition ([Windows.Automation.AutomationElement]::ClassNameProperty, '#32770'))) | Where-Object { $_.Current.ProcessId -eq $p.Id } | Select-Object -First 1 } }
function Pick($p, $folder) {
  $d = Dialog $p; Start-Sleep 1; [void][Win]::SetForegroundWindow([IntPtr]$d.Current.NativeWindowHandle); Start-Sleep -Milliseconds 400
  if ($folder) { [Windows.Forms.SendKeys]::SendWait($folder); Start-Sleep -Milliseconds 400; [Windows.Forms.SendKeys]::SendWait('{ENTER}'); Start-Sleep 1; try { Dialog-Gone $p 2 } catch { [Windows.Forms.SendKeys]::SendWait('{ENTER}') } } else { [Windows.Forms.SendKeys]::SendWait('{ESC}') }
  Dialog-Gone $p 8
}
function Dialog-Gone($p, $s) { Until 'The dialog closing' $s { -not ([Windows.Automation.AutomationElement]::RootElement.FindAll('Descendants', (New-Object Windows.Automation.PropertyCondition ([Windows.Automation.AutomationElement]::ClassNameProperty, '#32770'))) | Where-Object { $_.Current.ProcessId -eq $p.Id }) } | Out-Null }

Scenario 'the folder picker' {
  Remove-Item "$steam\steamapps\appmanifest_346110.acf"; $far = "$pc\Games\My ARK"; New-Item -ItemType Directory -Force (Split-Path $far) | Out-Null; Move-Item $ark $far
  New-Item -ItemType Directory -Force "$pc\Wrong" | Out-Null
  Put-App | Out-Null; $p = Start-App
  See $p 'Where is ARK installed?' 20 | Out-Null
  Press $p 'Choose ARK folder'; [void](Dialog $p); Start-Sleep 1; Shot 'picker-open'; Pick $p $null; 'cancel: nothing happens'
  Press $p 'Choose ARK folder'; Pick $p "$pc\Wrong"; Said '*ShooterGame*' 10
  Press $p 'Choose ARK folder'; Pick $p $far; Until 'The folder being saved' 15 { (Get-Content "$env:LOCALAPPDATA\OpenARK\config.json" -Raw -ErrorAction Ignore) -match 'My ARK' } | Out-Null
  Close-App $p; $p = Start-App; Start-Sleep 4
  Check (-not (Texts $p | Where-Object Name -eq 'Where is ARK installed?')) 'the folder was forgotten after reopening'; 'the right folder is kept after reopening'
}

Scenario 'closing while the folder picker is open' {
  Put-App | Out-Null; $p = Start-App; $h = Window $p; Press $p 'Settings'; Press $p 'Choose*'; [void](Dialog $p); Start-Sleep 1; $p.Refresh()
  Check $p.Responding 'the window froze behind the picker'
  [void][Win]::PostMessageW($h, 0x10, 0, 0); Check ($p.WaitForExit(5000)) 'still running 5 s after its window was closed'
}

Scenario 'no internet' {
  $app = Put-App; $n = "openark-off"
  New-NetFirewallRule -DisplayName $n -Direction Outbound -Program $app -Action Block | Out-Null
  $hostsNow = [IO.File]::ReadAllText($hosts); [IO.File]::WriteAllText($hosts, $hostsNow.Replace('127.0.0.1', '203.0.113.9')); ipconfig /flushdns | Out-Null
  try {
    $t = [Diagnostics.Stopwatch]::StartNew(); $p = Start-App; "window in $([math]::Round($t.Elapsed.TotalSeconds, 1)) s"
    Start-Sleep 12; Shot 'offline-play'; Press $p 'Servers'; Start-Sleep 2; Shot 'offline-servers'; Press $p 'Mods'; Start-Sleep 8; Shot 'offline-mods'
    Press $p 'Settings'; Press $p 'Install'; Said '*' 40; Shot 'offline-install'
    Close-App $p
  } finally { Remove-NetFirewallRule -DisplayName $n; [IO.File]::WriteAllText($hosts, $hostsNow); ipconfig /flushdns | Out-Null }
}

Scenario 'game fixes install, and a cut-off one' {
  Put-App | Out-Null; Fault 'openark-bundle' 'cut'; $p = Start-App; Press $p 'Settings'; Press $p 'Install' ; Said '*' 40
  Check (-not (Test-Path "$win64\d3d11.dll")) 'half an install was left'; $left = Leftovers $pc; Check (-not $left) "left behind: $left"
  Fault $null; Press $p 'Install'; Until 'The install' 60 { Test-Path "$win64\d3d11.dll" } | Out-Null; Start-Sleep 2; Shot 'fixes-installed'; 'a second try works'
}

Scenario 'game fixes into a folder it may not write' {
  Put-App | Out-Null; Deny $win64
  try { $p = Start-App; Press $p 'Settings'; Press $p 'Install'; Said '*' 60; $left = Leftovers $ark; Check (-not $left) "left behind: $left" } finally { Allow $win64 }
}

Scenario 'a full disk' {
  $vhd = "$work\full.vhdx"; "create vdisk file=`"$vhd`" maximum=64 type=fixed`nattach vdisk`ncreate partition primary`nformat fs=ntfs quick`nassign letter=Q" | Set-Content "$work\d.txt"; diskpart /s "$work\d.txt" | Out-Null
  try {
    New-Item -ItemType Directory 'Q:\local', 'Q:\app' | Out-Null; $env:LOCALAPPDATA = 'Q:\local'; Copy-Item $Exe 'Q:\app\OpenARK.exe'
    Offer $next; $p = Start-App 'Q:\app\OpenARK.exe'; See $p "Update to $next" 25 | Out-Null
    $free = (Get-PSDrive Q).Free; fsutil file createnew Q:\filler ($free - 1MB) | Out-Null
    Press $p "Update to $next"; Start-Sleep 5; Shot 'full-disk-update'; "update: $((See $p '*disk*' 5).Name)"; Check (Same 'Q:\app\OpenARK.exe' $Exe) 'the app was changed'
    fsutil file createnew Q:\filler2 ((Get-PSDrive Q).Free) | Out-Null
    $before = Get-Content 'Q:\local\OpenARK\config.json' -Raw -ErrorAction Ignore
    Press $p 'Settings'; Press $p 'Look again'; Launch-Slice $p; Start-Sleep 5; Shot 'full-disk-client'; "client: $((See $p '*Blood client did not*disk*' 5).Name)"
    $left = Leftovers 'Q:\'; Check (-not $left) "left behind: $left"
    Close-App $p
  } finally { Apps | Stop-Process -Force -ErrorAction Ignore; Start-Sleep 1; "select vdisk file=`"$vhd`"`ndetach vdisk" | Set-Content "$work\d.txt"; diskpart /s "$work\d.txt" | Out-Null; Remove-Item $vhd -ErrorAction Ignore }
}

Scenario 'settings it may not save' {
  Put-App | Out-Null; $p = Start-App; Start-Sleep 5; Deny "$env:LOCALAPPDATA\OpenARK"
  try { Press $p 'Add server'; Start-Sleep 1; [Windows.Forms.SendKeys]::SendWait('203.0.113.7:27015'); Press $p 'Add'; Start-Sleep 6; Shot 'not-saved'; See $p '*not*save*' 5 | ForEach-Object Name } finally { Allow "$env:LOCALAPPDATA\OpenARK" }
}

Scenario 'two copies started at once' {
  $app = Put-App; $a = Start-Process $app -PassThru; $b = Start-Process $app -PassThru; Start-Sleep 6
  $open = @(Apps | Where-Object MainWindowHandle -ne 0); Check ($open.Count -eq 1) "$($open.Count) windows are open"
  $one = $open[0]; [void][Win]::ShowWindow($one.MainWindowHandle, 6); Start-Sleep 1
  Start-Process $app; Start-Sleep 3; $one.Refresh(); Check (@(Copies).Count -eq 1) 'a third copy stayed'
  Check ([Win]::GetForegroundWindow() -eq $one.MainWindowHandle) 'the open window did not come forward'; 'one window, brought forward'
}
