//! Cancellation-safety stress: futures dropped at arbitrary points must
//! never leak slab entries (the reactor reclaims them via terminal CQEs),
//! and an orphaned op keeps the fd it names open until then.
//!
//! With `IOTGT_TRACE_DIR` set, the tests that end with `save` also write down
//! what they saw of each op. `testing/tlc.sh` replays that against
//! `src/Reactor.model/`.

use std::cell::{Cell, RefCell};
use std::fmt::{Debug, Write as _};
use std::future::{Future, poll_fn};
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Duration;

use iotgt_io::ops::SharedFd;
use iotgt_io::{QueueRuntime, RingConfig, ops};

const OPS: usize = 1000;

/// What a test saw of its ops, as the events of `Reactor.model/ReactorTrace.tla`.
struct Recorder {
    rt: Rc<QueueRuntime>,
    sq_entries: u32,
    ops: Cell<usize>,
    events: RefCell<Vec<String>>,
}

impl Recorder {
    fn new(rt: &Rc<QueueRuntime>, config: RingConfig) -> Rc<Recorder> {
        Rc::new(Recorder {
            rt: Rc::clone(rt),
            sq_entries: config.sq_entries,
            ops: Cell::new(0),
            events: RefCell::default(),
        })
    }

    /// Add an event, with the reactor's counters after it.
    fn event(&self, name: &str, fields: &str) {
        let stats = self.rt.reactor().stats();
        self.events.borrow_mut().push(format!(
            "[e |-> \"{name}\", {fields}pending |-> {}, sqes |-> {}, cqes |-> {}, parks |-> {}]",
            self.rt.reactor().pending_ops(),
            stats.sqes,
            stats.cqes,
            stats.parks,
        ));
    }

    /// Follow the op that was built just now.
    fn op<T: Debug>(self: &Rc<Self>, op: T) -> Recorded<T> {
        let id = self.ops.get() + 1;
        self.ops.set(id);
        let text = format!("{op:?}");
        let multi = text.contains("op: MultiOp {");
        let (_, key) = text.split_once("key: ").expect("no key in the op's Debug");
        let (key, _) = key.split_once(',').expect("no key in the op's Debug");
        let fields = format!("op |-> {id}, key |-> {key}, multi |-> {}, ", tla(multi));
        self.event("submit", &fields);
        Recorded {
            op: Some(op),
            id,
            pending: false,
            recorder: self.clone(),
        }
    }

    /// Write the events as a TLA+ module, if `IOTGT_TRACE_DIR` is set.
    fn save(&self, test: &str) {
        let Some(dir) = std::env::var_os("IOTGT_TRACE_DIR") else {
            return;
        };
        let dir = std::path::Path::new(&dir).join(test);
        let mut module = String::from("---- MODULE Trace ----\n");
        writeln!(module, "SqEntries == {}", self.sq_entries).unwrap();
        let events = self.events.borrow().join(",\n  ");
        writeln!(module, "Recorded == <<\n  {events}\n>>\n====").unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Trace.tla"), module).unwrap();
    }
}

fn tla(b: bool) -> &'static str {
    if b { "TRUE" } else { "FALSE" }
}

/// An op whose polls and drop are recorded.
struct Recorded<T: Debug> {
    /// `None` only while being dropped.
    op: Option<T>,
    id: usize,
    /// The last poll returned `Pending`.
    pending: bool,
    recorder: Rc<Recorder>,
}

impl<T: Debug> Recorded<T> {
    fn poll_with<O>(&mut self, poll: impl FnOnce(&mut T) -> Poll<O>) -> Poll<O> {
        // Polled again: the thread may have parked in between.
        if self.pending {
            self.recorder.event("park", "");
        }
        let op = self.op.as_mut().expect("dropped");
        let res = poll(op);
        self.pending = res.is_pending();
        let done = format!("{op:?}").contains("done: true");
        let (id, ready, done) = (self.id, tla(res.is_ready()), tla(done));
        let fields = format!("op |-> {id}, ready |-> {ready}, done |-> {done}, ");
        self.recorder.event("poll", &fields);
        res
    }
}

impl<T: Debug + Future + Unpin> Future for Recorded<T> {
    type Output = T::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T::Output> {
        self.poll_with(|op| Pin::new(op).poll(cx))
    }
}

