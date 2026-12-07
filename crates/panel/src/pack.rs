//! Builds the 1-click Windows speedup installer ZIP (`d3d11.dll` + install/uninstall scripts)
//! pre-configured for this cluster's public join address and password.

use crate::config::{self, Config};
use crate::util;

/// Stable per-cluster token authorizing automatic client performance report uploads.
pub fn telemetry_token(c: &Config) -> String {
    let seed = format!("ark-telemetry:{}:{}", c.cluster_id, c.game.admin_password);
    util::hex(&util::sha256(seed.as_bytes()))[..32].to_string()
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
    let steam_connect = if pw.is_empty() {
        format!("steam://connect/{host}:{query_port}")
    } else {
        format!("steam://connect/{host}:{query_port}/{pw}")
    };
    let shortcut_args = if pw.is_empty() {
        format!("-NoBattlEye -nosplash -arkjoin={host}:{game_port} -arkqport={query_port}")
    } else {
        format!("-NoBattlEye -nosplash -arkjoin={host}:{game_port} -arkqport={query_port} -arkpw={pw}")
    };

    let arkjoin_handler_ps1 = "\
param([string]$Uri)\r\n\
$bin = Split-Path -Parent $MyInvocation.MyCommand.Path\r\n\
if (-not $Uri) { exit 0 }\r\n\
$raw = $Uri -replace '^arkjoin://', ''\r\n\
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
if (-not $addr) { exit 0 }\r\n\
$running = Get-Process -Name ShooterGame -ErrorAction SilentlyContinue\r\n\
if ($running) {\r\n\
  Set-Content -Path (Join-Path $bin 'ark-join-now.txt') -Value \"$addr|$qport|$pw\" -Encoding ASCII\r\n\
  exit 0\r\n\
}\r\n\
$args = @('-NoBattlEye', '-nosplash', \"-arkjoin=$addr\", \"-arkqport=$qport\")\r\n\
if ($pw) { $args += \"-arkpw=$pw\" }\r\n\
Start-Process -FilePath (Join-Path $bin 'ShooterGame.exe') -WorkingDirectory $bin -ArgumentList $args\r\n";

    let install_bat = format!(
        "@echo off\r\n\
setlocal enabledelayedexpansion\r\n\
title ARK Speedup Installer ({name})\r\n\
echo ============================================================\r\n\
echo   ARK: Survival Evolved Speedup Patch Installer\r\n\
echo   Server: {name} ({host}:{query_port})\r\n\
echo ============================================================\r\n\
echo.\r\n\
echo What this does:\r\n\
echo  1. Finds your Steam ARK folder automatically.\r\n\
echo  2. Copies d3d11.dll next to ShooterGame.exe (no game files overwritten).\r\n\
echo  3. Creates a 1-click Desktop shortcut and registers the website Join button.\r\n\
echo  * Press F1 anytime in-game or on menus to open the console.\r\n\
echo  * Uninstall anytime by double-clicking Uninstall-ARK-Speedup.bat.\r\n\
echo.\r\n\
powershell -NoProfile -ExecutionPolicy Bypass -Command ^\r\n\
  \"$src = Join-Path '%~dp0' 'd3d11.dll'; $hdl = Join-Path '%~dp0' 'arkjoin-handler.ps1'; $tel = Join-Path '%~dp0' 'ark-telemetry.txt';\" ^\r\n\
  \"if (-not (Test-Path $src)) {{ Write-Host 'ERROR: Extract the entire ZIP folder first!' -ForegroundColor Red; exit 1 }};\" ^\r\n\
  \"$roots = @('C:\\Program Files (x86)\\Steam','C:\\Program Files\\Steam');\" ^\r\n\
  \"try {{ $r = (Get-ItemProperty 'HKCU:\\Software\\Valve\\Steam' -EA SilentlyContinue).SteamPath; if ($r) {{ $roots += ($r -replace '/','\\') }} }} catch {{}};\" ^\r\n\
  \"$libs = @($roots);\" ^\r\n\
  \"foreach ($r in $roots) {{ $vdf = Join-Path $r 'steamapps\\libraryfolders.vdf'; if (Test-Path $vdf) {{ [regex]::Matches((Get-Content $vdf -Raw), '\\\"path\\\"\\s+\\\"([^\\\"]+)\\\"') | ForEach-Object {{ $libs += ($_.Groups[1].Value -replace '\\\\\\\\','\\') }} }} }};\" ^\r\n\
  \"'C','D','E','F','G','H' | ForEach-Object {{ $libs += $_ + ':\\SteamLibrary'; $libs += $_ + ':\\Steam' }};\" ^\r\n\
  \"$bin = $null; foreach ($l in ($libs | Select-Object -Unique)) {{ $cand = Join-Path $l 'steamapps\\common\\ARK\\ShooterGame\\Binaries\\Win64'; if (Test-Path (Join-Path $cand 'ShooterGame.exe')) {{ $bin = $cand; break }} }};\" ^\r\n\
  \"if (-not $bin) {{ $bin = Read-Host 'Could not auto-find ARK. Paste your ...\\ARK\\ShooterGame\\Binaries\\Win64 path' }};\" ^\r\n\
  \"if (-not (Test-Path (Join-Path $bin 'ShooterGame.exe'))) {{ Write-Host 'ERROR: ShooterGame.exe not found in that folder.' -ForegroundColor Red; exit 1 }};\" ^\r\n\
  \"Copy-Item -Force $src (Join-Path $bin 'd3d11.dll');\" ^\r\n\
  \"if (Test-Path $tel) {{ Copy-Item -Force $tel (Join-Path $bin 'ark-telemetry.txt') }};\" ^\r\n\
  \"if (Test-Path $hdl) {{ Copy-Item -Force $hdl (Join-Path $bin 'arkjoin-handler.ps1');\" ^\r\n\
  \"  $reg = 'HKCU:\\Software\\Classes\\arkjoin'; New-Item -Path ($reg + '\\shell\\open\\command') -Force | Out-Null;\" ^\r\n\
  \"  Set-ItemProperty -Path $reg -Name '(default)' -Value 'URL:ARK Fast Join'; Set-ItemProperty -Path $reg -Name 'URL Protocol' -Value '';\" ^\r\n\
  \"  Set-ItemProperty -Path ($reg + '\\shell\\open\\command') -Name '(default)' -Value ('powershell.exe -NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File \"' + (Join-Path $bin 'arkjoin-handler.ps1') + '\" \"%1\"') }};\" ^\r\n\
  \"$ws = New-Object -ComObject WScript.Shell; $desk = [Environment]::GetFolderPath('Desktop');\" ^\r\n\
  \"$sc = $ws.CreateShortcut((Join-Path $desk 'Play ARK (Fast - {name}).lnk'));\" ^\r\n\
  \"$sc.TargetPath = (Join-Path $bin 'ShooterGame.exe'); $sc.WorkingDirectory = $bin; $sc.Arguments = '{shortcut_args}'; $sc.Save();\" ^\r\n\
  \"Write-Host ('Installed cleanly into: ' + $bin) -ForegroundColor Green;\" ^\r\n\
  \"Write-Host 'Registered website 1-click Join button (arkjoin://) and Desktop shortcut.' -ForegroundColor Green\"\r\n\
if errorlevel 1 ( pause & exit /b 1 )\r\n\
echo.\r\n\
echo Ready! Double-click 'Play ARK (Fast - {name})' on your Desktop OR click Join on the website.\r\n\
echo.\r\n\
pause\r\n"
    );

    let uninstall_bat = format!(
        "@echo off\r\n\
title Uninstall ARK Speedup Patch\r\n\
powershell -NoProfile -ExecutionPolicy Bypass -Command ^\r\n\
  \"$roots = @('C:\\Program Files (x86)\\Steam','C:\\Program Files\\Steam');\" ^\r\n\
  \"try {{ $r = (Get-ItemProperty 'HKCU:\\Software\\Valve\\Steam' -EA SilentlyContinue).SteamPath; if ($r) {{ $roots += ($r -replace '/','\\') }} }} catch {{}};\" ^\r\n\
  \"$libs = @($roots);\" ^\r\n\
  \"foreach ($r in $roots) {{ $vdf = Join-Path $r 'steamapps\\libraryfolders.vdf'; if (Test-Path $vdf) {{ [regex]::Matches((Get-Content $vdf -Raw), '\\\"path\\\"\\s+\\\"([^\\\"]+)\\\"') | ForEach-Object {{ $libs += ($_.Groups[1].Value -replace '\\\\\\\\','\\') }} }} }};\" ^\r\n\
  \"'C','D','E','F','G','H' | ForEach-Object {{ $libs += $_ + ':\\SteamLibrary'; $libs += $_ + ':\\Steam' }};\" ^\r\n\
  \"$removed = 0; foreach ($l in ($libs | Select-Object -Unique)) {{ $b = Join-Path $l 'steamapps\\common\\ARK\\ShooterGame\\Binaries\\Win64'; foreach ($f in @('d3d11.dll','arkjoin-handler.ps1','ark-join-now.txt','ark-telemetry.txt','ark-session-report.txt','ark-session-report.json')) {{ $p = Join-Path $b $f; if (Test-Path $p) {{ Remove-Item -Force $p; if ($f -eq 'd3d11.dll') {{ Write-Host ('Removed: ' + $p) -ForegroundColor Green; $removed++ }} }} }} }};\" ^\r\n\
  \"Remove-Item -Recurse -Force -ErrorAction SilentlyContinue 'HKCU:\\Software\\Classes\\arkjoin';\" ^\r\n\
  \"$lnk = Join-Path ([Environment]::GetFolderPath('Desktop')) 'Play ARK (Fast - {name}).lnk'; if (Test-Path $lnk) {{ Remove-Item -Force $lnk }};\" ^\r\n\
  \"if ($removed -eq 0) {{ Write-Host 'No d3d11.dll found (already uninstalled).' -ForegroundColor Yellow }}\"\r\n\
pause\r\n"
    );

    let readme = format!(
        "ARK: Survival Evolved Speedup Patch ({name})\r\n\
=============================================\r\n\
\r\n\
Server address: {host}:{query_port}\r\n\
Steam link:     {steam_connect}\r\n\
Join password:  {pw}\r\n\
DLL SHA-256:    {sha}\r\n\
\r\n\
HOW TO INSTALL (10 seconds):\r\n\
1. Extract this entire ZIP into a normal folder.\r\n\
2. Double-click Install-ARK-Speedup.bat.\r\n\
3. Launch ARK using the new Desktop shortcut (or Steam -> 'Play ARK (No BattlEye Anti-Cheat)').\r\n\
\r\n\
WHAT IT DOES:\r\n\
- Merges metal/stone/wood base pieces into 32m chunks (2x+ faster FPS in bases).\r\n\
- Replaces slow UE4 memory allocator, tick scheduler, and frustum/occlusion culling.\r\n\
- Fixes ARK's long map-load freeze on first join.\r\n\
- Zero game files are modified. Delete d3d11.dll (or run Uninstall-ARK-Speedup.bat) to revert.\r\n\
- On close, writes ark-session-report.txt and sends anonymous FPS/function timings to the cluster panel.\r\n\
- For private/unofficial No-BattlEye servers only (our server has BattlEye off).\r\n"
    );

    util::zip_store(&[
        ("d3d11.dll", dll_bytes),
        ("arkjoin-handler.ps1", arkjoin_handler_ps1.as_bytes()),
        ("ark-telemetry.txt", telemetry_cfg.as_bytes()),
        ("Install-ARK-Speedup.bat", install_bat.as_bytes()),
        ("Uninstall-ARK-Speedup.bat", uninstall_bat.as_bytes()),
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
        assert!(text.contains("Install-ARK-Speedup.bat"));
        assert!(text.contains("-arkjoin=play.ark.noisemakerjon.com:7777 -arkqport=27015 -arkpw=pw123"));
        assert!(text.contains("Uninstall-ARK-Speedup.bat"));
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
        assert!(text.contains(&format!("steam://connect/play.ark.noisemakerjon.com:{want_query}")));
    }
}
