//! File read/write/fsync/fallocate through the ring.

use std::os::fd::AsRawFd;

use iotgt::uring::ops::SharedFd;
use iotgt::uring::{BackendFile, QueueRuntime, RingConfig, ops};

#[test]
fn write_fsync_read_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    let fd = file.as_raw_fd();
    let file = SharedFd::new(file);

    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    rt.block_on(async move {
        let data: Box<[u8]> = b"hello iotgt".to_vec().into_boxed_slice();
        let (res, _) = ops::write_at(&file, data, 0).unwrap().await;
        assert_eq!(res.unwrap(), 11);

        // SAFETY: `file` stays open across the await.
        unsafe { ops::fsync(ops::BackendFd::Raw(fd), false) }
            .unwrap()
            .await
            .unwrap();

        let buf = vec![0u8; 11].into_boxed_slice();
        let (res, buf) = ops::read_at(&file, buf, 0).unwrap().await;
        assert_eq!(res.unwrap(), 11);
        assert_eq!(&buf[..], b"hello iotgt");
    });
}

#[test]
fn writev_readv_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vdata");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    let fd = file.as_raw_fd();

    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    rt.block_on(async move {
        // Two non-adjacent source buffers written as one vectored op land
        // back to back on disk, in order.
        let a = vec![0x11u8; 4096];
        let b = vec![0x22u8; 2048];
        let iov = [
            libc::iovec {
                iov_base: a.as_ptr().cast_mut().cast(),
                iov_len: a.len(),
            },
            libc::iovec {
                iov_base: b.as_ptr().cast_mut().cast(),
                iov_len: b.len(),
            },
        ];
        // SAFETY: iov + a/b outlive the awaited op.
        let n = unsafe { ops::writev_at_raw(ops::BackendFd::Raw(fd), iov.as_ptr(), 2, 0, 0) }
            .unwrap()
            .await
            .unwrap();
        assert_eq!(n, 4096 + 2048);

        let mut r0 = vec![0u8; 4096];
        let mut r1 = vec![0u8; 2048];
        let riov = [
            libc::iovec {
                iov_base: r0.as_mut_ptr().cast(),
                iov_len: r0.len(),
            },
            libc::iovec {
                iov_base: r1.as_mut_ptr().cast(),
                iov_len: r1.len(),
            },
        ];
        // SAFETY: riov + r0/r1 outlive the awaited op.
        let n = unsafe { ops::readv_at_raw(ops::BackendFd::Raw(fd), riov.as_ptr(), 2, 0, 0) }
            .unwrap()
            .await
            .unwrap();
        assert_eq!(n, 4096 + 2048);
        assert!(r0.iter().all(|&x| x == 0x11));
        assert!(r1.iter().all(|&x| x == 0x22));
    });
}

#[test]
fn writev_readv_fixed_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixeddata");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    let fd = file.as_raw_fd();

    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    let reactor = rt.reactor().clone();
    rt.block_on(async move {
        // One registered buffer holds both the source and the read-back
        // region; the fixed ops reference it by index with iovecs that are
        // sub-ranges of it.
        let mut buf = vec![0u8; 16384];
        // SAFETY: `buf` is not resized or dropped before the
        // `unregister_buffer` at the end of this block, and is not read
        // through a reference while a fixed read is in flight. A failed
        // assertion unwinds with the slot still registered and no op in
        // flight (each is awaited to completion); tolerated in a test.
        let idx = match unsafe { reactor.register_buffer(buf.as_ptr(), buf.len()) } {
            Ok(idx) => idx,
            Err(e) => {
                eprintln!("skip: {e}");
                return;
            }
        };

        // Source: [0x11 ×4096][0x22 ×2048] at the front of the registered buf.
        buf[..4096].fill(0x11);
        buf[4096..6144].fill(0x22);
        let base = buf.as_ptr();
        // SAFETY: all offsets stay within the 16 KiB registered buffer.
        let (w1, r0, r1) = unsafe { (base.add(4096), base.add(8192), base.add(8192 + 4096)) };
        let wiov = [
            libc::iovec {
                iov_base: base.cast_mut().cast(),
                iov_len: 4096,
            },
            libc::iovec {
                iov_base: w1.cast_mut().cast(),
                iov_len: 2048,
            },
        ];
        // SAFETY: iov bases lie within registered buffer `idx`; buf outlives
        // the awaited op.
        let n = unsafe {
            ops::writev_fixed_at_raw(ops::BackendFd::Raw(fd), wiov.as_ptr(), 2, 0, idx, 0)
        }
        .unwrap()
        .await
        .unwrap();
        assert_eq!(n, 6144);

        // Read back into the second half of the same registered buffer.
        let riov = [
            libc::iovec {
                iov_base: r0.cast_mut().cast(),
                iov_len: 4096,
            },
            libc::iovec {
                iov_base: r1.cast_mut().cast(),
                iov_len: 2048,
            },
        ];
        // SAFETY: as the write; the read-back region is within buffer `idx`.
        let n = unsafe {
            ops::readv_fixed_at_raw(ops::BackendFd::Raw(fd), riov.as_ptr(), 2, 0, idx, 0)
        }
        .unwrap()
        .await
        .unwrap();
        assert_eq!(n, 6144);
        assert!(buf[8192..12288].iter().all(|&x| x == 0x11), "first segment");
        assert!(
            buf[12288..14336].iter().all(|&x| x == 0x22),
            "second segment"
        );

        reactor.unregister_buffer(idx);
    });
}

