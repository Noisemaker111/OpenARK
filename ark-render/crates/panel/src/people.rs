//! Who may manage the servers, and what each of them may do. One list in `private.json`
//! (`people`), read on every request, so removing someone takes effect on their next click.
//! Who may *join the game* is a different list (the ARK whitelist).

use crate::api::{ApiError, CmdResult, Ctx};
use crate::config::Config;
use crate::util;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The ARK cluster's server id. Other games are identified by their engine's id.
pub const ARK: &str = "ark";

/// An invite link works once, for this long.
pub const INVITE_SECS: u64 = 7 * 86400;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub enum Role {
    /// See everything, kick and message players.
    Helper,
    /// Also settings, restarts, mods and players. Sessions saved before people had roles
    /// called this "Friend".
    #[serde(alias = "Friend")]
    Manager,
    /// Also delete, restore a backup over a live world, and change who has access.
    Owner,
}

/// What an action needs. A role has every permission up to its own.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Perm {
    View,
    Moderate,
    Manage,
    Own,
}

impl Role {
    pub fn allows(self, p: Perm) -> bool {
        match p {
            Perm::View | Perm::Moderate => true,
            Perm::Manage => self >= Role::Manager,
            Perm::Own => self == Role::Owner,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Role::Helper => "Helper",
            Role::Manager => "Manager",
            Role::Owner => "Owner",
        }
    }
    pub fn parse(s: &str) -> Option<Role> {
        [Role::Helper, Role::Manager, Role::Owner].into_iter().find(|r| r.name().eq_ignore_ascii_case(s.trim()))
    }
}

/// A role on one server, or on all of them (`server: None`, including ones added later).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    pub role: Role,
}

/// The unused invite link of a person. Only its hash is kept.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Invite {
    pub hash: String,
    pub expires: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Person {
    pub id: String,
    pub name: String,
    /// The Google account that signs in as this person; empty until an invite binds one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub grants: Vec<Grant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite: Option<Invite>,
    #[serde(default)]
    pub added_by: String,
    #[serde(default)]
    pub added_at: u64,
}

/// The strongest role these grants give on `server`.
pub fn role_on(grants: &[Grant], server: &str) -> Option<Role> {
    grants.iter().filter(|g| g.server.as_deref().is_none_or(|s| s == server)).map(|g| g.role).max()
}

/// An owner of every server: the only kind of person who may change who has access.
pub fn owns_everything(grants: &[Grant]) -> bool {
    grants.iter().any(|g| g.server.is_none() && g.role == Role::Owner)
}

impl Person {
    /// Their strongest role anywhere, for the invite page and sign-in records.
    pub fn role(&self) -> Role {
        self.grants.iter().map(|g| g.role).max().unwrap_or(Role::Helper)
    }

    pub fn by_email<'a>(c: &'a Config, email: &str) -> Option<&'a Person> {
        c.people.iter().find(|p| p.email.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(email)))
    }
}

/// The people an older config's two email lists mean: owners own everything, and friends
/// keep what they could already do, which is a Manager's work.
pub fn from_email_lists(owners: &[String], friends: &[String]) -> Vec<Person> {
    let mut out: Vec<Person> = Vec::new();
    for (list, role) in [(owners, Role::Owner), (friends, Role::Manager)] {
        for email in list {
            let email = email.trim().to_ascii_lowercase();
            if email.is_empty() || out.iter().any(|p| p.email.as_deref() == Some(&email)) {
                continue;
            }
            out.push(Person {
                id: token_hash(&email)[..16].to_string(),
                name: email.split('@').next().unwrap_or(&email).to_string(),
                email: Some(email),
                grants: vec![Grant { server: None, role }],
                invite: None,
                added_by: String::new(),
                added_at: 0,
            });
        }
    }
    out
}

/// Keeps the two email lists an older panel reads in step with `people`, never giving an
/// older panel more than a person has here: only all-server Owners and Managers appear.
pub fn sync_email_lists(c: &mut Config) {
    let emails = |role: Role| -> Vec<String> {
        c.people.iter().filter(|p| p.grants.iter().any(|g| g.server.is_none() && g.role == role)).filter_map(|p| p.email.clone()).collect()
    };
    let (owners, friends) = (emails(Role::Owner), emails(Role::Manager));
    c.owner_emails = owners;
    c.friend_emails = friends;
}

/// The admin password can destroy a world and the join password decides who gets in, and
/// server logs print both. Anyone who isn't an Owner gets them blanked wherever they appear.
pub fn hide_passwords(v: &mut Value, c: &Config) {
    hide(v, [&c.game.admin_password, &c.game.server_password]);
}

