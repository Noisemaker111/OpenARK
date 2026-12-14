//! World-snapshot diff: two saves compared object by object (matched by class and full name path),
//! property by property, byte for byte. The 1:1 proof of a native module is "the world it saves is
//! the world stock saves"; this says where it is not.
use crate::Save;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub objects: (usize, usize),
    /// Classes whose object counts differ: (class, count in a, count in b).
    pub class_counts: Vec<(String, usize, usize)>,
    pub matched: usize,
    pub only_a: usize,
    pub only_b: usize,
    /// Matched objects with any property, extra data or location difference.
    pub changed: usize,
    /// `Class.Property` -> matched objects where it differs, most first.
    pub changed_props: Vec<(String, usize)>,
    /// Header fields that differ (game time, save count, data files, hibernation, embedded data).
    pub header: Vec<String>,
}

impl Report {
    pub fn identical(&self) -> bool {
        self.class_counts.is_empty() && self.only_a == 0 && self.only_b == 0 && self.changed == 0 && self.header.is_empty()
    }
}

fn key(s: &Save, i: usize) -> String {
    let o = &s.objects[i];
    let path: Vec<String> = o.names.iter().map(|n| s.name(*n)).collect();
    format!("{}|{}", s.name(o.class), path.join("."))
}

/// Compares `b` against `a`.
pub fn diff(a: &Save, b: &Save) -> Report {
    let mut r = Report { objects: (a.objects.len(), b.objects.len()), ..Report::default() };
    if a.game_time.to_bits() != b.game_time.to_bits() {
        r.header.push(format!("game time {} -> {}", a.game_time, b.game_time));
    }
    if a.save_count != b.save_count {
        r.header.push(format!("save count {} -> {}", a.save_count, b.save_count));
    }
    let files = |s: &Save| s.data_files.iter().map(|f| f.to_string_lossy()).collect::<Vec<_>>();
    if files(a) != files(b) {
        r.header.push("data files differ".into());
    }
    if a.hibernation != b.hibernation {
        r.header.push(format!("hibernation section {} B -> {} B", a.hibernation.len(), b.hibernation.len()));
    }
    if a.embedded != b.embedded {
        r.header.push("embedded data differs".into());
    }
    let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for o in &a.objects {
        counts.entry(a.name(o.class)).or_default().0 += 1;
    }
    for o in &b.objects {
        counts.entry(b.name(o.class)).or_default().1 += 1;
    }
    r.class_counts = counts.into_iter().filter(|(_, (x, y))| x != y).map(|(c, (x, y))| (c, x, y)).collect();
    r.class_counts.sort_by_key(|(_, x, y)| std::cmp::Reverse(x.abs_diff(*y)));
    // Duplicate keys (rare) pair up in order.
    let mut bk: HashMap<String, Vec<usize>> = HashMap::with_capacity(b.objects.len());
    for i in (0..b.objects.len()).rev() {
        bk.entry(key(b, i)).or_default().push(i);
    }
    let mut props: HashMap<String, usize> = HashMap::new();
    for i in 0..a.objects.len() {
        let Some(j) = bk.get_mut(&key(a, i)).and_then(Vec::pop) else {
            r.only_a += 1;
            continue;
        };
        r.matched += 1;
        let (oa, ob) = (&a.objects[i], &b.objects[j]);
        let class = a.name(oa.class);
        let mut changed = oa.extra != ob.extra || oa.location.map(|l| l.map(f32::to_bits)) != ob.location.map(|l| l.map(f32::to_bits));
        let pa: HashMap<(String, i32), &[u8]> = oa.properties.iter().map(|p| ((a.name(p.name), p.index), &p.value[..])).collect();
        let pb: HashMap<(String, i32), &[u8]> = ob.properties.iter().map(|p| ((b.name(p.name), p.index), &p.value[..])).collect();
        let mut names: Vec<&(String, i32)> = pa.keys().chain(pb.keys()).collect();
        names.sort();
        names.dedup();
        for k in names {
            if pa.get(k) != pb.get(k) {
                changed = true;
                *props.entry(format!("{class}.{}", k.0)).or_default() += 1;
            }
        }
        r.changed += usize::from(changed);
    }
    r.only_b = bk.values().map(Vec::len).sum();
    r.changed_props = props.into_iter().collect();
    r.changed_props.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_matches_itself_and_a_changed_value_shows_by_name() {
        let a = crate::tests::sample();
        assert!(diff(&a, &a).identical());
        let mut b = a.clone();
        b.objects[0].properties[0].value = 50f32.to_le_bytes().to_vec();
        b.game_time += 1.0;
        let r = diff(&a, &b);
        assert_eq!(r.changed, 1);
        assert_eq!(r.changed_props, vec![("Dodo_Character_BP_C.Health".to_string(), 1)]);
        assert_eq!(r.header.len(), 1);
        let mut c = a.clone();
        c.objects.pop();
        let r = diff(&a, &c);
        assert_eq!((r.only_a, r.only_b), (1, 0));
        assert_eq!(r.class_counts, vec![("Dodo_Character_BP_C".to_string(), 2, 1)]);
    }
}
