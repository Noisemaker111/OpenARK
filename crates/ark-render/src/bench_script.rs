//! The benchmark script format, one step per line (`#` starts a comment):
//!
//! ```text
//! wait-controller        until the local player controller exists
//! wait-pawn              until it controls a pawn (the player is in the world)
//! wait 10                seconds of real time
//! cmd cheat SetTimeOfDay 12:00   a console command, as if typed
//! look -10 90            camera pitch and yaw in degrees
//! where                  log the player's position and view, to copy into a script
//! measure base-500 60    record frame stats for 60 s under this name
//! quit                   close the game
//! ```
//!
//! Kept free of the rest of the crate so offline checks can parse the shipped scripts.

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    WaitController,
    WaitPawn,
    Wait(f64),
    Cmd(String),
    Look { pitch: f32, yaw: f32 },
    Where,
    Measure { name: String, seconds: f64 },
    Quit,
}

pub fn parse(text: &str) -> Result<Vec<Step>, String> {
    let mut steps = vec![];
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let (word, rest) = line.split_once(char::is_whitespace).map(|(w, r)| (w, r.trim())).unwrap_or((line, ""));
        let err = |what: &str| format!("line {}: {what}: {raw}", i + 1);
        let num = |s: &str| s.parse::<f64>().map_err(|_| err("expected a number"));
        steps.push(match word {
            "wait-controller" => Step::WaitController,
            "wait-pawn" => Step::WaitPawn,
            "wait" => Step::Wait(num(rest)?),
            "cmd" if !rest.is_empty() => Step::Cmd(rest.to_string()),
            "look" => {
                let v: Vec<&str> = rest.split_whitespace().collect();
                let [p, y] = v[..] else { return Err(err("look takes pitch and yaw")) };
                Step::Look { pitch: num(p)? as f32, yaw: num(y)? as f32 }
            }
            "measure" => {
                let (name, secs) = rest.rsplit_once(char::is_whitespace).ok_or_else(|| err("measure takes a name and seconds"))?;
                Step::Measure { name: name.trim().to_string(), seconds: num(secs.trim())? }
            }
            "where" => Step::Where,
            "quit" => Step::Quit,
            _ => return Err(err("unknown step")),
        });
    }
    if steps.is_empty() {
        return Err("script has no steps".into());
    }
    Ok(steps)
}
