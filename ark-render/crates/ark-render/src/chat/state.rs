//! Chat state: history with cached wrapped layout, scroll, input box and outgoing messages.
//! Pure (no game calls); `chat::mod` feeds it hooks, window messages and frame times.

use std::collections::VecDeque;

use super::input::{KeyAction, KeyRouter, LineEditor};
use super::model::{Channel, ChatLine};
use super::scroll::Scroll;
use super::wrap::{self, Measure, Row};

/// Lines kept in memory (oldest dropped first; the view never jumps when they go).
pub const HISTORY_CAP: usize = 300;
/// Rows the mouse wheel moves per notch.
const WHEEL_ROWS: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LayoutKey {
    width: i32,
    scale_milli: i32,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub line: ChatLine,
    /// Arrival time in seconds (chat clock).
    pub at: f64,
    pub rows: Vec<Row>,
    key: Option<LayoutKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub text: String,
    pub channel: Channel,
}

#[derive(Debug)]
pub struct ChatState {
    pub entries: VecDeque<Entry>,
    pub scroll: Scroll,
    pub editor: LineEditor,
    pub router: KeyRouter,
    pub open: bool,
    pub channel: Channel,
    pub outbox: Vec<Outgoing>,
    /// Last keypress time, so the caret stays solid while typing.
    pub last_key_at: f64,
    /// Previous frame time, for the scroll easing step.
    pub last_frame: f64,
    /// Row height and history viewport height from the last layout.
    pub row_h: f32,
    pub view_h: f32,
    /// Lines pushed since the last layout pass (their height feeds the scroll model).
    unlaid: usize,
}

impl Default for ChatState {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            scroll: Scroll::default(),
            editor: LineEditor::default(),
            router: KeyRouter::default(),
            open: false,
            channel: Channel::Global,
            outbox: Vec::new(),
            last_key_at: 0.0,
            last_frame: 0.0,
            row_h: 20.0,
            view_h: 0.0,
            unlaid: 0,
        }
    }
}

/// Vertical gap between two messages, in rows.
pub const ENTRY_GAP_ROWS: f32 = 0.18;

impl ChatState {
    pub fn push(&mut self, line: ChatLine, now: f64) {
        self.entries.push_back(Entry {
            line,
            at: now,
            rows: Vec::new(),
            key: None,
        });
        self.unlaid = (self.unlaid + 1).min(HISTORY_CAP);
        while self.entries.len() > HISTORY_CAP {
            self.entries.pop_front();
        }
    }

    pub fn entry_height(&self, e: &Entry) -> f32 {
        (e.rows.len().max(1) as f32 + ENTRY_GAP_ROWS) * self.row_h
    }

    pub fn content_height(&self) -> f32 {
        self.entries.iter().map(|e| self.entry_height(e)).sum()
    }

    /// Wraps any line not laid out for this width/scale, then feeds new lines' height to the
    /// scroll model and refreshes its range.
    pub fn layout(&mut self, width: f32, scale: f32, row_h: f32, view_h: f32, measure: Measure) {
        let key = LayoutKey {
            width: width.round() as i32,
            scale_milli: (scale * 1000.0).round() as i32,
        };
        self.row_h = row_h;
        self.view_h = view_h;
        for e in self.entries.iter_mut() {
            if e.key != Some(key) {
                e.rows = wrap::wrap(&e.line.spans(), width, 0.0, measure);
                e.key = Some(key);
            }
        }
        if self.unlaid > 0 {
            let n = self.unlaid.min(self.entries.len());
            let added: f32 = self.entries.iter().rev().take(n).map(|e| self.entry_height(e)).sum();
            self.scroll.on_added(added, n as u32);
            self.unlaid = 0;
        }
        self.scroll.set_extent(self.content_height(), view_h);
    }

    pub fn open(&mut self, channel: Channel, now: f64) {
        if !self.open {
            self.router.on_open();
        }
        self.open = true;
        self.channel = channel;
        self.last_key_at = now;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.scroll.jump_bottom();
    }

    /// Applies one routed key action. `paste` is the clipboard text for [`KeyAction::Paste`].
    pub fn apply(&mut self, action: KeyAction, now: f64, paste: Option<&str>) {
        if !self.open {
            return;
        }
        if action != KeyAction::None {
            self.last_key_at = now;
        }
        let page = (self.view_h - self.row_h).max(self.row_h);
        match action {
            KeyAction::None => {}
            KeyAction::Char(c) => self.editor.insert(c),
            KeyAction::Backspace => self.editor.backspace(),
            KeyAction::WordBackspace => self.editor.word_backspace(),
            KeyAction::Delete => self.editor.delete(),
            KeyAction::Left
            | KeyAction::Right
            | KeyAction::WordLeft
            | KeyAction::WordRight
            | KeyAction::Home
            | KeyAction::End => self.editor.apply_motion(action),
            KeyAction::HistoryPrev => self.editor.history_prev(),
            KeyAction::HistoryNext => self.editor.history_next(),
            KeyAction::PageUp => self.scroll.scroll_by(page),
            KeyAction::PageDown => self.scroll.scroll_by(-page),
            KeyAction::JumpTop => self.scroll.jump_top(),
            KeyAction::JumpBottom => self.scroll.jump_bottom(),
            KeyAction::Wheel(d) => self.scroll.scroll_by(d as f32 / 120.0 * WHEEL_ROWS * self.row_h),
            KeyAction::NextChannel => self.channel = self.channel.next_send(),
            KeyAction::Paste => self.editor.insert_str(paste.unwrap_or("")),
            KeyAction::Cancel => {
                self.editor.clear();
                self.close();
            }
            KeyAction::Submit => {
                if let Some(text) = self.editor.submit() {
                    if is_clear_command(&text) {
                        self.entries.clear();
                        self.unlaid = 0;
                        self.scroll = Scroll::default();
                    } else {
                        self.outbox.push(Outgoing {
                            text,
                            channel: self.channel,
                        });
                    }
                }
                self.close();
            }
        }
    }
}

