//! The screens: top navigation, the map you last played full screen with one
//! Join button and what OpenARK adds under it, a server table, the mods, and
//! the hosting page.

use std::f32::consts::PI;

use rune::tok::TextStyle;
use rune::{Cursor, Cx, El, GrowthSpec, ScrollSpec, col, el, icon, row, spacer, text_input};

use crate::content;
use crate::maps;
use crate::model::{
    Action, Directory, Flag, ModItem, ModList, Mode, Page, PlayState, Server, UiModel, format_bytes, format_count,
};
use crate::theme::*;
use crate::showcase;
use crate::widgets::*;

pub fn view(s: &UiModel, cx: &mut Cx<UiModel>) -> El {
    let (w, h) = cx.window_size();
    let body = match s.page {
        Page::Play => play(s, w, h),
        Page::Servers => servers(s, w),
        Page::Mods => mods(s, w, h),
        Page::Host => host(s, w, h),
        Page::Settings => settings(s),
    };
    col().w(w).h(h).fill(bg()).child(top_bar(s)).child(body)
}

fn top_bar(s: &UiModel) -> El {
    let tab = |key: &str, label: &str, page: Page| {
        let on = s.page == page;
        let t = col()
            .h(56.0)
            .px(4.0)
            .justify_between()
            .child(el().h(3.0))
            .child(name(label.to_uppercase(), 18.0, if on { ink() } else { ink3() }))
            .child(el().h(3.0).w_full().fill(if on { amber() } else { amber().alpha(0.0) }));
        clickable(t, key, label, Action::Open(page))
    };
    let mut bar = row()
        .key("top-bar")
        .w_full()
        .h(56.0)
        
        .px(20.0)
        .gap(22.0)
        .center_y()
        .fill(c("#0a0d10"))
        .border_sides([0.0, 0.0, 1.0, 0.0], line())
        .child(
            row()
                .gap(8.0)
                .pr(10.0)
                .center_y()
                .child(icon(&IMPLANT, 26.0))
                .child(head("OPENARK", 24.0, ink())),
        )
        .child(tab("nav-play", "Play", Page::Play))
        .child(tab("nav-servers", "Servers", Page::Servers))
        .child(tab("nav-mods", "Mods", Page::Mods));
    if !s.hosting.hidden {
        bar = bar.child(tab("nav-host", "Server hosting", Page::Host));
    }
    bar = bar.child(spacer());
    if s.offline {
        bar = bar.child(tag("Offline", warn()));
    }
    if let Some(u) = update_button(s) {
        bar = bar.child(u);
    }
    let on = s.page == Page::Settings;
    let gear = row()
        .h(32.0)
        .px(8.0)
        .gap(7.0)
        .radius(2.0)
        .center()
        .child(icon(&GEAR, 16.0).color(if on { amber() } else { ink2() }))
        .child(tm("Settings", 13.0, if on { amber() } else { ink2() }));
    bar.child(clickable(gear, "nav-settings", "Settings", Action::Open(Page::Settings)))
}

// ---------------------------------------------------------------- Play

fn your_server_row(s: &UiModel, server: &Server, selected: bool) -> El {
    let mut sub = row()
        .gap(6.0)
        .center_y()
        .child(t(server.short_title(), 12.0, ink3()).truncate().min_w(0.0));
    if server.featured {
        sub = sub.child(t("Featured", 12.0, cyan()));
    }
    let r = row()
        .w_full()
        .h(58.0)
        .px(10.0)
        .gap(10.0)
        .center_y()
        .fill(if selected { c("#ffffff14") } else { c("#ffffff00") })
        .border_sides([0.0, 0.0, 0.0, 3.0], if selected { amber() } else { amber().alpha(0.0) })
        .child(picture(s.art.map_thumb(&server.map), 74.0, 42.0, &server.map_name()))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(name(server.map_name(), 18.0, ink()).truncate().w_full())
                .child(sub),
        )
        .child(
            col()
                .items_end()
                
                .child(tm(server.players_label(), 14.0, ink()))
                .child(t(server.ping_label(), 12.0, ping_color(server.ping_ms))),
        );
    clickable(r, &format!("yours-{}", server.key), &server.map_name(), Action::Select(server.key.clone()))
}

