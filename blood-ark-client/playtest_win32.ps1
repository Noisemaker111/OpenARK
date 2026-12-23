param(
    [string]$ClientExe = "C:\b\blood-ark-client.exe",
    [string]$ServerExe = (Join-Path $env:USERPROFILE ".cache\blood-bins\blood-ark-server.exe"),
    [string]$ProofDir = (Join-Path $env:USERPROFILE "Projects\_proof\blood-ark-client"),
    [int]$GamePort = 17791,
    [int]$QueryPort = 27031,
    [int]$Actors = 0
)

$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force $ProofDir | Out-Null
$env:WGPU_NATIVE_LIB = Join-Path $env:USERPROFILE ".cache\blood-bins\wgpu_native.dll"

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;

public static class Win32Playtest {
    public const uint WM_CLOSE         = 0x0010;
    public const uint WM_KEYDOWN       = 0x0100;
    public const uint WM_KEYUP         = 0x0101;
    public const uint WM_MOUSEMOVE     = 0x0200;
    public const uint WM_LBUTTONDOWN   = 0x0201;
    public const uint WM_LBUTTONUP     = 0x0202;
    public const uint WM_LBUTTONDBLCLK = 0x0203;
    public const uint MK_LBUTTON       = 0x0001;

    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint Msg, IntPtr wParam, IntPtr lParam);

    public static IntPtr MakeLParam(int x, int y) {
        return (IntPtr)((y << 16) | (x & 0xFFFF));
    }

    public static void SendKey(IntPtr hwnd, int vk) {
        PostMessage(hwnd, WM_KEYDOWN, (IntPtr)vk, IntPtr.Zero);
        PostMessage(hwnd, WM_KEYUP, (IntPtr)vk, IntPtr.Zero);
    }

    public static void Click(IntPtr hwnd, int x, int y) {
        var lp = MakeLParam(x, y);
        PostMessage(hwnd, WM_MOUSEMOVE, IntPtr.Zero, lp);
        PostMessage(hwnd, WM_LBUTTONDOWN, (IntPtr)MK_LBUTTON, lp);
        PostMessage(hwnd, WM_LBUTTONUP, IntPtr.Zero, lp);
    }

    public static void DoubleClick(IntPtr hwnd, int x, int y) {
        var lp = MakeLParam(x, y);
        PostMessage(hwnd, WM_MOUSEMOVE, IntPtr.Zero, lp);
        PostMessage(hwnd, WM_LBUTTONDOWN, (IntPtr)MK_LBUTTON, lp);
        PostMessage(hwnd, WM_LBUTTONUP, IntPtr.Zero, lp);
        PostMessage(hwnd, WM_LBUTTONDBLCLK, (IntPtr)MK_LBUTTON, lp);
        PostMessage(hwnd, WM_LBUTTONUP, IntPtr.Zero, lp);
    }
}
"@

$srvLog = Join-Path $ProofDir "playtest-server.log"
$cliLog = Join-Path $ProofDir "playtest-client.log"
$cliErr = Join-Path $ProofDir "playtest-client.err"
Remove-Item $srvLog,$cliLog,$cliErr -ErrorAction SilentlyContinue

