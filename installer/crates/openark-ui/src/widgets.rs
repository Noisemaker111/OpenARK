//! Shared pieces: pictures, the get-in-the-game block, first run,
//! progress, problems, the password box and the settings page.

use std::f32::consts::PI;

use rune::tok::TextStyle;
use rune::{Color, Cursor, El, Image, ScrollSpec, SurfaceFit, col, el, icon, row, spacer, text_input};

use crate::model::{Action, Fix, PlayState, Progress, Removal, Server, UiModel, format_bytes};
use crate::theme::*;

/// A picture that fills its box. Without one (still downloading, offline, a
/// modded map) the box shows the name on a flat ground, never a stand-in image.
pub fn picture(img: Option<&Image>, w: f32, h: f32, fallback: &str) -> El {
    let frame = row().w(w).h(h).radius(2.0).clip_rounded(0.0).fill(raised()).center();
    match img {
        Some(i) => frame.pixels_fit(i.pixels(), SurfaceFit::Fill),
        None => {
            let words: Vec<&str> = fallback.split_whitespace().collect();
            let initials: String = match words.as_slice() {
                [one] => one.chars().take(2).collect(),
                many => many.iter().filter_map(|word| word.chars().next()).take(3).collect(),
            };
            frame.child(name(initials.to_uppercase(), (h * 0.42).clamp(11.0, 40.0).round(), ink3()))
        }
    }
}

/// Full-bleed map art with a scrim dark enough to read on, from the left and
/// from the bottom.
pub fn backdrop(img: Option<&Image>, left: f32, bottom: f32) -> Vec<El> {
    let base = el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).fill(bg());
    let base = match img {
        Some(i) => base.pixels_fit(i.pixels(), SurfaceFit::Fill),
        None => base.linear_gradient(PI, [(0.0, c("#17222a")), (1.0, bg())]),
    };
    vec![
        base,
        el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).linear_gradient(
            PI / 2.0,
            [(0.0, bg().alpha(left)), (0.45, bg().alpha(left * 0.55)), (0.75, bg().alpha(0.0))],
        ),
        el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).linear_gradient(
            PI,
            [(0.0, bg().alpha(0.35)), (0.3, bg().alpha(0.0)), (0.62, bg().alpha(bottom * 0.35)), (1.0, bg().alpha(bottom))],
        ),
    ]
}

/// Whether the selected server's mods are on this PC, in words.
pub fn mods_words(s: &UiModel, server: &Server) -> (String, Color) {
    if server.mods.is_empty() {
        return ("None".into(), ink());
    }
    let count = server.mods.len();
    let known = s.server_mods(server).len();
    let (missing, bytes) = s.missing_bytes(server);
    if known < count {
        (format!("{count} mods"), ink())
    } else if missing == 0 {
        (format!("{count}, all here"), good())
    } else {
        (format!("{} to get", format_bytes(bytes)), warn())
    }
}

/// The facts a player checks before joining.
pub fn facts(s: &UiModel, server: &Server, with_mods: bool) -> El {
    let mut items = vec![
        fact("Players", server.players_label(), ink()),
        fact("Ping", server.ping_label(), ping_color(server.ping_ms)),
    ];
    if let Some(day) = server.day {
        items.push(fact("In-game day", crate::model::format_count(day.into()), ink()));
    }
    if !server.mode_label().is_empty() {
        items.push(fact("Mode", server.mode_label(), ink()));
    }
    if with_mods && server.online != Some(false) {
        let (words, color) = mods_words(s, server);
        items.push(fact("Mods", words, color));
    }
    if server.password == Some(true) {
        items.push(fact("Access", "Password", ink()));
    }
    let mut out = row().gap(18.0).center_y();
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out = out.child(vline(32.0));
        }
        out = out.child(item);
    }
    out
}

/// One plain sentence when joining this server differs from the usual.
pub fn join_note(server: &Server) -> Option<&'static str> {
    if server.online == Some(false) {
        Some("This server is not answering right now.")
    } else if server.battleye == Some(true) {
        Some("BattlEye server: ARK starts with BattlEye on, without OpenARK's in-game extras.")
    } else {
        None
    }
}

/// Join, invite and favourite for a server.
pub fn join_buttons(server: &Server, h: f32) -> El {
    let key = server.key.clone();
    row()
        .gap(10.0)
        .center_y()
        .child(primary("join", "Join", Some(&PLAY), h, Action::Join(Some(key.clone()))))
        .child(button("invite", "Invite a friend", None, h * 0.82, Action::Invite(key.clone())))
        .child(favorite_button(server, h * 0.82))
}