fn your_servers(s: &UiModel) -> El {
    let current = s.current().map(|c| c.key.clone());
    let rows = s.yours();
    let mut list = col().w_full();
    for server in rows.iter().take(12) {
        list = list.child(your_server_row(s, server, current.as_deref() == Some(server.key.as_str())));
    }
    col()
        .w(336.0)
        
        .h_full()
        .fill(c("#0a0d10d9"))
        .child(
            row()
                .w_full()
                .px(14.0)
                .h(44.0)
                .center_y()
                .child(head("YOUR SERVERS", 18.0, ink()))
                .child(spacer())
                .child(link(
                    "all-servers",
                    &format!("All {} servers", format_count(s.servers.len() as u64)),
                    13.0,
                    amber(),
                    Action::Open(Page::Servers),
                )),
        )
        .child(col().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(list))
}

/// The last card in the home strip: the way to your own server.
fn hosting_card(s: &UiModel, w: f32) -> El {
    let pic_h = (w * 0.625).round();
    let card = col()
        .w(w)
        .radius(3.0)
        .clip_rounded(3.0)
        .fill(panel())
        .border(1.0, line())
        .child(picture(s.art.map_thumb("Ragnarok"), w, pic_h, "Ragnarok"))
        .child(
            col()
                .w_full()
                .h(showcase::WORDS)
                .px(12.0)
                .pt(8.0)
                .gap(2.0)
                .child(name("Your own server", 20.0, ink()).truncate().w_full())
                .child(para("ARK hosting from the OpenARK team. Not open yet.", 12.5, ink2()).max_lines(2).w_full()),
        );
    clickable(card, "band-host", "Your own server", Action::Open(Page::Host))
}

fn play(s: &UiModel, w: f32, h: f32) -> El {
    let ready = matches!(s.play, PlayState::Ready);
    let map = s.current().map(|c| c.map.clone()).unwrap_or_else(|| "TheIsland".into());
    let art = if matches!(s.play, PlayState::NoArk { .. }) { s.art.map_wide("TheIsland") } else { s.art.map_wide(&map) };
    let narrow = w < 1150.0;
    let tight = h < 700.0;
    let mut content_row = row()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .items_stretch()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .px(32.0)
                .pb(if tight { 10.0 } else { 22.0 })
                .justify_end()
                .items_start()
                .child(play_block(s, if tight { 46.0 } else { 68.0 }, narrow)),
        );
    if ready {
        content_row = content_row.child(your_servers(s));
    }
    let hero = el()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .clip_rounded(0.0)
        .children(backdrop(art, 0.92, 0.92))
        .child(content_row);
    // Setting up, downloading or fixing something needs the room; the cards step back.
    let card_w = if ready { showcase::card_width(w, h) } else { showcase::COMPACT };
    let extra = (!s.hosting.hidden).then(|| hosting_card(s, card_w));
    col().grow(1.0).min_h(0.0).w_full().child(hero).child(showcase::band(s, card_w, "in your game", extra))
}

// ---------------------------------------------------------------- Servers

