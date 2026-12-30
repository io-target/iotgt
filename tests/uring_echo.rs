//! Concurrent echo over a socketpair: exercises recv/send wake paths and
//! task interleaving on one reactor.

use std::os::unix::net::UnixStream;

use iotgt::uring::ops::SharedFd;
use iotgt::uring::{QueueRuntime, RingConfig, ops};

const MSG_LEN: usize = 64;
const ROUNDS: usize = 200;

#[test]
fn socketpair_echo() {
    let (client, server) = UnixStream::pair().unwrap();
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();

    rt.block_on(async move {
        let server = SharedFd::new(server);
        let echo = tokio::task::spawn_local(async move {
            let mut buf = vec![0u8; MSG_LEN].into_boxed_slice();
            let mut echoed = 0usize;
            loop {
                let (res, b) = ops::recv(&server, buf).unwrap().await;
                let n = res.unwrap() as usize;
                if n == 0 {
                    break; // client closed
                }
                assert_eq!(n, MSG_LEN);
                let (res, b) = ops::send(&server, b).unwrap().await;
                assert_eq!(res.unwrap() as usize, MSG_LEN);
                buf = b;
                echoed += 1;
            }
            echoed
        });

        let client = SharedFd::new(client);
        let mut buf = vec![0u8; MSG_LEN].into_boxed_slice();
        for round in 0..ROUNDS {
            #[allow(clippy::cast_possible_truncation)]
            buf.iter_mut()
                .enumerate()
                .for_each(|(i, b)| *b = (round + i) as u8);
            let expect = buf.clone();
            let (res, b) = ops::send(&client, buf).unwrap().await;
            assert_eq!(res.unwrap() as usize, MSG_LEN);
            let (res, b) = ops::recv(&client, b).unwrap().await;
            assert_eq!(res.unwrap() as usize, MSG_LEN);
            assert_eq!(b, expect, "echo corrupted in round {round}");
            buf = b;
        }
        drop(client); // EOF for the server task: no op holds the fd now
        assert_eq!(echo.await.unwrap(), ROUNDS);
    });
}

#[test]
fn sendmsg_raw_gathers_three_chunks() {
    let (client, server) = UnixStream::pair().unwrap();
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();

    rt.block_on(async move {
        let (client, server) = (SharedFd::new(client), SharedFd::new(server));
        let a = b"hdr:".to_vec();
        let b = b"payload-".to_vec();
        let c = b"trailer".to_vec();
        let iovs = [
            libc::iovec {
                iov_base: a.as_ptr().cast_mut().cast(),
                iov_len: a.len(),
            },
            libc::iovec {
                iov_base: b.as_ptr().cast_mut().cast(),
                iov_len: b.len(),
            },
            libc::iovec {
                iov_base: c.as_ptr().cast_mut().cast(),
                iov_len: c.len(),
            },
        ];
        // SAFETY: a zeroed msghdr is a valid value; iov fields set below.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = iovs.as_ptr().cast_mut();
        msg.msg_iovlen = iovs.len();
        let total = a.len() + b.len() + c.len();

        // SAFETY: msg, iovs, and the three buffers outlive the await.
        let op = unsafe { ops::sendmsg_raw(&client, &raw const msg) }.unwrap();
        assert_eq!(op.await.unwrap() as usize, total);

        let buf = vec![0u8; total].into_boxed_slice();
        let (res, buf) = ops::recv(&server, buf).unwrap().await;
        assert_eq!(res.unwrap() as usize, total);
        assert_eq!(&buf[..], b"hdr:payload-trailer");
    });
}

#[test]
fn vectored_send_reassembles() {
    let (client, server) = UnixStream::pair().unwrap();
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();

    rt.block_on(async move {
        let (client, server) = (SharedFd::new(client), SharedFd::new(server));
        let header: Box<[u8]> = b"hdr:".to_vec().into_boxed_slice();
        let payload: Box<[u8]> = b"payload-bytes".to_vec().into_boxed_slice();
        let total = header.len() + payload.len();

        let (res, _bufs) = ops::send_vectored(&client, header, payload).unwrap().await;
        assert_eq!(res.unwrap() as usize, total);

        let buf = vec![0u8; total].into_boxed_slice();
        let (res, buf) = ops::recv(&server, buf).unwrap().await;
        assert_eq!(res.unwrap() as usize, total);
        assert_eq!(&buf[..], b"hdr:payload-bytes");
    });
}
