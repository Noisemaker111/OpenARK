//! `OpenARK.exe diagnostics on|off|status|send-now` (also MCP tools `diagnostics_*`).

use super::queue::{DiagState, MAX_SENDS_PER_DAY};
use crate::api::{Arg, Command, Ctx};
use ark_contracts::diag_report::{DiagReport, INGEST_URL};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::SystemTime;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct NoArgs {}

#[derive(Serialize)]
pub struct StatusOut {
    pub enabled: bool,
    pub install_id: Option<String>,
    pub endpoint: String,
    pub queued_reports: usize,
    pub queued_events: usize,
    pub sent_last_day: usize,
    pub daily_limit: usize,
    pub sent_total: u64,
    /// Seconds until the rate limit allows the next send.
    pub next_send_in_secs: u64,
    pub last_attempt_secs_ago: Option<u64>,
    pub last_error: Option<String>,
    pub line: String,
}

fn status_of(st: &DiagState, now: u64) -> StatusOut {
    let line = if st.enabled {
        format!(
            "Diagnostics are on: app steps, crashes, freezes, join stages, mods, hitches and stream stats go to the OpenARK servers (scrubbed). {} report(s) waiting.",
            st.queue.len()
        )
    } else {
        "Diagnostics are off. Nothing is collected or sent. Turn on with `OpenARK.exe diagnostics on`.".into()
    };
    StatusOut {
        enabled: st.enabled,
        install_id: (!st.install_id.is_empty()).then(|| st.install_id.clone()),
        endpoint: INGEST_URL.into(),
        queued_reports: st.queue.len(),
        queued_events: st.queued_events(),
        sent_last_day: st.sends_last_day(now),
        daily_limit: MAX_SENDS_PER_DAY,
        sent_total: st.sent_total,
        next_send_in_secs: st.wait_secs(now),
        last_attempt_secs_ago: (st.last_attempt != 0).then(|| now.saturating_sub(st.last_attempt)),
        last_error: st.last_error.clone(),
        line,
    }
}

fn text_line(v: &Value) -> String {
    let mut out = vec![v["line"].as_str().unwrap_or_default().to_string()];
    for k in ["queued_reports", "sent_last_day", "next_send_in_secs", "last_error", "sent", "endpoint"] {
        match &v[k] {
            Value::Null => {}
            Value::String(s) => out.push(format!("  {k}: {s}")),
            other => out.push(format!("  {k}: {other}")),
        }
    }
    out.join("\n")
}

pub struct DiagStatus;
impl Command for DiagStatus {
    type Args = NoArgs;
    type Output = StatusOut;
    const NAME: &'static str = "diagnostics status";
    const SUMMARY: &'static str = "Whether OpenARK sends diagnostics, what is queued and when it may send next";
    const ARGS: &'static [Arg] = &[];
    fn run(_: &Ctx, _: NoArgs) -> Result<StatusOut, String> {
        Ok(status_of(&super::load(), super::now_unix()))
    }
    fn text(v: &Value) -> String {
        text_line(v)
    }
}

pub struct DiagOn;
impl Command for DiagOn {
    type Args = NoArgs;
    type Output = StatusOut;
    const NAME: &'static str = "diagnostics on";
    const SUMMARY: &'static str = "Send diagnostics (crashes, join failures, hitches, stream stats; scrubbed of names, ids, IPs, passwords)";
    const ARGS: &'static [Arg] = &[];
    fn run(ctx: &Ctx, _: NoArgs) -> Result<StatusOut, String> {
        let mut st = super::load();
        let now = super::now_unix();
        let was_on = st.enabled;
        let insts = super::installs(&ctx.cfg, ctx.game);
        super::turn_on(&mut st, &insts, now);
        if !was_on {
            let scrubber = super::local_scrubber(&ctx.cfg);
            st.enqueue(super::switch_on_report(&st, now, &scrubber));
            let _ = super::send_queued(&mut st, now);
        }
        super::save(&st)?;
        super::wake_background();
        Ok(status_of(&st, now))
    }
    fn text(v: &Value) -> String {
        text_line(v)
    }
}

