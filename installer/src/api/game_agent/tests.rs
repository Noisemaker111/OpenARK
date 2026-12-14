//! Fake agent-pipe server plus an INI fixture: every `game *` command is driven end-to-end
//! through the real pipe transport against canned `AgentResponse`s, and the closed-game
//! settings path edits a scratch ini. No ShooterGame is started (our own test pid's pipe).

use super::*;
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

fn fake_ctx(root: &Path, stdin_free: bool) -> Ctx {
    let steam = root.join("Steam");
    std::fs::create_dir_all(steam.join("steamapps")).unwrap();
    let cfg = crate::patcher::PatcherConfig {
        steam_root_override: Some(steam),
        game_dir_override: Some(root.join("NoGame")),
        stream_dir_override: Some(root.join("Tiny")),
        payload_dir_override: Some(root.join("payloads")),
        stream_origin_url: None,
        ram_mb: None,
        steam_running_override: Some(false),
    };
    Ctx::new(cfg, crate::game::Game::Ase, stdin_free)
}

fn run(ctx: &Ctx, name: &str, args: Value) -> Result<Value, String> {
    super::super::find(name).unwrap_or_else(|| panic!("no command {name}")).call(ctx, args)
}

type Recorded = Arc<Mutex<Vec<String>>>;
type FakeSettings = Arc<Mutex<Vec<(String, String)>>>;
/// The screen the fake `ui` answers, so goto can be driven through steps
/// (accept leaves the password screen, like the real game).
type FakeScreen = Arc<Mutex<String>>;

#[cfg(windows)]
fn fake_state() -> Value {
    json!({
        "phase": "in_world", "map": "TheIsland", "server": "fake cluster",
        "location": [1.0, 2.0, 3.0], "rotation": [0.0, 0.0, 0.0],
        "player": { "level": 2, "xp": 10.0, "unspent_points": 1, "engram_points": 3,
                    "stats": [["health", 100.0, 100.0], ["weight", 50.0, 200.0]] },
        "fps": 60.0
    })
}

#[cfg(windows)]
fn canned(req: &Value, settings: &FakeSettings, screen: &FakeScreen) -> Value {
    match req["op"].as_str().unwrap_or("") {
        "hello" => json!({ "ok": true, "text": "fake payload protocol 1" }),
        "state" => json!({ "ok": true, "state": fake_state() }),
        "console" => json!({ "ok": true, "text": format!("ran: {}", req["command"].as_str().unwrap_or("")) }),
        "settings_get" => json!({ "ok": true, "settings": settings.lock().unwrap().iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>() }),
        "settings_set" => {
            let mut s = settings.lock().unwrap();
            for pair in req["values"].as_array().into_iter().flatten() {
                let a: Vec<&Value> = pair.as_array().into_iter().flatten().collect();
                if a.len() == 2 {
                    let (k, v) = (a[0].as_str().unwrap_or("").to_string(), a[1].as_str().unwrap_or("").to_string());
                    match s.iter_mut().find(|(ek, _)| *ek == k) {
                        Some(slot) => slot.1 = v,
                        None => s.push((k, v)),
                    }
                }
            }
            json!({ "ok": true, "text": "fake settings saved" })
        }
        "browser_list" => json!({ "ok": true, "servers": [{
            "name": "Fake Island", "address": "127.0.0.1:7777", "map": "TheIsland",
            "players": 3, "max_players": 70, "ping": 12, "password": true }] }),
        "join" => {
            if req["password"] == json!("wrong-test") {
                json!({ "ok": false, "error": "Wrong password (fake). Try again." })
            } else {
                json!({ "ok": true, "state": fake_state() })
            }
        }
        "engrams" => json!({ "ok": true, "engrams": [{
            "name": "Stone Pick", "blueprint": "/Game/PrimalEarth/CoreBlueprints/Items/Tools/StonePick",
            "level": 1, "cost": 3, "learned": false, "learnable": true }] }),
        "learn_engram" => json!({ "ok": true,
            "text": "learned Stone Pick (/Game/PrimalEarth/CoreBlueprints/Items/Tools/StonePick): learned=true, engram points 8 -> 5",
            "engrams": [{
                "name": "Stone Pick", "blueprint": "/Game/PrimalEarth/CoreBlueprints/Items/Tools/StonePick",
                "level": 1, "cost": 3, "learned": true, "learnable": false }] }),
        op @ ("ui" | "ui_click" | "ui_fill" | "ui_close") => {
            // Accepting the password enters the world; cancelling/closing
            // returns to the menu (so `game goto` can be driven end to end).
            let mut cur = screen.lock().unwrap();
            match (op, req["target"].as_str()) {
                ("ui_click", Some("accept")) => *cur = "in_world".into(),
                ("ui_click", Some("cancel")) | ("ui_close", _) => *cur = "main_menu".into(),
                _ => {}
            }
            let now = cur.clone();
            json!({ "ok": true, "ui": {
                "screen": now, "phase": "main_menu", "top": "UI_ListSessions",
                "widgets": [{ "class": "MainMenu_C", "native": "UI_MainMenu", "visible": true },
                            { "class": "ListSessions_C", "native": "UI_ListSessions", "visible": true }],
                "dialog": { "kind": "password", "title": "", "message": "", "buttons": ["accept", "cancel"], "fields": ["password"] },
                "buttons": ["accept", "cancel"], "fields": ["password"] } })
        }
        other => json!({ "ok": true, "text": format!("fake {other} ok") }),
    }
}