impl Recorded<ops::PollMulti> {
    async fn next(&mut self) -> Option<std::io::Result<u32>> {
        // `next()` has no state of its own, so each poll can use a new one.
        poll_fn(|cx| self.poll_with(|op| pin!(op.next()).poll(cx))).await
    }
}

impl<T: Debug> Drop for Recorded<T> {
    fn drop(&mut self) {
        self.op = None;
        self.recorder
            .event("drop", &format!("op |-> {}, ", self.id));
    }
}

/// Park until the reactor has no entry left, for at most about a second.
async fn wait_reclaimed(rec: &Rc<Recorder>) {
    for _ in 0..500 {
        if rec.rt.reactor().pending_ops() == 0 {
            break;
        }
        let sleep = ops::sleep(Duration::from_millis(2)).unwrap();
        rec.op(sleep).await.unwrap();
    }
}

#[test]
fn dropped_ops_drain_completely() {
    drop_all(OPS, 256);
}

/// The same with few ops, for the replay: with 1000, the model checker would
/// have to try the orders in which one park can free them. The queue is as
/// small, so that here too it is full when an op is dropped.
#[test]
fn few_dropped_ops_drain_completely() {
    drop_all(4, 4).save("few_dropped_ops_drain_completely");
}

fn drop_all(count: usize, sq_entries: u32) -> Rc<Recorder> {
    // Sockets with no incoming data: every recv parks in the kernel until
    // cancelled.
    let (a, _b) = UnixStream::pair().unwrap();
    let mut config = RingConfig::default();
    config.sq_entries = sq_entries;
    config.cq_entries = 4096;
    let rt = Rc::new(QueueRuntime::new(config).unwrap());
    let reactor = rt.reactor();
    let recorder = Recorder::new(&rt, config);
    let rec = recorder.clone();

    rt.block_on(async move {
        let fd = SharedFd::new(a);
        let mut never_polled = Vec::new();
        let mut polled_once = Vec::new();
        for i in 0..count {
            let buf = vec![0u8; 16].into_boxed_slice();
            let op = rec.op(ops::recv(&fd, buf).unwrap());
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
        assert_eq!(reactor.pending_ops(), count);
        drop(never_polled);
        drop(polled_once);

        // All entries are orphaned now; cancels + terminal CQEs must
        // reclaim every one of them.
        wait_reclaimed(&rec).await;
        assert_eq!(
            reactor.pending_ops(),
            0,
            "leaked op entries after mass drop"
        );
    });
    recorder
}

#[test]
fn drop_completed_but_unconsumed_op() {
    // An op whose CQE arrived but whose future was dropped before polling
    // the result must also be reclaimed.
    let (a, b) = UnixStream::pair().unwrap();
    let rt = Rc::new(QueueRuntime::new(RingConfig::default()).unwrap());
    let reactor = rt.reactor();
    let recorder = Recorder::new(&rt, RingConfig::default());
    let rec = recorder.clone();

    rt.block_on(async move {
        let (a, b) = (SharedFd::new(a), SharedFd::new(b));
        let buf = vec![0u8; 4].into_boxed_slice();
        let op = rec.op(ops::recv(&a, buf).unwrap());

        // Complete it: write 4 bytes from the other end, then give the
        // reactor a chance to reap (the sleep forces a park cycle).
        let send = ops::send(&b, b"ping".to_vec().into_boxed_slice()).unwrap();
        let (res, _) = rec.op(send).await;
        assert_eq!(res.unwrap(), 4);
        let sleep = ops::sleep(Duration::from_millis(10)).unwrap();
        rec.op(sleep).await.unwrap();

        drop(op); // completed, never consumed
        assert_eq!(reactor.pending_ops(), 0, "completed-unconsumed op leaked");
    });
    recorder.save("drop_completed_but_unconsumed_op");
}

/// A multishot op dropped after a result, with the kernel still armed.
#[test]
fn dropped_multishot_op_drains() {
    let (a, mut b) = UnixStream::pair().unwrap();
    let rt = Rc::new(QueueRuntime::new(RingConfig::default()).unwrap());
    let reactor = rt.reactor();
    let recorder = Recorder::new(&rt, RingConfig::default());
    let rec = recorder.clone();

    rt.block_on(async move {
        let fd = SharedFd::new(a);
        let events = u32::from(libc::POLLIN.cast_unsigned());
        let mut op = rec.op(ops::poll_add_multi(&fd, events).unwrap());
        b.write_all(b"x").unwrap();
        let ready = op.next().await.expect("still armed").unwrap();
        assert_ne!(ready & events, 0);

        drop(op);
        assert_eq!(reactor.pending_ops(), 1, "entry freed before its last CQE");

        wait_reclaimed(&rec).await;
        assert_eq!(reactor.pending_ops(), 0, "leaked multishot op entry");
    });
    recorder.save("dropped_multishot_op_drains");
}

/// A multishot op whose first CQE says that more will come (`F_MORE`), and
/// finds the op dropped: it must not free the entry.
#[test]
fn dropped_multishot_op_outlives_its_first_cqe() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let _host = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let rt = Rc::new(QueueRuntime::new(RingConfig::default()).unwrap());
    let reactor = rt.reactor();
    let recorder = Recorder::new(&rt, RingConfig::default());
    let rec = recorder.clone();

    rt.block_on(async move {
        let fd = SharedFd::new(listener);
        // The kernel accepts the waiting connection when it takes the SQE,
        // before it takes the cancel.
        let op = rec.op(ops::accept_multi(&fd).unwrap());
        drop(op);

        wait_reclaimed(&rec).await;
        assert_eq!(reactor.pending_ops(), 0, "leaked multishot op entry");
        // That CQE, the cancel's, the op's last and one per sleep.
        let stats = reactor.stats();
        assert_eq!(stats.cqes, stats.sqes + 1, "no CQE with F_MORE came");
    });
    recorder.save("dropped_multishot_op_outlives_its_first_cqe");
}