pub struct DiagOff;
impl Command for DiagOff {
    type Args = NoArgs;
    type Output = StatusOut;
    const NAME: &'static str = "diagnostics off";
    const SUMMARY: &'static str = "Stop sending diagnostics and delete anything still queued";
    const ARGS: &'static [Arg] = &[];
    fn run(_: &Ctx, _: NoArgs) -> Result<StatusOut, String> {
        let mut st = super::load();
        st.turn_off();
        super::save(&st)?;
        Ok(status_of(&st, super::now_unix()))
    }
    fn text(v: &Value) -> String {
        text_line(v)
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SendArgs {
    pub dry_run: bool,
}

#[derive(Serialize)]
pub struct SendOut {
    pub sent: usize,
    pub line: String,
    pub queued_reports: usize,
    pub next_send_in_secs: u64,
    pub last_error: Option<String>,
    /// `--dry-run`: exactly what would be sent (queue + what is new), nothing sent or saved.
    pub preview: Option<Vec<DiagReport>>,
}

pub struct DiagSendNow;
impl Command for DiagSendNow {
    type Args = SendArgs;
    type Output = SendOut;
    const NAME: &'static str = "diagnostics send-now";
    const SUMMARY: &'static str = "Collect and send diagnostics now, within the rate limit (--dry-run shows the reports instead)";
    const ARGS: &'static [Arg] = &[Arg::flag("dry-run", "Print the scrubbed reports that would be sent; send nothing")];
    fn run(ctx: &Ctx, a: SendArgs) -> Result<SendOut, String> {
        let mut st = super::load();
        if !st.enabled {
            return Err("Diagnostics are off. Run `OpenARK.exe diagnostics on` first.".into());
        }
        let insts = super::installs(&ctx.cfg, ctx.game);
        let scrubber = super::local_scrubber(&ctx.cfg);
        let now_sys = SystemTime::now();
        let now = super::collect::unix(now_sys);
        let mut built = super::collect_into(&mut st, &insts, &scrubber, now_sys, !a.dry_run);
        if let Some(log_path) = crate::app_crash::log_path() {
            if let Some(r) = super::collect_app_log(&mut st, &log_path, &scrubber, now, !a.dry_run) {
                built.push(r);
            }
        }
        for r in built {
            st.enqueue(r);
        }
        if a.dry_run {
            let n = st.queue.len();
            return Ok(SendOut {
                sent: 0,
                line: format!("Dry run: {n} report(s) would be sent. Nothing was sent."),
                queued_reports: n,
                next_send_in_secs: st.wait_secs(now),
                last_error: None,
                preview: Some(st.queue),
            });
        }
        let res = super::send_queued(&mut st, now);
        super::save(&st)?;
        let sent = *res.as_ref().unwrap_or(&0);
        let line = match (&res, st.queue.len()) {
            (Err(e), _) => format!("Could not send diagnostics: {e}"),
            (Ok(0), 0) => "Nothing new to send.".to_string(),
            (Ok(0), n) => format!("{n} report(s) waiting; the rate limit allows the next send in {} s.", st.wait_secs(now)),
            (Ok(s), n) => format!("Sent {s} report(s); {n} waiting."),
        };
        Ok(SendOut {
            sent,
            line,
            queued_reports: st.queue.len(),
            next_send_in_secs: st.wait_secs(now),
            last_error: st.last_error.clone(),
            preview: None,
        })
    }
    fn text(v: &Value) -> String {
        match &v["preview"] {
            Value::Null => text_line(v),
            p => format!("{}\n{}", v["line"].as_str().unwrap_or_default(), serde_json::to_string_pretty(p).unwrap_or_default()),
        }
    }
}
