//! Chat typing: the Win32 key router (what ARK sees while the chat box is open) and the line
//! editor with sent-message history. Pure state machines, tested offline.

pub const WM_ACTIVATE: u32 = 0x0006;
pub const WM_KILLFOCUS: u32 = 0x0008;
pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_KEYUP: u32 = 0x0101;
pub const WM_CHAR: u32 = 0x0102;
pub const WM_SYSKEYDOWN: u32 = 0x0104;
pub const WM_SYSKEYUP: u32 = 0x0105;
pub const WM_MOUSEWHEEL: u32 = 0x020A;

const VK_BACK: usize = 0x08;
const VK_TAB: usize = 0x09;
const VK_RETURN: usize = 0x0D;
const VK_MENU: usize = 0x12;
const VK_ESCAPE: usize = 0x1B;
const VK_PRIOR: usize = 0x21;
const VK_NEXT: usize = 0x22;
const VK_END: usize = 0x23;
const VK_HOME: usize = 0x24;
const VK_LEFT: usize = 0x25;
const VK_UP: usize = 0x26;
const VK_RIGHT: usize = 0x27;
const VK_DOWN: usize = 0x28;
const VK_DELETE: usize = 0x2E;
const VK_F4: usize = 0x73;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    None,
    Char(char),
    Backspace,
    WordBackspace,
    Delete,
    Left,
    Right,
    WordLeft,
    WordRight,
    Home,
    End,
    HistoryPrev,
    HistoryNext,
    PageUp,
    PageDown,
    JumpTop,
    JumpBottom,
    NextChannel,
    Paste,
    Submit,
    Cancel,
    /// Mouse wheel delta (120 per notch, positive = away from the player = scroll up).
    Wheel(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Routed {
    /// True when ARK must not see this message.
    pub consume: bool,
    pub action: KeyAction,
}

const PASS: Routed = Routed {
    consume: false,
    action: KeyAction::None,
};

fn eat(action: KeyAction) -> Routed {
    Routed { consume: true, action }
}

/// 256-bit virtual-key set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct KeySet([u64; 4]);

impl KeySet {
    fn set(&mut self, vk: usize, on: bool) {
        if vk < 256 {
            let m = 1u64 << (vk & 63);
            if on {
                self.0[vk >> 6] |= m;
            } else {
                self.0[vk >> 6] &= !m;
            }
        }
    }
    fn has(&self, vk: usize) -> bool {
        vk < 256 && self.0[vk >> 6] & (1u64 << (vk & 63)) != 0
    }
}

/// Routes window messages while the chat box is open, keeping every key press paired: a key
/// ARK saw go down always reaches ARK when it goes up (no stuck walking), and a key the chat
/// took never leaks its release to ARK.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyRouter {
    ark_held: KeySet,
    captured: KeySet,
    /// Characters count only after a key press the chat itself received, so the key that opened
    /// the chat (Enter, or a letter bound to tribe chat) never types into it.
    chars_armed: bool,
    high_surrogate: Option<u16>,
}

impl KeyRouter {
    pub fn on_open(&mut self) {
        self.chars_armed = false;
        self.high_surrogate = None;
    }