#[cfg(windows)]
fn start_fake_server(requests: Recorded, settings: FakeSettings, screen: FakeScreen) {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    let name = pipe_name(std::process::id());
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // Accept the next instance immediately; each connection is served on its own thread so a
    // disconnecting instance never blocks (or races) the next client.
    loop {
        let handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                std::ptr::null(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return;
        }
        // 535 (ERROR_PIPE_CONNECTED): the client beat us to it — that still means connected.
        if unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) } == 0
            && std::io::Error::last_os_error().raw_os_error() != Some(535)
        {
            unsafe { CloseHandle(handle) };
            continue;
        }
        let (reqs, st, sc) = (Arc::clone(&requests), Arc::clone(&settings), Arc::clone(&screen));
        let h = handle as usize;
        std::thread::spawn(move || serve_conn(h, reqs, st, sc));
    }
}

#[cfg(windows)]
fn serve_conn(handle: usize, requests: Recorded, settings: FakeSettings, screen: FakeScreen) {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
    use windows_sys::Win32::System::Pipes::DisconnectNamedPipe;
    let handle = handle as windows_sys::Win32::Foundation::HANDLE;
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return;
    }
    {
        let mut buf = String::new();
        loop {
            let mut chunk = [0u8; 512];
            let mut read = 0u32;
            let ok = unsafe { ReadFile(handle, chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut read, std::ptr::null_mut()) };
            if ok == 0 || read == 0 {
                break;
            }
            buf.push_str(&String::from_utf8_lossy(&chunk[..read as usize]));
            while let Some(nl) = buf.find('\n') {
                let line: String = buf.drain(..=nl).collect();
                requests.lock().unwrap().push(line.trim().to_string());
                let req: Value = serde_json::from_str(line.trim()).unwrap_or_else(|_| json!({}));
                let mut out = canned(&req, &settings, &screen).to_string();
                out.push('\n');
                let mut written = 0u32;
                unsafe { WriteFile(handle, out.as_ptr(), out.len() as u32, &mut written, std::ptr::null_mut()) };
            }
        }
        unsafe {
            DisconnectNamedPipe(handle);
            CloseHandle(handle);
        }
    }
}

#[cfg(windows)]
static FAKE: OnceLock<(Recorded, FakeSettings, FakeScreen)> = OnceLock::new();

