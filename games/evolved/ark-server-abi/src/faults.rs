//! Page faults the calling thread has taken (`getrusage(RUSAGE_THREAD)`): tells work that ran slow
//! from work that waited on memory paged out to zswap (a major fault reads the page back).

/// `(major, minor)` page faults of the calling thread so far.
pub fn thread_faults() -> (u64, u64) {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut ru) } != 0 {
        return (0, 0);
    }
    (ru.ru_majflt as u64, ru.ru_minflt as u64)
}

/// Faults taken since `start` (a [`thread_faults`] reading), as `majflt=N minflt=N`.
pub fn faults_since(start: (u64, u64)) -> String {
    let (maj, min) = thread_faults();
    format!("majflt={} minflt={}", maj.saturating_sub(start.0), min.saturating_sub(start.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touching_fresh_pages_counts_minor_faults() {
        let start = thread_faults();
        let mut v = vec![0u8; 8 << 20];
        for i in (0..v.len()).step_by(4096) {
            v[i] = 1;
        }
        assert!(v.iter().step_by(4096).all(|&b| b == 1));
        assert!(thread_faults().1 > start.1);
        assert!(faults_since(start).starts_with("majflt="));
    }
}
