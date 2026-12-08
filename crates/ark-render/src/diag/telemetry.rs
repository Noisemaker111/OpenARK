//! Shared ark-telemetry.txt config, machine identity, and WinHTTP JSON uploader.
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use ark_loader_abi::shared::{TelemetryConfig, read_telemetry_config as read_cfg_file};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use crate::ue::wide;

pub(crate) fn read_telemetry_config() -> Option<TelemetryConfig> {
    read_cfg_file(&crate::exe_dir()).filter(|c| !c.url.is_empty() && !c.token.is_empty())
}

/// `(url, token)` for one of the panel's endpoints (`client-report`, `client-timeline`),
/// from `ark-telemetry.txt`; None when telemetry isn't set up.
pub(crate) fn telemetry_url(endpoint: &str) -> Option<(String, String)> {
    static CFG: OnceLock<Option<(String, String)>> = OnceLock::new();
    let (url, token) = CFG.get_or_init(|| read_telemetry_config().map(|c| (c.url, c.token))).clone()?;
    let base = url.rsplit_once("/api/").map_or(url.as_str(), |(b, _)| b).trim_end_matches('/').to_string();
    Some((format!("{base}/api/{endpoint}"), token))
}

pub(crate) fn post_json(url: &str, token: &str, body: &[u8]) -> bool {
    post_json_winhttp(url, token, body, 10_000)
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_url(url: &str) -> Option<ParsedUrl> {
    let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return None;
    };
    let (host_port, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok()?),
        None => (host_port, if https { 443 } else { 80 }),
    };
    if host.is_empty() {
        return None;
    }
    Some(ParsedUrl {
        https,
        host: host.to_string(),
        port,
        path: path.to_string(),
    })
}


fn post_json_winhttp(url: &str, token: &str, body: &[u8], timeout_ms: i32) -> bool {
    let Some(parsed) = parse_url(url) else {
        return false;
    };
    let dll_name = wide("winhttp.dll");
    let hmod = unsafe { LoadLibraryW(dll_name.as_ptr()) };
    if hmod.is_null() {
        return false;
    }
    macro_rules! sym {
        ($name:literal, $ty:ty) => {{
            let p = unsafe { GetProcAddress(hmod, concat!($name, "\0").as_ptr()) };
            let Some(f) = p else { return false };
            unsafe { std::mem::transmute::<_, $ty>(f) }
        }};
    }
    type HInternet = *mut c_void;
    type OpenFn = unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> HInternet;
    type TimeoutFn = unsafe extern "system" fn(HInternet, i32, i32, i32, i32) -> i32;
    type ConnectFn = unsafe extern "system" fn(HInternet, *const u16, u16, u32) -> HInternet;
    type OpenReqFn = unsafe extern "system" fn(HInternet, *const u16, *const u16, *const u16, *const u16, *const *const u16, u32) -> HInternet;
    type SendReqFn = unsafe extern "system" fn(HInternet, *const u16, u32, *const c_void, u32, u32, usize) -> i32;
    type RecvRespFn = unsafe extern "system" fn(HInternet, *mut c_void) -> i32;
    type QueryHeadersFn = unsafe extern "system" fn(HInternet, u32, *const u16, *mut c_void, *mut u32, *mut u32) -> i32;
    type CloseFn = unsafe extern "system" fn(HInternet) -> i32;

    let open = sym!("WinHttpOpen", OpenFn);
    let set_timeouts = sym!("WinHttpSetTimeouts", TimeoutFn);
    let connect = sym!("WinHttpConnect", ConnectFn);
    let open_req = sym!("WinHttpOpenRequest", OpenReqFn);
    let send_req = sym!("WinHttpSendRequest", SendReqFn);
    let recv_resp = sym!("WinHttpReceiveResponse", RecvRespFn);
    let query_headers = sym!("WinHttpQueryHeaders", QueryHeadersFn);
    let close = sym!("WinHttpCloseHandle", CloseFn);

    const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    let ua = wide("ark-render/1.0");
    let session = unsafe { open(ua.as_ptr(), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, std::ptr::null(), std::ptr::null(), 0) };
    if session.is_null() {
        return false;
    }
    unsafe { set_timeouts(session, timeout_ms, timeout_ms, timeout_ms, timeout_ms) };

    let host_w = wide(&parsed.host);
    let conn = unsafe { connect(session, host_w.as_ptr(), parsed.port, 0) };
    if conn.is_null() {
        unsafe { close(session) };
        return false;
    }

    let method = wide("POST");
    let path_w = wide(&parsed.path);
    let flags = if parsed.https { WINHTTP_FLAG_SECURE } else { 0 };
    let req = unsafe { open_req(conn, method.as_ptr(), path_w.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), flags) };
    if req.is_null() {
        unsafe {
            close(conn);
            close(session);
        }
        return false;
    }

    let headers = wide(&format!("Content-Type: application/json\r\nX-Ark-Report-Token: {token}\r\n"));
    let sent = unsafe {
        send_req(
            req,
            headers.as_ptr(),
            u32::MAX,
            body.as_ptr() as *const c_void,
            body.len() as u32,
            body.len() as u32,
            0,
        ) != 0
            && recv_resp(req, std::ptr::null_mut()) != 0
    };
    let mut status = 0u32;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    let ok = if sent
        && unsafe {
            query_headers(
                req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                (&mut status as *mut u32).cast(),
                &mut status_len,
                std::ptr::null_mut(),
            ) != 0
        } {
        (200..300).contains(&status)
    } else {
        false
    };
    if !ok {
        crate::log(&format!("telemetry: POST {url} failed (sent={sent}, status={status})"));
    }
    unsafe {
        close(req);
        close(conn);
        close(session);
    }
    ok
}


pub fn upload_pending() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Relaxed) || (crate::bench::is_bench_mode() && !crate::has_switch("-arktimeline")) {
        return;
    }
    let (Some((url, token)), Some((timeline_url, _))) = (telemetry_url("client-report"), telemetry_url("client-timeline")) else { return };
    let rep_dir = crate::exe_dir().join("ark-reports");
    std::thread::spawn(move || {
        let Ok(dir) = std::fs::read_dir(&rep_dir) else { return };
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_prefix("pending-") else { continue };
            let Ok(body) = std::fs::read(e.path()) else { continue };
            if let Some(rest) = id.strip_prefix("timeline-") {
                if post_json_winhttp(&timeline_url, &token, &body, 10_000) {
                    let _ = std::fs::rename(e.path(), rep_dir.join(format!("sent-timeline-{rest}")));
                }
            } else if post_json_winhttp(&url, &token, &body, 10_000) {
                let _ = std::fs::rename(e.path(), rep_dir.join(format!("session-{id}")));
            }
        }
    });
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_https_and_http_urls() {
        assert_eq!(
            parse_url("https://gameservers.noisemakerjon.com/api/client-report"),
            Some(ParsedUrl {
                https: true,
                host: "gameservers.noisemakerjon.com".into(),
                port: 443,
                path: "/api/client-report".into(),
            })
        );
        assert_eq!(
            parse_url("http://127.0.0.1:8080/api/client-report"),
            Some(ParsedUrl {
                https: false,
                host: "127.0.0.1".into(),
                port: 8080,
                path: "/api/client-report".into(),
            })
        );
        assert_eq!(parse_url("ftp://example.com/a"), None);
    }
}