// Round-trip through a registered fixed-file: register the fd once, then drive
// writev/readv addressed by the fixed-file index. Skips/falls back to Raw where
// the kernel lacks the fixed-file table.
#[test]
fn fixed_file_writev_readv_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixedfile");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    let file = BackendFile::new(file);
    let fd = file.as_raw_fd();

    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    let reactor = rt.reactor();
    rt.block_on(async move {
        // Lazily register the fd into the per-thread fixed-file table. When the
        // kernel supports it, registration must succeed; otherwise fall back to
        // the raw fd so the round-trip still exercises the data path.
        let target = match reactor.fixed_file_index(&file) {
            Ok(idx) => {
                assert!(
                    iotgt::uring::fixed_files_supported(),
                    "got a fixed-file index but support reported false"
                );
                ops::BackendFd::Fixed(idx)
            }
            Err(e) => {
                assert!(
                    !iotgt::uring::fixed_files_supported(),
                    "no index handed out despite fixed-file support: {e}"
                );
                eprintln!("{e}; falling back to Raw");
                ops::BackendFd::Raw(fd)
            }
        };
        // A second lookup must hit the cache and yield the same target index.
        assert!(
            matches!(
                (target, reactor.fixed_file_index(&file)),
                (ops::BackendFd::Fixed(a), Ok(b)) if a == b
            ) || matches!(target, ops::BackendFd::Raw(_)),
            "fixed-file index not stable across lookups"
        );

        let a = vec![0x33u8; 4096];
        let b = vec![0x44u8; 2048];
        let wiov = [
            libc::iovec {
                iov_base: a.as_ptr().cast_mut().cast(),
                iov_len: a.len(),
            },
            libc::iovec {
                iov_base: b.as_ptr().cast_mut().cast(),
                iov_len: b.len(),
            },
        ];
        // SAFETY: wiov + a/b outlive the awaited op.
        let n = unsafe { ops::writev_at_raw(target, wiov.as_ptr(), 2, 0, 0) }
            .unwrap()
            .await
            .unwrap();
        assert_eq!(n, 4096 + 2048);

        let mut r0 = vec![0u8; 4096];
        let mut r1 = vec![0u8; 2048];
        let riov = [
            libc::iovec {
                iov_base: r0.as_mut_ptr().cast(),
                iov_len: r0.len(),
            },
            libc::iovec {
                iov_base: r1.as_mut_ptr().cast(),
                iov_len: r1.len(),
            },
        ];
        // SAFETY: riov + r0/r1 outlive the awaited op.
        let n = unsafe { ops::readv_at_raw(target, riov.as_ptr(), 2, 0, 0) }
            .unwrap()
            .await
            .unwrap();
        assert_eq!(n, 4096 + 2048);
        assert!(
            r0.iter().all(|&x| x == 0x33),
            "first segment via fixed file"
        );
        assert!(
            r1.iter().all(|&x| x == 0x44),
            "second segment via fixed file"
        );
    });
}

#[test]
fn fallocate_punch_hole_zeroes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("holes");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    let fd = file.as_raw_fd();
    let file = SharedFd::new(file);

    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    rt.block_on(async move {
        let data = vec![0xAAu8; 8192].into_boxed_slice();
        let (res, _) = ops::write_at(&file, data, 0).unwrap().await;
        assert_eq!(res.unwrap(), 8192);

        let mode = libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE;
        // SAFETY: `file` stays open across the await.
        unsafe { ops::fallocate(ops::BackendFd::Raw(fd), mode, 0, 4096) }
            .unwrap()
            .await
            .unwrap();

        let buf = vec![0xFFu8; 8192].into_boxed_slice();
        let (res, buf) = ops::read_at(&file, buf, 0).unwrap().await;
        assert_eq!(res.unwrap(), 8192);
        assert!(buf[..4096].iter().all(|&b| b == 0), "hole not zeroed");
        assert!(buf[4096..].iter().all(|&b| b == 0xAA), "data clobbered");
    });
}

