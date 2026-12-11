//! Runtime Linux kernel capability probe (`io_uring`, `SQPOLL`, `DEFER_TASKRUN`, `recvmmsg`/`sendmmsg`, `UDP_SEGMENT` GSO, `UDP_GRO`, `SO_REUSEPORT`, CPU mitigations).

use std::fmt;

/// Snapshot of runtime OS/kernel networking capabilities.
#[derive(Clone, Debug, Default)]
pub struct KernelCaps {
    pub os: String,
    pub kernel_release: String,
    pub cpu_model: String,
    pub cpu_threads: usize,
    pub cpu_mitigations: Vec<String>,
    pub rmem_max: Option<u64>,
    pub wmem_max: Option<u64>,
    pub io_uring_disabled: Option<i32>,
    pub io_uring_default: bool,
    pub io_uring_defer_taskrun: bool,
    pub io_uring_sqpoll: bool,
    pub io_uring_features: u32,
    pub io_uring_op_recvmsg: bool,
    pub io_uring_op_sendmsg: bool,
    pub io_uring_op_recv: bool,
    pub io_uring_op_send: bool,
    pub io_uring_op_send_zc: bool,
    pub io_uring_op_sendmsg_zc: bool,
    pub recvmmsg_sendmmsg: bool,
    pub udp_segment_gso: bool,
    pub udp_gro: bool,
    pub so_reuseport: bool,
}

impl fmt::Display for KernelCaps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "OS: {} ({})", self.os, self.kernel_release)?;
        writeln!(f, "CPU: {} ({} threads)", self.cpu_model, self.cpu_threads)?;
        if !self.cpu_mitigations.is_empty() {
            writeln!(f, "CPU Mitigations: {}", self.cpu_mitigations.join(", "))?;
        }
        writeln!(
            f,
            "Socket Buffers: rmem_max={} wmem_max={}",
            self.rmem_max
                .map(|v| format!("{v} B"))
                .unwrap_or_else(|| "n/a".into()),
            self.wmem_max
                .map(|v| format!("{v} B"))
                .unwrap_or_else(|| "n/a".into())
        )?;
        writeln!(
            f,
            "io_uring: default={} defer_taskrun={} sqpoll={} features=0x{:x} disabled={:?}",
            self.io_uring_default,
            self.io_uring_defer_taskrun,
            self.io_uring_sqpoll,
            self.io_uring_features,
            self.io_uring_disabled
        )?;
        writeln!(
            f,
            "io_uring ops: RECVMSG={} SENDMSG={} RECV={} SEND={} SEND_ZC={} SENDMSG_ZC={}",
            self.io_uring_op_recvmsg,
            self.io_uring_op_sendmsg,
            self.io_uring_op_recv,
            self.io_uring_op_send,
            self.io_uring_op_send_zc,
            self.io_uring_op_sendmsg_zc
        )?;
        write!(
            f,
            "UDP fast-path: recvmmsg/sendmmsg={} UDP_SEGMENT(GSO)={} UDP_GRO={} SO_REUSEPORT={}",
            self.recvmmsg_sendmmsg, self.udp_segment_gso, self.udp_gro, self.so_reuseport
        )
    }
}

/// Probes the local host for Linux networking & `io_uring` capabilities (strictly read-only,
/// using only temporary unbound sockets and rings that are closed immediately).
pub fn probe_kernel_caps() -> KernelCaps {
    let mut caps = KernelCaps {
        os: std::env::consts::OS.to_string(),
        cpu_threads: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
        ..Default::default()
    };

    #[cfg(target_os = "linux")]
    probe_linux(&mut caps);

    #[cfg(not(target_os = "linux"))]
    {
        caps.kernel_release = "non-linux".to_string();
        caps.cpu_model = std::env::consts::ARCH.to_string();
    }

    caps
}