/// The admin password alone, for someone who may see the join password.
pub fn hide_admin_password(v: &mut Value, c: &Config) {
    hide(v, [&c.game.admin_password]);
}

fn hide<const N: usize>(v: &mut Value, secrets: [&String; N]) {
    for secret in secrets {
        if secret.len() >= 4 {
            blank(v, secret);
        }
    }
}

fn blank(v: &mut Value, secret: &str) {
    match v {
        Value::String(s) if s.contains(secret) => *s = s.replace(secret, "(hidden)"),
        Value::Array(a) => a.iter_mut().for_each(|x| blank(x, secret)),
        Value::Object(o) => o.values_mut().for_each(|x| blank(x, secret)),
        _ => {}
    }
}

/// While `roles_on` is off: is this someone from the old friend list, who keeps what that gave?
pub fn kept_friend(c: &Config, s: &crate::auth::Session) -> bool {
    !c.roles_on
        && s.email.as_deref().and_then(|e| Person::by_email(c, e)).is_some_and(|p| p.added_at == 0 && p.added_by.is_empty() && p.role() == Role::Manager)
}

fn clean_name(raw: &str) -> String {
    raw.trim().chars().filter(|c| !c.is_control()).take(48).collect()
}

fn clean_email(raw: &str) -> Option<String> {
    let e = raw.trim().to_ascii_lowercase();
    let (user, host) = e.split_once('@')?;
    (!user.is_empty() && host.contains('.') && e.len() <= 120 && !e.contains(char::is_whitespace)).then_some(e)
}

fn grants_from(role: &str, servers: Option<&[String]>) -> Result<Vec<Grant>, ApiError> {
    let role = Role::parse(role).ok_or_else(|| ApiError::bad("role is Helper, Manager or Owner"))?;
    match servers {
        None => Ok(vec![Grant { server: None, role }]),
        Some(list) => {
            let grants: Vec<Grant> = list.iter().map(|s| clean_name(s)).filter(|s| !s.is_empty()).map(|s| Grant { server: Some(s), role }).collect();
            if grants.is_empty() {
                return Err(ApiError::bad("pick at least one server, or all of them"));
            }
            Ok(grants)
        }
    }
}

fn new_invite() -> (String, Invite) {
    let token = util::random_token(32);
    let invite = Invite { hash: token_hash(&token), expires: util::now_unix() + INVITE_SECS };
    (token, invite)
}

pub fn token_hash(token: &str) -> String {
    util::hex(&util::sha256(token.as_bytes()))
}

/// The person a still-unused, unexpired invite link belongs to.
pub fn invited<'a>(c: &'a Config, token: &str) -> Option<&'a Person> {
    let hash = token_hash(token);
    c.people.iter().find(|p| p.invite.as_ref().is_some_and(|i| i.hash == hash && util::now_unix() < i.expires))
}

/// Uses up an invite. With a Google account, binds it to the person; an invite made for one
/// address only works for that address, and an account already on the list keeps its own entry.
pub fn accept(c: &mut Config, token: &str, email: Option<&str>) -> Result<Person, &'static str> {
    let id = invited(c, token).ok_or("This invite link was already used or has run out. Ask for a new one.")?.id.clone();
    if let Some(email) = email {
        if Person::by_email(c, email).is_some_and(|p| p.id != id) {
            return Err("That Google account already has its own access here.");
        }
    }
    let p = c.people.iter_mut().find(|p| p.id == id).ok_or("This invite is gone.")?;
    if let Some(email) = email {
        if p.email.as_deref().is_some_and(|e| !e.eq_ignore_ascii_case(email)) {
            return Err("This invite was made for a different Google account.");
        }
        p.email = Some(email.to_ascii_lowercase());
    }
    p.invite = None;
    Ok(p.clone())
}

/// Refuses a change that would leave nobody able to manage access.
fn keeps_an_owner(people: &[Person]) -> Result<(), ApiError> {
    if people.iter().any(|p| owns_everything(&p.grants) && (p.email.is_some() || p.invite.is_some())) {
        Ok(())
    } else {
        Err(ApiError::bad("someone has to stay Owner of every server"))
    }
}

/// Runs a change to the list, then writes who did what to the activity log.
fn change(ctx: &Ctx, f: impl FnOnce(&mut Config) -> Result<(Value, String), ApiError>) -> CmdResult {
    may_change(ctx)?;
    let (out, did) = ctx.app.edit_access(f)?;
    ctx.audit(&did);
    Ok(out)
}

