//! What only the compio driver does (`--cfg iotgt_compio`): it refuses the
//! requests it cannot do, and its file ops run on threads. The other tests
//! run on both drivers.
#![cfg(iotgt_compio)]

use std::fmt::Debug;
use std::fs::File;
use std::io::{self, Read as _, Seek as _, Write as _};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use iotgt_io::bufring::BufRing;
use iotgt_io::ops::{BackendFd, SharedFd};
use iotgt_io::{BackendFile, QueueRuntime, RegisterError, RingConfig, ops, probe};

fn runtime() -> QueueRuntime {
    QueueRuntime::new(RingConfig::default()).unwrap()
}

/// `res` says `Unsupported`, and the reactor kept nothing of the op.
fn assert_unsupported<T: Debug>(rt: &QueueRuntime, res: io::Result<T>) {
    assert_eq!(res.unwrap_err().kind(), io::ErrorKind::Unsupported);
    assert_eq!(rt.reactor().pending_ops(), 0);
}

#[test]
fn requests_it_cannot_do_are_unsupported() {
    let features = probe().unwrap();
    assert!(features.data_path_ok());
    assert!(!features.send_zc && !features.sendmsg_zc);
    assert!(!features.buf_ring && !features.recv_multi);

    let rt = runtime();
    rt.block_on(async {
        let (a, _b) = UnixStream::pair().unwrap();
        let fd = SharedFd::new(a);
        // SAFETY: all-zero is a valid, empty `msghdr`.
        let msg: libc::msghdr = unsafe { std::mem::zeroed() };
        // SAFETY: `msg` outlives the call, which submits nothing.
        assert_unsupported(&rt, unsafe { ops::sendmsg_zc_raw(&fd, &raw const msg) });
        // SAFETY: no segment is named.
        let op = unsafe { ops::send_zc_vec_fixed_raw(&fd, std::ptr::null(), 0, 0) };
        assert_unsupported(&rt, op);
        assert_unsupported(&rt, BufRing::for_connection(8192));
        assert_unsupported(
            &rt,
            ops::poll_add(&fd, (libc::POLLIN | libc::POLLOUT) as u32),
        );
        // SAFETY: the index names no file, and nothing is submitted.
        assert_unsupported(&rt, unsafe { ops::fsync(BackendFd::Fixed(0), false) });
        let file = BackendFile::new(tempfile::tempfile().unwrap());
        let index = rt.reactor().fixed_file_index(&file);
        assert_eq!(index, Err(RegisterError::Unsupported));
    });
}

#[cfg(feature = "unstable")]
#[test]
fn nor_can_submit_do_them() {
    use iotgt_io::request;

    let rt = runtime();
    rt.block_on(async {
        let (a, _b) = UnixStream::pair().unwrap();
        let fd = a.as_raw_fd();
        // SAFETY: all-zero is a valid, empty `msghdr`.
        let msg: libc::msghdr = unsafe { std::mem::zeroed() };
        let msg = &raw const msg;
        // SAFETY: `msg` outlives the call, which submits nothing.
        let op = unsafe { ops::submit(&request::SendMsgZc { fd, msg }) };
        assert_unsupported(&rt, op);
        let request = request::SendZcVecFixed {
            fd,
            iov: std::ptr::null(),
            nr_segs: 0,
            buf_index: 0,
        };
        // SAFETY: no segment is named.
        assert_unsupported(&rt, unsafe { ops::submit(&request) });
    });
}

/// A file op runs on another thread, maybe only after its future was dropped
/// and its file closed. The fd number then belongs to another file, which it
/// must not touch.
#[test]
fn a_late_file_op_does_not_touch_the_next_file() {
    const LEN: usize = 4096;
    let rt = runtime();
    rt.block_on(async {
        for _ in 0..300 {
            let old = tempfile::tempfile().unwrap();
            old.set_len(LEN as u64).unwrap();
            let raw = old.as_raw_fd();
            let mut next = tempfile::tempfile().unwrap();
            next.write_all(&[7; LEN]).unwrap();

            let mode = libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE;
            // SAFETY: breaks the rule that the file stays open, on purpose:
            // this driver must be safe even so.
            drop(unsafe { ops::fallocate(BackendFd::Raw(raw), mode, 0, LEN as u64) }.unwrap());
            // SAFETY: as above; the data is static.
            let write =
                unsafe { ops::write_at_raw(BackendFd::Raw(raw), [1; 512].as_ptr(), 512, 0) };
            drop(write.unwrap());
            // Give the number to the other file, and close the first one.
            // SAFETY: both are open fds; `old` still owns the number.
            assert_eq!(unsafe { libc::dup2(next.as_raw_fd(), raw) }, raw);

            while rt.reactor().pending_ops() > 0 {
                ops::sleep(Duration::from_micros(100))
                    .unwrap()
                    .await
                    .unwrap();
            }
            let mut data = Vec::new();
            next.rewind().unwrap();
            next.read_to_end(&mut data).unwrap();
            assert!(data == [7; LEN], "a file op changed the wrong file");
        }
    });
}

/// The socket becomes readable once, so a multishot poll completes once, however
/// long nobody reads it; and again for the next byte.
#[test]
fn multishot_poll_completes_once_per_edge() {
    let rt = runtime();
    rt.block_on(async {
        let (a, mut b) = UnixStream::pair().unwrap();
        let fd = SharedFd::new(a);
        let mut poll = ops::poll_add_multi(&fd, libc::POLLIN as u32).unwrap();
        for _ in 0..2 {
            b.write_all(b"x").unwrap();
            assert_ne!(poll.next().await.unwrap().unwrap() & libc::POLLIN as u32, 0);
            let before = rt.reactor().stats().cqes;
            for _ in 0..5 {
                ops::sleep(Duration::from_millis(1)).unwrap().await.unwrap();
            }
            let cqes = rt.reactor().stats().cqes - before;
            assert_eq!(cqes, 5, "more than those of the sleeps");
        }
    });
}

/// Teardown gives up on a call that hangs on the pool, and the call may still
/// end afterwards. That what it uses is leaked by then is not checked here.
#[test]
fn teardown_survives_a_call_that_hangs() {
    let mut fds = [0; 2];
    // SAFETY: `pipe` fills the array with two fresh fds.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: nobody else owns them.
    let [rd, wr] = fds.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    let buf: &'static mut [u8] = vec![0; 8].leak();
    let iov = Box::leak(Box::new(libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    }));
    let rt = runtime();
    rt.block_on(async {
        // Offset -1 reads a pipe at its current position, and so waits.
        let file = BackendFd::Raw(rd.as_raw_fd());
        // SAFETY: the memory is leaked, and `rd` outlives the call below.
        drop(unsafe { ops::readv_at_raw(file, iov, 1, u64::MAX, 0) }.unwrap());
    });
    drop(rt);
    File::from(wr).write_all(b"late").unwrap();
    std::thread::sleep(Duration::from_millis(100));
}