fn featured_strip(s: &UiModel) -> Option<El> {
    let featured: Vec<&Server> = s.servers.iter().filter(|x| x.featured).collect();
    let first = featured.first()?;
    let selected = s.current().map(|c| c.key.clone());
    let mut tiles = row().gap(8.0);
    for server in &featured {
        let on = selected.as_deref() == Some(server.key.as_str());
        let tile = el()
            .w(128.0)
            .h(66.0)
            .radius(2.0)
            .clip_rounded(0.0)
            .border(if on { 2.0 } else { 1.0 }, if on { amber() } else { line() })
            .child(picture(s.art.map_thumb(&server.map), 128.0, 66.0, &server.map_name()).pin(Some(0.0), Some(0.0), None, None))
            .child(
                el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .linear_gradient(PI, [(0.2, bg().alpha(0.0)), (1.0, bg().alpha(0.95))]),
            )
            .child(
                col()
                    .pin(Some(6.0), None, Some(6.0), Some(3.0))
                    .child(name(server.map_name(), 15.0, ink()).truncate().w_full())
                    .child(t(format!("{}  ·  {}", server.players_label(), server.ping_label()), 11.0, ink2())),
            );
        tiles = tiles.child(clickable(tile, &format!("featured-{}", server.key), &server.map_name(), Action::Select(server.key.clone())));
    }
    Some(
        row()
            .key("featured")
            .w_full()
            .h(88.0)
            
            .px(20.0)
            .gap(18.0)
            .center_y()
            .fill(panel())
            .border_sides([0.0, 0.0, 1.0, 0.0], line())
            .child(
                col()
                    .w(190.0)
                    
                    .gap(2.0)
                    .child(tag("Featured", cyan()).self_start())
                    .child(name(first.title().split(" - ").next().unwrap_or("").to_string(), 20.0, ink()).truncate().w_full())
                    .child(t("Run by the OpenARK team", 12.0, ink3())),
            )
            .child(el().grow(1.0).min_w(0.0).h(70.0).scroll_x().child(tiles)),
    )
}

fn search_box(edit: &rune::TextEdit, key: &str, hint: &str, lens: fn(&mut UiModel) -> &mut rune::TextEdit, w: f32) -> El {
    row()
        .w(w)
        .h(32.0)
        .px(10.0)
        .gap(8.0)
        .radius(2.0)
        .center_y()
        .fill(panel())
        .border(1.0, line())
        .child(icon(&SEARCH, 14.0).color(ink3()))
        .child(
            text_input(edit, TextStyle::new(14.0, 400.0))
                .key(key.to_string())
                .single_line()
                .grow(1.0)
                .min_w(0.0)
                .color(ink())
                .placeholder(hint.to_string(), ink3())
                .label(hint.to_string())
                .on_edit(lens),
        )
}

pub(crate) fn search(s: &UiModel, w: f32) -> El {
    search_box(&s.filter.search, "server-search", "Search name or map", |m| &mut m.filter.search, w)
}

fn filters(s: &UiModel) -> El {
    let f = &s.filter;
    let bar = row()
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .center_y()
        .child(search(s, 250.0))
        .child(chip("mode-pve", "PvE", f.mode == Mode::Pve, Action::ModeFilter(if f.mode == Mode::Pve { Mode::Any } else { Mode::Pve })))
        .child(chip("mode-pvp", "PvP", f.mode == Mode::Pvp, Action::ModeFilter(if f.mode == Mode::Pvp { Mode::Any } else { Mode::Pvp })))
        .child(chip("flag-password", "No password", f.no_password, Action::Flag(Flag::NoPassword)))
        .child(chip("flag-players", "Has players", f.has_players, Action::Flag(Flag::HasPlayers)))
        .child(chip("flag-favorites", "Favorites", f.favorites, Action::Flag(Flag::Favorites)))
        .child(chip("flag-openark", "Runs OpenARK", f.openark, Action::Flag(Flag::OpenArk)))
        ;

    let mut maps_row = row().gap(6.0).child(chip("map-all", "All maps", f.map.is_none(), Action::MapFilter(None)));
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for server in &s.servers {
        *counts.entry(server.map_name()).or_default() += 1;
    }
    for map in s.map_choices() {
        let label = maps::display(&map);
        let on = f.map.as_deref().is_some_and(|m| maps::display(m) == label);
        let count = counts.get(&label).copied().unwrap_or(0);
        maps_row = maps_row.child(chip(
            &format!("map-{map}"),
            &format!("{label}  {count}"),
            on,
            Action::MapFilter((!on).then(|| map.clone())),
        ));
    }
    col()
        .w_full()
        
        .px(20.0)
        .pt(12.0)
        .pb(8.0)
        .gap(8.0)
        .child(bar)
        .child(el().w_full().h(32.0).scroll_x().child(maps_row))
}

