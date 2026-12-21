//! Owner chat requests for `openark chat` (tools/chat-agent.ts): a global or local chat line that starts with
//! the word `ai` is appended, with the sender's Steam64, to `chat-requests.jsonl` in the map directory.
//!
//! Why a tap and not RCON `GetChat`: `URCONServer::GetChatBuffer` drains one shared buffer and the panel's
//! `@bob` watcher already polls it every 400 ms, so a second reader loses lines. This wraps
//! `AShooterPlayerController::ServerSendChatMessage` (the RPC typing uses), copies the line, then always runs
//! stock unchanged. Read-only on the game: nothing is written into game memory.

/// Largest request file kept; past it the file starts over (the PC reader tracks its offset and resets).
pub const MAX_FILE_BYTES: u64 = 256 * 1024;

/// The request after the `ai` trigger word (same rule as `requestOf` in tools/chat-agent.ts), or `None`.
pub fn request_of(text: &str) -> Option<&str> {
    let t = text.trim();
    let t = t.strip_prefix('!').or_else(|| t.strip_prefix('@')).unwrap_or(t);
    let head = t.get(..2)?;
    if !head.eq_ignore_ascii_case("ai") {
        return None;
    }
    let rest = &t[2..];
    if rest.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_') {
        return None;
    }
    let body = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | '!' | '-')).trim();
    (!body.is_empty()).then_some(body)
}

/// One JSONL record: `{"t":<unix ms>,"steam":"<id>","text":"<full line>"}`.
pub fn json_line(t_ms: u128, steam64: u64, text: &str) -> String {
    format!(
        "{{\"t\":{t_ms},\"steam\":\"{steam64}\",\"text\":\"{}\"}}\n",
        ark_contracts::kv::json_escape(text)
    )
}

#[cfg(target_os = "linux")]
pub use live::tick;

#[cfg(target_os = "linux")]
mod live {
    use super::{MAX_FILE_BYTES, json_line, request_of};
    use crate::players::steam_id_of_pc;
    use crate::rpc::{self, RetryInstall, Wrapped};
    use ark_server_abi::inventory::rpc_locals;
    use ark_server_abi::ue::{is_valid_uobj, read_fstring};
    use ark_server_abi::world::{find_function, find_shooter_class};
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const FILE: &str = "chat-requests.jsonl";
    static ORIG: AtomicUsize = AtomicUsize::new(0);
    static FUNC: AtomicUsize = AtomicUsize::new(0);
    static GM: AtomicUsize = AtomicUsize::new(0);
    static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    static INSTALL: Mutex<RetryInstall> = Mutex::new(RetryInstall::new());

    pub fn tick(dir: &std::path::Path, gm: usize) {
        GM.store(gm, Ordering::Relaxed);
        if let Ok(mut d) = DIR.lock()
            && d.is_none()
        {
            *d = Some(dir.to_path_buf());
        }
        let Ok(mut inst) = INSTALL.lock() else { return };
        inst.try_step(|| {
            let class = find_shooter_class("ShooterPlayerController");
            if class == 0 {
                return false;
            }
            FUNC.store(find_function(class, "ServerSendChatMessage"), Ordering::Relaxed);
            match rpc::wrap("ShooterPlayerController", "ServerSendChatMessage", "CHATREQ_ServerSendChatMessage", w_chat, &ORIG) {
                Wrapped::Ok => {
                    eprintln!("livemods: chat_requests active (ai lines -> {FILE})");
                    true
                }
                Wrapped::NoClass => false,
                Wrapped::Failed(why) => {
                    eprintln!("livemods: chat_requests: {why}; off");
                    true
                }
            }
        });
    }


    extern "C" fn w_chat(this: usize, stack: usize, result: usize) {
        if let Some(locals) = rpc_locals(stack, FUNC.load(Ordering::Relaxed)).filter(|_| unsafe { is_valid_uobj(this) }) {
            // Parms: FString ChatMessage first (then the send mode, not needed here).
            let text = unsafe { read_fstring(locals) };
            if request_of(&text).is_some() {
                record(steam_id_of_pc(GM.load(Ordering::Relaxed), this), &text);
            }
        }
        rpc::call_orig(&ORIG, this, stack, result);
    }

    fn record(steam64: u64, text: &str) {
        let Some(dir) = DIR.lock().ok().and_then(|d| d.clone()) else { return };
        let path = dir.join(FILE);
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_FILE_BYTES) {
            let _ = std::fs::remove_file(&path);
        }
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let line = json_line(t, steam64, text);
        match std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| f.write_all(line.as_bytes())) {
            Ok(()) => eprintln!("livemods: chat request from {steam64} ({} chars)", text.chars().count()),
            Err(e) => eprintln!("livemods: chat request not written: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{json_line, request_of};

    #[test]
    fn only_lines_that_start_with_the_ai_word() {
        assert_eq!(request_of("ai resources closer"), Some("resources closer"));
        assert_eq!(request_of("AI: undo"), Some("undo"));
        assert_eq!(request_of("!ai, faster tames"), Some("faster tames"));
        assert_eq!(request_of("air drop incoming"), None);
        assert_eq!(request_of("ai"), None);
        assert_eq!(request_of("said ai stuff"), None);
        assert_eq!(request_of("a"), None);
        assert_eq!(request_of("ÄI x"), None);
    }

    #[test]
    fn json_line_escapes_the_text() {
        assert_eq!(json_line(5, 7656, "ai say \"hi\""), "{\"t\":5,\"steam\":\"7656\",\"text\":\"ai say \\\"hi\\\"\"}\n");
    }
}