pub fn favorite_button(server: &Server, h: f32) -> El {
    let on = server.favorite;
    let b = row()
        .key(format!("favorite-{}", server.key))
        .size(h, h)
        .radius(2.0)
        .border(1.0, c("#ffffff3d"))
        .fill(c("#0b0f1299"))
        .center()
        .role("button")
        .label(if on { "Remove from favorites" } else { "Add to favorites" })
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover(Color::WHITE.alpha(0.09))
        .child(icon(if on { &STAR_ON } else { &STAR }, h * 0.44).color(if on { amber() } else { ink() }));
    let key = server.key.clone();
    b.on_press(move |m: &mut UiModel| m.push(Action::Favorite(key.clone())))
}

fn fix_action(fix: Fix) -> Action {
    Action::Fix(fix)
}

/// First run: ARK is not on this PC in a form we can start.
pub fn first_run(owns_hint: bool, narrow: bool) -> El {
    let option = |key: &str, title: &str, lines: [&str; 2], button_label: &str, action: Action, main: bool| {
        let cta = if main {
            primary(key, button_label, Some(&DOWN), 44.0, action)
        } else {
            button(key, button_label, None, 40.0, action)
        };
        col()
            .w(if narrow { 300.0 } else { 340.0 })
            .padding(20.0)
            .gap(10.0)
            .radius(2.0)
            .fill(c("#0b0f12e6"))
            .border_sides([3.0, 0.0, 0.0, 0.0], if main { amber() } else { line() })
            .child(head(title.to_uppercase(), 26.0, ink()))
            .child(para(lines[0], 14.0, ink2()))
            .child(para(lines[1], 13.0, ink3()))
            .child(spacer())
            .child(row().pt(4.0).child(cta))
    };
    col()
        .gap(14.0)
        .child(head("ARK ISN'T ON THIS PC YET", 46.0, ink()))
        .child(t("Two ways to get playing.", 16.0, ink2()))
        .child(
            row()
                .gap(14.0)
                .items_stretch()
                .child(option(
                    "install-small",
                    "Small install",
                    [
                        "Starts at 324 MB. Maps and creatures download the first time you see them.",
                        "Needs 1.5 GB free, and ARK on your Steam account.",
                    ],
                    "Set up small install",
                    Action::InstallSmall,
                    true,
                ))
                .child(option(
                    "install-full",
                    "Full game",
                    [
                        "All of ARK and your DLC, downloaded by Steam like any other game.",
                        "Best if you have the space and a fast connection.",
                    ],
                    "Install with Steam",
                    Action::InstallFullInSteam,
                    false,
                )),
        )
        .child(
            row()
                .gap(22.0)
                .child(link("choose-folder", "I already have it: choose the folder", 13.0, ink2(), Action::ChooseFolder))
                .child(link(
                    "buy-ark",
                    if owns_hint { "Open ARK on Steam" } else { "I don't own ARK yet" },
                    13.0,
                    ink2(),
                    Action::Fix(Fix::OpenSteamStore),
                )),
        )
}

pub fn progress_panel(p: &Progress, w: f32) -> El {
    let mut out = col()
        .w(w)
        .gap(10.0)
        .child(head(p.title.to_uppercase(), 30.0, ink()).truncate().w_full());
    if !p.detail.is_empty() {
        out = out.child(para(p.detail.clone(), 14.0, ink2()));
    }
    out = out.child(bar(p.fraction(), w, 6.0));
    let mut under = row().w_full().center_y().gap(12.0).child(tm(
        if p.metrics().is_empty() { "Working…".to_string() } else { p.metrics() },
        13.0,
        ink(),
    ));
    if p.cancellable {
        under = under.child(spacer()).child(button("cancel", "Cancel", None, 32.0, Action::Cancel));
    }
    out.child(under)
}

/// Something the player does in Steam, and what OpenARK is waiting for.
fn step_panel(title: &str, body: &str, button_label: Option<&str>, waiting: bool, dismiss: &str, w: f32) -> El {
    let mut out = col()
        .w(w)
        .gap(12.0)
        .child(head(title.to_uppercase(), 32.0, ink()))
        .child(para(body, 15.0, ink2()));
    let mut under = row().gap(12.0).center_y();
    if let Some(label) = button_label {
        under = under.child(primary("step", label, None, 44.0, Action::StepButton));
    }
    if waiting {
        under = under.child(t("Waiting for Steam…", 13.0, ink3()));
    }
    under = under.child(link("cancel", dismiss, 13.0, ink2(), Action::Cancel));
    out = out.child(under);
    out
}

