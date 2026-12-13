//! Offline `game settings` file editing: `GameUserSettings.ini` when ARK is closed.

use std::path::{Path, PathBuf};

pub(super) fn settings_ini_path(ctx: &super::Ctx, tiny: bool, full: bool, ini: &Option<String>) -> Result<PathBuf, String> {
    if let Some(p) = ini {
        let p = PathBuf::from(p);
        if p.as_os_str().is_empty() {
            return Err("--ini needs a path.".into());
        }
        return Ok(p);
    }
    if tiny && full {
        return Err("Pick --tiny or --full, not both.".into());
    }
    let st = crate::patcher::inspect_status(&ctx.cfg, ctx.game);
    let root = match (tiny, full) {
        (true, _) => st.stream_dir.filter(|_| st.stream_installed),
        (_, true) => st.game_dir.filter(|_| st.game_dir_valid),
        _ => st
            .stream_dir
            .filter(|_| st.stream_installed)
            .or_else(|| st.game_dir.filter(|_| st.game_dir_valid)),
    };
    let root = root.ok_or("No OpenARK install found (run `OpenARK.exe status`), or pass --ini <path>.")?;
    Ok(root
        .join("ShooterGame")
        .join("Saved")
        .join("Config")
        .join("WindowsNoEditor")
        .join("GameUserSettings.ini"))
}

/// Flattened `(Section.Key, value)` pairs in file order; `;`/`#` comments and blanks skipped.
pub(super) fn ini_get(path: &Path) -> Result<Vec<(String, String)>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let mut section = String::new();
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = s.trim().to_string();
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            out.push((format!("{section}.{}", k.trim()), v.trim().to_string()));
        }
    }
    Ok(out)
}

/// Set `key=value` in the INI, preserving the rest of the file. Dotted keys are matched by
/// trying each `.` as the section split (UE keys like `sg.ResolutionQuality` contain dots);
/// a plain key updates its first occurrence in any section.
pub(super) fn ini_set(path: &Path, key: &str, value: &str) -> Result<Vec<(String, String)>, String> {
    if key.is_empty() || value.contains(['\n', '\r']) {
        return Err("Bad settings key/value.".into());
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let sections: Vec<String> = lines
        .iter()
        .filter_map(|l| l.trim().strip_prefix('[').and_then(|s| s.strip_suffix(']')).map(|s| s.trim().to_string()))
        .collect();
    let find_line = |lines: &[String], want_section: Option<&str>, want_key: &str| -> Option<usize> {
        let mut section = String::new();
        for (i, l) in lines.iter().enumerate() {
            let t = l.trim();
            if let Some(s) = t.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
                section = s.trim().to_string();
                continue;
            }
            if t.starts_with(';') || t.starts_with('#') {
                continue;
            }
            if let Some((k, _)) = t.split_once('=') {
                if k.trim() == want_key && want_section.is_none_or(|s| section == s) {
                    return Some(i);
                }
            }
        }
        None
    };
    let done = 'outer: {
        if key.contains('.') {
            for (cut, _) in key.match_indices('.') {
                let (section, k) = (&key[..cut], &key[cut + 1..]);
                if !sections.iter().any(|s| s == section) {
                    continue;
                }
                match find_line(&lines, Some(section), k) {
                    Some(i) => {
                        lines[i] = format!("{k}={value}");
                    }
                    None => {
                        // Append at the end of that section.
                        let mut at = lines.len();
                        let mut in_section = false;
                        for (i, l) in lines.iter().enumerate() {
                            let t = l.trim();
                            if let Some(s) = t.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
                                if in_section {
                                    at = i;
                                    break;
                                }
                                in_section = s.trim() == section;
                            }
                        }
                        lines.insert(at, format!("{k}={value}"));
                    }
                }
                break 'outer true;
            }
        }
        false
    };
    if !done {
        match find_line(&lines, None, key) {
            Some(i) => {
                lines[i] = format!("{key}={value}");
            }
            None => {
                return Err(format!(
                    "No '{key}' in {}. Keys look like Section.Key; run `OpenARK.exe game settings` to list them.",
                    path.display()
                ));
            }
        }
    }
    let mut out = lines.join("\r\n");
    out.push_str("\r\n");
    std::fs::write(path, out).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    ini_get(path)
}