/// The list as the People page shows it. Only someone who may change it sees addresses.
pub fn list(ctx: &Ctx) -> Value {
    let c = ctx.cfg();
    let full = owns_everything(&ctx.who.grants);
    let people: Vec<Value> = c
        .people
        .iter()
        .map(|p| {
            let mut v = json!({ "id": p.id, "name": p.name, "grants": p.grants, "you": ctx.who.person.as_deref() == Some(p.id.as_str()) });
            if full {
                v["email"] = json!(p.email);
                v["invite_pending"] = json!(p.invite.as_ref().is_some_and(|i| util::now_unix() < i.expires));
                v["added_by"] = json!(p.added_by);
            }
            v
        })
        .collect();
    json!({ "people": people, "can_change": full })
}

fn may_change(ctx: &Ctx) -> Result<(), ApiError> {
    if owns_everything(&ctx.who.grants) {
        Ok(())
    } else {
        Err(ApiError::new(axum::http::StatusCode::FORBIDDEN, "only an Owner of every server can change who has access"))
    }
}

/// Adds a person by name, email or both, and returns their one-use invite path.
pub fn add(ctx: &Ctx, who: &str, email: Option<&str>, role: &str, servers: Option<&[String]>) -> CmdResult {
    let grants = grants_from(role, servers)?;
    let typed = clean_name(who);
    let email = match email.map(str::trim).filter(|e| !e.is_empty()) {
        Some(e) => Some(clean_email(e).ok_or_else(|| ApiError::bad("that email address does not look right"))?),
        None => clean_email(&typed),
    };
    let name = if typed.contains('@') { typed.split('@').next().unwrap_or("").to_string() } else { typed };
    if name.is_empty() {
        return Err(ApiError::bad("type a name or an email"));
    }
    // A forwarded link must not be able to make a stranger an Owner.
    if email.is_none() && grants.iter().any(|g| g.role == Role::Owner) {
        return Err(ApiError::bad("an Owner needs an email address, so only that person can use the link"));
    }
    change(ctx, |c| {
        if email.as_deref().is_some_and(|e| Person::by_email(c, e).is_some()) || c.people.iter().any(|p| p.name.eq_ignore_ascii_case(&name)) {
            return Err(ApiError::bad(format!("{name} is already on the list; change their role instead")));
        }
        let (token, invite) = new_invite();
        let person = Person { id: util::random_token(12), name, email, grants, invite: Some(invite), added_by: ctx.who.name.clone(), added_at: util::now_unix() };
        let out = json!({ "ok": true, "id": person.id, "name": person.name, "invite": format!("/invite/{token}") });
        let did = format!("added {} as {}", person.name, describe(&person.grants));
        c.people.push(person);
        Ok((out, did))
    })
}

fn describe(grants: &[Grant]) -> String {
    grants.iter().map(|g| format!("{} of {}", g.role.name(), g.server.as_deref().unwrap_or("every server"))).collect::<Vec<_>>().join(", ")
}

fn find(c: &Config, id: &str) -> Result<usize, ApiError> {
    c.people.iter().position(|p| p.id == id).ok_or_else(|| ApiError::new(axum::http::StatusCode::NOT_FOUND, "no such person"))
}

/// Changes what a person may do.
pub fn set(ctx: &Ctx, id: &str, role: &str, servers: Option<&[String]>) -> CmdResult {
    let grants = grants_from(role, servers)?;
    change(ctx, |c| {
        let i = find(c, id)?;
        if c.people[i].email.is_none() && grants.iter().any(|g| g.role == Role::Owner) {
            return Err(ApiError::bad("an Owner needs an email address"));
        }
        c.people[i].grants = grants;
        keeps_an_owner(&c.people)?;
        Ok((json!({ "ok": true }), format!("made {} {}", c.people[i].name, describe(&c.people[i].grants))))
    })
}

/// Takes a person off the list and ends their sessions now.
pub fn remove(ctx: &Ctx, id: &str) -> CmdResult {
    let mut gone = None;
    let out = change(ctx, |c| {
        let i = find(c, id)?;
        let p = c.people.remove(i);
        keeps_an_owner(&c.people)?;
        let did = format!("removed {}", p.name);
        gone = Some(p);
        Ok((json!({ "ok": true }), did))
    })?;
    if let Some(gone) = gone {
        ctx.app.edit_sessions(|m| {
            m.retain(|_, s| s.person.as_deref() != Some(gone.id.as_str()) && !(s.email.is_some() && s.email == gone.email));
        });
    }
    Ok(out)
}

/// A fresh invite link (the old one stops working).
pub fn relink(ctx: &Ctx, id: &str) -> CmdResult {
    change(ctx, |c| {
        let i = find(c, id)?;
        let (token, invite) = new_invite();
        c.people[i].invite = Some(invite);
        Ok((json!({ "ok": true, "invite": format!("/invite/{token}") }), format!("made a new invite link for {}", c.people[i].name)))
    })
}