pub(crate) fn list_status(s: &UiModel, shown: usize) -> El {
    let words = match s.directory {
        Directory::Loading => format!("{} servers so far. Still looking…", format_count(shown as u64)),
        Directory::Ready => format!("{} servers", format_count(shown as u64)),
        Directory::Partial => format!(
            "Partial list: {} servers, not every ARK server yet.",
            format_count(shown as u64)
        ),
        Directory::Unavailable => format!("{} servers you already know. Connect to the internet for more.", format_count(shown as u64)),
    };
    let mut out = row().w_full().gap(14.0).center_y().child(t(words, 12.5, ink3()).truncate().min_w(0.0)).child(spacer());
    if s.adding.is_none() {
        out = out
            .child(link("sort", &format!("Sort: {}", s.sort.label()), 12.5, ink(), Action::CycleSort))
            .child(link("refresh", "Refresh", 12.5, ink(), Action::Refresh));
    }
    if s.filter.is_narrowed() && s.adding.is_none() {
        out = out.child(link("clear-filters", "Clear filters", 12.5, amber(), Action::ClearFilters));
    }
    match &s.adding {
        Some(edit) => out
            .child(search_box(edit, "add-address", "Address:query port", |m| m.adding.get_or_insert_default(), 200.0))
            .child(button("add-submit", "Add", None, 28.0, Action::AddServer))
            .child(link("add-cancel", "Cancel", 12.5, ink2(), Action::CancelAdd)),
        None => out.child(link("add-server", "Add a server by address", 12.5, amber(), Action::AddServer)),
    }
}

struct Columns {
    day: bool,
    mode: bool,
}

fn header_row(cols: &Columns) -> El {
    let h = |label: &str, w: f32| row().w(w).child(tm(label, 12.0, ink3()));
    let mut r = row()
        .w_full()
        .h(26.0)
        
        .px(10.0)
        .gap(10.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], line())
        .child(el().w(18.0))
        .child(row().grow(1.0).min_w(0.0).child(tm("Server", 12.0, ink3())))
        .child(h("Map", 112.0))
        .child(h("Players", 64.0))
        .child(h("Ping", 54.0));
    if cols.day {
        r = r.child(h("Day", 58.0));
    }
    if cols.mode {
        r = r.child(h("Mode", 36.0));
    }
    r.child(h("Mods", 36.0)).child(h("Access", 92.0))
}

fn table_row(server: &Server, selected: bool, cols: &Columns) -> El {
    let cell = |w: f32, el: El| row().w(w).center_y().child(el);
    let offline = server.online == Some(false);
    let main = if offline { ink3() } else { ink() };
    let mut title = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(tm(server.title(), 13.5, main).truncate().min_w(0.0));
    if server.featured {
        title = title.child(tag("Featured", cyan()));
    } else if server.openark {
        title = title.child(tag("OpenARK", cyan()));
    }
    let mut r = row()
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(10.0)
        .center_y()
        .fill(if selected { c("#eaa23a1f") } else { c("#ffffff00") })
        .border_sides([0.0, 0.0, 1.0, 0.0], c("#ffffff0d"))
        .child(cell(18.0, icon(if server.favorite { &STAR_ON } else { &STAR }, 13.0).color(if server.favorite { amber() } else { ink3().alpha(0.5) })))
        .child(title)
        .child(cell(112.0, t(server.map_name(), 13.0, ink2()).truncate().w_full()))
        .child(cell(64.0, tm(server.players_label(), 13.0, main)))
        .child(cell(54.0, t(server.ping_label(), 13.0, ping_color(server.ping_ms))));
    if cols.day {
        r = r.child(cell(58.0, t(server.day.map_or_else(|| "–".into(), |d| format_count(d.into())), 13.0, ink2())));
    }
    if cols.mode {
        r = r.child(cell(36.0, t(server.mode_label(), 13.0, ink2())));
    }
    r = r.child(cell(36.0, t(if server.mods.is_empty() { "–".into() } else { server.mods.len().to_string() }, 13.0, ink2())));
    let mut access = row().w(92.0).gap(6.0).center_y();
    if server.password == Some(true) {
        access = access.child(icon(&LOCK, 13.0).color(ink2()).label("Password"));
    }
    if server.battleye == Some(true) {
        access = access.child(t("BattlEye", 12.0, ink3()));
    }
    r = r.child(access);
    let key = server.key.clone();
    r.key(format!("server-{}", server.key))
        .role("button")
        .label(server.title())
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover(c("#ffffff0d"))
        .on_press(move |m: &mut UiModel| m.push(Action::Select(key.clone())))
}

