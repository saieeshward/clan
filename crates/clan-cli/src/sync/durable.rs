// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Durability and time, the two things the protocol trusts the machine for
//! (spec rules 1 and 9).
//!
//! - [`write_atomic`]: write to a temporary file, flush it to the disk
//!   (`F_FULLFSYNC` on macOS, where `fsync` only reaches the drive's cache),
//!   rename it into place, then flush the directory so the rename survives
//!   a power cut too.
//! - [`now`]: seconds on a clock that keeps counting while the laptop is
//!   suspended (`CLOCK_BOOTTIME` on Linux, `mach_continuous_time` through
//!   `CLOCK_MONOTONIC` on macOS). A lease measured on a clock that stops
//!   during suspend would look fresh after a night asleep.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

use super::Res;

/// Flush a file's data to stable storage.
pub fn sync_file(f: &File) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: fcntl on a valid, open file descriptor.
        let r = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_FULLFSYNC) };
        if r == 0 {
            return Ok(());
        }
        // some file systems (network ones) refuse F_FULLFSYNC: fall back
    }
    f.sync_all()
}

/// Flush a directory, so a rename or a new file in it is durable.
pub fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let d = File::open(dir)?;
        sync_file(&d)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Replace `path` with `bytes` atomically and durably, readable by this
/// user only.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Res<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut o = OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o.open(&tmp)?;
    f.write_all(bytes)?;
    f.flush()?;
    sync_file(&f)?;
    drop(f);
    std::fs::rename(&tmp, path)?;
    sync_dir(dir)?;
    Ok(())
}

/// Seconds since an arbitrary point, counting time spent suspended.
pub fn now() -> f64 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        clock(libc::CLOCK_BOOTTIME)
    }
    #[cfg(target_vendor = "apple")]
    {
        // On Apple systems CLOCK_MONOTONIC is mach_continuous_time: it keeps
        // counting while asleep (CLOCK_UPTIME_RAW, what Rust's Instant uses,
        // does not).
        clock(libc::CLOCK_MONOTONIC)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    {
        use std::sync::OnceLock;
        static START: OnceLock<std::time::Instant> = OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_secs_f64()
    }
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn clock(id: libc::clockid_t) -> f64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes one timespec we own.
    let r = unsafe { libc::clock_gettime(id, &mut ts) };
    if r != 0 {
        return 0.0;
    }
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("fence.json");
        write_atomic(&p, b"one").unwrap();
        write_atomic(&p, b"two").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"two");
        let names: Vec<String> = std::fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["fence.json".to_string()]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn the_clock_moves_forward() {
        let a = now();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let b = now();
        assert!(a > 0.0 && b - a >= 0.015, "{a} {b}");
    }
}
