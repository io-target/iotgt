//! A file backend dropped while its reactor lives on: a later backend that
//! gets the same fd number must reach its own file, and the dropped one's
//! fixed-file slot must be released.
//!
//! These tests depend on fd numbers and on who else has a file open, so
//! they live in their own process and take [`SERIAL`].

use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use iotgt::backend::FileBackend;
use iotgt::engine::backend::{Backend, LbaRange};
use iotgt::engine::buf::AlignedBuf;
use iotgt::uring::{QueueRuntime, RingConfig, ops};

const BLK: usize = 4096;

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A scratch file of 16 blocks of `fill`, on a real filesystem.
fn image(name: &str, fill: u8) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, vec![fill; 16 * BLK]).unwrap();
    path.canonicalize().unwrap()
}

fn open(path: &Path) -> FileBackend {
    FileBackend::open(path, false).unwrap()
}

/// The fd number this process has open on `path`, if any.
fn fd_number(path: &Path) -> Option<i32> {
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .map(|entry| entry.unwrap())
        .find(|entry| std::fs::read_link(entry.path()).is_ok_and(|target| target == path))
        .and_then(|entry| entry.file_name().to_str()?.parse().ok())
}

/// Wait on the ring, so that the reactor parks, until `done`.
async fn park_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        ops::sleep(Duration::from_millis(1)).unwrap().await.unwrap();
    }
}

/// Whether nothing else has `path` open: a write lease is refused while
/// anyone does, an io_uring file table included.
fn is_closed(path: &Path) -> bool {
    let file = std::fs::File::open(path).unwrap();
    // SAFETY: plain fcntl on an fd this function owns.
    let r = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLEASE, libc::F_WRLCK) };
    if r < 0 {
        let err = std::io::Error::last_os_error();
        assert_eq!(err.raw_os_error(), Some(libc::EAGAIN), "lease: {err}");
    }
    r == 0
}

async fn first_byte(be: &FileBackend) -> u8 {
    let mut buf = AlignedBuf::zeroed(BLK);
    be.read(0, &mut buf[..BLK]).await.unwrap();
    buf[0]
}

#[test]
fn reused_fd_number_reaches_the_new_file() {
    let _serial = serial();
    let (a, b) = (image("reuse-a", 0xaa), image("reuse-b", 0xbb));
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    rt.block_on(async {
        let be = open(&a);
        assert_eq!(first_byte(&be).await, 0xaa);
        let number = fd_number(&a).expect("open");
        drop(be);
        park_until("the fd is closed", || fd_number(&a).is_none()).await;

        let be = open(&b);
        assert_eq!(fd_number(&b), Some(number), "the fd number must be reused");
        assert_eq!(first_byte(&be).await, 0xbb, "read reached the old file");

        let mut buf = AlignedBuf::zeroed(BLK);
        buf.fill(0xcc);
        be.write(0, &buf[..BLK]).await.unwrap();
        let blocks = |bytes: usize| u32::try_from(bytes >> be.block_shift()).unwrap();
        be.write_zeroes(LbaRange {
            slba: u64::from(blocks(BLK)),
            nlb: blocks(BLK),
        })
        .await
        .unwrap();
        be.flush().await.unwrap();
    });
    let (a, b) = (std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
    assert!(a.iter().all(|&x| x == 0xaa), "the old file was changed");
    assert!(b[..BLK].iter().all(|&x| x == 0xcc), "write missed the file");
    assert!(
        b[BLK..2 * BLK].iter().all(|&x| x == 0),
        "write-zeroes missed the file"
    );
}

#[test]
fn dropped_backends_release_their_slots() {
    let _serial = serial();
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    if rt.reactor().fixed_file_table().is_err() {
        eprintln!("kernel lacks the fixed-file table; skipping");
        return;
    }
    let paths: Vec<PathBuf> = (0..50).map(|i| image(&format!("slots-{i}"), i)).collect();
    rt.block_on(async {
        // 50 at a time, so that each round holds 50 distinct fd numbers, and
        // three rounds need more slots than the table's 64.
        for round in 0..3 {
            let backends: Vec<FileBackend> = paths.iter().map(|p| open(p)).collect();
            for (i, be) in backends.iter().enumerate() {
                assert_eq!(usize::from(first_byte(be).await), i, "round {round}");
            }
            drop(backends);
            // The reactor releases slots when it parks.
            for path in &paths {
                park_until("a dropped backend's file is closed", || is_closed(path)).await;
            }
        }
    });
}

/// A busy thread that keeps dropping timers (a keepalive in a `select!`)
/// parks each time with a cancelled one in flight. That must not hold up
/// the release.
#[test]
fn dropped_timers_do_not_delay_the_release() {
    let _serial = serial();
    let path = image("timers", 0x22);
    let null = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/null")
        .unwrap();
    let null = ops::SharedFd::new(null);
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    rt.block_on(async {
        let be = open(&path);
        assert_eq!(first_byte(&be).await, 0x22);
        drop(be);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !is_closed(&path) {
            assert!(Instant::now() < deadline, "dropped timers block release");
            drop(ops::sleep(Duration::from_secs(60)).unwrap());
            // Completes as it is submitted, together with the cancel.
            let (written, _) = ops::write_at(&null, Box::new([0; 8]), 0).unwrap().await;
            written.unwrap();
        }
    });
}

#[test]
fn idle_thread_releases_a_backend_dropped_elsewhere() {
    let _serial = serial();
    let path = image("idle", 0x11);
    let be = std::sync::Arc::new(open(&path));
    let (used_tx, used_rx) = mpsc::channel();
    let queue_be = std::sync::Arc::clone(&be);
    let queue = std::thread::spawn(move || {
        let rt = QueueRuntime::new(RingConfig::default()).unwrap();
        rt.block_on(async {
            assert_eq!(first_byte(&queue_be).await, 0x11);
            drop(queue_be);
            used_tx.send(()).unwrap();
            // Idle, with one op pending as a queue thread's mailbox has.
            ops::sleep(Duration::from_secs(4)).unwrap().await.unwrap();
        });
    });
    used_rx.recv().unwrap();
    // Let the queue thread go to sleep, then drop the last reference here.
    std::thread::sleep(Duration::from_millis(100));
    drop(be);
    // The park backstop is 1 s.
    let deadline = Instant::now() + Duration::from_millis(2500);
    while !is_closed(&path) {
        assert!(Instant::now() < deadline, "idle thread keeps the file open");
        std::thread::sleep(Duration::from_millis(20));
    }
    queue.join().unwrap();
}