#[cfg(windows)]
fn fake() -> (Recorded, FakeSettings, FakeScreen) {
    let pair = FAKE.get_or_init(|| {
        let requests: Recorded = Arc::new(Mutex::new(Vec::new()));
        let settings: FakeSettings = Arc::new(Mutex::new(vec![
            ("FOV".into(), "90".into()),
            ("ResolutionSizeX".into(), "1920".into()),
        ]));
        let screen: FakeScreen = Arc::new(Mutex::new("password".into()));
        let (r, s, sc) = (Arc::clone(&requests), Arc::clone(&settings), Arc::clone(&screen));
        let name = pipe_name(std::process::id());
        std::thread::spawn(move || start_fake_server(r, s, sc));
        // Wait until the first instance exists so the first client never races CreateNamedPipeW.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            if unsafe { windows_sys::Win32::System::Pipes::WaitNamedPipeW(wide.as_ptr(), 100) } != 0 {
                break;
            }
        }
        (requests, settings, screen)
    });
    (Arc::clone(&pair.0), Arc::clone(&pair.1), Arc::clone(&pair.2))
}

#[cfg(windows)]
unsafe extern "system" fn shot_wndproc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, HDC, PAINTSTRUCT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DefWindowProcW, WM_PAINT};
    const WM_PRINT: u32 = 0x0317;
    unsafe fn fill(hwnd: windows_sys::Win32::Foundation::HWND, dc: HDC) {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect};
        use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
        let mut rc: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(hwnd, &mut rc) };
        let brush = unsafe { CreateSolidBrush(0x0000FF) }; // COLORREF red (0x00BBGGRR)
        unsafe { FillRect(dc, &rc, brush) };
        unsafe { DeleteObject(brush as _) };
    }
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let dc = BeginPaint(hwnd, &mut ps);
                fill(hwnd, dc);
                EndPaint(hwnd, &ps);
                0
            }
            WM_PRINT => {
                fill(hwnd, wparam as HDC);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// A real 320x240 popup window owned by this test process, painted solid red:
/// `game screenshot --pid <own pid>` must capture it (Stage 24.6 #4: tested on any window).
#[cfg(windows)]
fn create_shot_window() -> windows_sys::Win32::Foundation::HWND {
    use windows_sys::Win32::Graphics::Gdi::UpdateWindow;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, RegisterClassExW, ShowWindow, WNDCLASSEXW, SW_SHOWNOACTIVATE,
    };
    static REGISTERED: OnceLock<()> = OnceLock::new();
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    REGISTERED.get_or_init(|| {
        let class_name: Vec<u16> = "OpenArkShotTestWindow".encode_utf16().chain(std::iter::once(0)).collect();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(shot_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        unsafe { RegisterClassExW(&wc) };
    });
    let class_name: Vec<u16> = "OpenArkShotTestWindow".encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = "shot-test".encode_utf16().chain(std::iter::once(0)).collect();
    const WS_POPUP: u32 = 0x8000_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_VISIBLE,
            100,
            100,
            320,
            240,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        )
    };
    assert!(!hwnd.is_null(), "shot test window creation failed");
    unsafe {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        UpdateWindow(hwnd);
    }
    hwnd
}

#[cfg(windows)]
fn last_request(requests: &Recorded) -> Value {
    let all = requests.lock().unwrap();
    serde_json::from_str(all.last().expect("fake server got a request")).unwrap()
}