pub(crate) fn mod_line(m: &ModItem, size: f32) -> El {
    let (state, color) = if m.needs_update {
        ("Update", warn())
    } else if m.installed {
        ("On this PC", good())
    } else {
        ("Downloads on join", ink3())
    };
    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(t(m.name.clone(), size, ink()).truncate().grow(1.0).min_w(0.0))
        .child(t(format_bytes(m.bytes), size - 1.0, ink3()))
        .child(t(state, size - 1.0, color))
}

fn server_detail(s: &UiModel, server: &Server) -> El {
    let w = 340.0;
    let mut mods_list = col().w_full().gap(7.0);
    for m in s.server_mods(server) {
        mods_list = mods_list.child(mod_line(m, 12.5));
    }
    let known = s.server_mods(server).len();
    if server.mods.len() > known {
        mods_list = mods_list.child(t(format!("Looking up {} more…", server.mods.len() - known), 12.5, ink3()));
    }
    let fact_pair = |a: El, b: El| row().w_full().child(a.w(150.0)).child(b);
    let mut info = col()
        .w_full()
        .px(18.0)
        .gap(10.0)
        .child(fact_pair(
            fact("Players", server.players_label(), ink()),
            fact("Ping", server.ping_label(), ping_color(server.ping_ms)),
        ))
        .child(fact_pair(
            fact("In-game day", server.day.map_or_else(|| "–".into(), |d| format_count(d.into())), ink()),
            fact("Mode", if server.mode_label().is_empty() { "–" } else { server.mode_label() }, ink()),
        ))
        .child(row().gap(10.0).center_y().child(primary("join", "Join", Some(&PLAY), 44.0, Action::Join(Some(server.key.clone())))).child(button("invite", "Invite", None, 36.0, Action::Invite(server.key.clone()))).child(favorite_button(server, 36.0)));
    if let Some(note) = join_note(server) {
        info = info.child(para(note, 12.5, warn()));
    } else if server.password == Some(true) {
        let note = if server.featured {
            "The password is asked once. After that you just press Join."
        } else {
            "Needs a password from the owner."
        };
        info = info.child(para(note, 12.5, ink3()));
    }
    if !server.mods.is_empty() {
        let (words, color) = mods_words(s, server);
        info = info
            .child(row().w_full().pt(6.0).child(head("MODS", 18.0, ink())).child(spacer()).child(tm(words, 13.0, color)))
            .child(hairline())
            .child(mods_list);
    } else {
        info = info.child(t("No mods. Stock ARK.", 13.0, ink3()));
    }
    col()
        .key("server-detail")
        .w(w)
        
        .h_full()
        .fill(panel())
        .border_sides([0.0, 0.0, 0.0, 1.0], line())
        .child(
            el().w(w).h(132.0)
                
                .clip_rounded(0.0)
                .child(picture(s.art.map_thumb(&server.map), w, 132.0, &server.map_name()).pin(Some(0.0), Some(0.0), None, None))
                .child(el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).linear_gradient(PI, [(0.3, panel().alpha(0.0)), (1.0, panel())]))
                .child(head(server.map_name().to_uppercase(), 34.0, ink()).pin(Some(18.0), None, None, Some(2.0))),
        )
        .child(col().w_full().px(18.0).py(6.0).child(tm(server.title(), 14.0, ink2()).wrap().max_lines(2).w_full()))
        .child(col().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(info.pb(16.0)))
}

