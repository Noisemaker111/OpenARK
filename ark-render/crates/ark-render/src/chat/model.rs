//! Chat lines, channels and their ARK-style colours.

use super::markup::{self, Span, SpanStyle};
use crate::hud::canvas::Color;

/// Where a line came from. Send channels map to `EChatSendMode` (PDB: GlobalChat 0,
/// GlobalTribeChat 1, LocalChat 2, AllianceChat 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Channel {
    Global,
    Tribe,
    Alliance,
    Local,
    Radio,
    /// Server / admin broadcasts (`AShooterHUD::ReceivedServerChatMessage`).
    Server,
}

impl Channel {
    /// From `FChatMessage::ChatType` (`EChatType`: Global 0, Proximity 1, Radio 2, GlobalTribe 3,
    /// Alliance 4); unknown values read as global.
    pub fn from_chat_type(chat_type: u8) -> Self {
        match chat_type {
            0 => Self::Global,
            1 => Self::Local,
            2 => Self::Radio,
            3 => Self::Tribe,
            4 => Self::Alliance,
            _ => Self::Global,
        }
    }

    pub fn from_send_mode(mode: u8) -> Self {
        match mode {
            1 => Self::Tribe,
            2 => Self::Local,
            3 => Self::Alliance,
            _ => Self::Global,
        }
    }

    /// `EChatSendMode` value for sending on this channel (receive-only channels send global).
    pub fn send_mode(self) -> u32 {
        match self {
            Self::Tribe => 1,
            Self::Local => 2,
            Self::Alliance => 3,
            _ => 0,
        }
    }

    /// Tab order in the input box, like ARK's SwitchChatMode.
    pub fn next_send(self) -> Self {
        match self {
            Self::Global => Self::Tribe,
            Self::Tribe => Self::Alliance,
            Self::Alliance => Self::Local,
            _ => Self::Global,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Global => "GLOBAL",
            Self::Tribe => "TRIBE",
            Self::Alliance => "ALLIANCE",
            Self::Local => "LOCAL",
            Self::Radio => "RADIO",
            Self::Server => "SERVER",
        }
    }