#[cfg(windows)]
#[test]
fn every_game_command_talks_to_the_fake_pipe() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = fake_ctx(dir.path(), false);
    let (requests, _settings, screen) = fake();
    *screen.lock().unwrap() = "password".into();
    let pid = std::process::id() as u64;

    let out = run(&ctx, "game hello", json!({ "pid": pid })).unwrap();
    assert_eq!(out["ok"], true);
    assert!(out["text"].as_str().unwrap().contains("fake payload"), "{out}");
    assert_eq!(last_request(&requests)["op"], "hello");

    let out = run(&ctx, "game state", json!({ "pid": pid })).unwrap();
    assert_eq!(out["state"]["map"], "TheIsland");
    assert_eq!(out["state"]["player"]["unspent_points"], 1);

    let out = run(&ctx, "game console", json!({ "pid": pid, "command": "stat fps" })).unwrap();
    assert_eq!(last_request(&requests)["command"], "stat fps");
    assert!(out["text"].as_str().unwrap().contains("stat fps"));

    let out = run(&ctx, "game settings", json!({ "pid": pid })).unwrap();
    assert_eq!(out["source"], "game");
    assert!(out["settings"].to_string().contains("FOV"));
    let out = run(&ctx, "game settings", json!({ "pid": pid, "set": "FOV=95" })).unwrap();
    assert_eq!(last_request(&requests)["op"], "settings_set");
    assert_eq!(last_request(&requests)["values"][0], json!(["FOV", "95"]));
    assert_eq!(out["source"], "game");
    // SettingsSet's own response carries no list; a follow-up get shows the new value.
    let out = run(&ctx, "game settings", json!({ "pid": pid })).unwrap();
    assert!(out["settings"].to_string().contains("95"), "{out}");
    run(&ctx, "game settings", json!({ "pid": pid, "set": "FOV=90" })).unwrap();

    let out = run(&ctx, "game browser", json!({ "pid": pid, "search": "Island" })).unwrap();
    let req = last_request(&requests);
    assert_eq!(req["op"], "browser_list");
    assert_eq!(req["search"], "Island");
    assert_eq!(req["timeout_ms"], 60_000);
    // Default: passworded servers shown too (absent field = payload default true).
    assert!(req["show_password"].is_null(), "{req}");
    assert_eq!(out["servers"][0]["name"], "Fake Island");

    // --filter rides along (the payload defaults an absent filter to unofficial).
    let out = run(&ctx, "game browser", json!({ "pid": pid, "filter": "unofficial", "search": "Noisemakerjon" })).unwrap();
    let req = last_request(&requests);
    assert_eq!(req["op"], "browser_list");
    assert_eq!(req["filter"], "unofficial");
    assert_eq!(req["search"], "Noisemakerjon");
    assert_eq!(out["servers"][0]["name"], "Fake Island");

    // --no-password-servers hides passworded servers (explicit false over the pipe).
    let out = run(&ctx, "game browser", json!({ "pid": pid, "no_password_servers": true })).unwrap();
    let req = last_request(&requests);
    assert_eq!(req["op"], "browser_list");
    assert_eq!(req["show_password"], false);
    assert_eq!(out["servers"][0]["name"], "Fake Island");

    // A mistyped filter is refused before anything reaches the game pipe.
    let err = run(&ctx, "game browser", json!({ "pid": pid, "filter": "bogus" })).unwrap_err();
    assert!(err.contains("--filter 'bogus'") && err.contains("unofficial"), "{err}");

    // Password reaches the pipe but never comes back in output or errors.
    let out = run(&ctx, "game join", json!({ "pid": pid, "server": "Ragnarok", "password": "sekrit-test" })).unwrap();
    let req = last_request(&requests);
    assert_eq!(req["op"], "join");
    assert_eq!(req["password"], "sekrit-test");
    // Sent, not followed: the payload holds the request only a few seconds (`game wait world` follows).
    assert_eq!(req["timeout_ms"], 4_000, "{req}");
    // The game port as listed (7783), the query port (27018) only for A2S: joining the query
    // port as a game port timed out at 65 s live (2026-12-13).
    assert_eq!(req["address"], "play.ark.noisemakerjon.com:7783", "{req}");
    assert_eq!(req["query_port"], 27018, "{req}");
    assert!(!out.to_string().contains("sekrit-test"), "password leaked into output: {out}");
    // A bare host:query_port leaves the game port to A2S (host:0) and keeps the query port.
    run(&ctx, "game join", json!({ "pid": pid, "server": "10.1.2.3:27019", "password": "x-test" })).unwrap();
    let req = last_request(&requests);
    assert_eq!((req["address"].as_str(), req["query_port"].as_u64()), (Some("10.1.2.3:0"), Some(27019)), "{req}");
    assert_eq!(out["password_sent"], true);
    let err = run(&ctx, "game join", json!({ "pid": pid, "server": "Ragnarok", "password": "wrong-test" })).unwrap_err();
    assert!(err.contains("Wrong password"), "{err}");
    assert!(!err.contains("wrong-test"), "password leaked into error: {err}");
    // Over MCP (stdin busy) --password-stdin is refused before anything is read.
    let err = run(&ctx, "game join", json!({ "pid": pid, "server": "Ragnarok", "password_stdin": true })).unwrap_err();
    assert!(err.contains("CLI only"), "{err}");

    // Already in the world (the fake state says in_world): spawn answers from `state` at once.
    let out = run(&ctx, "game spawn", json!({ "pid": pid })).unwrap();
    assert_eq!(last_request(&requests)["op"], "state");
    assert_eq!(out["ok"], true);
    assert_eq!(out["text"], "already in the world");

    run(&ctx, "game move", json!({ "pid": pid, "forward": "1", "ms": 500 })).unwrap();
    let req = last_request(&requests);
    assert_eq!(req["op"], "move");
    assert_eq!(req["forward"].as_f64(), Some(1.0));
    assert_eq!(req["ms"], 500);
    run(&ctx, "game move", json!({ "pid": pid })).unwrap();
    assert_eq!(last_request(&requests)["forward"].as_f64(), Some(1.0), "bare move walks forward");

    run(&ctx, "game look", json!({ "pid": pid, "yaw": "45", "pitch": "-5" })).unwrap();
    let req = last_request(&requests);
    assert_eq!(req["yaw"].as_f64(), Some(45.0));
    assert_eq!(req["pitch"].as_f64(), Some(-5.0));

    run(&ctx, "game level-up", json!({ "pid": pid, "stat": "health" })).unwrap();
    assert_eq!(last_request(&requests)["stat"], "health");

    let out = run(&ctx, "game engrams", json!({ "pid": pid, "learnable": true })).unwrap();
    assert_eq!(last_request(&requests)["learnable_only"], true);
    assert_eq!(out["engrams"][0]["name"], "Stone Pick");

    let out = run(&ctx, "game learn", json!({ "pid": pid, "name": "Stone Pick" })).unwrap();
    assert_eq!(last_request(&requests)["op"], "learn_engram");
    assert!(out["text"].as_str().unwrap().contains("learned=true"), "{out}");
    assert_eq!(out["engrams"][0]["learned"], true);

    run(&ctx, "game action", json!({ "pid": pid, "name": "inventory" })).unwrap();
    assert_eq!(last_request(&requests)["name"], "inventory");

    // `wait world` on a game already in the world answers from one `state` round-trip (< 2 s live).
    let t = std::time::Instant::now();
    let out = run(&ctx, "game wait", json!({ "pid": pid, "what": "world" })).unwrap();
    assert_eq!(last_request(&requests)["op"], "state");
    assert!(out["text"].as_str().unwrap().starts_with("already in the world: in_world after"), "{out}");
    assert!(t.elapsed() < std::time::Duration::from_secs(2));
    // The payload's own conditions still go over `wait_for`.
    run(&ctx, "game wait", json!({ "pid": pid, "what": "pawn" })).unwrap();
    let req = last_request(&requests);
    assert_eq!(req["op"], "wait_for");
    assert_eq!(req["timeout_ms"], 60_000);

    // Screenshot is captured by OpenARK from the game window itself (no pipe op):
    // a real dummy window owned by this process stands in for ShooterGame.
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let shot_hwnd = create_shot_window();
        let shot_path = dir.path().join("nested").join("shot.png");
        let out = run(&ctx, "game screenshot", json!({ "pid": pid, "path": shot_path.to_string_lossy() })).unwrap();
        assert_eq!(out["ok"], true, "{out}");
        assert!(out["text"].as_str().unwrap().contains("320x240"), "{out}");
        let png = std::fs::read(&shot_path).expect("screenshot file written");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "PNG signature");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 320);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 240);
        assert!(png.len() > 100, "png too small: {} bytes", png.len());
        unsafe { DestroyWindow(shot_hwnd) };
    }

    run(&ctx, "game disconnect", json!({ "pid": pid })).unwrap();
    assert_eq!(last_request(&requests)["op"], "disconnect");

    // Screens, dialogs and their controls.
    let out = run(&ctx, "game ui", json!({ "pid": pid })).unwrap();
    assert_eq!(last_request(&requests)["op"], "ui");
    assert_eq!(out["ui"]["screen"], "password");
    let text = (super::super::find("game ui").unwrap()).text(&out);
    assert!(text.contains("screen: password") && text.contains("buttons: accept, cancel") && text.contains("dialog (password)"), "{text}");
    run(&ctx, "game click", json!({ "pid": pid, "target": "accept" })).unwrap();
    assert_eq!(last_request(&requests)["target"], "accept");
    let out = run(&ctx, "game fill", json!({ "pid": pid, "field": "password", "text": "fill-secret-test" })).unwrap();
    let req = last_request(&requests);
    assert_eq!((req["op"].as_str(), req["field"].as_str(), req["text"].as_str()), (Some("ui_fill"), Some("password"), Some("fill-secret-test")));
    assert!(!out.to_string().contains("fill-secret-test"), "filled text echoed: {out}");
    let err = run(&ctx, "game fill", json!({ "pid": pid, "field": "password" })).unwrap_err();
    assert!(err.contains("--text"), "{err}");
    let err = run(&ctx, "game fill", json!({ "pid": pid, "field": "password", "text_stdin": true })).unwrap_err();
    assert!(err.contains("CLI only"), "{err}");
    run(&ctx, "game close", json!({ "pid": pid })).unwrap();
    assert_eq!(last_request(&requests)["op"], "ui_close");

    // Stage 56: `game goto` from the password screen fills, accepts, and
    // lands in-world (the fake accept answers screen in_world).
    *screen.lock().unwrap() = "password".into();
    let out = run(&ctx, "game goto", json!({ "pid": pid, "goal": "server:Ragnarok", "password": "goto-secret-test", "timeout": 30 })).unwrap();
    assert_eq!(out["screen"], "in-world", "{out}");
    let steps = out["steps"].to_string();
    assert!(steps.contains("fill:password") && steps.contains("click:accept"), "{steps}");
    assert!(!out.to_string().contains("goto-secret-test"), "goto echoed the password: {out}");

    // `game wait` on an event spec: the screen already up answers from one `ui` call.
    *screen.lock().unwrap() = "password".into();
    let out = run(&ctx, "game wait", json!({ "pid": pid, "what": "screen:password" })).unwrap();
    assert_eq!(last_request(&requests)["op"], "ui");
    assert!(out["text"].as_str().unwrap().contains("screen password"), "{out}");
    let err = run(&ctx, "game wait", json!({ "pid": pid, "what": "bogus" })).unwrap_err();
    assert!(err.contains("unknown event 'bogus'"), "{err}");
    let err = run(&ctx, "game events", json!({ "pid": pid, "until": "nope:x" })).unwrap_err();
    assert!(err.contains("unknown event 'nope'"), "{err}");
}