#[cfg(target_os = "linux")]
fn read_trimmed(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(target_os = "linux")]
fn probe_linux(caps: &mut KernelCaps) {
    use crate::sys::*;
    use std::ffi::c_int;
    use std::mem::size_of;

    caps.kernel_release =
        read_trimmed("/proc/sys/kernel/osrelease").unwrap_or_else(|| "unknown".into());
    caps.rmem_max = read_trimmed("/proc/sys/net/core/rmem_max").and_then(|s| s.parse().ok());
    caps.wmem_max = read_trimmed("/proc/sys/net/core/wmem_max").and_then(|s| s.parse().ok());
    caps.io_uring_disabled =
        read_trimmed("/proc/sys/kernel/io_uring_disabled").and_then(|s| s.parse().ok());

    if let Ok(cpuinfo) = std::fs::read_to_string("/proc/cpuinfo") {
        for line in cpuinfo.lines() {
            if let Some(val) = line.strip_prefix("model name") {
                if let Some((_, rhs)) = val.split_once(':') {
                    caps.cpu_model = rhs.trim().to_string();
                    break;
                }
            }
        }
    }

    for (label, path) in [
        ("meltdown", "/sys/devices/system/cpu/vulnerabilities/meltdown"),
        ("spectre_v2", "/sys/devices/system/cpu/vulnerabilities/spectre_v2"),
        ("retbleed", "/sys/devices/system/cpu/vulnerabilities/retbleed"),
        ("mds", "/sys/devices/system/cpu/vulnerabilities/mds"),
    ] {
        if let Some(val) = read_trimmed(path) {
            if val.starts_with("Mitigation:") {
                let short = val.trim_start_matches("Mitigation:").trim();
                caps.cpu_mitigations.push(format!("{label}={short}"));
            }
        }
    }

    // recvmmsg/sendmmsg are standard Linux >= 3.0 syscalls
    caps.recvmmsg_sendmmsg = true;

    // Probe io_uring default + feature flags + supported opcodes
    let mut params = IoUringParams::default();
    let fd = unsafe { io_uring_setup(64, &mut params) };
    if fd >= 0 {
        caps.io_uring_default = true;
        caps.io_uring_features = params.features;
        let mut probe = IoUringProbe64::default();
        let rc = unsafe {
            io_uring_register(
                fd,
                IORING_REGISTER_PROBE,
                (&mut probe as *mut IoUringProbe64).cast(),
                64,
            )
        };
        if rc == 0 {
            let supported = |op: u8| -> bool {
                let idx = op as usize;
                idx < probe.ops.len() && (probe.ops[idx].flags & IO_URING_OP_SUPPORTED) != 0
            };
            caps.io_uring_op_recvmsg = supported(IORING_OP_RECVMSG);
            caps.io_uring_op_sendmsg = supported(IORING_OP_SENDMSG);
            caps.io_uring_op_recv = supported(IORING_OP_RECV);
            caps.io_uring_op_send = supported(IORING_OP_SEND);
            caps.io_uring_op_send_zc = supported(IORING_OP_SEND_ZC);
            caps.io_uring_op_sendmsg_zc = supported(IORING_OP_SENDMSG_ZC);
        }
        unsafe { close(fd) };
    }

    // Probe SINGLE_ISSUER | DEFER_TASKRUN
    let mut p_defer = IoUringParams {
        flags: IORING_SETUP_SINGLE_ISSUER | IORING_SETUP_DEFER_TASKRUN,
        ..Default::default()
    };
    let fd_defer = unsafe { io_uring_setup(64, &mut p_defer) };
    if fd_defer >= 0 {
        caps.io_uring_defer_taskrun = true;
        unsafe { close(fd_defer) };
    }

    // Probe SQPOLL
    let mut p_sqpoll = IoUringParams {
        flags: IORING_SETUP_SQPOLL,
        sq_thread_idle: 50,
        ..Default::default()
    };
    let fd_sqpoll = unsafe { io_uring_setup(64, &mut p_sqpoll) };
    if fd_sqpoll >= 0 {
        caps.io_uring_sqpoll = true;
        unsafe { close(fd_sqpoll) };
    }

    // Probe UDP socket options (SO_REUSEPORT, UDP_SEGMENT GSO, UDP_GRO)
    let sock = unsafe { socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0) };
    if sock >= 0 {
        let one: c_int = 1;
        let gso_size: c_int = 1200;
        caps.so_reuseport = unsafe {
            setsockopt(
                sock,
                SOL_SOCKET,
                SO_REUSEPORT,
                (&one as *const c_int).cast(),
                size_of::<c_int>() as u32,
            ) == 0
        };
        caps.udp_segment_gso = unsafe {
            setsockopt(
                sock,
                IPPROTO_UDP,
                UDP_SEGMENT,
                (&gso_size as *const c_int).cast(),
                size_of::<c_int>() as u32,
            ) == 0
        };
        caps.udp_gro = unsafe {
            setsockopt(
                sock,
                IPPROTO_UDP,
                UDP_GRO,
                (&one as *const c_int).cast(),
                size_of::<c_int>() as u32,
            ) == 0
        };
        unsafe { close(sock) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_runs_cleanly_and_formats() {
        let caps = probe_kernel_caps();
        assert!(!caps.os.is_empty());
        assert!(caps.cpu_threads >= 1);
        let text = caps.to_string();
        assert!(text.contains("OS:"));
    }
}