fn servers(s: &UiModel, w: f32) -> El {
    let cols = Columns { day: w >= 1200.0, mode: w >= 1060.0 };
    let listed = s.listed();
    let count = listed.len();
    let table: El = if count == 0 {
        col()
            .grow(1.0)
            .center()
            .gap(10.0)
            .child(head("NO SERVER MATCHES", 28.0, ink()))
            .child(button("clear-empty", "Clear filters", None, 34.0, Action::ClearFilters))
    } else {
        col().key("server-table").grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(
            col().key("server-rows").w_full().growth(GrowthSpec::default()).virtual_rows(
                count,
                34.0,
                |s: &UiModel, i| s.listed().get(i).map_or_else(|| i.to_string(), |x| x.key.clone()).into(),
                {
                    let selected = s.current().map(|c| c.key.clone());
                    let (day, mode) = (cols.day, cols.mode);
                    move |s: &UiModel, i| match s.listed().get(i) {
                        Some(server) => table_row(server, selected.as_deref() == Some(server.key.as_str()), &Columns { day, mode }),
                        None => el().h(34.0),
                    }
                },
            ),
        )
    };
    let left = col()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(filters(s))
        .child(col().w_full().px(20.0).h(28.0).justify_center().child(list_status(s, count)))
        .child(header_row(&cols))
        .child(table);
    let mut body = row().grow(1.0).min_h(0.0).w_full().items_stretch().child(left);
    if let Some(server) = s.current() {
        body = body.child(server_detail(s, server));
    }
    let mut page = col().grow(1.0).min_h(0.0).w_full();
    if let Some(strip) = featured_strip(s) {
        page = page.child(strip);
    }
    page.child(body)
}

// ---------------------------------------------------------------- Mods

pub(crate) fn mod_tabs(s: &UiModel) -> El {
    let server = s.current().map_or_else(|| "this server".to_string(), |x| x.map_name());
    row()
        .gap(6.0)
        .child(chip("mods-ours", "On OpenARK servers", s.mod_list == ModList::Ours, Action::ModTab(ModList::Ours)))
        .child(chip("mods-server", &format!("On {server}"), s.mod_list == ModList::Server, Action::ModTab(ModList::Server)))
        .child(chip("mods-popular", "Most popular", s.mod_list == ModList::Popular, Action::ModTab(ModList::Popular)))
        .child(chip("mods-installed", "On this PC", s.mod_list == ModList::Installed, Action::ModTab(ModList::Installed)))
}

pub(crate) fn mod_search(s: &UiModel, w: f32) -> El {
    search_box(&s.mod_search, "mod-search", "Search mods", |m| &mut m.mod_search, w)
}

/// A Workshop mod as a card: its own picture big, then what it is and whether
/// it is on this PC.
fn mod_card(s: &UiModel, m: &ModItem, w: f32, selected: bool) -> El {
    let (state, color) = if m.needs_update {
        ("Update ready", warn())
    } else if m.installed {
        ("On this PC", good())
    } else {
        ("Downloads on join", ink3())
    };
    let card = col()
        .w(w)
        .radius(3.0)
        .clip_rounded(3.0)
        .fill(panel())
        .border(1.0, if selected { amber() } else { line() })
        .child(picture(s.art.get(&m.art_key()), w, w, &m.name))
        .child(
            col()
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(3.0)
                .child(name(m.name.clone(), 18.0, ink()).truncate().w_full())
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(t(state, 12.0, color).truncate().min_w(0.0))
                        .child(spacer())
                        .child(t(format_bytes(m.bytes), 12.0, ink3())),
                ),
        );
    clickable(card, &format!("mod-{}", m.id), &m.name, Action::SelectMod(m.id))
}

