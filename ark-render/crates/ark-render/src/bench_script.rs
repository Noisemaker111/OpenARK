//! The benchmark script format, one step per line (`#` starts a comment):
//!
//! ```text
//! wait-world             until a map is loaded and ticking (client and server)
//! wait-menu              until back on MainMenu, not loading (client)
//! open-browser           open the in-game server list via UUI_MainMenu (client)
//! find-server <needle>   wait until a server whose name contains needle is listed (client)
//! scroll-list 200        keep scrolling the open server list to its end, as a player
//!                        dragging the scrollbar, until 200 rows are on it (client)
//! wait-controller        until the local player controller exists (client)
//! wait-pawn              until it controls a pawn, i.e. the player is in the world (client)
//! spawn                  like wait-pawn, but with no character yet (a fresh save stops
//!                        at character creation) presses the creation screen's Spawn:
//!                        a default character in the first spawn region (client)
//! join 127.0.0.1:7777?Password=x   connect to a server from the main menu, as typing
//!                        `open <address>` in the console does, and wait until in its game
//!                        (again every 30 s until then); later steps use that game's player
//! wait 10                seconds of real time
//! wait-event livemods_mounted livemods_failed
//!                        until the DLL reports the first event kind; any later kind
//!                        reported first fails the script (what a step waits on, not a clock)
//! cmd cheat SetTimeOfDay 12:00   a console command: typed by the local player on the
//!                        client, sent over the server's own RCON on the dedicated server
//! look -10 90            camera pitch and yaw in degrees (client)
//! where                  log the player's position and view, to copy into a script (client)
//! ping                   trigger a middle-mouse ping once the server channel is ready (client)
//! use-slot 0             use hotbar slot 0..9, as pressing 1..0 does: equips a weapon (client)
//! equip Bow              use the first inventory item whose name holds `Bow`, as double-clicking
//!                        it does, until the weapon in hand is named for it too (`item:weapon`
//!                        matches item and spawned weapon separately); `equip Fists` puts away
//!                        whatever is in hand (client)
//! attach-ammo ArrowTranq WeaponCrossbow
//!                        drag the first inventory item matching `ArrowTranq` onto `WeaponCrossbow`
//!                        via `ServerRequestInventoryUseItemWithItem` (client)
//! attack 20 60 [1.0] [Trike]
//!                        20 times: stand 60 cm from the nearest wild creature's capsule (named
//!                        with `Trike`, if given), face it, fire once (a melee swing or a shot;
//!                        fire held 1.0 s, default 0.15, so a bow is drawn), then read its health as the
//!                        server replicated it; logs how many attacks the server applied (client)
//! open Spoiler 60         face the nearest storage structure named like `Spoiler` and tap E,
//!                        as a player does, until its inventory opens with a remote side;
//!                        fails after 60 s (default 30) (client)
//! drop-all               drop all items from the player's inventory so weight never accumulates (client)
//! reload                 press Reload on the local pawn (`AShooterCharacter::OnReload`) (client)
//! weapon-state           log the held weapon's clip, reserve ammo, state and reload flags (client)
//! shoot-reload 50 400 0.08 0.05 [Trike] [kite]
//!                        50 rapid shoot+reload cycles against the nearest wild creature at 400 cm
//!                        (hold fire 0.08 s, press reload 0.05 s after release, or <0 for auto-reload;
//!                        optional `kite` sprints briefly and stops before each shot, as players do
//!                        while taming), measuring stuck episodes (>=1 s clip=0, reload refused) (client)
//! fight 60 110 [0.15] [Raptor] [head] [from=2000]
//!                        a real fight for 60 s: face the nearest wild creature (named with
//!                        `Raptor`, if given; its head with `head`) every frame and fire whenever
//!                        it is within 110 cm of the player's centre as the client sees it (and
//!                        at least 2000 cm with `from=`, stepping back when it comes closer);
//!                        each arrow the client saw strike it is logged with the body part and
//!                        distance and whether the server applied it (client)
//! phone                  press the up arrow as a player does: the GTA phone opens, calls the
//!                        tribe's tracker, and the step ends when its tame list shows; fails when
//!                        it cannot open or the server never answers (client)
//! phone-close            press Esc on the open phone, until it is gone (client)
//! wheel-open [ammo]      hold the ping key (middle mouse) past the hold time, as a player does,
//!                        until the COMMANDS wheel (the aimed tame's own wheel when the crosshair is
//!                        on your tame) is fully open; `ammo` holds R instead: the ammo wheel of the
//!                        weapon in hand, its loaded type marked EQUIPPED (needs a second ammo type
//!                        in the inventory). The key stays held until `wheel-close` (client)
//! wheel-close            let go of the held key, until no wheel is open (client)
//! ui-dump wheel          write what OpenARK's UI drew on the next whole HUD frame (every panel's
//!                        DrawList, text lines, viewport, phone/wheel summary; ark_ui::dump) to
//!                        `ark-bench-ui/wheel.json` beside the game, `ui/wheel.json` in a
//!                        `vps client` run; `openark mod ui --dump <file>` renders it (client)
//! viewers 20             keep the world awake around 20 fake players, spread over the
//!                        places wild creatures are, every tick (0 stops them)
//! measure base-500 60    record 60 s under this name; same as `begin`, `wait`, `end`
//! begin save             start recording; steps until `end` run inside it
//! end                    stop recording and append the results
//! serve                  stay alive in the world, publish `ark-bench-status.json`, and
//!                        run mini-scripts written to `ark-bench-req.txt` (warm client)
//! quit                   close the game or server
//! ```
//!
//! Kept free of the rest of the crate so offline checks can parse the shipped scripts.

