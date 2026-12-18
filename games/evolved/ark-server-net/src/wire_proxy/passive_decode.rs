//! Classification helpers for datagrams a passive decoder can attribute without a
//! verified schema. Everything here only *labels* evidence; it never invents a
//! layout or RPC table and never counts an undecoded payload as decoded.

/// SNS lead bytes for `ConnectionClosed` (`0x24`) / `NoConnection` (`0x25`).
const SNS_CONNECTION_CLOSED: u8 = 0x24;
const SNS_NO_CONNECTION: u8 = 0x25;

/// Event name for a repeated SNS close datagram, when `sns_session_seen` proves
/// this session is SNS-framed. The first close is consumed by the SNS transport
/// (which removes the session); stock clients then retransmit the same
/// zero-padded close frame, and without a live session the transport passes it
/// through. Feeding that frame to the UE packet decoder misreports it as a
/// missing trailing termination bit, because its last byte is zero padding.
/// Raw (non-SNS) sessions return `None` here: a `0x24` lead byte there is a UE
/// packet-id byte and must reach the packet decoder untouched.
pub(super) fn repeated_sns_close_kind(raw: &[u8], sns_session_seen: bool) -> Option<&'static str> {
    if !sns_session_seen {
        return None;
    }
    match raw.first() {
        Some(&SNS_CONNECTION_CLOSED) => Some("sns_connection_closed"),
        Some(&SNS_NO_CONNECTION) => Some("sns_no_connection"),
        _ => None,
    }
}

/// Precise reason for a content block whose class resolved to no verified
/// `RepLayout`/`ClassNetCache` in the stock or generated tables. A mod
/// Blueprint (archetype under `/Game/Mods/`, e.g. Structures Plus buffs whose
/// package schema the passive decoder does not load) is named as such instead
/// of looking like a decoder/cache bug; the payload stays `raw_undecoded`.
/// `schema_kind` is `"RepLayout"` or `"ClassNetCache"`.
pub(super) fn missing_schema_reason(schema_kind: &str, class_name: &str, archetype_path: Option<&str>) -> String {
    if class_name.is_empty() {
        format!(
            "no verified {schema_kind} for '<unnamed channel>' (no spawned archetype class); payload preserved undecoded"
        )
    } else if let Some(path) = archetype_path.filter(|p| p.starts_with("/Game/Mods/")) {
        format!(
            "mod class '{class_name}' has no verified {schema_kind} in stock/generated tables \
             (archetype {path}; mod package schema not loaded); payload preserved undecoded"
        )
    } else {
        format!(
            "no verified {schema_kind} for class '{class_name}' in stock/generated tables; payload preserved undecoded"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_sns_close_requires_a_seen_sns_session() {
        for (lead, name) in [(0x24, "sns_connection_closed"), (0x25, "sns_no_connection")] {
            let raw = [lead, 0x0d, 1, 2, 3, 4];
            assert_eq!(repeated_sns_close_kind(&raw, true), Some(name));
            // Raw sessions: a 0x24 lead is a UE packet-id byte, never SNS.
            assert_eq!(repeated_sns_close_kind(&raw, false), None);
        }
        assert_eq!(repeated_sns_close_kind(&[0x80, 1], true), None);
        assert_eq!(repeated_sns_close_kind(&[], true), None);
    }

    #[test]
    fn missing_schema_reason_distinguishes_mod_generic_and_unnamed() {
        let mod_reason = missing_schema_reason(
            "ClassNetCache",
            "Buff_StructuresPlus_GlobalBuff_C",
            Some("/Game/Mods/StructuresPlusMod/_Buffs/Buff_StructuresPlus_GlobalBuff.Buff_StructuresPlus_GlobalBuff_C"),
        );
        assert!(
            mod_reason.starts_with("mod class 'Buff_StructuresPlus_GlobalBuff_C'"),
            "{mod_reason}"
        );
        assert!(
            mod_reason.contains("no verified ClassNetCache in stock/generated tables"),
            "{mod_reason}"
        );
        assert!(mod_reason.contains("mod package schema not loaded"), "{mod_reason}");
        assert!(mod_reason.ends_with("payload preserved undecoded"), "{mod_reason}");

        let generic = missing_schema_reason("RepLayout", "BP_ForgePlus_C", None);
        assert_eq!(
            generic,
            "no verified RepLayout for class 'BP_ForgePlus_C' in stock/generated tables; payload preserved undecoded"
        );

        let unnamed = missing_schema_reason("RepLayout", "", Some("/Game/Maps/TheIsland"));
        assert!(unnamed.contains("'<unnamed channel>'"), "{unnamed}");
        assert!(unnamed.contains("no spawned archetype class"), "{unnamed}");
    }
}
