//! Total physical RAM (`lzma_physmem()`) and the resource limits, for the
//! default memory budget of the threads (a quarter of the RAM, below the
//! limits, like xz).
//!
//! Windows and macOS need one OS call each for the RAM, and Unix one for
//! the limits.

/// Total RAM in bytes, or None if unknown.
pub fn total() -> Option<u64> {
    imp::total().filter(|&n| n > 0)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod imp {
    /// `MemTotal`, or the cgroup v2 `memory.max` if that is lower (as
    /// `lzma_physmem()` in xz 5.8.5), so that the default budget of the
    /// threads fits in a container's limit.
    pub fn total() -> Option<u64> {
        let info = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = info.lines().find(|l| l.starts_with("MemTotal:"))?;
        let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        let ram = kib.checked_mul(1024)?;
        let proc_cgroup = std::fs::read_to_string("/proc/self/cgroup").ok();
        let max = proc_cgroup
            .and_then(|c| super::cgroup_memory_max(&c, |p| std::fs::read_to_string(p).ok()));
        Some(max.map_or(ram, |m| m.min(ram)))
    }
}

/// The lowest cgroup v2 `memory.max` of this process's control group and
/// its parents (`tuklib_cgroup_memory_max()` in xz 5.8.5), or None if there
/// is none. `proc_cgroup` is `/proc/self/cgroup`; `read` reads a file.
/// Only cgroup v2 is supported: the file must begin with `0::/`.
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
fn cgroup_memory_max(proc_cgroup: &str, read: impl Fn(&str) -> Option<String>) -> Option<u64> {
    const ROOT: &str = "/sys/fs/cgroup";
    let (line, _) = proc_cgroup.split_once('\n')?;
    let path = line.strip_prefix("0::")?;
    if !path.starts_with('/') {
        return None;
    }
    let mut dir = format!("{ROOT}{path}");
    if !dir.ends_with('/') {
        dir.push('/');
    }
    // /proc/self/cgroup shouldn't have these, but don't walk outside.
    if dir.contains("/../") {
        return None;
    }
    // A controller file may be missing where the controller isn't enabled;
    // an ancestor can still set a limit, so walk up to the root.
    let mut lowest = None;
    while dir.len() > ROOT.len() {
        if let Some(s) = read(&format!("{dir}memory.max"))
            && let Some(v) = s.strip_suffix('\n')
        {
            // A number or "max"; 0 isn't a sensible limit.
            if let Ok(v @ 1..) = v.parse::<u64>() {
                lowest = Some(lowest.map_or(v, |l: u64| l.min(v)));
            }
        }
        dir.pop();
        let parent = dir.rfind('/').map_or(0, |i| i + 1);
        dir.truncate(parent);
    }
    lowest
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    /// `MEMORYSTATUSEX`.
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }

    pub fn total() -> Option<u64> {
        let mut m = MemoryStatusEx {
            length: size_of::<MemoryStatusEx>() as u32,
            memory_load: 0,
            total_phys: 0,
            avail_phys: 0,
            total_page_file: 0,
            avail_page_file: 0,
            total_virtual: 0,
            avail_virtual: 0,
            avail_extended_virtual: 0,
        };
        // SAFETY: `m` is a valid, writable MEMORYSTATUSEX with its length
        // set, as the call requires.
        let ok = unsafe { GlobalMemoryStatusEx(&mut m) };
        (ok != 0).then_some(m.total_phys)
    }
}

#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
mod imp {
    use std::ffi::{c_char, c_int, c_void};

    unsafe extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *mut c_void,
            newlen: usize,
        ) -> c_int;
    }

    pub fn total() -> Option<u64> {
        let mut mem: u64 = 0;
        let mut len = size_of::<u64>();
        // SAFETY: the name is NUL-terminated, and `mem` and `len` are valid
        // and writable; hw.memsize is a 64-bit integer.
        let r = unsafe {
            sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&raw mut mem).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (r == 0 && len == size_of::<u64>()).then_some(mem)
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    windows,
    target_vendor = "apple"
)))]
mod imp {
    pub fn total() -> Option<u64> {
        None
    }
}

