//! Lowering a process-wide rlimit for one test.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Rlimits are process-wide and the tests of one file share a process, so
/// each test holds this lock. It also keeps a test that fills the buffer
/// table, which pins megabytes, from starving another of locked memory.
static RLIMITS: Mutex<()> = Mutex::new(());

pub fn rlimits() -> MutexGuard<'static, ()> {
    // A failed test poisons the lock; `LowLimit` has restored the limit.
    RLIMITS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Lowers a soft rlimit, restoring it on drop.
pub struct LowLimit {
    resource: libc::__rlimit_resource_t,
    old: libc::rlimit,
}

impl LowLimit {
    pub fn new(resource: libc::__rlimit_resource_t, soft: libc::rlim_t) -> LowLimit {
        let mut old = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `old` is a valid out pointer for the call.
        assert_eq!(unsafe { libc::getrlimit(resource, &raw mut old) }, 0);
        let new = libc::rlimit {
            rlim_cur: soft.min(old.rlim_max),
            ..old
        };
        // SAFETY: `new` is a valid pointer for the call.
        assert_eq!(unsafe { libc::setrlimit(resource, &raw const new) }, 0);
        LowLimit { resource, old }
    }
}

impl Drop for LowLimit {
    fn drop(&mut self) {
        // SAFETY: `old` is a valid pointer for the call.
        unsafe { libc::setrlimit(self.resource, &raw const self.old) };
    }
}

/// Whether `RLIMIT_MEMLOCK` binds this process: `CAP_IPC_LOCK` lifts it.
pub fn memlock_binds() -> bool {
    const CAP_IPC_LOCK: u32 = 14;
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let caps = status
        .lines()
        .find_map(|l| l.strip_prefix("CapEff:"))
        .expect("CapEff in /proc/self/status");
    let binds = u64::from_str_radix(caps.trim(), 16).unwrap() & (1 << CAP_IPC_LOCK) == 0;
    if !binds {
        eprintln!("CAP_IPC_LOCK lifts RLIMIT_MEMLOCK; skipping");
    }
    binds
}
