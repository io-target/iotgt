//! `StreamSender` goes on by copy when the kernel refuses a zero-copy send.
//!
//! The kernel charges the pages of a plain `SENDMSG_ZC` to the user's
//! `RLIMIT_MEMLOCK` until its notification: the whole send up front, also if
//! it then comes back short. Past the limit the send fails with `ENOMEM`.

use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::time::Duration;

use iotgt::engine::slotq::{SendList, SlotArray};
use iotgt::stream::{Staged, StreamSender, ZcStats};
use iotgt::uring::ops::{self, SharedFd};
use iotgt::uring::{QueueRuntime, RingConfig};

mod rlimit;
use rlimit::{LowLimit, memlock_binds, rlimits};

/// Header bytes of one item: its tag, little endian.
const HDR: usize = 2;

fn runtime() -> QueueRuntime {
    QueueRuntime::new(RingConfig::default()).expect("queue runtime")
}

/// A connected loopback pair, as `(client, server)`. `bufs` sets the client's
/// send and the server's receive buffer.
fn tcp_pair(bufs: Option<libc::c_int>) -> (SharedFd, SharedFd) {
    let set = |fd, opt| {
        let Some(bytes) = bufs else { return };
        // SAFETY: plain setsockopt on a live fd with a local int.
        let rc = unsafe {
            let len = libc::socklen_t::try_from(size_of_val(&bytes)).unwrap();
            libc::setsockopt(fd, libc::SOL_SOCKET, opt, (&raw const bytes).cast(), len)
        };
        assert_eq!(rc, 0, "setsockopt");
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    // The accepted socket inherits it.
    set(listener.as_raw_fd(), libc::SO_RCVBUF);
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    set(client.as_raw_fd(), libc::SO_SNDBUF);
    let (server, _) = listener.accept().unwrap();
    (SharedFd::new(client), SharedFd::new(server))
}

/// Sends `items` items of `len` payload bytes through `sender`, and checks that
/// all arrive intact and every tag is released. Returns the sender's counters.
fn send_items(
    rt: &QueueRuntime,
    (client, server): (SharedFd, SharedFd),
    mut sender: StreamSender,
    items: u16,
    len: usize,
) -> ZcStats {
    let reactor = rt.reactor().clone();
    let slots = Rc::new(SlotArray::new(items, 4096, ()));
    let work = SendList::new(items);
    let mut payloads = vec![Vec::new(); usize::from(items)];
    let mut expected = Vec::new();
    for _ in 0..items {
        let tag = slots.claim_tag().unwrap();
        assert!(slots.respond_receiving(tag));
        let payload = vec![u8::try_from(tag).unwrap() + 1; len];
        expected.extend_from_slice(&tag.to_le_bytes());
        expected.extend_from_slice(&payload);
        payloads[usize::from(tag)] = payload;
        work.push(tag);
    }
    work.close(); // the sender still ships what is queued

    rt.block_on(async {
        let task = tokio::task::spawn_local({
            let slots = slots.clone();
            async move {
                let result = sender
                    .run(&client, true, &slots, &work, |gather, &tag| {
                        let payload = &payloads[usize::from(tag)];
                        gather.arena_tail()[..HDR].copy_from_slice(&tag.to_le_bytes());
                        gather.push_arena(HDR);
                        // SAFETY: `payloads` outlives `run`, which returns
                        // only after every notification. If the batch has a
                        // buffer index, nothing is registered there: the
                        // kernel refuses that send before it reads.
                        unsafe { gather.push_raw(payload.as_ptr(), payload.len()) };
                        gather.note_payload(payload.len());
                        Staged::AtNotif(tag)
                    })
                    .await;
                (result, sender.stats())
                // Closes `client`: the peer reads EOF, also after an error.
            }
        });

        let mut got = Vec::with_capacity(expected.len());
        let mut buf = vec![0u8; 64 * 1024].into_boxed_slice();
        loop {
            let (res, b) = ops::recv(&server, buf).unwrap().await;
            let n = res.unwrap() as usize;
            if n == 0 {
                break;
            }
            got.extend_from_slice(&b[..n]);
            buf = b;
        }

        let (result, stats) = task.await.unwrap();
        result.expect("a refused zero-copy send is no connection error");
        assert_eq!(got.len(), expected.len());
        assert!(got == expected, "bytes corrupted or out of order");
        assert!(slots.idle(), "a tag was not released");
        assert_eq!(slots.violation(), None);
        assert_eq!(reactor.pending_ops(), 0, "leaked op entries");
        stats
    })
}

/// No zero-copy send fits the limit: every batch goes by copy.
#[test]
#[cfg_attr(iotgt_compio, ignore = "no zero-copy send")]
fn every_batch_falls_back_below_one_payload() {
    let _lock = rlimits();
    if !memlock_binds() {
        return;
    }
    // The ring first: some kernels charge the ring itself to the limit.
    let rt = runtime();
    let _limit = LowLimit::new(libc::RLIMIT_MEMLOCK, 64 << 10);
    // SAFETY: no pool arena.
    let sender = unsafe { StreamSender::new(16, HDR, 2, None, 0) };

    // Two batches: the sender stops gathering at 1 MiB.
    let stats = send_items(&rt, tcp_pair(None), sender, 16, 128 << 10);

    assert_eq!(stats.zc_fallbacks, 2, "{stats:?}");
}

/// The first zero-copy send of a batch fits the limit but comes back short, as
/// the socket buffers are small. The first one is still charged when the rest
/// is sent, so that is refused and goes by copy.
///
/// The limit counts what the user's other processes pin, too. With more than
/// about 1 MiB there, the first send is refused as well: try again for a while.
#[test]
#[cfg_attr(iotgt_compio, ignore = "no zero-copy send")]
fn one_batch_part_zero_copy_part_copy() {
    let _lock = rlimits();
    if !memlock_binds() {
        return;
    }
    let rt = runtime();
    // Room for one send of the 1.5 MiB batch, not for two.
    let _limit = LowLimit::new(libc::RLIMIT_MEMLOCK, 2816 << 10);

    let stats = (0..50)
        .map(|_| {
            // SAFETY: no pool arena.
            let sender = unsafe { StreamSender::new(2, HDR, 2, None, 0) };
            let stats = send_items(&rt, tcp_pair(Some(16 << 10)), sender, 2, 768 << 10);
            assert_eq!(stats.zc_batches, 1, "{stats:?}");
            assert_eq!(stats.zc_fallbacks, 1, "{stats:?}");
            stats
        })
        // On loopback every zero-copy op reports "copied", a refused one too.
        // One more than the refusals is a zero-copy send that went through.
        .find(|stats| {
            let mixed = stats.zc_copied > stats.zc_fallbacks;
            if !mixed {
                std::thread::sleep(Duration::from_millis(100));
            }
            mixed
        });

    assert!(
        stats.is_some(),
        "no zero-copy send got through: is the hard RLIMIT_MEMLOCK below 2816 KiB, \
         or does another process of this user pin memory?"
    );
}

/// The kernel refuses the vectored fixed-buffer send: the sender repeats the
/// batch as plain `SENDMSG_ZC`, and does not try the fixed send again.
#[test]
#[cfg_attr(iotgt_compio, ignore = "no zero-copy send")]
fn refused_fixed_buffer_send_goes_on_as_plain_zero_copy() {
    let _lock = rlimits();
    let rt = runtime();
    // One header per batch, so each item is a batch of its own.
    let mut arena = [0u8; 2 * HDR];
    // No buffer is registered at this index.
    let pool_arena = Some((arena.as_mut_ptr(), u16::MAX));
    // SAFETY: `arena` holds both batches' headers and outlives the sender,
    // which `send_items` drops.
    let sender = unsafe { StreamSender::new(1, HDR, 2, pool_arena, 0) };
    let fds = tcp_pair(None);
    // Whether a refused send reports "copied" too: not before Linux 6.17, which
    // refuses the unknown IORING_SEND_VECTORIZED before it looks at the buffer.
    let refused_copied = rt.block_on(async {
        let iov = libc::iovec {
            iov_base: std::ptr::null_mut(),
            iov_len: 1,
        };
        // SAFETY: `iov` outlives the notification, and the kernel refuses the
        // send before it reads any data.
        let mut op =
            unsafe { ops::send_zc_vec_fixed_raw(&fds.0, &raw const iov, 1, u16::MAX) }.unwrap();
        op.sent().await.unwrap_err();
        op.into_notif().await
    });
    let before = rt.reactor().stats().send_sqes;

    // Small enough that no send comes back short.
    let stats = send_items(&rt, fds, sender, 3, 4096);

    assert_eq!(stats.zc_batches, 3, "{stats:?}");
    assert_eq!(stats.zc_fallbacks, 0, "{stats:?}");
    // Three zero-copy sends, and maybe the refused one: nothing went by copy.
    assert_eq!(stats.zc_copied, 3 + u64::from(refused_copied), "{stats:?}");
    // One send for each batch, and the refused one.
    assert_eq!(rt.reactor().stats().send_sqes - before, 3 + 1);
}