    /// Prefix shown before the sender for non-global lines.
    pub fn tag(self) -> Option<&'static str> {
        match self {
            Self::Global => None,
            Self::Tribe => Some("[Tribe] "),
            Self::Alliance => Some("[Alliance] "),
            Self::Local => Some("[Local] "),
            Self::Radio => Some("[Radio] "),
            Self::Server => Some("[Server] "),
        }
    }

    /// Sender-name colour.
    pub fn name_color(self) -> Color {
        match self {
            Self::Global => Color::hex(0x88E9FF, 1.0),
            Self::Tribe => Color::hex(0x7CF57C, 1.0),
            Self::Alliance => Color::hex(0xFFC85A, 1.0),
            Self::Local => Color::hex(0xC9D6DB, 1.0),
            Self::Radio => Color::hex(0xC9A0FF, 1.0),
            Self::Server => Color::hex(0xFFD54A, 1.0),
        }
    }

    /// Message text colour.
    pub fn body_color(self) -> Color {
        match self {
            Self::Global => Color::hex(0xFFFFFF, 1.0),
            Self::Tribe => Color::hex(0xDDFFDD, 1.0),
            Self::Alliance => Color::hex(0xFFF1D6, 1.0),
            Self::Local => Color::hex(0xE4E9EB, 1.0),
            Self::Radio => Color::hex(0xEBDDFF, 1.0),
            Self::Server => Color::hex(0xFFF3C4, 1.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChatLine {
    pub channel: Channel,
    /// Character name (`FChatMessage::SenderName`).
    pub sender: String,
    /// Steam name (`SenderSteamName`), shown first like ARK does.
    pub steam_name: String,
    pub body: String,
    /// Server message colour (`FLinearColor`) when the server sent one.
    pub color: Option<Color>,
}

impl ChatLine {
    /// "Steam (Character)" like ARK's chat, or whichever name exists.
    pub fn display_name(&self) -> String {
        let (s, c) = (self.steam_name.trim(), self.sender.trim());
        match (s.is_empty(), c.is_empty()) {
            (false, false) if !s.eq_ignore_ascii_case(c) => format!("{s} ({c})"),
            (false, _) => s.to_string(),
            (true, false) => c.to_string(),
            (true, true) => String::new(),
        }
    }

    /// Styled spans: channel tag, bold sender, then the parsed message body.
    pub fn spans(&self) -> Vec<Span> {
        let mut out = Vec::new();
        let tag_style = SpanStyle {
            color: Some(self.channel.name_color().with_alpha(0.85)),
            ..Default::default()
        };
        if let Some(tag) = self.channel.tag() {
            out.push(Span::new(tag, tag_style));
        }
        let name = self.display_name();
        if !name.is_empty() {
            let style = SpanStyle {
                color: Some(self.channel.name_color()),
                bold: true,
                ..Default::default()
            };
            out.push(Span::new(format!("{name}: "), style));
        }
        let body_color = self.color.unwrap_or(self.channel.body_color());
        for mut span in markup::parse(&self.body) {
            span.style.color = Some(span.style.color.unwrap_or(body_color));
            out.push(span);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(channel: Channel, steam: &str, name: &str, body: &str) -> ChatLine {
        ChatLine {
            channel,
            sender: name.into(),
            steam_name: steam.into(),
            body: body.into(),
            color: None,
        }
    }

    #[test]
    fn channels_map_from_pdb_enums_and_cycle() {
        assert_eq!(Channel::from_chat_type(3), Channel::Tribe);
        assert_eq!(Channel::from_chat_type(1), Channel::Local);
        assert_eq!(Channel::from_chat_type(4), Channel::Alliance);
        assert_eq!(Channel::from_chat_type(9), Channel::Global);
        for c in [Channel::Global, Channel::Tribe, Channel::Alliance, Channel::Local] {
            assert_eq!(Channel::from_send_mode(c.send_mode() as u8), c);
        }
        let mut c = Channel::Global;
        let mut seen = vec![];
        for _ in 0..4 {
            seen.push(c);
            c = c.next_send();
        }
        assert_eq!(
            seen,
            [Channel::Global, Channel::Tribe, Channel::Alliance, Channel::Local]
        );
        assert_eq!(c, Channel::Global);
        assert_eq!(Channel::Server.send_mode(), 0, "receive-only channels send global");
    }

    #[test]
    fn display_name_matches_ark() {
        assert_eq!(
            line(Channel::Global, "Jon", "Rex Tamer", "").display_name(),
            "Jon (Rex Tamer)"
        );
        assert_eq!(line(Channel::Global, "Jon", "jon", "").display_name(), "Jon");
        assert_eq!(line(Channel::Global, "", "Rex", "").display_name(), "Rex");
        assert_eq!(line(Channel::Server, "", "", "").display_name(), "");
    }

    #[test]
    fn spans_carry_tag_name_and_coloured_body() {
        let l = line(Channel::Tribe, "Jon", "Rex", "hi **all**");
        let s = l.spans();
        assert_eq!(s[0].text, "[Tribe] ");
        assert_eq!(s[1].text, "Jon (Rex): ");
        assert!(s[1].style.bold);
        assert_eq!(s[2].text, "hi ");
        assert_eq!(s[2].style.color, Some(Channel::Tribe.body_color()));
        assert!(s[3].style.bold && s[3].text == "all");
        let mut server = line(Channel::Server, "", "", r#"<RichColor Color="1,0,0,1">wipe</> soon"#);
        server.color = Some(Color::hex(0x00FF00, 1.0));
        let s = server.spans();
        assert_eq!(s[0].text, "[Server] ");
        assert_eq!(
            s[1].style.color,
            Some(Color::rgba(1.0, 0.0, 0.0, 1.0)),
            "RichColor wins"
        );
        assert_eq!(
            s[2].style.color,
            Some(Color::hex(0x00FF00, 1.0)),
            "server colour for the rest"
        );
    }
}