/// Connect `N` clients to a listener, let `drop_accept` build an accept op on
/// it and drop that, and check that each client then sees its connection
/// closed: the kernel accepted it, but nobody took its fd.
fn assert_clients_closed<const N: usize>(drop_accept: impl AsyncFnOnce(&SharedFd)) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let clients: [TcpStream; N] = std::array::from_fn(|_| TcpStream::connect(addr).unwrap());
    let rt = Rc::new(QueueRuntime::new(RingConfig::default()).unwrap());
    let rec = Recorder::new(&rt, RingConfig::default());

    rt.block_on(async move {
        let fd = SharedFd::new(listener);
        drop_accept(&fd).await;
        wait_reclaimed(&rec).await;
        assert_eq!(rec.rt.reactor().pending_ops(), 0, "leaked accept op entry");

        // The listener is still open, so only a close of the accepted
        // connection ends the client's read.
        for mut client in clients {
            client
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let end = client.read(&mut [0u8; 1]);
            assert_eq!(end.expect("accepted connection left open"), 0);
        }
    });
}

/// Long enough for the reactor to reap what an accept op has already done.
async fn park_once() {
    ops::sleep(Duration::from_millis(10))
        .unwrap()
        .await
        .unwrap();
}

#[test]
fn dropped_accept_closes_its_connection() {
    assert_clients_closed::<1>(async |fd| drop(ops::accept(fd).unwrap()));
}

#[test]
fn accept_dropped_with_an_unread_result_closes_its_connection() {
    assert_clients_closed::<1>(async |fd| {
        let op = ops::accept(fd).unwrap();
        park_once().await;
        drop(op);
    });
}

#[test]
fn dropped_accept_multi_closes_its_connections() {
    assert_clients_closed::<3>(async |fd| drop(ops::accept_multi(fd).unwrap()));
}

/// The op is still armed when it is dropped, with results in its entry.
#[test]
fn accept_multi_dropped_with_unread_results_closes_its_connections() {
    assert_clients_closed::<3>(async |fd| {
        let op = ops::accept_multi(fd).unwrap();
        park_once().await;
        drop(op);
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
    let rt = Rc::new(QueueRuntime::new(RingConfig::default()).unwrap());
    let reactor = rt.reactor();
    let recorder = Recorder::new(&rt, RingConfig::default());
    let rec = recorder.clone();

    rt.block_on(async move {
        let fd = SharedFd::new(a);
        let raw = fd.as_raw_fd();
        let socket = file_id(raw).expect("socket open");
        // No await between building the op and dropping it: no park has
        // submitted its SQE.
        let op = rec.op(ops::recv(&fd, vec![0u8; 16].into_boxed_slice()).unwrap());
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
        wait_reclaimed(&rec).await;
        assert_eq!(reactor.pending_ops(), 0, "orphaned op never completed");
        assert_ne!(file_id(raw), Some(socket), "the fd outlived its last op");
    });
    recorder.save("orphaned_op_keeps_its_fd_open");
}