    pub fn route(&mut self, msg: u32, wparam: usize, open: bool, ctrl: bool) -> Routed {
        match msg {
            WM_KILLFOCUS => {
                *self = Self {
                    chars_armed: self.chars_armed,
                    ..Self::default()
                };
                PASS
            }
            WM_ACTIVATE if wparam & 0xFFFF == 0 => {
                *self = Self {
                    chars_armed: self.chars_armed,
                    ..Self::default()
                };
                PASS
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wparam & 0xFF;
                let system_nav = msg == WM_SYSKEYDOWN && matches!(vk, VK_TAB | VK_F4 | VK_MENU);
                if !open || system_nav {
                    self.ark_held.set(vk, true);
                    self.captured.set(vk, false);
                    return PASS;
                }
                if self.ark_held.has(vk) {
                    // Auto-repeat of a key held since before the chat opened: ARK keeps the press.
                    self.chars_armed = false;
                    return eat(KeyAction::None);
                }
                self.captured.set(vk, true);
                self.chars_armed = true;
                eat(key_action(vk, ctrl))
            }
            WM_KEYUP | WM_SYSKEYUP => {
                let vk = wparam & 0xFF;
                if self.captured.has(vk) {
                    self.captured.set(vk, false);
                    return eat(KeyAction::None);
                }
                self.ark_held.set(vk, false);
                PASS
            }
            WM_CHAR if open => {
                let unit = wparam as u32;
                if !self.chars_armed || ctrl {
                    return eat(KeyAction::None);
                }
                if (0xD800..0xDC00).contains(&unit) {
                    self.high_surrogate = Some(unit as u16);
                    return eat(KeyAction::None);
                }
                let ch = if (0xDC00..0xE000).contains(&unit) {
                    self.high_surrogate
                        .take()
                        .and_then(|hi| char::decode_utf16([hi, unit as u16]).next()?.ok())
                } else {
                    char::from_u32(unit)
                };
                match ch {
                    Some(c) if !c.is_control() => eat(KeyAction::Char(c)),
                    _ => eat(KeyAction::None),
                }
            }
            WM_MOUSEWHEEL if open => eat(KeyAction::Wheel(((wparam >> 16) & 0xFFFF) as i16 as i32)),
            _ => PASS,
        }
    }
}

fn key_action(vk: usize, ctrl: bool) -> KeyAction {
    match vk {
        VK_RETURN => KeyAction::Submit,
        VK_ESCAPE => KeyAction::Cancel,
        VK_BACK if ctrl => KeyAction::WordBackspace,
        VK_BACK => KeyAction::Backspace,
        VK_DELETE => KeyAction::Delete,
        VK_LEFT if ctrl => KeyAction::WordLeft,
        VK_LEFT => KeyAction::Left,
        VK_RIGHT if ctrl => KeyAction::WordRight,
        VK_RIGHT => KeyAction::Right,
        VK_HOME if ctrl => KeyAction::JumpTop,
        VK_HOME => KeyAction::Home,
        VK_END if ctrl => KeyAction::JumpBottom,
        VK_END => KeyAction::End,
        VK_UP => KeyAction::HistoryPrev,
        VK_DOWN => KeyAction::HistoryNext,
        VK_PRIOR => KeyAction::PageUp,
        VK_NEXT => KeyAction::PageDown,
        VK_TAB => KeyAction::NextChannel,
        0x56 if ctrl => KeyAction::Paste,
        _ => KeyAction::None,
    }
}

/// Longest message the editor accepts (ARK servers cut longer lines anyway).
pub const MAX_LEN: usize = 400;
const HISTORY_CAP: usize = 50;

/// One-line text editor with a caret and Up/Down recall of sent messages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineEditor {
    chars: Vec<char>,
    cursor: usize,
    history: Vec<String>,
    /// Index into `history` while recalling; `None` while editing a fresh line.
    recall: Option<usize>,
    draft: String,
}

impl LineEditor {
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn chars(&self) -> &[char] {
        &self.chars
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    pub fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
        self.recall = None;
    }

    pub fn insert(&mut self, c: char) {
        if self.chars.len() < MAX_LEN && !c.is_control() {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
        }
    }

