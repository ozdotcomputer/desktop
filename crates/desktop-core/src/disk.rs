//! The low-disk rule, the same as the Edge Device's disk guard: below 0.5 GB
//! free, recording pauses; it resumes above 1 GB. Unsent audio is never
//! removed to make room.

use std::io;
use std::path::Path;

pub const PAUSE_BELOW: u64 = 500 * 1000 * 1000;
pub const RESUME_ABOVE: u64 = 1000 * 1000 * 1000;

/// Bytes free to this user on the file system holding `path`.
pub fn free_bytes(path: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let mut st = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: `c` is a valid C string and `st` is writable for one statvfs.
    let rc = unsafe { libc::statvfs(c.as_ptr(), st.as_mut_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs returned 0, so it filled `st`.
    let st = unsafe { st.assume_init() };
    #[allow(
        clippy::useless_conversion,
        reason = "the field widths differ by platform"
    )]
    Ok(u64::from(st.f_bavail) * u64::from(st.f_frsize))
}

/// Pause and resume with a gap between the thresholds, so recording does not
/// flap around one value.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DiskGuard {
    paused: bool,
}

/// A change the guard asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskChange {
    Pause,
    Resume,
}

impl DiskGuard {
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn observe(&mut self, free: u64) -> Option<DiskChange> {
        if !self.paused && free < PAUSE_BELOW {
            self.paused = true;
            Some(DiskChange::Pause)
        } else if self.paused && free > RESUME_ABOVE {
            self.paused = false;
            Some(DiskChange::Resume)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_low_and_resumes_only_well_above() {
        let mut g = DiskGuard::default();
        assert_eq!(g.observe(2 * RESUME_ABOVE), None);
        assert_eq!(g.observe(PAUSE_BELOW - 1), Some(DiskChange::Pause));
        assert_eq!(g.observe(PAUSE_BELOW - 1), None);
        assert_eq!(g.observe(700_000_000), None);
        assert!(g.is_paused());
        assert_eq!(g.observe(RESUME_ABOVE + 1), Some(DiskChange::Resume));
        assert_eq!(g.observe(700_000_000), None);
    }

    #[test]
    fn reads_free_space() {
        assert!(free_bytes(&std::env::temp_dir()).unwrap() > 0);
        assert!(free_bytes(Path::new("/no/such/dir/anywhere")).is_err());
    }
}
