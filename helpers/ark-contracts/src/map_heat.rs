//! `mapheat` wire contract: the map asks the server where the live wild dinos are, and the server
//! answers with real counts.
//!
//! - Client: `arkmods mapheat <species>`, or `*` for every species.
//! - Server: `mapheat <seq> <part>/<parts> <chunk>`, each one RPC of at most `MAX_WIRE_LEN` bytes.
//!
//! The joined chunks are `<selected>|<name>:<count>:<class path>,...|<iy>:<ix>*<n>,...;<iy>:...`: the species
//! asked for, every wild species alive with its total, and how many of the selected ones stand in
//! each `CELL_CM` square (`ix = floor(x / CELL_CM)`, `iy = floor(y / CELL_CM)`). Spaces travel as
//! `~`, so no chunk ever starts or ends on whitespace.

use crate::map_social::MAX_WIRE_LEN;

pub const VERB: &str = "mapheat";
/// Side of one counted square, in Unreal units (100 m).
pub const CELL_CM: f32 = 10_000.0;
/// The `selected` value that counts every species.
pub const ALL: &str = "*";
const MAX_NAME_CHARS: usize = 40;
const MAX_PARTS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeciesCount {
    pub name: String,
    pub count: u32,
    /// Blueprint class path, for ARK's own species icon; empty when unknown.
    pub path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeatCell {
    pub ix: i16,
    pub iy: i16,
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeatData {
    pub selected: String,
    /// Every wild species alive, most numerous first.
    pub species: Vec<SpeciesCount>,
    /// Sorted by `(iy, ix)`.
    pub cells: Vec<HeatCell>,
}

impl HeatData {
    /// How many wild dinos `selected` covers.
    pub fn selected_total(&self) -> u32 {
        self.species
            .iter()
            .filter(|s| self.selected == ALL || s.name == self.selected)
            .map(|s| s.count)
            .sum()
    }
}

/// The species name as it travels and is compared: no separator characters, no doubled spaces.
pub fn clean_species(raw: &str) -> String {
    let kept: String = raw
        .chars()
        .filter(|c| !matches!(c, '"' | '\\' | '|' | ';' | ':' | ',' | '*' | '~') && !c.is_control())
        .collect();
    let joined = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(MAX_NAME_CHARS).collect::<String>().trim_end().to_string()
}

/// An object path holds none of the separators; anything that does is dropped rather than sent.
fn clean_path(path: &str) -> &str {
    if path.contains(|c: char| matches!(c, '|' | ';' | ':' | ',') || c.is_whitespace()) { "" } else { path }
}

fn pack(name: &str) -> String {
    name.replace(' ', "~")
}

fn unpack(name: &str) -> String {
    name.replace('~', " ")
}

/// The request's text after `arkmods `.
pub fn encode_request(selected: &str) -> String {
    let sel = if selected == ALL { ALL.to_string() } else { pack(&clean_species(selected)) };
    format!("{VERB} {sel}")
}

/// The species a `mapheat <arg>` request names.
pub fn parse_request(arg: &str) -> Option<String> {
    let arg = arg.trim();
    if arg == ALL {
        return Some(ALL.to_string());
    }
    if arg.is_empty() || arg.contains(char::is_whitespace) {
        return None;
    }
    let name = clean_species(&unpack(arg));
    (!name.is_empty()).then_some(name)
}

fn payload(data: &HeatData) -> String {
    let selected = if data.selected == ALL { ALL.to_string() } else { pack(&data.selected) };
    let species = data
        .species
        .iter()
        .map(|s| format!("{}:{}:{}", pack(&s.name), s.count, clean_path(&s.path)))
        .collect::<Vec<_>>()
        .join(",");
    let mut rows = String::new();
    let mut row = None;
    for c in &data.cells {
        if row == Some(c.iy) {
            rows.push(',');
        } else {
            if row.is_some() {
                rows.push(';');
            }
            rows.push_str(&format!("{}:", c.iy));
            row = Some(c.iy);
        }
        rows.push_str(&format!("{}*{}", c.ix, c.count));
    }
    format!("{selected}|{species}|{rows}")
}

/// The answer as `mapheat ...` messages, each within one RPC.
pub fn encode(seq: u32, data: &HeatData) -> Vec<String> {
    let body = payload(data);
    // Room for "mapheat 4294967295 128/128 ".
    let room = MAX_WIRE_LEN - 32;
    let mut chunks = Vec::new();
    let mut rest = body.as_str();
    while !rest.is_empty() {
        let mut cut = rest.len().min(room);
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let (head, tail) = rest.split_at(cut);
        chunks.push(head);
        rest = tail;
    }
    let n = chunks.len();
    chunks.iter().enumerate().map(|(i, c)| format!("{VERB} {seq} {}/{n} {c}", i + 1)).collect()
}

fn parse_payload(body: &str) -> Option<HeatData> {
    let mut fields = body.splitn(3, '|');
    let (selected, species, rows) = (fields.next()?, fields.next()?, fields.next()?);
    let selected = unpack(selected);
    let species = species
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|s| {
            let mut it = s.split(':');
            let (name, count, path) = (it.next()?, it.next()?, it.next()?);
            Some(SpeciesCount { name: unpack(name), count: count.parse().ok()?, path: path.to_string() })
        })
        .collect::<Option<Vec<_>>>()?;
    let mut cells = Vec::new();
    for row in rows.split(';').filter(|r| !r.is_empty()) {
        let (iy, list) = row.split_once(':')?;
        let iy = iy.parse().ok()?;
        for cell in list.split(',') {
            let (ix, count) = cell.split_once('*')?;
            cells.push(HeatCell { ix: ix.parse().ok()?, iy, count: count.parse().ok()? });
        }
    }
    let data = HeatData { selected, species, cells };
    // A lost or garbled chunk must never pass for a smaller population.
    let in_cells: u64 = data.cells.iter().map(|c| u64::from(c.count)).sum();
    (in_cells == u64::from(data.selected_total())).then_some(data)
}

/// Joins the parts of one answer as they arrive.
#[derive(Clone, Debug, Default)]
pub struct Assembler {
    seq: u32,
    parts: Vec<Option<String>>,
}

impl Assembler {
    /// Takes the text after `mapheat `; returns the answer once its last part is in.
    pub fn push(&mut self, arg: &str) -> Option<HeatData> {
        let mut it = arg.splitn(3, ' ');
        let seq: u32 = it.next()?.parse().ok()?;
        let (i, n) = it.next()?.split_once('/')?;
        let (i, n): (usize, usize) = (i.parse().ok()?, n.parse().ok()?);
        let chunk = it.next()?;
        if i == 0 || i > n || n > MAX_PARTS {
            return None;
        }
        if seq != self.seq || self.parts.len() != n {
            self.seq = seq;
            self.parts = vec![None; n];
        }
        self.parts[i - 1] = Some(chunk.to_string());
        if self.parts.iter().any(Option::is_none) {
            return None;
        }
        let body: String = std::mem::take(&mut self.parts).into_iter().flatten().collect();
        parse_payload(&body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(cells: i16) -> HeatData {
        let cells: Vec<HeatCell> = (0..cells)
            .flat_map(|iy| (-3..3).map(move |ix| HeatCell { ix, iy: iy - 40, count: 2 }))
            .collect();
        let total = cells.iter().map(|c| c.count).sum();
        HeatData {
            selected: "Ankylosaurus".into(),
            species: vec![
                SpeciesCount { name: "Alpha Raptor Ω".into(), count: 900, path: "/Game/A.A_C".into() },
                SpeciesCount { name: "Ankylosaurus".into(), count: total, path: "/Game/A.A_C".into() },
            ],
            cells,
        }
    }

    #[test]
    fn a_large_answer_splits_into_rpcs_and_joins_back_exactly() {
        let data = sample(80);
        let msgs = encode(7, &data);
        assert!(msgs.len() > 1);
        assert!(msgs.iter().all(|m| m.len() <= MAX_WIRE_LEN && m.trim() == m));
        let mut a = Assembler::default();
        let got: Vec<_> = msgs.iter().filter_map(|m| a.push(m.strip_prefix("mapheat ").unwrap())).collect();
        assert_eq!(got, vec![data]);
    }

    #[test]
    fn a_missing_part_never_reads_as_fewer_dinos() {
        let msgs = encode(1, &sample(80));
        let mut a = Assembler::default();
        for m in msgs.iter().skip(1) {
            assert_eq!(a.push(m.strip_prefix("mapheat ").unwrap()), None);
        }
        // The next answer is not joined to what was left of this one.
        let small = sample(1);
        let next = encode(2, &small);
        assert_eq!(a.push(next[0].strip_prefix("mapheat ").unwrap()), Some(small));
    }

    #[test]
    fn counts_that_do_not_add_up_are_refused() {
        let mut data = sample(1);
        data.cells.pop();
        let msgs = encode(1, &data);
        assert_eq!(Assembler::default().push(msgs[0].strip_prefix("mapheat ").unwrap()), None);
    }

    #[test]
    fn nothing_alive_is_an_answer_not_silence() {
        let data = HeatData { selected: ALL.into(), species: Vec::new(), cells: Vec::new() };
        let msgs = encode(1, &data);
        assert_eq!(Assembler::default().push(msgs[0].strip_prefix("mapheat ").unwrap()), Some(data));
    }

    #[test]
    fn requests_carry_names_with_spaces() {
        assert_eq!(encode_request("Dire Bear"), "mapheat Dire~Bear");
        assert_eq!(parse_request("Dire~Bear"), Some("Dire Bear".to_string()));
        assert_eq!(parse_request(ALL), Some(ALL.to_string()));
        assert_eq!(parse_request("a b"), None);
    }
}
