//! Shared `curl --config -` HTTP client so OAuth secrets and Pelican API tokens
//! never appear in `/proc/<pid>/cmdline`.

use tokio::io::AsyncWriteExt;

pub fn curl_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\r', '\n'], "")
}

/// Runs `curl -sS --config -` with directives piped via stdin and returns raw stdout.
pub async fn curl_stdin(config_lines: &str, timeout_secs: u64) -> Result<Vec<u8>, String> {
    let mut child = tokio::process::Command::new("curl")
        .args(["-sS", "-m", &timeout_secs.to_string(), "--config", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(config_lines.as_bytes()).await;
    }
    let out = child.wait_with_output().await.map_err(|e| format!("curl wait: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err.trim().to_string())
    }
}

/// Performs an HTTP request via `curl --config -`, returning `(status_code, body)`.
pub async fn http_call(
    method: &str,
    url: &str,
    token: Option<&str>,
    content_type: Option<&str>,
    body: Option<&[u8]>,
    timeout_secs: u64,
) -> Result<(u16, Vec<u8>), String> {
    let mut cfg = format!(
        "request = \"{}\"\nurl = \"{}\"\nheader = \"Accept: application/json\"\nwrite-out = \"\\n%{{http_code}}\"\n",
        curl_escape(method),
        curl_escape(url),
    );
    if let Some(t) = token {
        cfg.push_str(&format!("header = \"Authorization: Bearer {}\"\n", curl_escape(t)));
    }
    if let Some(ct) = content_type {
        cfg.push_str(&format!("header = \"Content-Type: {}\"\n", curl_escape(ct)));
    }

    // Stdin carries `--config -`, so pass any request body through a short-lived temp file.
    let mut temp_path: Option<std::path::PathBuf> = None;
    if let Some(b) = body {
        let p = std::env::temp_dir().join(format!(
            "ark-panel-body-{}-{}.tmp",
            std::process::id(),
            crate::util::random_token(8)
        ));
        tokio::fs::write(&p, b).await.map_err(|e| format!("temp body write: {e}"))?;
        cfg.push_str(&format!("data-binary = \"@{}\"\n", curl_escape(&p.to_string_lossy())));
        temp_path = Some(p);
    }

    let res = curl_stdin(&cfg, timeout_secs).await;
    if let Some(p) = temp_path {
        let _ = tokio::fs::remove_file(p).await;
    }
    let raw = res.map_err(|e| format!("HTTP request failed: {e}"))?;
    let Some(nl) = raw.iter().rposition(|&b| b == b'\n') else {
        return Err("invalid HTTP response".into());
    };
    let status: u16 = String::from_utf8_lossy(&raw[nl + 1..]).trim().parse().unwrap_or(500);
    Ok((status, raw[..nl].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_escape_strips_newlines_and_escapes_quotes() {
        assert_eq!(curl_escape("a\"b\\c\r\nd"), "a\\\"b\\\\cd");
    }
}
