//! Snapshot the live app-server PIDs only. A missing metric is never reported
//! as zero. Keep different OS accounting methods distinct in exported data.

#[cfg(target_os = "macos")]
pub const KIND: &str = "macos_phys_footprint";
#[cfg(target_os = "linux")]
pub const KIND: &str = "linux_vm_rss";
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const KIND: &str = "unavailable";

#[cfg(target_os = "macos")]
fn usage(pid: u32) -> Option<libc::rusage_info_v0> {
    let pid = pid.try_into().ok()?;
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v0>::uninit();
    // SAFETY: the requested ABI version matches the allocated buffer. Darwin
    // populates it on success. The libproc declaration uses an opaque pointer.
    unsafe {
        if libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, info.as_mut_ptr().cast()) != 0 {
            return None;
        }
        Some(info.assume_init())
    }
}

#[cfg(target_os = "macos")]
pub fn bytes(pid: u32) -> Option<u64> {
    Some(usage(pid)?.ri_phys_footprint)
}

#[cfg(target_os = "macos")]
pub fn cpu_ms(pid: u32) -> Option<f64> {
    use std::sync::OnceLock;
    // Darwin reports CPU time in Mach ticks. A tick is not one nanosecond
    // on Apple Silicon. Convert once per host, before differencing samples.
    static SCALE: OnceLock<Option<f64>> = OnceLock::new();
    #[allow(
        deprecated,
        reason = "Use the existing libc Mach binding for this single stable C call"
    )]
    let scale = (*SCALE.get_or_init(|| {
        let mut tb = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: the ABI takes a pointer to a writable timebase struct.
        let rc = unsafe { libc::mach_timebase_info(&mut tb) };
        (rc == 0 && tb.denom > 0).then(|| f64::from(tb.numer) / f64::from(tb.denom) / 1e6)
    }))?;
    let u = usage(pid)?;
    Some((u.ri_user_time + u.ri_system_time) as f64 * scale)
}

#[cfg(target_os = "linux")]
pub fn cpu_ms(pid: u32) -> Option<f64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The comm field can have spaces and parentheses. State is field 3.
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let user = fields.nth(11)?.parse::<u64>().ok()?;
    let system = fields.next()?.parse::<u64>().ok()?;
    // SAFETY: sysconf takes a constant and no pointers.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    (hz > 0).then(|| (user + system) as f64 * 1000.0 / hz as f64)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn cpu_ms(_: u32) -> Option<f64> {
    None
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
    assert!(cpu_ms(std::process::id()).unwrap() >= 0.);
    assert!(cpu_ms(u32::MAX).is_none());
    assert!(bytes(u32::MAX).is_none());
}
