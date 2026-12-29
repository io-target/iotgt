//! Ops while the process has no fd left.

use std::fs::File;
use std::io::Write as _;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

use iotgt::uring::ops::BackendFd;
use iotgt::uring::{QueueRuntime, RingConfig, ops};

#[allow(dead_code)] // not every test file needs all of it
mod rlimit;
use rlimit::{LowLimit, rlimits};

fn runtime() -> QueueRuntime {
    QueueRuntime::new(RingConfig::default()).unwrap()
}

/// `drain` and `sleep` need no new fd: a caller frees memory once `drain` has
/// returned, so it must not give up on an op that still runs.
#[test]
fn drain_waits_without_a_free_fd() {
    let _lock = rlimits();
    let mut fds = [0; 2];
    // SAFETY: `pipe` fills the array with two fresh fds.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: nobody else owns them.
    let [rd, wr] = fds.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    // Leaked, so that a `drain` that fails this test does no harm.
    let buf: &'static mut [u8] = vec![0; 8].leak();
    let iov = Box::leak(Box::new(libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    }));
    let rt = runtime();
    rt.block_on(async {
        // Offset -1 reads a pipe at its current position, and so waits.
        let file = BackendFd::Raw(rd.as_raw_fd());
        // SAFETY: the memory is leaked, and `rd` outlives the runtime's use.
        drop(unsafe { ops::readv_at_raw(file, iov, 1, u64::MAX, 0) }.unwrap());
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            File::from(wr).write_all(b"late").unwrap();
        });

        let limit = LowLimit::new(libc::RLIMIT_NOFILE, 1);
        let full = File::open("/dev/null").unwrap_err();
        assert_eq!(full.raw_os_error(), Some(libc::EMFILE));
        rt.reactor().drain().await;
        assert_eq!(rt.reactor().pending_ops(), 0);
        ops::sleep(Duration::from_millis(1)).unwrap().await.unwrap();
        drop(limit);
        writer.join().unwrap();
    });
}