pub(crate) fn mod_detail(s: &UiModel, m: &ModItem, w: f32) -> El {
    let used: Vec<String> = s.used_by(m.id).iter().map(|x| x.map_name()).collect();
    let mut out = col()
        .w_full()
        .padding(18.0)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .gap(10.0)
                .items_start()
                .child(head(m.name.to_uppercase(), 28.0, ink()).wrap().grow(1.0).min_w(0.0))
                .child(link("mod-close", "Close", 13.0, ink2(), Action::CloseMod)),
        )
        .child(
            row()
                .gap(18.0)
                .child(fact("Download", format_bytes(m.bytes), ink()))
                .child(fact("Subscribers", format_count(m.subscribers), ink())),
        );
    if !used.is_empty() {
        out = out.child(para(format!("Runs on your servers: {}", used.join(", ")), 13.0, cyan()));
    }
    out = out.child(para(m.summary.clone(), 13.5, ink2()).max_lines(7));
    let mut actions = row().gap(10.0).center_y();
    if m.needs_update || !m.installed {
        actions = actions.child(primary("mod-get", if m.needs_update { "Update" } else { "Download" }, Some(&DOWN), 40.0, Action::GetMod(m.id)));
    }
    actions = actions.child(button("mod-workshop", "Open in Steam Workshop", None, 34.0, Action::OpenWorkshop(m.id)));
    out = out.child(actions);
    col()
        .key("mod-detail")
        .w(w)
        
        .h_full()
        .fill(panel())
        .border_sides([0.0, 0.0, 0.0, 1.0], line())
        .child(
            row()
                .w_full()
                .h(232.0)
                .center()
                .fill(c("#000000"))
                .child(picture(s.art.get(&m.art_key()), 232.0, 232.0, &m.name)),
        )
        .child(col().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(out))
}

pub(crate) fn mods_summary(s: &UiModel, rows: &[&ModItem]) -> String {
    let missing: u64 = rows.iter().filter(|m| !m.installed || m.needs_update).map(|m| m.bytes).sum();
    let total: u64 = rows.iter().map(|m| m.bytes).sum();
    match s.mod_list {
        _ if rows.is_empty() => String::new(),
        ModList::Ours => format!("{} Workshop mods run on OpenARK servers. Joining downloads any you don't have.", rows.len()),
        ModList::Server if missing == 0 => format!("{} mods, all on this PC. Ready to join.", rows.len()),
        ModList::Server => format!("{} mods. {} still to download; joining does it for you.", rows.len(), format_bytes(missing)),
        ModList::Popular => "The most subscribed ARK mods on Steam Workshop.".into(),
        ModList::Installed => format!("{} mods using {}.", rows.len(), format_bytes(total)),
    }
}

pub(crate) fn mods_empty(s: &UiModel) -> &'static str {
    match s.mod_list {
        _ if !s.mod_search.text.trim().is_empty() => "No mod matches your search.",
        ModList::Ours if s.servers.iter().any(|x| x.featured && !x.mods.is_empty()) => {
            "Steam hasn't answered about these mods yet. Refresh on the Servers page tries again."
        }
        ModList::Ours => "Couldn't reach the servers to read their mods. Check your connection.",
        ModList::Server => "This server runs stock ARK. No mods needed.",
        ModList::Popular => "Couldn't load Steam Workshop. Check your connection.",
        ModList::Installed => "No mods on this PC yet.",
    }
}

