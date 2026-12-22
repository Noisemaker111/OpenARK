//! HTTP front end of the command table.
//! - `GET  /api/v1`          the table: names, paths, MCP names, arg specs, input schemas.
//! - `POST /api/v1/<words>`  run one command; the body is its JSON arguments (may be empty).
//!   `Accept: text/plain` answers with the same text `ark <words>` prints.
//!
//! Auth: `Authorization: Bearer <token>` (`/srv/ark/.token`, `~/.openark/secrets/ark-panel-token`
//! on the PC) acts as the owner; `X-Ark-Actor` names the caller in the activity log. A website
//! session works too (with `X-Ark-Panel`), limited to the commands its role may run.
use super::{ApiError, CmdResult, Ctx, Entry, Exec, find, render_argv, table_json};
use crate::auth::{Role, Session, session_token};
use crate::state::{Shared, err};
use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::Duration;

/// Longest a process command (stage, promote, release...) may run for one HTTP call.
const PROCESS_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub async fn list(State(app): State<Shared>, h: HeaderMap) -> Response {
    match app.signed_in(&h, false) {
        Ok(_) => Json(table_json()).into_response(),
        Err(r) => r,
    }
}

pub async fn call(State(app): State<Shared>, h: HeaderMap, UrlPath(path): UrlPath<String>, body: axum::body::Bytes) -> Response {
    let name = path.trim_matches('/').replace('/', " ");
    let Some(e) = find(&name) else {
        return err(StatusCode::NOT_FOUND, format!("no command `{name}`; GET /api/v1 lists them"));
    };
    let args: Value = if body.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(x) => return err(StatusCode::BAD_REQUEST, format!("the body must be the JSON arguments ({x})")),
        }
    };
    let r = run_checked(&app, &h, e, args, true).await;
    respond(&h, e, r)
}

/// Checks the caller's session and role, then runs the entry. Every website adapter and
/// `POST /api/v1/...` comes through here.
pub async fn run_checked(app: &Shared, h: &HeaderMap, e: &'static Entry, args: Value, changing: bool) -> Result<Value, Response> {
    let who = app.session(h, changing)?;
    run(app, who, session_token(h), e, args).await.map_err(|x| err(x.status, x.message))
}

pub async fn run(app: &Shared, who: Session, token: String, e: &'static Entry, args: Value) -> CmdResult {
    if !e.allowed(&who, &app.cfg()) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, format!("you need to be {} to do that (`{}`)", e.least_role().name(), e.name)));
    }
    match e.exec {
        Exec::Panel(f) => {
            let owner = who.role == Role::Owner;
            let kept = crate::people::kept_friend(&app.cfg(), &who);
            let mut out = f(Ctx { app: app.clone(), who, token }, args).await?;
            if !owner {
                let c = app.cfg();
                if kept {
                    crate::people::hide_admin_password(&mut out, &c);
                } else {
                    crate::people::hide_passwords(&mut out, &c);
                }
            }
            Ok(out)
        }
        Exec::Shell { remote: false, .. } => Err(ApiError::bad(format!("`ark {}` needs a terminal; run it on the box", e.name))),
        Exec::Shell { .. } => {
            let argv = render_argv(e.args, &args)?;
            app.audit(&who, &format!("ark {} {}", e.name, argv.join(" ")).trim_end().to_string());
            run_process(e, &argv).await
        }
    }
}

/// Runs `ark <words> <argv>` (this binary) and returns what it printed.
async fn run_process(e: &Entry, argv: &[String]) -> CmdResult {
    let exe = std::env::current_exe().map_err(|x| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, x.to_string()))?;
    let child = tokio::process::Command::new(exe)
        .args(e.name.split(' '))
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output();
    let out = match tokio::time::timeout(PROCESS_TIMEOUT, child).await {
        Err(_) => return Err(ApiError::new(StatusCode::GATEWAY_TIMEOUT, format!("`ark {}` ran past {} min and was stopped", e.name, PROCESS_TIMEOUT.as_secs() / 60))),
        Ok(Err(x)) => return Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("could not start ark: {x}"))),
        Ok(Ok(o)) => o,
    };
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let code = out.status.code().unwrap_or(-1);
    if out.status.success() {
        Ok(json!({ "ok": true, "code": code, "output": text }))
    } else {
        Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, format!("{}\n(`ark {}` exited with {code})", text.trim_end(), e.name)))
    }
}

pub fn wants_text(h: &HeaderMap) -> bool {
    h.get(header::ACCEPT).and_then(|v| v.to_str().ok()).is_some_and(|a| a.starts_with("text/plain"))
}

pub fn respond(h: &HeaderMap, e: &Entry, r: Result<Value, Response>) -> Response {
    match r {
        Ok(v) if wants_text(h) => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], (e.text)(&v)).into_response(),
        Ok(v) => Json(v).into_response(),
        Err(r) => r,
    }
}
