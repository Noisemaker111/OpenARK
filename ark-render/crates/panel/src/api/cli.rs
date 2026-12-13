//! The `ark` command on the server, generated from `COMMANDS`: `ark <words> [args] [--json]`.
//! Panel commands go to the running website over localhost (token in `/srv/ark/.token`), so the
//! website and the command share one set of jobs, backups and activity log. Process commands
//! (gate, testmaps, waits) run right here and work with the website down.
use super::{Entry, Exec, help, match_words, parse_command_args};
use crate::config::Config;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

const READ_TIMEOUT: Duration = Duration::from_secs(60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// `job wait` answers within this, so a read never times out while a job runs.
const JOB_WAIT_S: u64 = 25;

/// A blocking client of the local panel's `/api/v1`.
pub struct Panel {
    token: String,
    listen: String,
}

impl Panel {
    pub fn connect(c: &Config) -> Result<Panel, String> {
        let token = std::fs::read_to_string(c.ark_dir.join(".token")).map_err(|_| "no access token; run ark as the ark user (ssh game-server)".to_string())?;
        Ok(Panel { token: token.trim().to_string(), listen: c.listen.clone() })
    }

    pub fn post(&self, path: &str, body: &Value) -> Result<Value, String> {
        let mut s = TcpStream::connect(&self.listen).map_err(|e| format!("the panel isn't answering on {} ({e}); is ark-panel running?", self.listen))?;
        let _ = s.set_read_timeout(Some(READ_TIMEOUT));
        let _ = s.set_write_timeout(Some(WRITE_TIMEOUT));
        let body = body.to_string();
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.token,
            body.len()
        );
        s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        let mut resp = String::new();
        s.read_to_string(&mut resp).map_err(|e| e.to_string())?;
        parse_response(&resp)
    }

    /// Follows a job to its end, handing each new log line to `line`.
    pub fn follow_job(&self, id: u64, mut line: impl FnMut(&str)) -> Result<Value, String> {
        let mut shown = 0u64;
        loop {
            let j = self.post("/api/v1/job/wait", &json!({ "id": id.to_string(), "since": shown, "timeout_s": JOB_WAIT_S }))?;
            for l in j["log"].as_array().into_iter().flatten() {
                line(l.as_str().unwrap_or(""));
            }
            shown = j["shown"].as_u64().unwrap_or(shown);
            if j["running"] != true {
                return if j["ok"] == true { Ok(j) } else { Err(format!("{} failed", j["name"].as_str().unwrap_or("job"))) };
            }
        }
    }
}

/// Status + JSON body of a raw `Connection: close` HTTP/1.1 response.
pub fn parse_response(resp: &str) -> Result<Value, String> {
    let (head, body) = resp.split_once("\r\n\r\n").unwrap_or((resp, ""));
    let ok = head.split_whitespace().nth(1).is_some_and(|c| c.starts_with('2'));
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if ok { Ok(v) } else { Err(v["error"].as_str().map(String::from).unwrap_or_else(|| head.lines().next().unwrap_or("error").to_string())) }
}

/// Whether `--json` asks for raw output (it is passed through when the command has its own).
fn json_output(e: &Entry, rest: &[&str]) -> bool {
    rest.contains(&"--json") && !e.args.iter().any(|a| a.name == "json") && !e.args.iter().any(|a| a.kind == super::ArgKind::Rest)
}

fn usage(e: &Entry) -> String {
    let mut s = format!("{}\n  {}\n", e.usage_line(), e.summary);
    for a in e.args {
        s.push_str(&format!("  {:<22} {}\n", a.cli_form(), a.help));
    }
    s.trim_end().to_string()
}

pub fn run(args: &[String], config: &Path) -> Result<(), String> {
    let mut toks: Vec<&str> = args.iter().map(String::as_str).collect();
    if matches!(toks[..], ["help"] | ["--help"] | ["-h"]) {
        println!("{}", help());
        return Ok(());
    }
    if toks.is_empty() {
        toks.push("status");
    }
    let Some((e, n)) = match_words(&toks) else {
        return Err(format!("unknown command: ark {}\n\n{}", toks.join(" "), help()));
    };
    let rest = &toks[n..];
    if rest == ["--help"] && !matches!(e.exec, Exec::Shell { .. }) {
        println!("{}", usage(e));
        return Ok(());
    }
    let c = Config::load(config)?;
    match e.exec {
        Exec::Shell { run, .. } => {
            parse_command_args(e.args, rest).map_err(|x| format!("{x}\n\n{}", usage(e)))?;
            run(&c, rest)
        }
        Exec::Panel(_) => {
            let raw = json_output(e, rest);
            let rest: Vec<&str> = rest.iter().copied().filter(|t| !(raw && *t == "--json")).collect();
            let v = parse_command_args(e.args, &rest).map_err(|x| format!("{x}\n\n{}", usage(e)))?;
            let p = Panel::connect(&c)?;
            let out = p.post(&e.http_path(), &v)?;
            if raw {
                println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
                return Ok(());
            }
            if let Some(id) = out["job"].as_u64().filter(|_| e.job) {
                p.follow_job(id, |l| {
                    println!("  {l}");
                    let _ = std::io::stdout().flush();
                })?;
                return Ok(());
            }
            let text = (e.text)(&out);
            if !text.is_empty() {
                println!("{text}");
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_panel_responses_and_errors() {
        assert_eq!(parse_response("HTTP/1.1 200 OK\r\nX: y\r\n\r\n{\"a\":1}").unwrap(), json!({ "a": 1 }));
        assert_eq!(parse_response("HTTP/1.1 404 Not Found\r\n\r\n{\"error\":\"no map called x\"}").unwrap_err(), "no map called x");
        assert_eq!(parse_response("HTTP/1.1 502 Bad Gateway\r\n\r\n").unwrap_err(), "HTTP/1.1 502 Bad Gateway");
    }
}