/// Which wheel `wheel-open` holds a key for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelKey {
    /// The ping key (middle mouse): the COMMANDS wheel, or the aimed tame's.
    Commands,
    /// R: the ammo wheel.
    Ammo,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    WaitWorld,
    WaitMenu,
    OpenBrowser,
    /// Clicks button `name` on the topmost open menu through the agent's own path (`agent::ui::click`, what
    /// `openark game click <name>` runs), retrying until the menu has built it.
    Click(String),
    /// Closes the top dialog or menu through its cancel/close/ok/back button (`agent::ui::close`).
    Close,
    FindServer(String),
    ScrollList(usize),
    WaitController,
    WaitPawn,
    Spawn,
    Join(String),
    Wait(f64),
    /// Until an event of kind `ok` is reported; one of `fail` fails the script.
    WaitEvent { ok: String, fail: Vec<String> },
    Cmd(String),
    Look { pitch: f32, yaw: f32 },
    Where,
    Ping,
    UseSlot(u8),
    Equip(String),
    AttachAmmo { ammo: String, weapon: String },
    DropAll,
    Open { name: String, secs: f64 },
    Attack { count: u32, range_cm: f32, hold_s: f32, target: String },
    Reload,
    WeaponState,
    ShootReload { count: u32, range_cm: f32, hold_s: f32, reload_delay_s: f32, target: String, kite: bool },
    Fight { secs: f64, reach_cm: f32, hold_s: f32, target: String, head: bool, from_cm: f32 },
    Phone,
    PhoneClose,
    WheelOpen(WheelKey),
    WheelClose,
    /// `ui/<name>.json`; the name is letters, digits, `-` and `_`.
    UiDump(String),
    Viewers(u32),
    Begin(String),
    End,
    Serve,
    Quit,
}

impl Step {
    /// Steps that act through a local player, which a dedicated server doesn't have.
    pub fn needs_local_player(&self) -> bool {
        matches!(
            self,
            Step::WaitMenu | Step::OpenBrowser | Step::Click(_) | Step::Close | Step::FindServer(_) | Step::ScrollList(_) | Step::WaitController | Step::WaitPawn | Step::Spawn | Step::Join(_) | Step::Look { .. } | Step::Where | Step::Ping | Step::UseSlot(_) | Step::Equip(_) | Step::AttachAmmo { .. } | Step::DropAll | Step::Open { .. } | Step::Attack { .. } | Step::Reload | Step::WeaponState | Step::ShootReload { .. } | Step::Fight { .. }
                | Step::Phone | Step::PhoneClose | Step::WheelOpen(_) | Step::WheelClose | Step::UiDump(_)
        )
    }
}

