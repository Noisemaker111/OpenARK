//! Compact UE 4.5 / ASE name table preserving exact serialized `ArkStr` forms (narrow or UTF-16)
//! while providing O(1) ASCII case-insensitive `FName` lookup.
//!
//! `.ark` v9 saves index the name table starting at 1 (`NameRef.index >= 1`). Keeping the exact
//! original table order and raw `ArkStr` encodings guarantees byte-identical `.ark` round-trips.

use std::collections::HashMap;
use std::mem::size_of;
use ue_archive::{ArkStr, NameRef};

/// Interned name table shared by `ObjectStore` and `SaveLoader`.
#[derive(Clone, Debug, Default)]
pub struct NameTable {
    entries: Vec<ArkStr>,
    /// Lowercased ASCII/UTF-8 text -> 1-based index into `entries`.
    index: HashMap<String, i32>,
    none_index: Option<i32>,
}

impl NameTable {
    /// Creates an empty name table with `None` pre-interned at index 1 (standard `.ark` v9 layout).
    pub fn new() -> Self {
        let mut t = Self::default();
        t.intern("None");
        t
    }

    /// Builds a name table from an existing `.ark` v9 save's name table, preserving exact indices
    /// and raw `ArkStr` variants for byte-identical round-tripping.
    pub fn from_save_names(names: Vec<ArkStr>) -> Self {
        let mut index = HashMap::with_capacity(names.len());
        let mut none_index = None;
        for (i, s) in names.iter().enumerate() {
            let idx = i32::try_from(i + 1).expect("name table index fits in i32");
            if none_index.is_none() && s.is_ascii("None") {
                none_index = Some(idx);
            }
            index.entry(s.to_string_lossy().to_ascii_lowercase()).or_insert(idx);
        }
        Self { entries: names, index, none_index }
    }

    /// Number of unique name entries in the table.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Raw slice of `ArkStr` entries in 1-based table order (for `.ark` v9 export).
    pub fn entries(&self) -> &[ArkStr] {
        &self.entries
    }

    /// Interns `name` (case-insensitive match against existing entries, matching UE4 `FName`).
    pub fn intern(&mut self, name: &str) -> NameRef {
        let key = name.to_ascii_lowercase();
        if let Some(&idx) = self.index.get(&key) {
            return NameRef { index: idx, instance: 0 };
        }
        let ark = ArkStr::new(name);
        let idx = i32::try_from(self.entries.len() + 1).expect("name table index fits in i32");
        if self.none_index.is_none() && ark.is_ascii("None") {
            self.none_index = Some(idx);
        }
        self.entries.push(ark);
        self.index.insert(key, idx);
        NameRef { index: idx, instance: 0 }
    }

    /// Interns a name with an explicit UE4 `FName` instance suffix (`instance > 0` => `_<N-1>`).
    pub fn intern_with_instance(&mut self, base: &str, instance: i32) -> NameRef {
        let mut r = self.intern(base);
        r.instance = instance;
        r
    }

    /// Looks up an existing name without mutating the table (case-insensitive).
    pub fn find(&self, name: &str) -> Option<NameRef> {
        let key = name.to_ascii_lowercase();
        self.index.get(&key).map(|&index| NameRef { index, instance: 0 })
    }

    /// Returns the `NameRef` for `None` (interning it if missing).
    pub fn none_ref_mut(&mut self) -> NameRef {
        if let Some(idx) = self.none_index {
            NameRef { index: idx, instance: 0 }
        } else {
            self.intern("None")
        }
    }

    /// Returns the `NameRef` for `None` if present, else `{0, 0}` (matching `ark_save::write`).
    pub fn none_ref(&self) -> NameRef {
        self.none_index.map_or(NameRef { index: 0, instance: 0 }, |index| NameRef { index, instance: 0 })
    }

    /// Returns true if `r` refers to `None` with instance 0.
    pub fn is_none(&self, r: NameRef) -> bool {
        r.instance == 0 && self.raw(r).is_some_and(|s| s.is_ascii("None"))
    }

    /// Resolves `r` to its underlying raw `ArkStr` entry (ignoring `instance`).
    pub fn raw(&self, r: NameRef) -> Option<&ArkStr> {
        usize::try_from(r.index.checked_sub(1)?).ok().and_then(|i| self.entries.get(i))
    }

    /// Resolves `r` to its display string (`Base` or `Base_<instance-1>`).
    pub fn resolve(&self, r: NameRef) -> String {
        let base = self.raw(r).map_or_else(|| format!("?{}", r.index), ArkStr::to_string_lossy);
        if r.instance > 0 { format!("{base}_{}", r.instance - 1) } else { base }
    }

    /// True if `r` (ignoring `instance`) equals `text` ASCII case-insensitively.
    pub fn eq_base_ignore_ascii_case(&self, r: NameRef, text: &str) -> bool {
        self.raw(r).is_some_and(|s| s.eq_ignore_ascii_case(text))
    }

    /// Approximate heap footprint of this name table in bytes.
    pub fn heap_bytes(&self) -> usize {
        let entries_vec = self.entries.capacity() * size_of::<ArkStr>();
        let entries_data: usize = self.entries.iter().map(|s| match s {
            ArkStr::Empty => 0,
            ArkStr::Narrow(b) => b.capacity(),
            ArkStr::Wide(u) => u.capacity() * 2,
        }).sum();
        let map_buckets = self.index.capacity() * (size_of::<String>() + size_of::<i32>() + 8);
        let map_keys: usize = self.index.keys().map(String::capacity).sum();
        entries_vec + entries_data + map_buckets + map_keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intern_preserves_case_insensitive_lookup_and_instances() {
        let mut names = NameTable::new();
        let a = names.intern("Dodo_Character_BP_C");
        let b = names.intern("dodo_character_bp_c");
        assert_eq!(a, b);
        assert_eq!(names.resolve(a), "Dodo_Character_BP_C");
        let inst = names.intern_with_instance("Dodo_Character_BP_C", 5);
        assert_eq!(inst.index, a.index);
        assert_eq!(names.resolve(inst), "Dodo_Character_BP_C_4");
        assert!(names.is_none(names.none_ref()));
    }
}
