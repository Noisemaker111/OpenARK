//! Isolated, named testmaps on the VPS (`ark testmap up|hold|down|list|status`).
//!
//! Each testmap gets its own systemd `--user` unit (`ark-test-<name>.service`),
//! collision-free ports (game, raw, query, RCON), isolated save folder (`TestMap_<name>`),
//! log file (`TestMap_<name>.log`), state folder (`/srv/ark/testmaps/<name>/state/`), and
//! its own hot-reloading `liblivemods.so` copy so parallel agent threads never collide.
mod provision;
mod registry;

pub use provision::cmd_staging;
pub use registry::{
    TestMapEntry, find, is_unit_running_state, load_registry, user_unit_state, valid_name,
};

use crate::config::Config;
use std::process::{Command, Stdio};

pub fn cmd(c: &Config, args: &[&str]) -> Result<(), String> {
    match args {
        ["list"] | [] => list(c),
        ["up", "--help" | "-h", ..] | ["up"] => Err(provision::UP_USAGE.into()),
        ["up", name, rest @ ..] => provision::up(c, name, rest, None),
        ["hold", name, rest @ ..] => hold(c, name, rest),
        ["down", name, rest @ ..] => provision::down(c, name, rest),
        ["status", name, rest @ ..] => status_one(c, name, rest),
        _ => Err(
            "usage:\n  ark testmap hold <name> [up options]   up for as long as this command's input stays open\n  ark testmap up <name> [options]        (ark testmap up --help lists every option)\n  ark testmap down <name> [--owner <who>] [--reason <text>] [--purge] [--force]\n  ark testmap list\n  ark testmap status <name> [--json]"
                .into(),
        ),
    }
}

/// `ark testmap hold <name> [up options]`: the testmap lives exactly as long as its user.
/// Brings it up unless it is already running, then waits for this command's input to close,
/// which happens when the ssh session, tool run or agent session that started it ends, and
/// stops the testmap it started. The hold runs in its own systemd scope and the testmap's
/// unit is bound to that scope, so a killed hold stops the testmap too. A testmap left up
/// by plain `up` holds 2-4 GB until someone runs `down`.
fn hold(c: &Config, name: &str, opts: &[&str]) -> Result<(), String> {
    use std::io::{Read, Write};
    valid_name(name)?;
    let scope = format!("ark-hold-{name}.scope");
    if !opts.contains(&"--in-scope") {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let status = Command::new("systemd-run")
            .args(["--user", "--scope", "--quiet", "--collect", &format!("--unit={scope}")])
            .arg(exe)
            .args(["testmap", "hold", name, "--in-scope"])
            .args(opts)
            .status()
            .map_err(|e| format!("systemd-run failed: {e}"))?;
        return if status.success() { Ok(()) } else { Err(format!("hold of testmap '{name}' failed (is it already held? systemctl --user status {scope})")) };
    }
    let mut up_opts: Vec<&str> = opts.iter().copied().filter(|o| *o != "--in-scope").collect();
    let running = find(&c.ark_dir, name).is_some_and(|e| is_unit_running_state(&user_unit_state(&e.unit)));
    if !running {
        if !up_opts.contains(&"--wait") {
            up_opts.push("--wait");
        }
        provision::up(c, name, &up_opts, Some(&scope))?;
    }
    println!("holding testmap '{name}'{}: it stops when this command's input closes", if running { " (already running; left up after)" } else { "" });
    let _ = std::io::stdout().flush();
    #[cfg(unix)]
    unsafe {
        // A hangup or stop interrupts the read below instead of killing the hold before
        // it has taken its testmap down.
        extern "C" fn wake(_: libc::c_int) {}
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = wake as *const () as usize;
        for sig in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT] {
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
    let mut buf = [0u8; 4096];
    let mut stdin = std::io::stdin().lock();
    while matches!(stdin.read(&mut buf), Ok(n) if n > 0) {}
    #[cfg(unix)]
    unsafe {
        // The session that held it is gone, and with it the terminal: printing must not fail.
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY);
        if null >= 0 {
            libc::dup2(null, 1);
            libc::dup2(null, 2);
        }
    }
    if running { Ok(()) } else { provision::down(c, name, &[]) }
}

fn list(c: &Config) -> Result<(), String> {
    let reg = load_registry(&c.ark_dir);
    if reg.maps.is_empty() {
        println!("No managed testmaps registered. Create one with: ark testmap up <name> --owner <you>");
    } else {
        println!("{:<14} {:<10} {:<16} {:<12} {:<18} {}", "NAME", "STATE", "OWNER", "MAP", "PORTS(G/Q/R)", "UNIT");
        for e in reg.maps.values() {
            let st = user_unit_state(&e.unit);
            let live = if st == "active" {
                if arkrcon::command_at("127.0.0.1", e.rcon_port, &e.admin_password, "ListPlayers", std::time::Duration::from_millis(800)).is_ok() {
                    "online"
                } else {
                    "starting"
                }
            } else {
                st.as_str()
            };
            let ports = format!("{}/{}/{}", e.game_port, e.query_port, e.rcon_port);
            println!("{:<14} {:<10} {:<16} {:<12} {:<18} {}", e.name, live, e.owner, e.map, ports, e.unit);
        }
    }

    // Also surface any unmanaged legacy `ark-*` user units so no thread blindly collides with them.
    if let Ok(out) = Command::new("systemctl")
        .args(["--user", "list-units", "--all", "ark-*", "--no-legend", "--plain"])
        .stdin(Stdio::null())
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        let legacy: Vec<&str> = text
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with("ark-test-") && !l.starts_with("ark-hold-"))
            .collect();
        if !legacy.is_empty() {
            println!("\nLegacy user units (not managed by testmap):");
            for l in legacy {
                println!("  {l}");
            }
        }
    }
    Ok(())
}

fn status_one(c: &Config, name: &str, opts: &[&str]) -> Result<(), String> {
    let as_json = opts.contains(&"--json");
    let Some(e) = find(&c.ark_dir, name) else {
        return Err(format!("no testmap called '{name}'"));
    };
    let st = user_unit_state(&e.unit);
    let rcon_ok = st == "active"
        && arkrcon::command_at("127.0.0.1", e.rcon_port, &e.admin_password, "ListPlayers", std::time::Duration::from_secs(2)).is_ok();
    let state = if rcon_ok { "online" } else if st == "active" { "starting" } else { st.as_str() };
    if as_json {
        let mut v = serde_json::to_value(&e).unwrap();
        v["state"] = serde_json::json!(state);
        v["rcon_ready"] = serde_json::json!(rcon_ok);
        println!("{}", serde_json::to_string_pretty(&v).unwrap());
    } else {
        println!("testmap:  {} ({state})", e.name);
        println!("owner:    {}", e.owner);
        println!("unit:     {}", e.unit);
        println!("map:      {}{}", e.map, if e.no_dinos { " (-NoDinos)" } else { "" });
        println!("ports:    game={} raw={} query={} rcon={}", e.game_port, e.game_port + 1, e.query_port, e.rcon_port);
        println!("password: {} (join: game join <host>:{} --password {})", e.server_password, e.query_port, e.server_password);
        println!("state:    {}", e.state_dir.display());
        println!("livemods: {}", e.livemods_so.display());
        println!("arkfix:   {}", e.arkfix_so.display());
        if let Ok(s) = std::fs::read_to_string(e.dir.join("stopped.txt")) {
            println!("stopped:  {}", s.trim());
        }
        println!("log:      {}/ShooterGame/Saved/Logs/{}", c.server_dir().display(), e.log_file);
    }
    Ok(())
}