pub fn parse(text: &str) -> Result<Vec<Step>, String> {
    let mut steps = vec![];
    let mut open: Option<usize> = None;
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let (word, rest) = line.split_once(char::is_whitespace).map(|(w, r)| (w, r.trim())).unwrap_or((line, ""));
        let err = |what: &str| format!("line {}: {what}: {raw}", i + 1);
        let num = |s: &str| s.parse::<f64>().map_err(|_| err("expected a number"));
        let begin = |name: &str, open: &mut Option<usize>, steps: &mut Vec<Step>| {
            if open.is_some() {
                return Err(err("already recording; `end` first"));
            }
            if name.is_empty() {
                return Err(err("needs a name"));
            }
            *open = Some(i);
            steps.push(Step::Begin(name.to_string()));
            Ok(())
        };
        match word {
            "wait-world" => steps.push(Step::WaitWorld),
            "wait-menu" => steps.push(Step::WaitMenu),
            "open-browser" => steps.push(Step::OpenBrowser),
            "click" if !rest.is_empty() && !rest.contains(char::is_whitespace) => steps.push(Step::Click(rest.to_string())),
            "click" => return Err(err("click takes one button name (`openark game ui` lists them)")),
            "close" if rest.is_empty() => steps.push(Step::Close),
            "close" => return Err(err("close takes no arguments")),
            "find-server" if !rest.is_empty() => steps.push(Step::FindServer(rest.to_string())),
            "scroll-list" => steps.push(Step::ScrollList(rest.parse().map_err(|_| err("scroll-list takes a row count"))?)),
            "wait-controller" => steps.push(Step::WaitController),
            "wait-pawn" => steps.push(Step::WaitPawn),
            "spawn" => steps.push(Step::Spawn),
            "join" if !rest.is_empty() => steps.push(Step::Join(rest.to_string())),
            "wait" => steps.push(Step::Wait(num(rest)?)),
            "wait-event" if !rest.is_empty() => {
                let mut kinds = rest.split_whitespace().map(str::to_string);
                let ok = kinds.next().unwrap_or_default();
                steps.push(Step::WaitEvent { ok, fail: kinds.collect() });
            }
            "cmd" if !rest.is_empty() => steps.push(Step::Cmd(rest.to_string())),
            "look" => {
                let v: Vec<&str> = rest.split_whitespace().collect();
                let [p, y] = v[..] else { return Err(err("look takes pitch and yaw")) };
                steps.push(Step::Look { pitch: num(p)? as f32, yaw: num(y)? as f32 });
            }
            "where" => steps.push(Step::Where),
            "ping" => steps.push(Step::Ping),
            "use-slot" => match rest.parse::<u8>() {
                Ok(i) if i < 10 => steps.push(Step::UseSlot(i)),
                _ => return Err(err("use-slot takes a hotbar slot 0..9")),
            },
            "open" if !rest.is_empty() => {
                let mut it = rest.split_whitespace();
                let name = it.next().unwrap_or_default().to_string();
                let secs = match it.next() {
                    Some(s) => num(s)?,
                    None => 30.0,
                };
                steps.push(Step::Open { name, secs });
            }
            "equip" if !rest.is_empty() => steps.push(Step::Equip(rest.to_string())),
            "attach-ammo" => {
                let v: Vec<&str> = rest.split_whitespace().collect();
                let [ammo, weapon] = v[..] else { return Err(err("attach-ammo takes an ammo name and a weapon name")) };
                steps.push(Step::AttachAmmo { ammo: ammo.to_string(), weapon: weapon.to_string() });
            }
            "attack" => {
                let v: Vec<&str> = rest.split_whitespace().collect();
                let (n, range, hold, target) = match v[..] {
                    [n, range] => (n, range, "0.15", ""),
                    [n, range, hold] => (n, range, hold, ""),
                    [n, range, hold, target] => (n, range, hold, target),
                    _ => return Err(err("attack takes a count, a range in cm, and optionally seconds to hold fire and a target name")),
                };
                let count = n.parse::<u32>().map_err(|_| err("attack count must be a whole number"))?;
                steps.push(Step::Attack { count, range_cm: num(range)? as f32, hold_s: num(hold)? as f32, target: target.to_string() });
            }
            "drop-all" => steps.push(Step::DropAll),
            "reload" => steps.push(Step::Reload),
            "weapon-state" => steps.push(Step::WeaponState),
            "shoot-reload" => {
                let v: Vec<&str> = rest.split_whitespace().collect();
                let (n, range, hold, delay, target, kite) = match v[..] {
                    [n, range] => (n, range, "0.08", "0.05", "", false),
                    [n, range, hold] => (n, range, hold, "0.05", "", false),
                    [n, range, hold, delay] => (n, range, hold, delay, "", false),
                    [n, range, hold, delay, target] if target.eq_ignore_ascii_case("kite") => (n, range, hold, delay, "", true),
                    [n, range, hold, delay, target] => (n, range, hold, delay, target, false),
                    [n, range, hold, delay, target, mode] if mode.eq_ignore_ascii_case("kite") => (n, range, hold, delay, target, true),
                    _ => return Err(err("shoot-reload takes count, range_cm, optional hold_s, reload_delay_s (<0 = auto-reload), target name, and optional 'kite'")),
                };
                let count = n.parse::<u32>().map_err(|_| err("shoot-reload count must be a whole number"))?;
                steps.push(Step::ShootReload {
                    count,
                    range_cm: num(range)? as f32,
                    hold_s: num(hold)? as f32,
                    reload_delay_s: num(delay)? as f32,
                    target: target.to_string(),
                    kite,
                });
            }
            "fight" => {
                let v: Vec<&str> = rest.split_whitespace().collect();
                let [secs, reach, more @ ..] = &v[..] else {
                    return Err(err("fight takes seconds, a reach in cm, then optionally seconds to hold fire, a target name, `head` and `from=<cm>`"));
                };
                let (mut hold_s, mut target, mut head, mut from_cm) = (0.15, String::new(), false, 0.0);
                for t in more {
                    if *t == "head" {
                        head = true;
                    } else if let Some(cm) = t.strip_prefix("from=") {
                        from_cm = num(cm)? as f32;
                    } else if let Ok(h) = t.parse::<f64>() {
                        hold_s = h as f32;
                    } else {
                        target = t.to_string();
                    }
                }
                steps.push(Step::Fight { secs: num(secs)?, reach_cm: num(reach)? as f32, hold_s, target, head, from_cm });
            }
            "phone" | "phone-close" | "wheel-close" if !rest.is_empty() => return Err(err(&format!("{word} takes no arguments"))),
            "phone" => steps.push(Step::Phone),
            "phone-close" => steps.push(Step::PhoneClose),
            "wheel-open" => steps.push(Step::WheelOpen(match rest {
                "" | "commands" => WheelKey::Commands,
                "ammo" => WheelKey::Ammo,
                _ => return Err(err("wheel-open takes nothing (hold the ping key: the COMMANDS wheel) or `ammo` (hold R: the ammo wheel)")),
            })),
            "wheel-close" => steps.push(Step::WheelClose),
            "ui-dump" if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => steps.push(Step::UiDump(rest.to_string())),
            "ui-dump" => return Err(err("ui-dump takes a name of letters, digits, `-` and `_` (it writes ui/<name>.json)")),
            "viewers" => steps.push(Step::Viewers(rest.parse().map_err(|_| err("viewers takes a count"))?)),
            "measure" => {
                let (name, secs) = rest.rsplit_once(char::is_whitespace).ok_or_else(|| err("measure takes a name and seconds"))?;
                let secs = num(secs.trim())?;
                begin(name.trim(), &mut open, &mut steps)?;
                steps.push(Step::Wait(secs));
                steps.push(Step::End);
                open = None;
            }
            "begin" => begin(rest, &mut open, &mut steps)?,
            "end" => {
                if open.take().is_none() {
                    return Err(err("`end` without `begin`"));
                }
                steps.push(Step::End);
            }
            "serve" => steps.push(Step::Serve),
            "quit" => steps.push(Step::Quit),
            _ => return Err(err("unknown step")),
        }
    }
    if let Some(line) = open {
        return Err(format!("line {}: `begin` never ended", line + 1));
    }
    if steps.is_empty() {
        return Err("script has no steps".into());
    }
    Ok(steps)
}