fn problem_panel(title: &str, body: &str, fix: Fix, fix_label: &str, w: f32) -> El {
    col()
        .w(w)
        .gap(12.0)
        .pl(16.0)
        .border_sides([0.0, 0.0, 0.0, 3.0], bad())
        .child(head(title.to_uppercase(), 32.0, ink()))
        .child(para(body, 15.0, ink2()))
        .child(row().gap(12.0).child(primary("fix", fix_label, None, 44.0, fix_action(fix))))
}

/// The bottom-left of the Play screen: always says what to do next.
pub fn play_block(s: &UiModel, map_size: f32, narrow: bool) -> El {
    match &s.play {
        PlayState::NoArk { owns_hint } => return first_run(*owns_hint, narrow),
        PlayState::Working(p) => return progress_panel(p, if narrow { 460.0 } else { 560.0 }),
        PlayState::Step { title, body, button, waiting, dismiss } => {
            return step_panel(title, body, button.as_deref(), *waiting, dismiss, if narrow { 460.0 } else { 560.0 });
        }
        PlayState::Problem { title, body, fix, fix_label } => {
            return problem_panel(title, body, *fix, fix_label, if narrow { 460.0 } else { 560.0 });
        }
        PlayState::Ready => {}
    }
    let Some(server) = s.current() else {
        return col()
            .gap(14.0)
            .child(head("READY TO PLAY", map_size, ink()))
            .child(t("Pick a server, or start a game on your own.", 16.0, ink2()))
            .child(
                row()
                    .gap(10.0)
                    .center_y()
                    .child(primary("find", "Find a server", None, 52.0, Action::Open(crate::model::Page::Servers)))
                    .child(button("solo", "Play solo", None, 42.0, Action::PlaySolo)),
            );
    };
    let when = match s.last_played_words(server) {
        Some(ago) => format!("You played here {ago}"),
        None if server.featured => "Featured server".into(),
        None => "Selected server".into(),
    };
    let mut who = row().gap(10.0).center_y().child(
        tm(server.title(), 18.0, ink()).truncate().max_w(if narrow { 300.0 } else { 460.0 }),
    );
    if server.featured {
        who = who.child(tag("Featured", cyan()));
    }
    let mut out = col()
        .gap(12.0)
        .child(t(when, 14.0, ink2()))
        .child(
            head(server.map_name().to_uppercase(), map_size, ink())
                .truncate()
                .max_w(if narrow { 480.0 } else { 700.0 }),
        )
        .child(who)
        .child(facts(s, server, true))
        .child(el().h(4.0))
        .child(join_buttons(server, 54.0));
    let offline = s.offline.then_some("You're offline. Connect to the internet to join.");
    if let Some(note) = offline.or_else(|| join_note(server)) {
        out = out.child(t(note, 13.0, warn()));
    }
    out
}

/// Centered card over a dimmed screen.
pub fn password_prompt(s: &UiModel) -> El {
    let p = &s.password;
    let input = text_input(&p.edit, TextStyle::new(16.0, 500.0))
        .key("password-input")
        .single_line()
        .grow(1.0)
        .min_w(0.0)
        .color(ink())
        .placeholder("Server password", ink3())
        .label("Server password")
        .on_edit(|m: &mut UiModel| &mut m.password.edit)
        .on_submit(|m: &mut UiModel, _| m.push(Action::SubmitPassword));
    let card = col()
        .w(420.0)
        .padding(22.0)
        .gap(14.0)
        .radius(2.0)
        .fill(panel())
        .border(1.0, line())
        .child(head("PASSWORD NEEDED", 26.0, ink()))
        .child(tm(p.server.clone(), 14.0, ink2()).truncate().w_full())
        .child(para("You only need to type it once. OpenARK remembers it and fills it in from then on.", 12.5, ink3()).w_full())
        .child(
            row()
                .h(44.0)
                .px(12.0)
                .gap(10.0)
                .center_y()
                .radius(2.0)
                .fill(bg())
                .border(1.0, amber())
                .child(input)
                .child(link(
                    "password-show",
                    if p.visible { "Hide" } else { "Show" },
                    13.0,
                    ink2(),
                    Action::TogglePasswordVisible,
                )),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .gap(10.0)
                .child(chip("password-remember", "Remember it", p.remember, Action::ToggleRemember))
                .children(p.saved.then(|| link("password-forget", "Forget saved", 14.0, ink2(), Action::ForgetPassword)))
                .child(spacer())
                .child(link("password-cancel", "Cancel", 14.0, ink2(), Action::CancelPassword))
                .child(primary("password-join", "Join", None, 40.0, Action::SubmitPassword)),
        );
    row()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(c("#000000b8"))
        .center()
        .child(card)
}

