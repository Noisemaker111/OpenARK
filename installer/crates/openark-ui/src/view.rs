//! The current screen, with the opened feature card, the password box and
//! notices over it.

use rune::{Cx, El, el};

use crate::model::UiModel;
use crate::widgets::{notice, password_prompt};
use crate::{deck, showcase};

pub const DEFAULT_SIZE: (f32, f32) = (1280.0, 760.0);
pub const MIN_SIZE: (f32, f32) = (960.0, 600.0);

pub fn view(s: &UiModel, cx: &mut Cx<UiModel>) -> El {
    let (w, h) = cx.window_size();
    let mut root = el().w(w).h(h).child(deck::view(s, cx));
    if let Some(open) = s.feature_open.and_then(|i| showcase::detail(s, i, w, h)) {
        root = root.child(open);
    }
    if s.password.open {
        root = root.child(password_prompt(s));
    }
    if let Some(text) = &s.notice {
        root = root.child(notice(text));
    }
    root
}
