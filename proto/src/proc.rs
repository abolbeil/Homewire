//! Resource use of the current process, for telemetry and leak checks.

/// CPU time used by this process (user + kernel) in microseconds.
#[cfg(target_os = "linux")]
pub fn cpu_time_us() -> u64 {
    let Ok(s) = std::fs::read_to_string("/proc/self/stat") else {
        return 0;
    };
    // The command name may contain spaces; fields are counted after ')'.
    let Some((_, rest)) = s.rsplit_once(')') else {
        return 0;
    };
    let f: Vec<&str> = rest.split_whitespace().collect();
    let t = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    (t(11) + t(12)) * 10_000 // USER_HZ is 100
}

#[cfg(target_os = "linux")]
pub fn rss_bytes() -> u64 {
    std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
        .unwrap_or(0)
        * 4096
}

#[cfg(windows)]
pub fn cpu_time_us() -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: all pointers are to live locals; the pseudo-handle is always valid.
    if unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) }.is_err() {
        return 0;
    }
    let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    (t(k) + t(u)) / 10
}

#[cfg(windows)]
pub fn rss_bytes() -> u64 {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut m = PROCESS_MEMORY_COUNTERS::default();
    let n = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: `m` is a live, correctly sized structure.
    let _ = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, n) };
    m.WorkingSetSize as u64
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn cpu_time_us() -> u64 {
    0
}
#[cfg(not(any(target_os = "linux", windows)))]
pub fn rss_bytes() -> u64 {
    0
}

/// Turns the CPU-time counter into a percentage of one core.
pub struct CpuMeter {
    last_cpu: u64,
    last_wall: u64,
}
impl Default for CpuMeter {
    fn default() -> Self {
        Self {
            last_cpu: cpu_time_us(),
            last_wall: crate::now_us(),
        }
    }
}
impl CpuMeter {
    pub fn sample(&mut self) -> f32 {
        let (c, w) = (cpu_time_us(), crate::now_us());
        let r = 100.0 * c.saturating_sub(self.last_cpu) as f32
            / w.saturating_sub(self.last_wall).max(1) as f32;
        self.last_cpu = c;
        self.last_wall = w;
        r
    }
}

pub fn cores() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
}