/// Update button for the top bar; nothing when up to date.
pub fn update_button(s: &UiModel) -> Option<El> {
    let u = s.update.as_ref()?;
    Some(if u.installing {
        row().h(30.0).center_y().child(tm(format!("Updating to {}…", u.version), 13.0, amber()))
    } else {
        chip("update", &format!("Update to {}", u.version), true, Action::InstallUpdate)
    })
}

/// Short message that something happened (link copied, settings saved).
pub fn notice(text: &str) -> El {
    row()
        .pin(None, None, Some(18.0), Some(18.0))
        .h(36.0)
        .px(14.0)
        .gap(8.0)
        .center()
        .radius(2.0)
        .fill(raised())
        .border(1.0, line())
        .child(icon(&CHECK, 14.0).color(good()))
        .child(tm(text, 13.0, ink()))
}

/// The settings page.
pub fn settings(s: &UiModel) -> El {
    let section = |title: &str| col().w_full().gap(0.0).child(head(title.to_uppercase(), 20.0, ink()).pb(8.0)).child(hairline());
    let toggle = |i: usize, label: &str, hint: &str, on: bool| {
        let knob = row()
            .w(38.0)
            .h(20.0)
            .px(2.0)
            .radius(2.0)
            .center_y()
            .fill(if on { amber() } else { raised() });
        let dot = el().size(16.0, 16.0).radius(1.0).fill(if on { amber_ink() } else { ink3() });
        let knob = if on { knob.child(spacer()).child(dot) } else { knob.child(dot) };
        let body = row()
            .w_full()
            .py(9.0)
            .gap(14.0)
            .center_y()
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .child(tm(label, 14.0, ink()))
                    .child(para(hint, 12.5, ink3())),
            )
            .child(knob);
        col()
            .w_full()
            .child(clickable(body, &format!("setting-{i}"), label, Action::ToggleSetting(i)).checked(on))
            .child(hairline())
    };

    let mut game = section("In game");
    for (i, item) in s.settings.iter().enumerate() {
        game = game.child(toggle(i, &item.label, &item.hint, item.on));
    }

    let row_line = |label: &str, value: String, action: Option<(&str, &str, Action)>| {
        let mut r = row().w_full().py(11.0).gap(14.0).center_y().child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(tm(label, 14.0, ink()))
                .child(t(value, 12.5, ink3()).truncate().w_full()),
        );
        if let Some((key, text, action)) = action {
            r = r.child(button(key, text, None, 32.0, action));
        }
        col().w_full().child(r).child(hairline())
    };

    let mut about = section("This PC")
        .child(row_line(
            if s.small_install { "Small install folder" } else { "ARK folder" },
            s.game_folder.clone(),
            Some(("change-folder", "Change", Action::ChooseFolder)),
        ))
        .child(row_line(
            "OpenARK version",
            s.version.clone(),
            Some(("check-updates", "Check for updates", Action::CheckUpdates)),
        ))
        .child(row_line(
            "Source code",
            "OpenARK is open source on GitHub.".into(),
            Some(("source", "Open", Action::Link("https://github.com/Noisemaker111/OpenARK"))),
        ));
    for what in &s.removable {
        let what = *what;
        let key = match what {
            Removal::Patch => "remove-patch",
            Removal::Small => "remove-small",
        };
        about = about.child(if s.confirm_remove == Some(what) {
            col()
                .w_full()
                .gap(10.0)
                .py(12.0)
                .child(para(format!("{}? Your saves and characters stay.", what.title()), 13.0, ink2()))
                .child(
                    row()
                        .gap(10.0)
                        .child(button("remove-confirm", "Yes, remove it", None, 34.0, Action::ConfirmRemove))
                        .child(link("remove-cancel", "Keep it", 13.0, ink2(), Action::CancelRemove)),
                )
        } else {
            row_line(what.title(), what.hint().into(), Some((key, "Remove", Action::Remove(what))))
        });
    }

    col()
        .key("settings-scroll")
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(
            row()
                .w_full()
                .padding(28.0)
                .gap(48.0)
                .items_start()
                .child(col().grow(1.0).min_w(0.0).child(game))
                .child(col().grow(1.0).min_w(0.0).child(about)),
        )
}
