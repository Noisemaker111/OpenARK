//! Zero-SipHash multiplicative open-addressing pointer set and map for hot tick paths.

#[inline]
pub fn fast_hash(k: usize) -> usize {
    (k >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32
}

/// Fast open-addressing non-zero pointer set with O(used) `clear()`.
pub struct FastPtrSet {
    slots: Vec<usize>,
    used: Vec<usize>,
    mask: usize,
}

impl FastPtrSet {
    pub fn new(cap_pow2: usize) -> Self {
        let cap = cap_pow2.next_power_of_two().max(64);
        Self { slots: vec![0; cap], used: Vec::with_capacity(256), mask: cap - 1 }
    }

    #[inline]
    pub fn clear(&mut self) {
        for &idx in &self.used {
            self.slots[idx] = 0;
        }
        self.used.clear();
    }

    #[cold]
    fn grow(&mut self) {
        let new_len = self.slots.len() * 2;
        let old = std::mem::replace(&mut self.slots, vec![0; new_len]);
        self.mask = self.slots.len() - 1;
        self.used.clear();
        for k in old {
            if k != 0 {
                self.insert(k);
            }
        }
    }

    #[inline]
    pub fn insert(&mut self, k: usize) {
        if k == 0 {
            return;
        }
        if self.used.len() * 2 >= self.slots.len() {
            self.grow();
        }
        let mut idx = fast_hash(k) & self.mask;
        loop {
            let cur = self.slots[idx];
            if cur == 0 {
                self.slots[idx] = k;
                self.used.push(idx);
                return;
            }
            if cur == k {
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    pub fn contains(&self, k: usize) -> bool {
        if self.used.is_empty() || k == 0 {
            return false;
        }
        let mut idx = fast_hash(k) & self.mask;
        loop {
            let cur = self.slots[idx];
            if cur == 0 {
                return false;
            }
            if cur == k {
                return true;
            }
            idx = (idx + 1) & self.mask;
        }
    }
}

/// Fast open-addressing map keyed by non-zero pointer addresses (`UClass* -> V`).
pub struct FastPtrMap<V: Copy + Default> {
    keys: Vec<usize>,
    vals: Vec<V>,
    mask: usize,
    len: usize,
}

impl<V: Copy + Default> FastPtrMap<V> {
    pub fn new(cap_pow2: usize) -> Self {
        let cap = cap_pow2.next_power_of_two().max(256);
        Self { keys: vec![0; cap], vals: vec![V::default(); cap], mask: cap - 1, len: 0 }
    }

    #[inline]
    pub fn get(&self, k: usize) -> Option<V> {
        if k == 0 {
            return None;
        }
        let mut idx = fast_hash(k) & self.mask;
        loop {
            let cur = self.keys[idx];
            if cur == k {
                return Some(self.vals[idx]);
            }
            if cur == 0 {
                return None;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    pub fn insert(&mut self, k: usize, v: V) {
        if k == 0 {
            return;
        }
        if self.len * 2 >= self.keys.len() {
            self.grow();
        }
        let mut idx = fast_hash(k) & self.mask;
        loop {
            let cur = self.keys[idx];
            if cur == 0 {
                self.keys[idx] = k;
                self.vals[idx] = v;
                self.len += 1;
                return;
            }
            if cur == k {
                self.vals[idx] = v;
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[cold]
    fn grow(&mut self) {
        let mut next = Self::new(self.keys.len() * 2);
        for i in 0..self.keys.len() {
            let k = self.keys[i];
            if k != 0 {
                next.insert(k, self.vals[i]);
            }
        }
        *self = next;
    }
}