#[test]
fn block_discard_on_regular_file_is_rejected() {
    // No regular file implements BLOCK_URING_CMD_DISCARD: most filesystems
    // have no uring_cmd handler (EOPNOTSUPP), and btrfs has one that does not
    // know the command (EINVAL). The round trip proves the op is wired (SQE
    // built, CQE reaped, errno surfaced) without needing a block device; the
    // real discard is gated in the VM.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notablockdev");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    file.set_len(1 << 20).unwrap();
    let fd = file.as_raw_fd();

    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    rt.block_on(async move {
        // SAFETY: `file` stays open across the await.
        let err = unsafe { ops::block_discard(ops::BackendFd::Raw(fd), 0, 4096) }
            .unwrap()
            .await
            .expect_err("regular files do not implement the block discard");
        assert!(
            matches!(err.raw_os_error(), Some(libc::EOPNOTSUPP | libc::EINVAL)),
            "unexpected errno: {err}"
        );
    });
}

/// A stray `unregister_buffer` (out of range, or an index that is already
/// free) must not reach the free list: in release builds it is ignored, in
/// debug builds it trips the assertion.
#[test]
fn stray_unregister_is_rejected() {
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    let reactor = rt.reactor().clone();
    let before = reactor.fixed_buffers_free();
    for idx in [u16::MAX, 0] {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            reactor.unregister_buffer(idx);
        }));
        assert_eq!(r.is_err(), cfg!(debug_assertions), "idx {idx}");
    }
    assert_eq!(reactor.fixed_buffers_free(), before);
}

/// An op whose future and file are dropped while its SQE is still queued
/// must run on its own file, not on the next one in the fixed-file slot.
///
/// Pipes, because a pipe write completes as it is submitted: a file write
/// may go to a kernel worker, where the dropped future's cancel stops it.
#[test]
fn queued_op_misses_the_next_file_in_its_slot() {
    use std::io::Read;

    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    if !iotgt::uring::fixed_files_supported() {
        eprintln!("kernel lacks the fixed-file table; skipping");
        return;
    }
    let reactor = rt.reactor();
    let pipe = || {
        let (reader, writer) = std::io::pipe().unwrap();
        // SAFETY: plain fcntl on an owned fd.
        let r = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        assert_eq!(r, 0);
        (reader, BackendFile::new(writer))
    };
    let (mut old_reader, old) = pipe();
    let (mut new_reader, new) = pipe();
    let (_, third) = pipe();
    let data = [0xcc; 512];
    rt.block_on(async {
        let idx = reactor.fixed_file_index(&old).unwrap();
        // SAFETY: `data` outlives the drain below, and the slot is released
        // only after this op completes, which is what is tested.
        let op = unsafe { ops::write_at_raw(ops::BackendFd::Fixed(idx), data.as_ptr(), 512, 0) };
        drop(op.unwrap());
        drop(old);
        let next = reactor.fixed_file_index(&new).unwrap();
        reactor.drain().await;
        let err = new_reader
            .read(&mut [0; 1024])
            .expect_err("the old file's write reached the new one");
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
        assert_ne!(next, idx, "slot reused while its op was queued");

        // With the op gone, the slot is released.
        ops::sleep(std::time::Duration::from_millis(1))
            .unwrap()
            .await
            .unwrap();
        assert_eq!(reactor.fixed_file_index(&third), Ok(idx));
    });
    assert_eq!(old_reader.read(&mut [0; 1024]).unwrap(), 512);
}

/// A file that found the table full gets a slot once another is released.
#[test]
fn full_file_table_recovers() {
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    if !iotgt::uring::fixed_files_supported() {
        eprintln!("kernel lacks the fixed-file table; skipping");
        return;
    }
    let reactor = rt.reactor();
    let null = || BackendFile::new(std::fs::File::open("/dev/null").unwrap());
    let mut held = Vec::new();
    let waiting = loop {
        let file = null();
        if reactor.fixed_file_index(&file).is_err() {
            break file;
        }
        held.push(file);
        assert!(held.len() < 1000, "the table never fills up");
    };
    let released = held.pop().unwrap();
    let idx = reactor.fixed_file_index(&released);
    drop(released);
    rt.block_on(async {
        ops::sleep(std::time::Duration::from_millis(1))
            .unwrap()
            .await
            .unwrap();
    });
    assert!(idx.is_ok());
    assert_eq!(reactor.fixed_file_index(&waiting), idx);
}