impl Step {
    /// Conservative scripted time estimate in seconds for live ETA reporting in `ark-bench-status.json`.
    pub fn est_secs(&self) -> f64 {
        match *self {
            Step::Wait(s) => s.max(0.0),
            Step::Fight { secs, .. } => secs.max(0.0),
            Step::Attack { count, hold_s, .. } => count as f64 * (hold_s.max(0.0) as f64 + 0.65),
            // The phone's "calling" moment (phone::model::CALL_MS); the wheel's hold time and fade.
            Step::Phone => 1.6,
            Step::WheelOpen(_) => 0.45,
            Step::ShootReload { count, hold_s, reload_delay_s, .. } => {
                count as f64 * (hold_s.max(0.0) as f64 + reload_delay_s.max(0.0) as f64 + 0.55)
            }
            _ => 0.0,
        }
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            Step::WaitWorld => "wait-world",
            Step::WaitMenu => "wait-menu",
            Step::OpenBrowser => "open-browser",
            Step::Click(_) => "click",
            Step::Close => "close",
            Step::FindServer(_) => "find-server",
            Step::ScrollList(_) => "scroll-list",
            Step::WaitController => "wait-controller",
            Step::WaitPawn => "wait-pawn",
            Step::Spawn => "spawn",
            Step::Join(_) => "join",
            Step::Wait(_) => "wait",
            Step::WaitEvent { .. } => "wait-event",
            Step::Cmd(_) => "cmd",
            Step::Look { .. } => "look",
            Step::Where => "where",
            Step::Ping => "ping",
            Step::UseSlot(_) => "use-slot",
            Step::Equip(_) => "equip",
            Step::AttachAmmo { .. } => "attach-ammo",
            Step::DropAll => "drop-all",
            Step::Open { .. } => "open",
            Step::Attack { .. } => "attack",
            Step::Reload => "reload",
            Step::WeaponState => "weapon-state",
            Step::ShootReload { .. } => "shoot-reload",
            Step::Fight { .. } => "fight",
            Step::Phone => "phone",
            Step::PhoneClose => "phone-close",
            Step::WheelOpen(_) => "wheel-open",
            Step::WheelClose => "wheel-close",
            Step::UiDump(_) => "ui-dump",
            Step::Viewers(_) => "viewers",
            Step::Begin(_) => "begin",
            Step::End => "end",
            Step::Serve => "serve",
            Step::Quit => "quit",
        }
    }
}