#[cfg(windows)]
#[test]
fn pipe_smoke_raw_client() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile};
    let _settings = fake();
    let name = pipe_name(std::process::id());
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // The parallel fake-pipe test may hold the single instance briefly; retry.
    let mut h = windows_sys::Win32::Foundation::HANDLE::default();
    for _ in 0..50 {
        h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0x8000_0000 | 0x4000_0000,
                0,
                std::ptr::null(),
                3,
                128,
                std::ptr::null_mut(),
            )
        };
        if !h.is_null() && h != INVALID_HANDLE_VALUE {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!h.is_null() && h != INVALID_HANDLE_VALUE, "client open failed");
    let req = "{\"op\":\"hello\"}\n";
    let mut written = 0u32;
    let ok = unsafe { WriteFile(h, req.as_ptr(), req.len() as u32, &mut written, std::ptr::null_mut()) };
    assert_eq!(ok, 1);
    assert_eq!(written as usize, req.len());
    let mut buf = [0u8; 1024];
    let mut read = 0u32;
    let ok = unsafe { ReadFile(h, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read, std::ptr::null_mut()) };
    assert_eq!(ok, 1);
    assert!(String::from_utf8_lossy(&buf[..read as usize]).contains("fake payload"));
}

#[cfg(windows)]
#[test]
fn dead_pid_fails_fast_with_the_next_step() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = fake_ctx(dir.path(), false);
    let bogus = u64::from(u32::MAX - 1);
    let err = run(&ctx, "game hello", json!({ "pid": bogus, "timeout": 1 })).unwrap_err();
    assert!(err.contains("No answer from ARK"), "{err}");
    assert!(err.contains("launch --tiny"), "{err}");
}

