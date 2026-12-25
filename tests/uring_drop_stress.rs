//! Cancellation-safety stress: futures dropped at arbitrary points must
//! never leak slab entries (the reactor reclaims them via terminal CQEs),
//! and an orphaned op keeps the fd it names open until then.

use std::future::Future;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use iotgt::uring::ops::SharedFd;
use iotgt::uring::{QueueRuntime, Reactor, RingConfig, ops};

const OPS: usize = 1000;

/// Park until the reactor has no entry left, for at most about a second.
async fn wait_reclaimed(reactor: &Reactor) {
    for _ in 0..500 {
        if reactor.pending_ops() == 0 {
            break;
        }
        ops::sleep(Duration::from_millis(2)).unwrap().await.unwrap();
    }
}

#[test]
fn dropped_ops_drain_completely() {
    // Sockets with no incoming data: every recv parks in the kernel until
    // cancelled.
    let (a, _b) = UnixStream::pair().unwrap();
    let rt = QueueRuntime::new(RingConfig {
        sq_entries: 256,
        cq_entries: 4096,
    })
    .unwrap();
    let reactor = rt.reactor().clone();

    rt.block_on(async move {
        let fd = SharedFd::new(a);
        let mut never_polled = Vec::new();
        let mut polled_once = Vec::new();
        for i in 0..OPS {
            let buf = vec![0u8; 16].into_boxed_slice();
            let op = ops::recv(&fd, buf).unwrap();
            if i % 2 == 0 {
                never_polled.push(op);
            } else {
                polled_once.push(op);
            }
        }
        // Poll half of them exactly once (registers wakers), then drop all.
        for op in &mut polled_once {
            std::future::poll_fn(|cx| {
                assert!(Pin::new(&mut *op).poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        assert_eq!(reactor.pending_ops(), OPS);
        drop(never_polled);
        drop(polled_once);

        // All entries are orphaned now; cancels + terminal CQEs must
        // reclaim every one of them.
        wait_reclaimed(&reactor).await;
        assert_eq!(
            reactor.pending_ops(),
            0,
            "leaked op entries after mass drop"
        );
    });
}

#[test]
fn drop_completed_but_unconsumed_op() {
    // An op whose CQE arrived but whose future was dropped before polling
    // the result must also be reclaimed.
    let (a, b) = UnixStream::pair().unwrap();
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    let reactor = rt.reactor().clone();

    rt.block_on(async move {
        let (a, b) = (SharedFd::new(a), SharedFd::new(b));
        let buf = vec![0u8; 4].into_boxed_slice();
        let op = ops::recv(&a, buf).unwrap();

        // Complete it: write 4 bytes from the other end, then give the
        // reactor a chance to reap (the sleep forces a park cycle).
        let (res, _) = ops::send(&b, b"ping".to_vec().into_boxed_slice())
            .unwrap()
            .await;
        assert_eq!(res.unwrap(), 4);
        ops::sleep(Duration::from_millis(10))
            .unwrap()
            .await
            .unwrap();

        drop(op); // completed, never consumed
        assert_eq!(reactor.pending_ops(), 0, "completed-unconsumed op leaked");
    });
}

/// A multishot op dropped after a result, with the kernel still armed.
#[test]
fn dropped_multishot_op_drains() {
    let (a, mut b) = UnixStream::pair().unwrap();
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    let reactor = rt.reactor().clone();

    rt.block_on(async move {
        let fd = SharedFd::new(a);
        let events = u32::from(libc::POLLIN.cast_unsigned());
        let mut op = ops::poll_add_multi(&fd, events).unwrap();
        b.write_all(b"x").unwrap();
        let ready = op.next().await.expect("still armed").unwrap();
        assert_ne!(ready & events, 0);

        drop(op);
        assert_eq!(reactor.pending_ops(), 1, "entry freed before its last CQE");

        wait_reclaimed(&reactor).await;
        assert_eq!(reactor.pending_ops(), 0, "leaked multishot op entry");
    });
}

/// A multishot op whose first CQE says that more will come (`F_MORE`), and
/// finds the op dropped: it must not free the entry.
#[test]
fn dropped_multishot_op_outlives_its_first_cqe() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let _host = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    let reactor = rt.reactor().clone();

    rt.block_on(async move {
        let fd = SharedFd::new(listener);
        // The kernel accepts the waiting connection when it takes the SQE,
        // before it takes the cancel.
        let op = ops::accept_multi(&fd).unwrap();
        drop(op);

        wait_reclaimed(&reactor).await;
        assert_eq!(reactor.pending_ops(), 0, "leaked multishot op entry");
        // That CQE, the cancel's, the op's last and one per sleep.
        let stats = reactor.stats();
        assert_eq!(stats.cqes, stats.sqes + 1, "no CQE with F_MORE came");
    });
}

/// The `(st_dev, st_ino)` of the file `fd` names, or `None` once `fd` is
/// closed.
fn file_id(fd: RawFd) -> Option<(u64, u64)> {
    // SAFETY: all-zero is a valid `stat`; fstat writes it on success.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `st` is a valid out-pointer; a closed fd fails with EBADF.
    if unsafe { libc::fstat(fd, &raw mut st) } < 0 {
        return None;
    }
    Some((st.st_dev, st.st_ino))
}

/// An SQE names its fd by number, and the reactor submits it only when the
/// thread parks. An op dropped before then, by a caller that then drops its
/// own handle too, must still find its fd open at submission: if the number
/// had closed, a new file could take it and the op would read from that
/// file. The op's slab entry keeps the fd open until the terminal CQE, and
/// then lets it close.
#[test]
fn orphaned_op_keeps_its_fd_open() {
    let (a, _b) = UnixStream::pair().unwrap();
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    let reactor = rt.reactor().clone();

    rt.block_on(async move {
        let fd = SharedFd::new(a);
        let raw = fd.as_raw_fd();
        let socket = file_id(raw).expect("socket open");
        // No await between building the op and dropping it: no park has
        // submitted its SQE.
        let op = ops::recv(&fd, vec![0u8; 16].into_boxed_slice()).unwrap();
        drop(op);
        drop(fd);

        assert_eq!(
            file_id(raw),
            Some(socket),
            "the orphaned op's fd closed before its SQE was submitted"
        );
        let probe = std::fs::File::open("/dev/null").unwrap();
        assert_ne!(
            probe.as_raw_fd(),
            raw,
            "a new file took the in-flight op's fd number"
        );
        drop(probe);

        // The cancel's terminal CQE frees the entry, and its clone of the
        // fd with it. (Another test thread may reuse the number afterwards,
        // so check the file, not the number.)
        wait_reclaimed(&reactor).await;
        assert_eq!(reactor.pending_ops(), 0, "orphaned op never completed");
        assert_ne!(file_id(raw), Some(socket), "the fd outlived its last op");
    });
}