/// ARK's own chat clears its box on `\cls` (UUI_ChatBox::ParseText); `/cls` and `/clear` too.
pub fn is_clear_command(text: &str) -> bool {
    matches!(text.trim().to_ascii_lowercase().as_str(), "\\cls" | "/cls" | "/clear")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::wrap::fixed_measure;

    fn line(body: &str) -> ChatLine {
        ChatLine {
            channel: Channel::Global,
            sender: String::new(),
            steam_name: "Jon".into(),
            body: body.into(),
            color: None,
        }
    }

    fn laid(st: &mut ChatState) {
        st.layout(300.0, 1.0, 20.0, 200.0, &fixed_measure);
    }

    #[test]
    fn new_lines_wrap_once_and_feed_the_scroll_model() {
        let mut st = ChatState::default();
        for i in 0..30 {
            st.push(line(&format!("message {i}")), i as f64);
        }
        laid(&mut st);
        assert!(st.entries.iter().all(|e| e.rows.len() == 1));
        let h = st.content_height();
        assert!((h - 30.0 * 20.0 * (1.0 + ENTRY_GAP_ROWS)).abs() < 0.01);
        assert!(st.scroll.stuck());
        assert!((st.scroll.max() - (h - 200.0)).abs() < 0.01);
        // Scroll up, then a long message arrives: the view holds and counts it.
        st.open(Channel::Global, 31.0);
        st.apply(KeyAction::Wheel(120), 31.0, None);
        let before = st.scroll.target;
        st.push(line(&"word ".repeat(30)), 32.0);
        laid(&mut st);
        let added = st.entry_height(st.entries.back().unwrap());
        assert!(st.entries.back().unwrap().rows.len() > 1, "wrapped");
        assert!((st.scroll.target - (before + added)).abs() < 0.01);
        assert_eq!(st.scroll.unseen, 1);
    }

    #[test]
    fn resize_rewraps_every_line() {
        let mut st = ChatState::default();
        st.push(line(&"abc ".repeat(20)), 0.0);
        laid(&mut st);
        let wide = st.entries[0].rows.len();
        st.layout(120.0, 1.0, 20.0, 200.0, &fixed_measure);
        assert!(st.entries[0].rows.len() > wide);
    }

    #[test]
    fn history_cap_drops_oldest() {
        let mut st = ChatState::default();
        for i in 0..(HISTORY_CAP + 25) {
            st.push(line(&i.to_string()), 0.0);
        }
        assert_eq!(st.entries.len(), HISTORY_CAP);
        assert_eq!(st.entries[0].line.body, "25");
        laid(&mut st);
        assert!(st.scroll.stuck());
    }

    #[test]
    fn typing_submit_tab_cancel_and_clear() {
        let mut st = ChatState::default();
        st.apply(KeyAction::Char('x'), 0.0, None);
        assert!(st.editor.is_empty(), "closed chat ignores keys");
        st.open(Channel::Tribe, 1.0);
        for c in "hi".chars() {
            st.apply(KeyAction::Char(c), 1.0, None);
        }
        st.apply(KeyAction::NextChannel, 1.0, None);
        st.apply(KeyAction::Paste, 1.0, Some(" all\r\n"));
        st.apply(KeyAction::Submit, 2.0, None);
        assert!(!st.open);
        assert_eq!(
            st.outbox,
            vec![Outgoing {
                text: "hi all".into(),
                channel: Channel::Alliance
            }]
        );
        st.open(Channel::Global, 3.0);
        st.apply(KeyAction::Char('z'), 3.0, None);
        st.apply(KeyAction::Cancel, 3.0, None);
        assert!(!st.open && st.editor.is_empty() && st.outbox.len() == 1);
        st.push(line("old"), 4.0);
        st.open(Channel::Global, 5.0);
        for c in "\\cls".chars() {
            st.apply(KeyAction::Char(c), 5.0, None);
        }
        st.apply(KeyAction::Submit, 5.0, None);
        assert!(st.entries.is_empty());
        assert_eq!(st.outbox.len(), 1, "\\cls is local");
        assert!(is_clear_command(" /CLEAR "));
    }

    #[test]
    fn closing_returns_to_the_newest_line() {
        let mut st = ChatState::default();
        for i in 0..40 {
            st.push(line(&i.to_string()), 0.0);
        }
        laid(&mut st);
        st.open(Channel::Global, 0.0);
        st.apply(KeyAction::PageUp, 0.0, None);
        assert!(!st.scroll.stuck());
        st.apply(KeyAction::Cancel, 0.0, None);
        assert!(st.scroll.stuck());
    }
}