/// Remaining scripted seconds from `cur` until `Step::Serve` (or end of script),
/// subtracting `cur_elapsed_s` already spent in `steps[cur]`.
pub fn remaining_est_secs(steps: &[Step], cur: usize, cur_elapsed_s: f64) -> f64 {
    if cur >= steps.len() {
        return 0.0;
    }
    let end = steps[cur..].iter().position(|s| matches!(s, Step::Serve)).map_or(steps.len(), |i| cur + i);
    if cur >= end {
        return 0.0;
    }
    let first = (steps[cur].est_secs() - cur_elapsed_s.max(0.0)).max(0.0);
    let rest: f64 = steps[cur + 1..end].iter().map(Step::est_secs).sum();
    first + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_eta_includes_hidden_waits_and_stops_at_serve() {
        let mut steps = parse("wait 12\nfight 20 900 0.6 Raptor\nwait 3\nfight 25 2200 0.6 Para_\n").unwrap();
        steps.push(Step::Serve);
        assert!((remaining_est_secs(&steps, 0, 0.0) - 60.0).abs() < 1e-6);
        assert!((remaining_est_secs(&steps, 0, 5.0) - 55.0).abs() < 1e-6);
        assert!((remaining_est_secs(&steps, 1, 10.0) - 38.0).abs() < 1e-6);
        assert!((remaining_est_secs(&steps, 4, 0.0) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn open_takes_a_name_and_optional_seconds() {
        assert_eq!(parse("open Spoiler 45").unwrap(), vec![Step::Open { name: "Spoiler".into(), secs: 45.0 }]);
        assert_eq!(parse("open StorageBox").unwrap(), vec![Step::Open { name: "StorageBox".into(), secs: 30.0 }]);
        assert!(parse("open").is_err());
        assert!(parse(include_str!("../../../tools/bench/live-mod-open.txt")).is_ok());
    }

    #[test]
    fn menu_clicks_parse_and_need_a_local_player() {
        let steps = parse("wait-menu\nclick servers\nclose\n").unwrap();
        assert_eq!(steps, vec![Step::WaitMenu, Step::Click("servers".into()), Step::Close]);
        assert!(steps.iter().all(Step::needs_local_player), "a dedicated server has no menus");
        assert_eq!(steps.iter().map(Step::short_label).collect::<Vec<_>>(), ["wait-menu", "click", "close"]);
        for bad in ["click", "click two words", "close now"] {
            assert!(parse(bad).is_err(), "{bad} should not parse");
        }
    }

    #[test]
    fn ui_proof_verbs_parse_and_need_a_local_player() {
        let steps = parse("phone\nui-dump phone\nphone-close\nwheel-open\nwheel-open commands\nwheel-open ammo\nui-dump wheel_ammo-2\nwheel-close\n").unwrap();
        assert_eq!(
            steps,
            vec![
                Step::Phone,
                Step::UiDump("phone".into()),
                Step::PhoneClose,
                Step::WheelOpen(WheelKey::Commands),
                Step::WheelOpen(WheelKey::Commands),
                Step::WheelOpen(WheelKey::Ammo),
                Step::UiDump("wheel_ammo-2".into()),
                Step::WheelClose,
            ]
        );
        assert!(steps.iter().all(Step::needs_local_player), "a dedicated server has no HUD, phone or wheel");
        let labels: Vec<&str> = steps.iter().map(Step::short_label).collect();
        assert_eq!(labels, ["phone", "ui-dump", "phone-close", "wheel-open", "wheel-open", "wheel-open", "ui-dump", "wheel-close"]);
        for bad in ["ui-dump", "ui-dump ../wheel", "ui-dump a b", "ui-dump w.json", "wheel-open tame", "phone now", "wheel-close 3"] {
            assert!(parse(bad).is_err(), "{bad} should not parse");
        }
        assert!(parse(include_str!("../../../tools/bench/ui-proof.txt")).is_ok());
    }
}
