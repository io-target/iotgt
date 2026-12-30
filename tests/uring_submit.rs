//! `ops::submit`, which takes any request. `ops` has a doc test for a read;
//! the functions there submit most of the others the same way.

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use iotgt::uring::{QueueRuntime, RingConfig, ops, request};

fn runtime() -> QueueRuntime {
    QueueRuntime::new(RingConfig::default()).unwrap()
}

/// Park until nothing is in flight.
async fn drained(rt: &QueueRuntime) {
    tokio::task::yield_now().await;
    rt.reactor().drain().await;
    assert_eq!(rt.reactor().pending_ops(), 0);
}

#[test]
fn multishot_requests_complete_many_times() {
    let rt = runtime();
    rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let fd = listener.as_raw_fd();
        // SAFETY: `listener` is open until `drained` returns.
        let mut accept = unsafe { ops::submit(&request::AcceptMulti { fd }) }.unwrap();
        for byte in [1, 2] {
            let mut client = TcpStream::connect(addr).unwrap();
            let mut conn = TcpStream::from(accept.next().await.unwrap().unwrap());
            client.write_all(&[byte]).unwrap();
            let mut got = [0];
            conn.read_exact(&mut got).unwrap();
            assert_eq!(got, [byte]);
        }
        drop(accept);

        let (a, mut b) = UnixStream::pair().unwrap();
        let events = libc::POLLIN as u32;
        let fd = a.as_raw_fd();
        // SAFETY: `a` is open until `drained` returns.
        let mut poll = unsafe { ops::submit(&request::PollMulti { fd, events }) }.unwrap();
        for _ in 0..2 {
            b.write_all(b"x").unwrap();
            assert_ne!(poll.next().await.unwrap().unwrap() & events, 0);
        }
        drop(poll);
        drained(&rt).await;
    });
}

#[test]
fn each_request_resolves_as_its_function_does() {
    let rt = runtime();
    rt.block_on(async {
        // The end of a timer is `Ok`, not `ETIME`.
        let timespec = request::Timespec {
            sec: 0,
            nsec: 1_000_000,
        };
        let timespec = &raw const timespec;
        // SAFETY: `timespec` outlives the op, which is awaited.
        let sleep = unsafe { ops::submit(&request::Timeout { timespec }) };
        sleep.unwrap().await.unwrap();

        // Counted as `recv_raw` counts it.
        let (a, mut b) = UnixStream::pair().unwrap();
        b.write_all(b"ping").unwrap();
        let mut buf = [0u8; 8];
        let before = rt.reactor().stats().recv_sqes;
        let recv = request::Recv {
            fd: a.as_raw_fd(),
            ptr: buf.as_mut_ptr(),
            len: 8,
        };
        // SAFETY: `a` and `buf` outlive the op, which is awaited.
        let n = unsafe { ops::submit(&recv) }.unwrap().await.unwrap();
        assert_eq!((n, &buf[..4]), (4, &b"ping"[..]));
        assert_eq!(rt.reactor().stats().recv_sqes, before + 1);
    });
}

/// A dropped future leaves its op in flight until it is cancelled, and an
/// accepted connection that nobody took is closed.
#[test]
fn a_dropped_future_leaves_nothing_behind() {
    let rt = runtime();
    rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let fd = listener.as_raw_fd();
        // SAFETY: `listener` is open until `drained` returns.
        drop(unsafe { ops::submit(&request::Accept { fd }) }.unwrap());

        let (a, _b) = UnixStream::pair().unwrap();
        let mut buf = [0u8; 8];
        let recv = request::Recv {
            fd: a.as_raw_fd(),
            ptr: buf.as_mut_ptr(),
            len: 8,
        };
        // SAFETY: `a` and `buf` outlive `drained`.
        drop(unsafe { ops::submit(&recv) }.unwrap());
        assert_eq!(rt.reactor().pending_ops(), 2);
        drained(&rt).await;

        client
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        assert_eq!(client.read(&mut [0]).expect("left open"), 0);
    });
}