/// The lowest soft limit on the data segment and the address space
/// (`getrlimit()`), or None if there is none.
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn rlimit() -> Option<u64> {
    let mut resources = vec![libc::RLIMIT_DATA];
    // OpenBSD has no RLIMIT_AS.
    #[cfg(not(target_os = "openbsd"))]
    resources.push(libc::RLIMIT_AS);
    resources
        .into_iter()
        .filter_map(|r| {
            let mut rl = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: `rl` is valid and writable.
            let ok = unsafe { libc::getrlimit(r, &mut rl) } == 0;
            // `rlim_t` is signed on FreeBSD.
            #[allow(clippy::unnecessary_cast)]
            (ok && rl.rlim_cur != libc::RLIM_INFINITY).then_some(rl.rlim_cur as u64)
        })
        .min()
}

#[cfg(not(unix))]
pub fn rlimit() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(any(target_os = "linux", windows, target_vendor = "apple"))]
    fn known_on_tier_1_targets() {
        let ram = super::total().expect("RAM size");
        assert!(ram >= 256 << 20, "{ram}");
    }

    /// A fake `/sys/fs/cgroup` tree.
    fn read(files: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let files: Vec<(String, String)> = files
            .iter()
            .map(|(p, c)| (p.to_string(), c.to_string()))
            .collect();
        move |p| files.iter().find(|(f, _)| f == p).map(|(_, c)| c.clone())
    }

    #[test]
    fn cgroup_memory_max_lowest_of_the_ancestors() {
        use super::cgroup_memory_max as max;
        let tree = read(&[
            ("/sys/fs/cgroup/a/b/c/memory.max", "max\n"),
            // b has no memory controller file.
            ("/sys/fs/cgroup/a/memory.max", "1073741824\n"),
        ]);
        assert_eq!(max("0::/a/b/c\n", &tree), Some(1 << 30));
        assert_eq!(max("0::/a/b/c/\n", &tree), Some(1 << 30));
        // The root has no memory.max, but it is read like the others.
        let root = read(&[
            ("/sys/fs/cgroup/a/memory.max", "1073741824\n"),
            ("/sys/fs/cgroup/memory.max", "1024\n"),
        ]);
        assert_eq!(max("0::/a\n", &root), Some(1024));
        let tree = read(&[
            ("/sys/fs/cgroup/a/b/memory.max", "536870912\n"),
            ("/sys/fs/cgroup/a/memory.max", "1073741824\n"),
        ]);
        assert_eq!(max("0::/a/b\n", &tree), Some(1 << 29));
        // No limits, or unusable values.
        let tree = read(&[
            ("/sys/fs/cgroup/a/memory.max", "max\n"),
            ("/sys/fs/cgroup/b/memory.max", "0\n"),
            ("/sys/fs/cgroup/c/memory.max", "123"), // no newline
            ("/sys/fs/cgroup/d/memory.max", "99999999999999999999999\n"),
        ]);
        for g in ["a", "b", "c", "d", "e"] {
            assert_eq!(max(&format!("0::/{g}\n"), &tree), None, "{g}");
        }
        // The root cgroup, cgroup v1 or hybrid, no newline, traversal.
        let any = read(&[("/sys/fs/cgroup/x/memory.max", "4096\n")]);
        assert_eq!(max("0::/\n", &any), None);
        assert_eq!(max("12:memory:/x\n0::/x\n", &any), None);
        assert_eq!(max("0::/x", &any), None);
        assert_eq!(max("0::x\n", &any), None);
        assert_eq!(max("0::/y/../x\n", &any), None);
        assert_eq!(max("0::/x\n", &any), Some(4096));
    }
}