#[test]
fn settings_ini_get_set_restore() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = fake_ctx(dir.path(), false);
    let ini = dir.path().join("GameUserSettings.ini");
    std::fs::write(
        &ini,
        "[/Script/Engine.GameUserSettings]\r\nResolutionSizeX=1280\r\nFOV=80\r\n[Scalability]\r\nsg.ResolutionQuality=100\r\n",
    )
    .unwrap();
    let p = ini.to_string_lossy().into_owned();

    let out = run(&ctx, "game settings", json!({ "ini": p })).unwrap();
    assert_eq!(out["source"], "ini");
    assert!(out["settings"].to_string().contains("ResolutionSizeX"), "{out}");

    // Plain key updates in place; sectioned dotted keys split at a real section name.
    run(&ctx, "game settings", json!({ "ini": p, "set": "FOV=95" })).unwrap();
    let text = std::fs::read_to_string(&ini).unwrap();
    assert!(text.contains("FOV=95"), "{text}");
    assert!(text.contains("ResolutionSizeX=1280"), "{text}");
    run(&ctx, "game settings", json!({ "ini": p, "set": "Scalability.sg.ResolutionQuality=90" })).unwrap();
    let text = std::fs::read_to_string(&ini).unwrap();
    assert!(text.contains("sg.ResolutionQuality=90"), "{text}");
    // A new key in an existing section is inserted at the section's end.
    run(&ctx, "game settings", json!({ "ini": p, "set": "Scalability.NewKey=5" })).unwrap();
    let text = std::fs::read_to_string(&ini).unwrap();
    assert!(text.contains("[Scalability]") && text.contains("NewKey=5"), "{text}");

    let err = run(&ctx, "game settings", json!({ "ini": p, "set": "Nope.Key=1" })).unwrap_err();
    assert!(err.contains("No 'Nope.Key'"), "{err}");

    // Restore both touched values.
    run(&ctx, "game settings", json!({ "ini": p, "set": "FOV=80" })).unwrap();
    run(&ctx, "game settings", json!({ "ini": p, "set": "Scalability.sg.ResolutionQuality=100" })).unwrap();
    let text = std::fs::read_to_string(&ini).unwrap();
    assert!(text.contains("FOV=80") && text.contains("sg.ResolutionQuality=100"), "{text}");
}