/// OpenARK's own features first, then the Workshop mods as cards with the
/// opened one beside them.
fn mods(s: &UiModel, w: f32, h: f32) -> El {
    let rows = s.mod_rows();
    let open = s.selected_mod.and_then(|id| s.mods.get(&id));
    let detail_w = if w < 1100.0 { 300.0 } else { 370.0 };
    let left_w = w - if open.is_some() { detail_w } else { 0.0 };
    let grid_w = left_w - 40.0;
    let columns = ((grid_w + 14.0) / 224.0).floor().max(2.0);
    let card_w = ((grid_w - 14.0 * (columns - 1.0)) / columns).floor();
    let mut grid = row().w_full().px(20.0).pb(20.0).gap(14.0).flex_wrap();
    for m in rows.iter().take(120) {
        grid = grid.child(mod_card(s, m, card_w, s.selected_mod == Some(m.id)));
    }
    let grid: El = if rows.is_empty() {
        col().w_full().py(40.0).center().child(t(mods_empty(s), 15.0, ink2()))
    } else {
        grid
    };
    let workshop = col()
        .w_full()
        .child(
            row()
                .w_full()
                .px(20.0)
                .pt(14.0)
                .pb(8.0)
                .gap(10.0)
                .flex_wrap()
                .center_y()
                .child(head("WORKSHOP MODS", 22.0, ink()))
                .child(el().w(6.0))
                .child(mod_tabs(s))
                .child(spacer())
                .child(mod_search(s, 220.0)),
        )
        .child(row().w_full().px(20.0).h(28.0).center_y().child(t(mods_summary(s, &rows), 12.5, ink3()).truncate().w_full()))
        .child(grid);
    let left = col()
        .key("mod-list")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .scroll(ScrollSpec::default())
        .child(showcase::band(s, showcase::card_width(left_w.min(1080.0), h), "built in, no Workshop needed", None))
        .child(workshop);
    let mut body = row().grow(1.0).min_h(0.0).w_full().items_stretch().child(left);
    if let Some(m) = open {
        body = body.child(mod_detail(s, m, detail_w));
    }
    body
}

// ---------------------------------------------------------------- Hosting

pub(crate) fn hosting_offer(s: &UiModel, w: f32) -> El {
    let mut perks = col().w_full().gap(10.0);
    for (title, line_text) in content::SERVER_PERKS {
        perks = perks.child(
            row()
                .w_full()
                .gap(12.0)
                .items_start()
                .child(row().pt(4.0).child(icon(&CHECK, 14.0).color(cyan())))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(name(*title, 19.0, ink()))
                        .child(para(*line_text, 13.0, ink2())),
                ),
        );
    }
    let mut slot = col().w_full().padding(16.0).gap(10.0).radius(2.0).fill(c("#0b0f12cc")).border(1.0, amber());
    if s.hosting.url.is_empty() {
        slot = slot
            .child(head("NOT OPEN YET", 24.0, amber()))
            .child(para("Plans, prices and ordering haven't been published. ARK will be the first game on a wider server service that is still being built.", 13.0, ink2()));
    } else {
        for (plan, price) in &s.hosting.plans {
            slot = slot.child(row().w_full().child(tm(plan.clone(), 15.0, ink())).child(spacer()).child(tm(price.clone(), 15.0, ink())));
        }
        slot = slot.child(primary("hosting-buy", "See plans", None, 44.0, Action::OpenHosting)).child(t("Opens in your browser.", 12.0, ink3()));
    }
    col()
        .w(w)
        .gap(16.0)
        .child(head("YOUR OWN ARK SERVER", 46.0, ink()))
        .child(para("From the people who make OpenARK. A server running OpenARK can do things a stock server can't:", 15.0, ink2()))
        .child(perks)
        .child(slot)
}

fn host(s: &UiModel, w: f32, h: f32) -> El {
    el().grow(1.0)
        .min_h(0.0)
        .w_full()
        .clip_rounded(0.0)
        .children(backdrop(s.art.map_wide("Ragnarok"), 0.97, 0.8))
        .child(
            col()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .scroll(ScrollSpec::default())
                .child(
                    col()
                        .w_full()
                        .min_h((h - 56.0).max(0.0))
                        .px(40.0)
                        .py(26.0)
                        .justify_center()
                        .items_start()
                        .child(hosting_offer(s, (w - 80.0).min(520.0))),
                ),
        )
}
