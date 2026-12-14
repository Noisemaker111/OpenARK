//! Builds the 1-click Windows JonsPatch installer ZIP (`d3d11.dll` + clean PowerShell
//! installer/uninstaller + `jonspatch://` / `arkjoin://` URL handler) pre-configured for
//! this cluster's public join address and password.

use crate::config::{self, Config};
use crate::util;

/// Stable per-cluster token authorizing automatic client performance report uploads.
pub fn telemetry_token(c: &Config) -> String {
    let seed = format!("ark-telemetry:{}:{}", c.cluster_id, c.game.admin_password);
    util::hex(&util::sha256(seed.as_bytes()))[..32].to_string()
}

fn ps_single(s: &str) -> String {
    s.replace('\'', "''")
}

pub fn build_client_pack_zip(c: &Config, dll_bytes: &[u8], panel_origin: &str) -> Vec<u8> {
    let sha = util::hex(&util::sha256(dll_bytes));
    let token = telemetry_token(c);
    let telemetry_cfg = format!(
        "# Auto-sends anonymous frame/function performance metrics on close (zero passwords).\r\n\
         url={}/api/client-report\r\n\
         token={token}\r\n",
        panel_origin.trim_end_matches('/'),
    );
    let host = &c.public_host;
    let maps = c.cluster_maps();
    let primary_index = maps
        .iter()
        .find(|m| m.map == "TheIsland")
        .or_else(|| maps.first())
        .map_or(0, |m| m.index);
    let (game_port, query_port, _) = config::ports(&c.game, primary_index);
    let pw = &c.game.server_password;
    let name = &c.game.session_name;
    let steam_host = std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), query_port))
        .ok()
        .and_then(|mut it| {
            it.find_map(|a| match a {
                std::net::SocketAddr::V4(v4) => Some(v4.ip().to_string()),
                _ => None,
            })
        })
        .unwrap_or_else(|| host.clone());
    let steam_connect = if pw.is_empty() {
        format!("steam://connect/{steam_host}:{query_port}")
    } else {
        format!("steam://connect/{steam_host}:{query_port}/{pw}")
    };
    let shortcut_args = if pw.is_empty() {
        format!("-NoBattlEye -nosplash -arkjoin={host}:{game_port} -arkqport={query_port}")
    } else {
        format!("-NoBattlEye -nosplash -arkjoin={host}:{game_port} -arkqport={query_port} -arkpw={pw}")
    };

    // URL protocol handler registered for both jonspatch:// and arkjoin://.
    let join_handler_ps1 = "\
param([string]$Uri)\r\n\
$ErrorActionPreference = 'Stop'\r\n\
$bin = $PSScriptRoot\r\n\
$logFile = Join-Path $bin 'jonspatch-join.log'\r\n\
function Log([string]$msg) {\r\n\
  try {\r\n\
    $ts = Get-Date -Format 'yyyy-MM-dd HH:mm:ss'\r\n\
    Add-Content -Path $logFile -Value \"[$ts] [pid=$PID] $msg\" -Encoding UTF8\r\n\
  } catch {}\r\n\
}\r\n\
function Resolve-IPv4([string]$name) {\r\n\
  try {\r\n\
    $ip = [System.Net.Dns]::GetHostAddresses($name) | Where-Object { $_.AddressFamily -eq [System.Net.Sockets.AddressFamily]::InterNetwork } | Select-Object -First 1\r\n\
    if ($ip) { return $ip.IPAddressToString }\r\n\
  } catch {}\r\n\
  return $name\r\n\
}\r\n\
try {\r\n\
  if (-not $Uri) { Log 'invoked without URI'; exit 0 }\r\n\
  $clean = $Uri.Trim().Trim('\"')\r\n\
  $safeUri = $clean -replace '(pw=)[^&]+', '$1***'\r\n\
  Log \"click: $safeUri (bin=$bin)\"\r\n\
  $raw = $clean -replace '^(jonspatch|arkjoin)://', ''\r\n\
  $parts = $raw.Split('?', 2)\r\n\
  $addr = $parts[0].TrimEnd('/')\r\n\
  $qport = '27015'; $pw = ''\r\n\
  if ($parts.Length -gt 1) {\r\n\
    foreach ($kv in $parts[1].Split('&')) {\r\n\
      $pair = $kv.Split('=', 2)\r\n\
      if ($pair.Length -eq 2) {\r\n\
        $k = $pair[0].ToLower(); $v = [Uri]::UnescapeDataString($pair[1])\r\n\
        if ($k -eq 'qport') { $qport = $v } elseif ($k -eq 'pw') { $pw = $v }\r\n\
      }\r\n\
    }\r\n\
  }\r\n\
  if (-not $addr) { Log 'ERROR: missing server address in URI'; exit 1 }\r\n\
  $hostOnly = ($addr -split ':')[0]\r\n\
  $dllPath = Join-Path $bin 'd3d11.dll'\r\n\
  # Ensure Steam is running so Steamworks auth and Workshop downloads work.\r\n\
  if (-not (Get-Process -Name steam -ErrorAction SilentlyContinue)) {\r\n\
    try {\r\n\
      $steamExe = (Get-ItemProperty 'HKCU:\\Software\\Valve\\Steam' -ErrorAction SilentlyContinue).SteamExe\r\n\
      if ($steamExe) { $steamExe = $steamExe -replace '/', '\\' }\r\n\
      if (-not $steamExe -or -not (Test-Path $steamExe)) { $steamExe = 'C:\\Program Files (x86)\\Steam\\steam.exe' }\r\n\
      if (Test-Path $steamExe) { Log \"starting Steam: $steamExe\"; Start-Process -FilePath $steamExe -ArgumentList '-silent' }\r\n\
    } catch { Log \"warn: failed starting Steam: $($_.Exception.Message)\" }\r\n\
  }\r\n\
  $running = @(Get-Process -Name ShooterGame -ErrorAction SilentlyContinue | Where-Object { $_ })\r\n\
  if ($running.Count -gt 0) {\r\n\
    $hasDll = Test-Path $dllPath\r\n\
    try {\r\n\
      $mods = @($running[0].Modules | ForEach-Object { $_.FileName })\r\n\
      if ($mods.Count -gt 0) { $hasDll = ($mods -contains $dllPath) }\r\n\
    } catch {}\r\n\
    if ($hasDll) {\r\n\
      $tmp = Join-Path $bin 'ark-join-now.txt.tmp'\r\n\
      $dst = Join-Path $bin 'ark-join-now.txt'\r\n\
      Set-Content -Path $tmp -Value \"$addr|$qport|$pw\" -Encoding ASCII -NoNewline\r\n\
      Move-Item -Force $tmp $dst\r\n\
      Log \"IPC: wrote ark-join-now.txt for running ShooterGame (pid=$($running[0].Id), target=$addr, qport=$qport, pw=$($pw.Length) chars)\"\r\n\
      $h = ($running | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1).MainWindowHandle\r\n\
      if ($h -and $h -ne [IntPtr]::Zero) {\r\n\
        try {\r\n\
          Add-Type -Name JonsPatchWin -Namespace Win32 -MemberDefinition '[DllImport(\"user32.dll\")] public static extern bool ShowWindow(IntPtr h, int n); [DllImport(\"user32.dll\")] public static extern bool SetForegroundWindow(IntPtr h);'\r\n\
          [Win32.JonsPatchWin]::ShowWindow($h, 9) | Out-Null\r\n\
          [Win32.JonsPatchWin]::SetForegroundWindow($h) | Out-Null\r\n\
        } catch {}\r\n\
      }\r\n\
      exit 0\r\n\
    }\r\n\
    $steamHost = Resolve-IPv4 $hostOnly\r\n\
    $steamUri = if ($pw) { \"steam://connect/$steamHost`:$qport/$([Uri]::EscapeDataString($pw))\" } else { \"steam://connect/$steamHost`:$qport\" }\r\n\
    Log \"fallback: ShooterGame (pid=$($running[0].Id)) running without JonsPatch DLL -> steam://connect/$steamHost`:$qport (pw=$($pw.Length) chars)\"\r\n\
    Start-Process $steamUri\r\n\
    exit 0\r\n\
  }\r\n\
  if (-not (Test-Path $dllPath)) {\r\n\
    $steamHost = Resolve-IPv4 $hostOnly\r\n\
    $steamUri = if ($pw) { \"steam://connect/$steamHost`:$qport/$([Uri]::EscapeDataString($pw))\" } else { \"steam://connect/$steamHost`:$qport\" }\r\n\
    Log \"fallback: d3d11.dll missing at $dllPath -> steam://connect/$steamHost`:$qport (pw=$($pw.Length) chars)\"\r\n\
    Start-Process $steamUri\r\n\
    exit 0\r\n\
  }\r\n\
  $exe = Join-Path $bin 'ShooterGame.exe'\r\n\
  if (-not (Test-Path $exe)) { Log \"ERROR: ShooterGame.exe not found at $exe\"; exit 1 }\r\n\
  $launchArgs = @('-NoBattlEye', '-nosplash', \"-arkjoin=$addr\", \"-arkqport=$qport\")\r\n\
  if ($pw) { $launchArgs += \"-arkpw=$pw\" }\r\n\
  $proc = Start-Process -FilePath $exe -WorkingDirectory $bin -ArgumentList $launchArgs -PassThru\r\n\
  Log \"launched: ShooterGame.exe (pid=$($proc.Id)) -> $addr (qport=$qport, pw=$($pw.Length) chars)\"\r\n\
} catch {\r\n\
  Log \"ERROR (line $($_.InvocationInfo.ScriptLineNumber)): $($_.Exception.Message)\"\r\n\
  exit 1\r\n\
}\r\n";

    let install_ps1 = format!(
        "$ErrorActionPreference = 'Stop'\r\n\
$here = $PSScriptRoot\r\n\
$expectedSha = '{sha}'\r\n\
$serverName = '{name_ps}'\r\n\
$shortcutArgs = '{shortcut_ps}'\r\n\
\r\n\
Write-Host '============================================================' -ForegroundColor Cyan\r\n\
Write-Host \"  JonsPatch Installer ($serverName)\" -ForegroundColor Cyan\r\n\
Write-Host '============================================================' -ForegroundColor Cyan\r\n\
Write-Host ''\r\n\
\r\n\
# Clear Mark-of-the-Web on extracted files so Windows never blocks the DLL or handler.\r\n\
Get-ChildItem -Path $here -File -ErrorAction SilentlyContinue | ForEach-Object {{ try {{ Unblock-File -Path $_.FullName -ErrorAction SilentlyContinue }} catch {{}} }}\r\n\
\r\n\
$srcDll = Join-Path $here 'd3d11.dll'\r\n\
$srcJoin = Join-Path $here 'jonspatch-join.ps1'\r\n\
$srcTel = Join-Path $here 'ark-telemetry.txt'\r\n\
if (-not (Test-Path $srcDll)) {{\r\n\
  Write-Host 'ERROR: Extract the entire JonsPatch.zip folder first (right-click -> Extract All), then run Install-JonsPatch.bat!' -ForegroundColor Red\r\n\
  exit 1\r\n\
}}\r\n\
\r\n\
function Find-ArkBin {{\r\n\
  $roots = New-Object System.Collections.Generic.List[string]\r\n\
  foreach ($p in @('C:\\Program Files (x86)\\Steam', 'C:\\Program Files\\Steam')) {{ $roots.Add($p) }}\r\n\
  foreach ($regPath in @('HKCU:\\Software\\Valve\\Steam', 'HKLM:\\SOFTWARE\\WOW6432Node\\Valve\\Steam', 'HKLM:\\SOFTWARE\\Valve\\Steam')) {{\r\n\
    try {{\r\n\
      $props = Get-ItemProperty $regPath -ErrorAction SilentlyContinue\r\n\
      foreach ($k in @('SteamPath', 'InstallPath')) {{\r\n\
        if ($props.$k) {{ $roots.Add(($props.$k -replace '/', '\\')) }}\r\n\
      }}\r\n\
    }} catch {{}}\r\n\
  }}\r\n\
  $libs = New-Object System.Collections.Generic.List[string]\r\n\
  foreach ($r in ($roots | Select-Object -Unique)) {{\r\n\
    if (-not $r) {{ continue }}\r\n\
    $libs.Add($r)\r\n\
    foreach ($rel in @('steamapps\\libraryfolders.vdf', 'config\\libraryfolders.vdf')) {{\r\n\
      $vdf = Join-Path $r $rel\r\n\
      if (Test-Path $vdf) {{\r\n\
        $raw = Get-Content -Path $vdf -Raw -ErrorAction SilentlyContinue\r\n\
        if ($raw) {{\r\n\
          foreach ($m in [regex]::Matches($raw, '\"path\"\\s+\"([^\"]+)\"')) {{\r\n\
            $libs.Add(($m.Groups[1].Value -replace '\\\\\\\\', '\\'))\r\n\
          }}\r\n\
        }}\r\n\
      }}\r\n\
    }}\r\n\
  }}\r\n\
  foreach ($drv in (Get-PSDrive -PSProvider FileSystem -ErrorAction SilentlyContinue)) {{\r\n\
    $root = $drv.Root\r\n\
    foreach ($sub in @('SteamLibrary', 'Steam', 'Games\\Steam', 'Games\\SteamLibrary', 'Program Files (x86)\\Steam', 'Program Files\\Steam')) {{\r\n\
      $libs.Add((Join-Path $root $sub))\r\n\
    }}\r\n\
  }}\r\n\
  foreach ($l in ($libs | Select-Object -Unique)) {{\r\n\
    $cand = Join-Path $l 'steamapps\\common\\ARK\\ShooterGame\\Binaries\\Win64'\r\n\
    if (Test-Path (Join-Path $cand 'ShooterGame.exe')) {{ return $cand }}\r\n\
  }}\r\n\
  return $null\r\n\
}}\r\n\
\r\n\
$bin = Find-ArkBin\r\n\
if (-not $bin) {{\r\n\
  Write-Host 'Could not auto-find ARK in Steam libraries.' -ForegroundColor Yellow\r\n\
  $bin = (Read-Host 'Paste your ...\\ARK\\ShooterGame\\Binaries\\Win64 folder path').Trim().Trim('\"')\r\n\
}}\r\n\
if (-not $bin -or -not (Test-Path (Join-Path $bin 'ShooterGame.exe'))) {{\r\n\
  Write-Host \"ERROR: ShooterGame.exe not found in: $bin\" -ForegroundColor Red\r\n\
  exit 1\r\n\
}}\r\n\
\r\n\
while (Get-Process -Name ShooterGame -ErrorAction SilentlyContinue) {{\r\n\
  Write-Host 'ARK (ShooterGame.exe) is currently running. Close ARK first so d3d11.dll can be updated cleanly.' -ForegroundColor Yellow\r\n\
  Read-Host 'Press Enter once ARK is closed (or Ctrl+C to cancel)' | Out-Null\r\n\
}}\r\n\
\r\n\
$dstDll = Join-Path $bin 'd3d11.dll'\r\n\
Copy-Item -Force $srcDll $dstDll\r\n\
try {{ Unblock-File -Path $dstDll -ErrorAction SilentlyContinue }} catch {{}}\r\n\
$gotSha = (Get-FileHash -Path $dstDll -Algorithm SHA256).Hash.ToLower()\r\n\
if ($gotSha -ne $expectedSha.ToLower()) {{\r\n\
  Write-Host \"ERROR: d3d11.dll copy verification failed (got $gotSha, expected $expectedSha)\" -ForegroundColor Red\r\n\
  exit 1\r\n\
}}\r\n\
\r\n\
if (Test-Path $srcTel) {{\r\n\
  Copy-Item -Force $srcTel (Join-Path $bin 'ark-telemetry.txt')\r\n\
}}\r\n\
if (Test-Path $srcJoin) {{\r\n\
  $dstJoin = Join-Path $bin 'jonspatch-join.ps1'\r\n\
  Copy-Item -Force $srcJoin $dstJoin\r\n\
  try {{ Unblock-File -Path $dstJoin -ErrorAction SilentlyContinue }} catch {{}}\r\n\
  $psExe = Join-Path $env:SystemRoot 'System32\\WindowsPowerShell\\v1.0\\powershell.exe'\r\n\
  $cmdLine = '\"' + $psExe + '\" -NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File \"' + $dstJoin + '\" \"%1\"'\r\n\
  foreach ($scheme in @('jonspatch', 'arkjoin')) {{\r\n\
    $reg = \"HKCU:\\Software\\Classes\\$scheme\"\r\n\
    New-Item -Path \"$reg\\shell\\open\\command\" -Force | Out-Null\r\n\
    Set-ItemProperty -Path $reg -Name '(default)' -Value 'URL:JonsPatch ARK Join'\r\n\
    Set-ItemProperty -Path $reg -Name 'URL Protocol' -Value ''\r\n\
    Set-ItemProperty -Path \"$reg\\shell\\open\\command\" -Name '(default)' -Value $cmdLine\r\n\
  }}\r\n\
}}\r\n\
\r\n\
$ws = New-Object -ComObject WScript.Shell\r\n\
$desk = [Environment]::GetFolderPath('Desktop')\r\n\
$oldLnk = Join-Path $desk \"Play ARK (Fast - $serverName).lnk\"\r\n\
if (Test-Path $oldLnk) {{ Remove-Item -Force $oldLnk -ErrorAction SilentlyContinue }}\r\n\
$lnkPath = Join-Path $desk 'Play ARK (JonsPatch).lnk'\r\n\
$sc = $ws.CreateShortcut($lnkPath)\r\n\
$sc.TargetPath = Join-Path $bin 'ShooterGame.exe'\r\n\
$sc.WorkingDirectory = $bin\r\n\
$sc.Arguments = $shortcutArgs\r\n\
$sc.Save()\r\n\
\r\n\
Write-Host ''\r\n\
Write-Host \"Installed JonsPatch cleanly into: $bin\" -ForegroundColor Green\r\n\
Write-Host 'Verified d3d11.dll SHA-256, registered website Join (jonspatch:// + arkjoin://), and created Desktop shortcut.' -ForegroundColor Green\r\n\
Write-Host ''\r\n\
Write-Host 'Ready! Double-click \"Play ARK (JonsPatch)\" on your Desktop OR click Join on the website.' -ForegroundColor Cyan\r\n",
        sha = sha,
        name_ps = ps_single(name),
        shortcut_ps = ps_single(&shortcut_args),
    );

    let uninstall_ps1 = format!(
        "$ErrorActionPreference = 'SilentlyContinue'\r\n\
$serverName = '{name_ps}'\r\n\
$roots = New-Object System.Collections.Generic.List[string]\r\n\
foreach ($p in @('C:\\Program Files (x86)\\Steam', 'C:\\Program Files\\Steam')) {{ $roots.Add($p) }}\r\n\
foreach ($regPath in @('HKCU:\\Software\\Valve\\Steam', 'HKLM:\\SOFTWARE\\WOW6432Node\\Valve\\Steam', 'HKLM:\\SOFTWARE\\Valve\\Steam')) {{\r\n\
  $props = Get-ItemProperty $regPath -ErrorAction SilentlyContinue\r\n\
  foreach ($k in @('SteamPath', 'InstallPath')) {{ if ($props.$k) {{ $roots.Add(($props.$k -replace '/', '\\')) }} }}\r\n\
}}\r\n\
$libs = New-Object System.Collections.Generic.List[string]\r\n\
foreach ($r in ($roots | Select-Object -Unique)) {{\r\n\
  if (-not $r) {{ continue }}\r\n\
  $libs.Add($r)\r\n\
  foreach ($rel in @('steamapps\\libraryfolders.vdf', 'config\\libraryfolders.vdf')) {{\r\n\
    $vdf = Join-Path $r $rel\r\n\
    if (Test-Path $vdf) {{\r\n\
      $raw = Get-Content -Path $vdf -Raw -ErrorAction SilentlyContinue\r\n\
      if ($raw) {{ foreach ($m in [regex]::Matches($raw, '\"path\"\\s+\"([^\"]+)\"')) {{ $libs.Add(($m.Groups[1].Value -replace '\\\\\\\\', '\\')) }} }}\r\n\
    }}\r\n\
  }}\r\n\
}}\r\n\
foreach ($drv in (Get-PSDrive -PSProvider FileSystem -ErrorAction SilentlyContinue)) {{\r\n\
  foreach ($sub in @('SteamLibrary', 'Steam', 'Games\\Steam', 'Games\\SteamLibrary', 'Program Files (x86)\\Steam', 'Program Files\\Steam')) {{\r\n\
    $libs.Add((Join-Path $drv.Root $sub))\r\n\
  }}\r\n\
}}\r\n\
$removed = 0\r\n\
foreach ($l in ($libs | Select-Object -Unique)) {{\r\n\
  $b = Join-Path $l 'steamapps\\common\\ARK\\ShooterGame\\Binaries\\Win64'\r\n\
  foreach ($f in @('d3d11.dll','jonspatch-join.ps1','jonspatch-join.log','arkjoin-handler.ps1','ark-join-now.txt','ark-telemetry.txt','ark-session-report.txt','ark-session-report.json')) {{\r\n\
    $p = Join-Path $b $f\r\n\
    if (Test-Path $p) {{\r\n\
      Remove-Item -Force $p\r\n\
      if ($f -eq 'd3d11.dll') {{ Write-Host \"Removed: $p\" -ForegroundColor Green; $removed++ }}\r\n\
    }}\r\n\
  }}\r\n\
  $pdir = Join-Path $b 'ark-payload'\r\n\
  if (Test-Path $pdir) {{ Remove-Item -Recurse -Force $pdir }}\r\n\
}}\r\n\
foreach ($scheme in @('jonspatch', 'arkjoin')) {{ Remove-Item -Recurse -Force \"HKCU:\\Software\\Classes\\$scheme\" -ErrorAction SilentlyContinue }}\r\n\
$desk = [Environment]::GetFolderPath('Desktop')\r\n\
foreach ($lnkName in @('Play ARK (JonsPatch).lnk', \"Play ARK (Fast - $serverName).lnk\")) {{\r\n\
  $lnk = Join-Path $desk $lnkName\r\n\
  if (Test-Path $lnk) {{ Remove-Item -Force $lnk }}\r\n\
}}\r\n\
if ($removed -eq 0) {{ Write-Host 'JonsPatch is already uninstalled (no d3d11.dll found).' -ForegroundColor Yellow }} else {{ Write-Host 'JonsPatch uninstalled cleanly.' -ForegroundColor Green }}\r\n",
        name_ps = ps_single(name),
    );

    let install_bat = "\
@echo off\r\n\
title JonsPatch Installer\r\n\
\"%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoProfile -ExecutionPolicy Bypass -File \"%~dp0Install-JonsPatch.ps1\"\r\n\
echo.\r\n\
pause\r\n";

    let uninstall_bat = "\
@echo off\r\n\
title Uninstall JonsPatch\r\n\
\"%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoProfile -ExecutionPolicy Bypass -File \"%~dp0Uninstall-JonsPatch.ps1\"\r\n\
echo.\r\n\
pause\r\n";

    let readme = format!(
        "JonsPatch for ARK: Survival Evolved ({name})\r\n\
=============================================\r\n\
\r\n\
Server address: {host}:{query_port}\r\n\
Steam link:     {steam_connect}\r\n\
Join password:  {pw}\r\n\
DLL SHA-256:    {sha}\r\n\
\r\n\
HOW TO INSTALL (10 seconds, one time only):\r\n\
1. Right-click JonsPatch.zip -> Extract All.\r\n\
2. Double-click Install-JonsPatch.bat.\r\n\
3. Launch ARK using 'Play ARK (JonsPatch)' on your Desktop OR click Join on the website.\r\n\
\r\n\
WHAT IT DOES:\r\n\
- One-time loader: installs d3d11.dll once; future performance fixes and updates are signed by Jon and hot-load automatically over HTTPS when you launch or join.\r\n\
- Boosts FPS and removes long map-load freezes.\r\n\
- Auto-downloads the server's Workshop mods before joining and hot-loads new mods live.\r\n\
- Registers the website's 1-click Join button (jonspatch:// and arkjoin://).\r\n\
- Zero game files are modified. Double-click Uninstall-JonsPatch.bat (or delete d3d11.dll) to revert.\r\n\
- For private/unofficial No-BattlEye servers only (our server has BattlEye off).\r\n"
    );

    util::zip_store(&[
        ("d3d11.dll", dll_bytes),
        ("Install-JonsPatch.bat", install_bat.as_bytes()),
        ("Install-JonsPatch.ps1", install_ps1.as_bytes()),
        ("Uninstall-JonsPatch.bat", uninstall_bat.as_bytes()),
        ("Uninstall-JonsPatch.ps1", uninstall_ps1.as_bytes()),
        ("jonspatch-join.ps1", join_handler_ps1.as_bytes()),
        ("ark-telemetry.txt", telemetry_cfg.as_bytes()),
        ("README.txt", readme.as_bytes()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_pack_zip_embeds_autojoin_args_and_dll() {
        let mut cfg = crate::config::tests::sample_config();
        cfg.public_host = "play.ark.noisemakerjon.com".into();
        cfg.game.server_password = "pw123".into();
        let zip = build_client_pack_zip(&cfg, b"FAKE-DLL", "https://gameservers.noisemakerjon.com");
        let text = String::from_utf8_lossy(&zip);
        assert!(text.contains("d3d11.dll"));
        assert!(text.contains("ark-telemetry.txt"));
        assert!(text.contains("https://gameservers.noisemakerjon.com/api/client-report"));
        assert!(text.contains("Install-JonsPatch.bat"));
        assert!(text.contains("Install-JonsPatch.ps1"));
        assert!(text.contains("jonspatch-join.ps1"));
        assert!(text.contains("-arkjoin=play.ark.noisemakerjon.com:7777 -arkqport=27015 -arkpw=pw123"));
        assert!(text.contains("Uninstall-JonsPatch.bat"));
    }

    #[test]
    fn client_pack_zip_uses_primary_enabled_map_ports_when_island_disabled() {
        let mut cfg = crate::config::tests::sample_config();
        cfg.public_host = "play.ark.noisemakerjon.com".into();
        cfg.maps = vec!["Ragnarok".into()];
        let (want_game, want_query, _) = config::ports(&cfg.game, cfg.cluster_maps()[0].index);
        assert_ne!(want_game, cfg.game.port);
        let zip = build_client_pack_zip(&cfg, b"FAKE-DLL", "https://gameservers.noisemakerjon.com");
        let text = String::from_utf8_lossy(&zip);
        assert!(text.contains(&format!("-arkjoin=play.ark.noisemakerjon.com:{want_game} -arkqport={want_query}")));
        assert!(text.contains("steam://connect/") && text.contains(&format!(":{want_query}")));
    }

    #[cfg(windows)]
    #[test]
    fn generated_powershell_scripts_parse_cleanly_in_windows_powershell() {
        let mut cfg = crate::config::tests::sample_config();
        cfg.public_host = "play.ark.noisemakerjon.com".into();
        cfg.game.session_name = "Jon's ARK (Test)".into();
        cfg.game.server_password = "pw123".into();
        let zip = build_client_pack_zip(&cfg, b"FAKE-DLL", "https://gameservers.noisemakerjon.com");
        let tmp = std::env::temp_dir().join(format!("jonspatch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let zip_path = tmp.join("JonsPatch.zip");
        std::fs::write(&zip_path, &zip).unwrap();
        let script = format!(
            "Expand-Archive -Force '{}' '{}'; $errs = @(); Get-ChildItem '{}' -Filter *.ps1 | ForEach-Object {{ $t=$null; $e=$null; [void][System.Management.Automation.Language.Parser]::ParseFile($_.FullName, [ref]$t, [ref]$e); if ($e.Count -gt 0) {{ $errs += ($_.Name + ': ' + ($e | Out-String)) }} }}; if ($errs.Count -gt 0) {{ Write-Error ($errs -join \"`n\"); exit 1 }}",
            zip_path.display(),
            tmp.display(),
            tmp.display()
        );
        let out = std::process::Command::new("powershell").env_remove("PSModulePath")
            .args(["-NoProfile", "-Command", &script])
            .output()
            .expect("powershell");
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(out.status.success(), "PowerShell parse failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[cfg(windows)]
    #[test]
    fn join_handler_exercises_all_paths_and_logs_without_leaking_password() {
        let mut cfg = crate::config::tests::sample_config();
        cfg.public_host = "play.ark.noisemakerjon.com".into();
        cfg.game.server_password = "secretpw".into();
        let zip = build_client_pack_zip(&cfg, b"FAKE-DLL", "https://gameservers.noisemakerjon.com");
        let tmp = std::env::temp_dir().join(format!("jonspatch-exec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let zip_path = tmp.join("JonsPatch.zip");
        std::fs::write(&zip_path, &zip).unwrap();
        std::fs::write(tmp.join("ShooterGame.exe"), b"fake").unwrap();

        let harness = r#"
param($ZipPath, $WorkDir)
Expand-Archive -Force $ZipPath $WorkDir
$handler = Join-Path $WorkDir 'jonspatch-join.ps1'
$dll = Join-Path $WorkDir 'd3d11.dll'
$runner = @'
param($HandlerPath, $Mode, $Uri, $DllPresent)
$bin = Split-Path -Parent $HandlerPath
$dll = Join-Path $bin 'd3d11.dll'
if ($DllPresent -eq '1') { Set-Content -Path $dll -Value 'fake' -Encoding ASCII } else { Remove-Item -Force $dll -ErrorAction SilentlyContinue }
$global:captured = @()
function Get-Process {
  param([string]$Name, $ErrorAction)
  if ($Name -eq 'steam') { return [pscustomobject]@{ Id = 100 } }
  if ($Name -eq 'ShooterGame') {
    if ($Mode -eq 'open_dll') {
      return [pscustomobject]@{ Id = 4242; MainWindowHandle = [IntPtr]::Zero; Modules = @([pscustomobject]@{ FileName = $dll }) }
    } elseif ($Mode -eq 'open_stock') {
      return [pscustomobject]@{ Id = 4242; MainWindowHandle = [IntPtr]::Zero; Modules = @([pscustomobject]@{ FileName = 'C:\Windows\System32\d3d11.dll' }) }
    }
    return
  }
}
function Start-Process {
  param([string]$FilePath, [string]$WorkingDirectory, [string[]]$ArgumentList, [switch]$PassThru)
  $global:captured += "START:$FilePath|$($ArgumentList -join ' ')"
  if ($PassThru) { return [pscustomobject]@{ Id = 9999 } }
}
& $HandlerPath $Uri
$ec = $LASTEXITCODE
"CASE=$Mode|EC=$ec"
$global:captured | ForEach-Object { $_ }
$ipc = Join-Path $bin 'ark-join-now.txt'
if (Test-Path $ipc) { "IPC=$(Get-Content $ipc -Raw)"; Remove-Item -Force $ipc }
'@
$runnerPath = Join-Path $WorkDir 'runner.ps1'
Set-Content -Path $runnerPath -Value $runner -Encoding UTF8
foreach ($c in @(
  @('closed_dll',   'arkjoin://play.ark.noisemakerjon.com:7777?qport=27015&pw=secretpw', '1'),
  @('closed_jp',    'jonspatch://play.ark.noisemakerjon.com:7777?qport=27015&pw=secretpw', '1'),
  @('open_dll',     'arkjoin://play.ark.noisemakerjon.com:7777?qport=27015&pw=secretpw', '1'),
  @('open_stock',   'arkjoin://play.ark.noisemakerjon.com:7777?qport=27015&pw=secretpw', '0'),
  @('closed_nodll', 'arkjoin://play.ark.noisemakerjon.com:7777?qport=27015&pw=secretpw', '0'),
  @('bad_uri',      'arkjoin://', '1')
)) {
  & powershell -NoProfile -ExecutionPolicy Bypass -File $runnerPath $handler $c[0] $c[1] $c[2]
}
"---LOG---"
Get-Content (Join-Path $WorkDir 'jonspatch-join.log')
"#;
        let harness_path = tmp.join("harness.ps1");
        std::fs::write(&harness_path, harness).unwrap();
        let out = std::process::Command::new("powershell").env_remove("PSModulePath")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                harness_path.to_str().unwrap(),
                zip_path.to_str().unwrap(),
                tmp.to_str().unwrap(),
            ])
            .output()
            .expect("powershell");
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(out.status.success(), "harness failed:\nstdout:\n{stdout}\nstderr:\n{stderr}");
        assert!(stdout.contains("-arkjoin=play.ark.noisemakerjon.com:7777 -arkqport=27015 -arkpw=secretpw"), "{stdout}");
        assert!(stdout.contains("IPC=play.ark.noisemakerjon.com:7777|27015|secretpw"), "{stdout}");
        assert!(stdout.contains("START:steam://connect/"), "{stdout}");
        let log = stdout.split("---LOG---").nth(1).unwrap_or("");
        assert!(!log.contains("secretpw"), "password leaked into jonspatch-join.log:\n{log}");
        assert!(log.contains("launched: ShooterGame.exe"), "missing launched log:\n{log}");
        assert!(log.contains("IPC: wrote ark-join-now.txt"), "missing IPC log:\n{log}");
        assert!(log.contains("fallback: ShooterGame"), "missing open_stock fallback log:\n{log}");
        assert!(log.contains("fallback: d3d11.dll missing"), "missing closed_nodll fallback log:\n{log}");
        assert!(log.contains("ERROR: missing server address"), "missing bad_uri error log:\n{log}");
    }
}