Write-Host "Starting blood-ark-server on 127.0.0.1:$GamePort..."
$srvArgs = @("serve","--game-port","$GamePort","--query-port","$QueryPort","--max-ticks","3600")
if ($Actors -gt 0) { $srvArgs += @("--actors","$Actors") }
$srv = Start-Process -FilePath $ServerExe `
    -ArgumentList $srvArgs `
    -RedirectStandardOutput $srvLog `
    -PassThru -WindowStyle Hidden

$cli = $null
try {
    watch-run wait --log $srvLog --until "READY blood-ark-server" --timeout 20
    Write-Host "Starting interactive blood-ark-client Win32 window..."
    $cli = Start-Process -FilePath $ClientExe `
        -ArgumentList "island","--connect","127.0.0.1:$GamePort","--window","--width","1920","--height","1080" `
        -RedirectStandardOutput $cliLog `
        -RedirectStandardError $cliErr `
        -PassThru

    watch-run wait --log $cliLog --until "window_ready:\s+hwnd=\d+" --timeout 35
    $txt = Get-Content $cliLog -Raw
    if (-not ($txt -match "window_ready:\s+hwnd=(\d+)")) {
        throw "Could not parse hwnd from playtest-client.log"
    }
    $hwnd = [IntPtr]([int64]$Matches[1])
    Write-Host "Window ready: hwnd=$hwnd"

    # 1. Harvest once with real LMB click (world swing + server resource grant)
    Write-Host "[1/6] Harvesting with LMB..."
    [Win32Playtest]::Click($hwnd, 960, 540)
    watch-run wait --log $cliLog --until "inv_sync:.*Mejoberry" --timeout 6

    # 2. Immediately open Inventory (I key), switch to Crafting, double-click Stone Pick
    Write-Host "[2/6] Opening Inventory (I) -> Crafting (615,108) -> Craft Stone Pick (135,255)..."
    [Win32Playtest]::SendKey($hwnd, 0x49)
    watch-run wait --log $cliLog --until "ui_toggle: inv_ui=true" --timeout 5
    [Win32Playtest]::Click($hwnd, 615, 108)
    watch-run wait --log $cliLog --until "ui_action: switch_tab=1" --timeout 5
    [Win32Playtest]::DoubleClick($hwnd, 135, 255)
    watch-run wait --log $cliLog --until "ui_action: craft_item kind=12" --timeout 5
    watch-run wait --log $cliLog --from-end --until "inv_sync:.*StonePick" --timeout 5

    # 3. Switch back to Inventory tab (195, 108) & double-click Mejoberry slot (slot 3 = x 424, y 255 after Thatch consumed)
    Write-Host "[3/6] Switching to Inventory (195,108) -> Double-click Mejoberry (424,255)..."
    [Win32Playtest]::Click($hwnd, 195, 108)
    watch-run wait --log $cliLog --until "ui_action: switch_tab=0" --timeout 5
    [Win32Playtest]::DoubleClick($hwnd, 424, 255)
    watch-run wait --log $cliLog --until "ui_action: use_inv_slot=.*Mejoberry" --timeout 5
    watch-run wait --log $cliLog --from-end --until "inv_sync:" --timeout 4

    # 4. Close Inventory (I), equip hotbar slot 1 (Stone Pick!) & swing
    Write-Host "[4/6] Closing Inventory, equipping hotbar slot 1 (Stone Pick), swinging..."
    [Win32Playtest]::SendKey($hwnd, 0x49)
    watch-run wait --log $cliLog --from-end --until "ui_toggle: inv_ui=false" --timeout 5
    [Win32Playtest]::Click($hwnd, 696, 1038) # click hotbar slot 1!
    watch-run wait --log $cliLog --until "hotbar_equip: slot=1" --timeout 5
    [Win32Playtest]::Click($hwnd, 960, 540) # swing Stone Pick!
    watch-run wait --log $cliLog --from-end --until "weapon_swing:.*stonepick" --timeout 5

    # 5. Click hotbar slot 2 & press '1' to verify key equip too
    Write-Host "[5/6] Clicking hotbar slot 2 (760,1038) & pressing '1'..."
    [Win32Playtest]::Click($hwnd, 760, 1038)
    watch-run wait --log $cliLog --until "hotbar_equip: slot=2" --timeout 5
    [Win32Playtest]::SendKey($hwnd, 0x31)
    watch-run wait --log $cliLog --from-end --until "hotbar_equip: slot=1" --timeout 5

    # Clean close via WM_CLOSE
    [Win32Playtest]::PostMessage($hwnd, [Win32Playtest]::WM_CLOSE, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
    $cli.WaitForExit(5000) | Out-Null
} finally {
    if ($cli -and !$cli.HasExited) { Stop-Process -Id $cli.Id -Force }
    if ($srv -and !$srv.HasExited) { Stop-Process -Id $srv.Id -Force }
}

Write-Host "`n=== Playtest Client Log ==="
if (Test-Path $cliLog) { Get-Content $cliLog }
if (Test-Path $cliErr) {
    $e = Get-Content $cliErr -Raw
    if ($e) { Write-Host "`n=== Client Stderr ===`n$e" }
}
