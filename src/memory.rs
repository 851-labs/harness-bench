//! Snapshot the live app-server PIDs only. A missing metric is never reported
//! as zero. Keep different OS accounting methods distinct in exported data.

#[cfg(target_os = "macos")]
pub const KIND: &str = "macos_phys_footprint";
#[cfg(target_os = "linux")]
pub const KIND: &str = "linux_vm_rss";
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const KIND: &str = "unavailable";

#[cfg(target_os = "macos")]
pub fn bytes(pid: u32) -> Option<u64> {
    let pid = pid.try_into().ok()?;
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v0>::uninit();
    // SAFETY: the requested ABI version matches the allocated buffer. Darwin
    // populates it on success. The libproc declaration uses an opaque pointer.
    unsafe {
        if libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, info.as_mut_ptr().cast()) != 0 {
            return None;
        }
        Some(info.assume_init().ri_phys_footprint)
    }
}

#[cfg(target_os = "linux")]
pub fn bytes(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let rss = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    rss.split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn bytes(_: u32) -> Option<u64> {
    None
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[test]
fn reads_own_process() {
    assert!(bytes(std::process::id()).unwrap() > 0);
    assert!(bytes(u32::MAX).is_none());
}
