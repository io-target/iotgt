//! A failed fixed-buffer or fixed-file registration says why: "table full"
//! and a refusal by the kernel, with its errno, are different errors.

use std::os::unix::fs::OpenOptionsExt;
use std::sync::{Mutex, MutexGuard, PoisonError};

use iotgt::queue::{Queue, QueueConfig, TEARDOWN_BUDGET};
use iotgt::uring::bufring::BufRing;
use iotgt::uring::{BackendFile, QueueRuntime, Reactor, RegisterError, RingConfig};

/// Rlimits are process-wide and the tests of this file share a process, so
/// each test holds this lock. It also keeps a test that fills the buffer
/// table, which pins megabytes, from starving another of locked memory.
static RLIMITS: Mutex<()> = Mutex::new(());

fn rlimits() -> MutexGuard<'static, ()> {
    // A failed test poisons the lock; `LowLimit` has restored the limit.
    RLIMITS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Lowers a soft rlimit, restoring it on drop.
struct LowLimit {
    resource: libc::__rlimit_resource_t,
    old: libc::rlimit,
}

impl LowLimit {
    fn new(resource: libc::__rlimit_resource_t, soft: libc::rlim_t) -> LowLimit {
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

const MEMLOCK: libc::rlim_t = 64 << 10;

/// Larger than [`MEMLOCK`], so registering it must fail.
const BIG: usize = 1 << 20;

/// Whether `RLIMIT_MEMLOCK` binds this process: `CAP_IPC_LOCK` lifts it.
fn memlock_binds() -> bool {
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

fn runtime() -> QueueRuntime {
    QueueRuntime::new(RingConfig::default()).expect("queue runtime")
}

/// Whether the kernel has fixed buffers, logging the skip if not. Panics if
/// the table is missing for any other reason.
fn fixed_buffers(reactor: &Reactor) -> bool {
    let supported = reactor.fixed_buffers_supported();
    if !supported {
        assert_eq!(register(reactor, &[]), Err(RegisterError::Unsupported));
        eprintln!("kernel lacks fixed buffers; skipping");
    }
    supported
}

fn register(reactor: &Reactor, buf: &[u8]) -> Result<u16, RegisterError> {
    // SAFETY: no op ever names the index, so the kernel never touches `buf`
    // through it; the kernel holds its own pin on the pages.
    unsafe { reactor.register_buffer(buf.as_ptr(), buf.len()) }
}

/// One aligned page, so that each slot naming it pins one page, not two: a
/// full table (4 MiB) then fits the usual 8 MiB lock limit.
#[repr(align(4096))]
struct Page([u8; 4096]);

/// The [`RegisterError`] inside an `io::Error`.
fn inner(err: &std::io::Error) -> Option<RegisterError> {
    err.get_ref()?.downcast_ref().copied()
}

fn install(pool_bytes: usize) -> Result<Queue<u32, u32>, RegisterError> {
    Queue::install(QueueConfig {
        qid: 1,
        sqsize: 4,
        pool_bytes,
        init: 0,
        send_arena_bytes: 0,
        teardown_budget: TEARDOWN_BUDGET,
    })
}

#[test]
fn memlock_refusal_is_enomem() {
    let _lock = rlimits();
    if !memlock_binds() {
        return;
    }
    // The ring first: some kernels charge the ring itself to the limit, and
    // uncharge a closed one (an earlier test's) only later.
    let rt = runtime();
    let _limit = LowLimit::new(libc::RLIMIT_MEMLOCK, MEMLOCK);
    let reactor = rt.reactor();
    if !fixed_buffers(reactor) {
        return;
    }
    let free = reactor.fixed_buffers_free();
    let enomem = RegisterError::Refused(libc::ENOMEM);

    assert_eq!(register(reactor, &vec![0u8; BIG]), Err(enomem));

    // The layers above pass the reason on.
    assert_eq!(install(BIG).expect_err("past the lock limit"), enomem);
    let err = BufRing::for_connection(BIG).expect_err("past the lock limit");
    assert_eq!(inner(&err), Some(enomem), "{err}");

    assert_eq!(reactor.fixed_buffers_free(), free, "a refusal took a slot");
}

/// The refusal path at any privilege: the kernel rejects an empty range.
#[test]
fn bad_buffer_is_efault() {
    let _lock = rlimits();
    let rt = runtime();
    let reactor = rt.reactor();
    if !fixed_buffers(reactor) {
        return;
    }
    let free = reactor.fixed_buffers_free();
    assert_eq!(
        register(reactor, &[]),
        Err(RegisterError::Refused(libc::EFAULT))
    );
    assert_eq!(reactor.fixed_buffers_free(), free, "a refusal took a slot");
}

#[test]
fn full_buffer_table_is_table_full() {
    let _lock = rlimits();
    let rt = runtime();
    let reactor = rt.reactor();
    if !fixed_buffers(reactor) {
        return;
    }
    // Unregisters on every exit. The slots pin megabytes of the user's lock
    // limit, and the kernel gives back a closed ring's only later, when the
    // next test may need them.
    struct Slots<'r>(&'r Reactor, Vec<u16>);
    impl Drop for Slots<'_> {
        fn drop(&mut self) {
            for idx in self.1.drain(..) {
                self.0.unregister_buffer(idx);
            }
        }
    }
    let buf = Page([0; 4096]);
    let mut slots = Slots(reactor, Vec::new());
    while reactor.fixed_buffers_free() > 0 {
        match register(reactor, &buf.0) {
            Ok(idx) => slots.1.push(idx),
            Err(RegisterError::Refused(libc::ENOMEM)) => {
                eprintln!("RLIMIT_MEMLOCK too low to fill the table; skipping");
                return;
            }
            Err(e) => panic!("a slot is free: {e}"),
        }
    }

    assert_eq!(register(reactor, &buf.0), Err(RegisterError::TableFull));
    assert_eq!(
        install(4 * 4096).expect_err("no slot left"),
        RegisterError::TableFull
    );
    let err = BufRing::for_connection(8192).expect_err("no slot left");
    assert_eq!(inner(&err), Some(RegisterError::TableFull), "{err}");
}

/// The fixed-buffer table is a free-list of indices: distinct on the way out,
/// exhausts when full, and reuses a released index. (No file IO — pure reactor
/// accounting; skips where the kernel lacks fixed buffers.)
#[test]
fn fixed_buffer_table_accounting() {
    let _lock = rlimits();
    let rt = runtime();
    let reactor = rt.reactor().clone();
    if !reactor.fixed_buffers_supported() {
        eprintln!("kernel lacks fixed buffers; skipping");
        return;
    }
    let buf = Page([0; 4096]);
    let register = || {
        // SAFETY: no op ever names these indexes, so the kernel never
        // touches `buf` through them; all are unregistered before it drops
        // unless an assertion fails first.
        unsafe { reactor.register_buffer(buf.0.as_ptr(), buf.0.len()) }
    };

    // Drain the whole table; every slot hands out a distinct index.
    let mut idxs = Vec::new();
    let full = loop {
        match register() {
            Ok(i) => idxs.push(i),
            Err(e) => break e,
        }
    };
    assert!(!idxs.is_empty(), "supported but no slots handed out");
    let mut uniq = idxs.clone();
    uniq.sort_unstable();
    uniq.dedup();
    assert_eq!(uniq.len(), idxs.len(), "duplicate indices handed out");

    // Full table declines further registration. A low RLIMIT_MEMLOCK can
    // stop the loop first; that is not checked again, as other rings share
    // the limit and may free some at any time. They may also take some, so
    // leave them room before registering again.
    if full == RegisterError::Refused(libc::ENOMEM) {
        for i in idxs.drain(..idxs.len() / 2) {
            reactor.unregister_buffer(i);
        }
    } else {
        assert_eq!(full, RegisterError::TableFull);
        assert_eq!(reactor.fixed_buffers_free(), 0);
        assert_eq!(register(), Err(RegisterError::TableFull));
    }

    // Releasing one slot frees exactly it for reuse.
    let freed = idxs.pop().unwrap();
    reactor.unregister_buffer(freed);
    assert_eq!(
        register(),
        Ok(freed),
        "released index should be the one reused"
    );

    for i in idxs {
        reactor.unregister_buffer(i);
    }
    reactor.unregister_buffer(freed);
}

#[test]
fn refused_file_keeps_its_errno() {
    let _lock = rlimits();
    let rt = runtime();
    // The kernel does not register an `O_PATH` fd.
    let path_fd = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open("/")
        .unwrap();
    let path_fd = BackendFile::new(path_fd);
    // The second call answers from the per-file memo.
    for call in 1..=2 {
        assert_eq!(
            rt.reactor().fixed_file_index(&path_fd),
            Err(RegisterError::Refused(libc::EBADF)),
            "call {call}"
        );
    }
}

#[test]
fn full_file_table_is_table_full() {
    let _lock = rlimits();
    let rt = runtime();
    let null = std::fs::File::open("/dev/null").unwrap();
    // One slot per open file; the table has 64.
    let files: Vec<_> = (0..65)
        .map(|_| BackendFile::new(null.try_clone().unwrap()))
        .collect();
    let (last, rest) = files.split_last().unwrap();
    for file in rest {
        rt.reactor().fixed_file_index(file).expect("a free slot");
    }
    assert_eq!(
        rt.reactor().fixed_file_index(last),
        Err(RegisterError::TableFull)
    );
}

/// A table the kernel refuses at ring setup is not "no kernel support".
#[test]
fn refused_file_table_keeps_its_errno() {
    let _lock = rlimits();
    let null = BackendFile::new(std::fs::File::open("/dev/null").unwrap());
    // One below the table's size, which the kernel checks against the limit.
    let _limit = LowLimit::new(libc::RLIMIT_NOFILE, 63);
    let rt = runtime();
    assert!(!rt.reactor().fixed_files_supported());
    assert_eq!(
        rt.reactor().fixed_file_index(&null),
        Err(RegisterError::Refused(libc::EMFILE))
    );
}

#[test]
fn no_runtime_is_no_reactor() {
    assert_eq!(
        install(4 * 4096).expect_err("no runtime"),
        RegisterError::NoReactor
    );
}

/// The text a transport logs names the fix, also when it passes the error on
/// as an `io::Error`.
#[test]
fn errors_say_what_to_change() {
    for (err, fix) in [
        (RegisterError::Refused(libc::ENOMEM), "RLIMIT_MEMLOCK"),
        (RegisterError::Refused(libc::EMFILE), "RLIMIT_NOFILE"),
        (RegisterError::Refused(libc::EFAULT), "1 GiB"),
        (RegisterError::Unsupported, "Linux 6.15"),
    ] {
        assert!(err.to_string().contains(fix), "{err}");
        let io = std::io::Error::from(err);
        assert_eq!(io.to_string(), err.to_string());
        assert_eq!(inner(&io), Some(err));
    }
}
