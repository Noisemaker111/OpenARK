// gate.rs — Strict -NoBattlEye private-server safety gate (refuses activation if BattlEye is present or -NoBattlEye is missing).

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    Allowed,
    Denied(&'static str),
}

/// Pure testable safety gate:
/// 1. Target exe must be `ArkAscended.exe` (or explicitly opted-in test harness).
/// 2. Command line MUST contain `-NoBattlEye` (case-insensitive token).
/// 3. Neither `BEClient_x64.dll` nor `ArkAscended_BE.exe` may be loaded/active.
pub fn evaluate_client_gate(
    exe_path: &str,
    cmdline: &str,
    loaded_modules: &[&str],
) -> GateDecision {
    let exe_low = exe_path.to_ascii_lowercase();
    let is_asa_client = exe_low.ends_with("arkascended.exe");
    if !is_asa_client {
        return GateDecision::Denied("not ArkAscended.exe");
    }
    if exe_low.contains("arkascended_be.exe") {
        return GateDecision::Denied("BattlEye launcher process");
    }
    for m in loaded_modules {
        let ml = m.to_ascii_lowercase();
        if ml.contains("beclient") || ml.contains("battleye") {
            return GateDecision::Denied("BattlEye module loaded");
        }
    }
    let has_nobattleye = cmdline.split_whitespace().any(|tok| {
        let t = tok.trim_matches('"').to_ascii_lowercase();
        t == "-nobattleye" || t == "/nobattleye"
    });
    if !has_nobattleye {
        return GateDecision::Denied("missing -NoBattlEye launch flag");
    }
    GateDecision::Allowed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_private_nobattleye_client() {
        let d = evaluate_client_gate(
            r"C:\Steam\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe",
            r#""ArkAscended.exe" -NoBattlEye -dx12"#,
            &["kernel32.dll", "d3d12.dll", "dxgi.dll"],
        );
        assert_eq!(d, GateDecision::Allowed);
    }

    #[test]
    fn denies_when_nobattleye_missing() {
        let d = evaluate_client_gate(
            r"C:\Steam\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe",
            r#""ArkAscended.exe" -dx12"#,
            &["kernel32.dll", "d3d12.dll"],
        );
        assert_eq!(d, GateDecision::Denied("missing -NoBattlEye launch flag"));
    }

    #[test]
    fn denies_when_battleye_dll_present() {
        let d = evaluate_client_gate(
            r"C:\Steam\ARK Survival Ascended\ShooterGame\Binaries\Win64\ArkAscended.exe",
            r#""ArkAscended.exe" -NoBattlEye"#,
            &["kernel32.dll", "BEClient_x64.dll"],
        );
        assert_eq!(d, GateDecision::Denied("BattlEye module loaded"));
    }

    #[test]
    fn denies_non_client_processes() {
        let d = evaluate_client_gate(
            r"C:\Windows\System32\notepad.exe",
            "notepad.exe -NoBattlEye",
            &[],
        );
        assert_eq!(d, GateDecision::Denied("not ArkAscended.exe"));
    }
}