    /// Pastes text, turning line breaks and tabs into spaces.
    pub fn insert_str(&mut self, s: &str) {
        for c in s.chars() {
            self.insert(if c.is_whitespace() { ' ' } else { c });
        }
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
        }
    }

    fn word_start(&self) -> usize {
        let mut i = self.cursor;
        while i > 0 && self.chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !self.chars[i - 1].is_whitespace() {
            i -= 1;
        }
        i
    }

    fn word_end(&self) -> usize {
        let n = self.chars.len();
        let mut i = self.cursor;
        while i < n && self.chars[i].is_whitespace() {
            i += 1;
        }
        while i < n && !self.chars[i].is_whitespace() {
            i += 1;
        }
        i
    }

    pub fn word_backspace(&mut self) {
        let start = self.word_start();
        self.chars.drain(start..self.cursor);
        self.cursor = start;
    }

    pub fn apply_motion(&mut self, a: KeyAction) {
        self.cursor = match a {
            KeyAction::Left => self.cursor.saturating_sub(1),
            KeyAction::Right => (self.cursor + 1).min(self.chars.len()),
            KeyAction::WordLeft => self.word_start(),
            KeyAction::WordRight => self.word_end(),
            KeyAction::Home => 0,
            KeyAction::End => self.chars.len(),
            _ => self.cursor,
        };
    }

    fn load(&mut self, s: &str) {
        self.chars = s.chars().collect();
        self.cursor = self.chars.len();
    }

    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let idx = match self.recall {
            None => {
                self.draft = self.text();
                self.history.len() - 1
            }
            Some(i) => i.saturating_sub(1),
        };
        self.recall = Some(idx);
        let s = self.history[idx].clone();
        self.load(&s);
    }

    pub fn history_next(&mut self) {
        let Some(i) = self.recall else { return };
        if i + 1 < self.history.len() {
            self.recall = Some(i + 1);
            let s = self.history[i + 1].clone();
            self.load(&s);
        } else {
            self.recall = None;
            let d = std::mem::take(&mut self.draft);
            self.load(&d);
        }
    }

    /// Takes the trimmed line (None when blank) and remembers it for Up recall.
    pub fn submit(&mut self) -> Option<String> {
        let line = self.text().trim().to_string();
        self.clear();
        self.draft.clear();
        if line.is_empty() {
            return None;
        }
        if self.history.last() != Some(&line) {
            self.history.push(line.clone());
            if self.history.len() > HISTORY_CAP {
                self.history.remove(0);
            }
        }
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(r: &mut KeyRouter, vk: usize, open: bool) -> Routed {
        r.route(WM_KEYDOWN, vk, open, false)
    }
    fn up(r: &mut KeyRouter, vk: usize, open: bool) -> Routed {
        r.route(WM_KEYUP, vk, open, false)
    }
    fn ch(r: &mut KeyRouter, c: char, open: bool) -> Routed {
        r.route(WM_CHAR, c as usize, open, false)
    }

    #[test]
    fn closed_chat_passes_everything() {
        let mut r = KeyRouter::default();
        assert_eq!(down(&mut r, 0x57, false), PASS);
        assert_eq!(ch(&mut r, 'w', false), PASS);
        assert_eq!(up(&mut r, 0x57, false), PASS);
        assert_eq!(r.route(WM_MOUSEWHEEL, 120 << 16, false, false), PASS);
    }

    #[test]
    fn opening_key_never_types_and_its_release_reaches_ark() {
        let mut r = KeyRouter::default();
        assert_eq!(down(&mut r, VK_RETURN, false), PASS, "ARK sees Enter and opens chat");
        r.on_open();
        assert_eq!(ch(&mut r, '\r', true), eat(KeyAction::None));
        assert_eq!(
            down(&mut r, VK_RETURN, true),
            eat(KeyAction::None),
            "auto-repeat does not submit"
        );
        assert_eq!(
            up(&mut r, VK_RETURN, true),
            PASS,
            "release goes to ARK, which saw the press"
        );
        // A letter bound to tribe chat: its WM_CHAR arrives after the chat opened.
        let mut r = KeyRouter::default();
        down(&mut r, 0x54, false);
        r.on_open();
        assert_eq!(ch(&mut r, 't', true), eat(KeyAction::None));
        assert_eq!(up(&mut r, 0x54, true), PASS);
        assert_eq!(down(&mut r, 0x54, true), eat(KeyAction::None));
        assert_eq!(ch(&mut r, 't', true), eat(KeyAction::Char('t')), "the next press types");
    }

    #[test]
    fn held_movement_key_stays_paired_while_typing() {
        let mut r = KeyRouter::default();
        down(&mut r, 0x57, false); // W held, walking
        r.on_open();
        assert!(down(&mut r, 0x57, true).consume, "auto-repeat W does not walk or type");
        assert_eq!(ch(&mut r, 'w', true), eat(KeyAction::None));
        assert_eq!(up(&mut r, 0x57, true), PASS, "ARK gets W up: no stuck walking");
        // Keys pressed inside the chat never leak their release, even after it closes.
        assert_eq!(down(&mut r, 0x41, true), eat(KeyAction::None));
        assert_eq!(ch(&mut r, 'a', true), eat(KeyAction::Char('a')));
        assert_eq!(down(&mut r, VK_RETURN, true), eat(KeyAction::Submit));
        assert_eq!(up(&mut r, 0x41, false), eat(KeyAction::None));
        assert_eq!(up(&mut r, VK_RETURN, false), eat(KeyAction::None));
        assert_eq!(down(&mut r, 0x41, false), PASS);
    }

    #[test]
    fn editing_keys_map_and_system_keys_pass() {
        let mut r = KeyRouter::default();
        r.on_open();
        let cases = [
            (VK_ESCAPE, false, KeyAction::Cancel),
            (VK_BACK, true, KeyAction::WordBackspace),
            (VK_LEFT, false, KeyAction::Left),
            (VK_RIGHT, true, KeyAction::WordRight),
            (VK_UP, false, KeyAction::HistoryPrev),
            (VK_PRIOR, false, KeyAction::PageUp),
            (VK_END, true, KeyAction::JumpBottom),
            (VK_HOME, true, KeyAction::JumpTop),
            (VK_TAB, false, KeyAction::NextChannel),
            (0x56, true, KeyAction::Paste),
        ];
        for (vk, ctrl, want) in cases {
            assert_eq!(r.route(WM_KEYDOWN, vk, true, ctrl), eat(want), "vk {vk:#x}");
            r.route(WM_KEYUP, vk, true, ctrl);
        }
        assert_eq!(
            r.route(WM_SYSKEYDOWN, VK_TAB, true, false),
            PASS,
            "Alt+Tab always works"
        );
        assert_eq!(
            r.route(WM_CHAR, 0x16, true, true),
            eat(KeyAction::None),
            "Ctrl+V's control char"
        );
        assert_eq!(
            r.route(WM_MOUSEWHEEL, ((-120i32 as u32 as usize) & 0xFFFF) << 16, true, false),
            eat(KeyAction::Wheel(-120))
        );
    }

    #[test]
    fn surrogate_pairs_and_focus_loss() {
        let mut r = KeyRouter::default();
        r.on_open();
        down(&mut r, 0x41, true);
        assert_eq!(r.route(WM_CHAR, 0xD83D, true, false), eat(KeyAction::None));
        assert_eq!(r.route(WM_CHAR, 0xDE00, true, false), eat(KeyAction::Char('😀')));
        down(&mut r, 0x57, false);
        r.route(WM_KILLFOCUS, 0, true, false);
        assert_eq!(up(&mut r, 0x41, true), PASS, "focus loss forgets captured keys");
    }

    #[test]
    fn editor_insert_delete_and_word_ops() {
        let mut e = LineEditor::default();
        e.insert_str("hello big\nworld");
        assert_eq!(e.text(), "hello big world");
        e.word_backspace();
        assert_eq!(e.text(), "hello big ");
        e.apply_motion(KeyAction::WordLeft);
        assert_eq!(e.cursor(), 6);
        e.apply_motion(KeyAction::Home);
        e.delete();
        e.insert('J');
        assert_eq!(e.text(), "Jello big ");
        e.apply_motion(KeyAction::End);
        e.backspace();
        e.apply_motion(KeyAction::WordLeft);
        e.apply_motion(KeyAction::WordRight);
        assert_eq!(e.cursor(), 9);
        e.apply_motion(KeyAction::Right);
        assert_eq!(e.cursor(), 9, "clamped at the end");
        for _ in 0..1000 {
            e.insert('x');
        }
        assert_eq!(e.chars().len(), MAX_LEN);
    }

    #[test]
    fn editor_history_recall_keeps_the_draft() {
        let mut e = LineEditor::default();
        assert_eq!(e.submit(), None, "blank lines are not sent");
        for m in ["one", "two", "two", "  three  "] {
            e.insert_str(m);
            assert!(e.submit().is_some());
        }
        e.insert_str("dra");
        e.history_prev();
        assert_eq!(e.text(), "three");
        e.history_prev();
        assert_eq!(e.text(), "two");
        e.history_prev();
        e.history_prev();
        assert_eq!(e.text(), "one", "stops at the oldest; duplicates collapse");
        e.history_next();
        e.history_next();
        e.history_next();
        assert_eq!(e.text(), "dra", "past the newest restores the draft");
        assert_eq!(e.cursor(), 3);
    }
}
