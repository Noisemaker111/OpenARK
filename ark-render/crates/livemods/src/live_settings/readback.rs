//! What the running game holds for every setting it was asked to take (`live-readback.json`).
use ark_contracts::kv::json_escape;
use ark_server_abi::reflect::{Scalar, Written};
use std::collections::BTreeMap;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Readback {
    /// Settings with a place in the game that was read.
    pub read: usize,
    /// Setting, property, wanted, held.
    pub differ: Vec<[String; 4]>,
    /// Settings another of our settings wrote over: setting, wanted, held, the other one.
    pub overridden: Vec<[String; 4]>,
    /// Settings with no place in the running game.
    pub nowhere: Vec<String>,
}

/// Judges every write against memory. `differs` gives what is there now when it is not what was asked for.
pub fn judge(written: &[Written], raw: Option<&BTreeMap<String, String>>, differs: impl Fn(&Written) -> Option<String>) -> Readback {
    let place = |w: &Written| (w.addr, match w.kind { Scalar::Bool(mask) => mask, _ => 0 });
    let last: BTreeMap<_, _> = written.iter().map(|w| (place(w), w)).collect();
    let mut out = Readback { read: last.len(), ..Default::default() };
    for w in written {
        let Some(got) = differs(w) else { continue };
        let by = last[&place(w)];
        if by.from != w.from && differs(by).is_none() {
            out.overridden.push([w.from.clone(), w.want.clone(), got, by.from.clone()]);
        } else {
            out.differ.push([w.from.clone(), w.label.clone(), w.want.clone(), got]);
        }
    }
    for list in [&mut out.differ, &mut out.overridden] {
        list.sort();
        list.dedup();
    }
    out.nowhere = raw
        .into_iter()
        .flat_map(|r| r.keys())
        .filter(|k| !k.starts_with("openark") && !written.iter().any(|w| w.from == **k))
        .cloned()
        .collect();
    out
}

impl Readback {
    /// `mtime` is the settings file this was read against.
    pub fn to_json(&self, mtime: (u64, u32)) -> String {
        let rows = |list: &[[String; 4]], keys: [&str; 4]| {
            let row = |r: &[String; 4]| {
                let cells: Vec<String> = keys.iter().zip(r).map(|(k, v)| format!("\"{k}\":\"{}\"", json_escape(v))).collect();
                format!("{{{}}}", cells.join(","))
            };
            list.iter().map(row).collect::<Vec<_>>().join(",")
        };
        let nowhere: Vec<String> = self.nowhere.iter().map(|k| format!("\"{}\"", json_escape(k))).collect();
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        format!(
            "{{\"mtime_s\":{},\"mtime_ns\":{},\"checked_at\":{at},\"read\":{},\"differ\":[{}],\"overridden\":[{}],\"nowhere\":[{}]}}\n",
            mtime.0,
            mtime.1,
            self.read,
            rows(&self.differ, ["setting", "property", "want", "got"]),
            rows(&self.overridden, ["setting", "want", "got", "by"]),
            nowhere.join(",")
        )
    }

    pub fn summary(&self) -> String {
        if self.differ.is_empty() {
            return format!("the game holds all {} settings it was given", self.read);
        }
        let list: Vec<String> = self.differ.iter().map(|[_, p, want, got]| format!("{p} is {got}, wanted {want}")).collect();
        format!("{} of {} settings are not what was asked for: {}", self.differ.len(), self.read, list.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrote(from: &str, label: &str, addr: usize, kind: Scalar, want: &str) -> Written {
        Written { from: from.into(), label: label.into(), addr, kind, want: want.into(), taken: true }
    }

    #[test]
    fn a_value_something_else_wrote_over_is_named_with_what_the_game_holds() {
        // Dec 28: the page said eggs hatch at 40x while ARK's own fetch had put 2x in the game.
        let (hatch, taming, tames, flags) = (2.0f32, 15.0f32, 5000i32, 0b10u8);
        let at = |p: *const f32| p as usize;
        let written = [
            wrote("egghatchspeedmultiplier", "EggHatchSpeedMultiplier", at(&hatch), Scalar::Float, "40.0"),
            wrote("tamingspeedmultiplier", "TamingSpeedMultiplier", at(&taming), Scalar::Float, "15"),
            wrote("maxtameddinos", "MaxTamedDinos", (&raw const tames) as usize, Scalar::Int, "5000.0"),
            wrote("serverhardcore", "bServerHardcore", (&raw const flags) as usize, Scalar::Bool(1), "False"),
            wrote("servercrosshair", "bServerCrosshair", (&raw const flags) as usize, Scalar::Bool(2), "true"),
        ];
        let raw: BTreeMap<String, String> = written.iter().map(|w| (w.from.clone(), w.want.clone())).chain([("ghostsetting".into(), "1".into()), ("openarkhiddenengrams".into(), "none".into())]).collect();
        let found = judge(&written, Some(&raw), |w| unsafe { w.differs() });
        assert_eq!(found.read, 5);
        assert_eq!(found.differ, [["egghatchspeedmultiplier", "EggHatchSpeedMultiplier", "40.0", "2"].map(String::from)]);
        assert_eq!(found.nowhere, ["ghostsetting"]);
        assert_eq!(found.summary(), "1 of 5 settings are not what was asked for: EggHatchSpeedMultiplier is 2, wanted 40.0");
        assert!(found.to_json((7, 9)).starts_with("{\"mtime_s\":7,\"mtime_ns\":9,"));
        assert!(found.to_json((7, 9)).contains("{\"setting\":\"egghatchspeedmultiplier\",\"property\":\"EggHatchSpeedMultiplier\",\"want\":\"40.0\",\"got\":\"2\"}"));
    }

    #[test]
    fn a_setting_another_of_ours_wrote_over_is_told_apart_from_one_the_game_changed() {
        let held = 6000i32;
        let addr = (&raw const held) as usize;
        let written = [
            wrote("maxstructuresinrange", "TheMaxStructuresInRange", addr, Scalar::Int, "1300"),
            wrote("newmaxstructuresinrange", "TheMaxStructuresInRange", addr, Scalar::Int, "6000"),
        ];
        let found = judge(&written, None, |w| unsafe { w.differs() });
        assert!(found.differ.is_empty());
        assert_eq!(found.overridden, [["maxstructuresinrange", "1300", "6000", "newmaxstructuresinrange"].map(String::from)]);
    }
}
