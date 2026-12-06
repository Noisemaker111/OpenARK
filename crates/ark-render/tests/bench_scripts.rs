//! The PowerShell bench tools build launch URLs like `...?ServerPassword=$pw?RCON...`.
//! `?` is a legal character in a PowerShell variable name, so `$pw?RCON` reads a
//! variable named `pw?RCON` that doesn't exist and drops both passwords (a joined-server
//! run hung on it, 2026-12-06). Write `${pw}?` instead.
#[test]
fn no_variable_runs_into_a_question_mark() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/bench");
    let mut bad = vec![];
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "ps1") {
            continue;
        }
        for (n, line) in std::fs::read_to_string(&path).unwrap().lines().enumerate() {
            let b = line.as_bytes();
            for i in 0..b.len() {
                if b[i] != b'$' || i + 1 >= b.len() || !(b[i + 1].is_ascii_alphabetic() || b[i + 1] == b'_') {
                    continue;
                }
                let end = (i + 1..b.len()).find(|&j| !(b[j].is_ascii_alphanumeric() || b[j] == b'_')).unwrap_or(b.len());
                if b.get(end) == Some(&b'?') {
                    bad.push(format!("{}:{}: {}", path.display(), n + 1, line.trim()));
                }
            }
        }
    }
    assert!(bad.is_empty(), "write ${{name}}? in these lines, or PowerShell reads `name?...` as the variable:\n{}", bad.join("\n"));
}
