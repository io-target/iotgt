//! Command data buffers viewed as one or more physical segments.
//!
//! A command's payload no longer has to be one contiguous allocation: it
//! can be a contiguous run leased from a shared per-queue pool or a scatter
//! list when the pool is fragmented. Consumers — backend IO, the gather-send
//! staging, digest passes — go through the segment API ([`SlotData::segs`],
//! [`SlotData::write_at`], [`SlotData::for_each_seg`], [`SlotData::as_slice`])
//! and never name the backing.
//!
//! [`SlotData`] has three backings (`Owner`): `Empty` (resting between
//! commands), `Owned` (one page-aligned `AlignedBuf` — admin buffers and the
//! never-block write fallback), and `Pool` (pages leased from a [`BufPool`],
//! returned on drop).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::task::{Poll, Waker};

use crate::engine::buf::AlignedBuf;

#[cfg(feature = "verify")]
mod proof;

/// Allocation granule and minimum segment size.
pub const PAGE: usize = 4096;

/// Default per-IO-queue data-buffer pool size, in MiB. The single source for
/// the `--queue-buf-mb` CLI default, the JSON `queue_buf_mb` default, and the
/// in-process `TargetConfig` default.
pub const DEFAULT_POOL_MB: usize = 8;

/// Maximum single-command transfer: 128 KiB. Transfers are validated
/// against this; a slot leases exactly the transfer size.
pub const MAX_TRANSFER_BYTES: u32 = 128 * 1024;

/// Max physical segments a single command buffer can span:
/// [`MAX_TRANSFER_BYTES`] divided by the 4 KiB page granule.
#[cfg_attr(feature = "verify", vstd::prelude::verus_spec)]
pub const MAX_SEGS: usize = 32;

const _: () = assert!(MAX_SEGS * 4096 == MAX_TRANSFER_BYTES as usize);

/// One physically-contiguous run of a command's data buffer.
///
/// The pointer may target a shared pool slab or kernel-owned ring
/// memory, so it is raw; the owning [`SlotData`] keeps the backing alive
/// for the segment's lifetime.
#[derive(Clone, Copy, Debug)]
pub struct Seg {
    /// Start of the run.
    pub ptr: *mut u8,
    /// Length of the run in bytes.
    pub len: usize,
}

/// A provider of recv-ring sub-buffers, implemented outside the engine (in
/// the transport, which owns the `iotgt_io` ring) so `engine` keeps its
/// no-`iotgt_io`-dependency invariant. A ring-backed [`SlotData`] holds an
/// `Rc<dyn RingProvider>` (a refcount clone of one long-lived handle — no
/// per-write allocation) and returns the borrowed sub-buffer on drop.
pub trait RingProvider {
    /// The io_uring fixed-buffer index of sub-buffer `bid`, if registered, so
    /// the backend can `WRITE_FIXED` straight from ring memory.
    fn buf_index(&self, bid: u16) -> Option<u16>;
    /// Release one borrow of sub-buffer `bid` (a retained write finished).
    ///
    /// # Safety
    ///
    /// The call must give up one borrow of `bid` that the caller holds and
    /// has not released yet, and nothing may use the region that borrow
    /// pinned afterwards. [`SlotData`]'s drop makes this call for the borrow
    /// [`SlotData::ring`] handed it.
    unsafe fn release(&self, bid: u16);
}

/// A command's data buffer, as a (possibly scattered) segment list.
///
/// The `segs` are the view every consumer uses; `owner` keeps the backing
/// alive and, for a pool lease, returns the pages on drop.
pub struct SlotData {
    segs: [Seg; MAX_SEGS],
    nsegs: u8,
    len: usize,
    owner: Owner,
}

impl std::fmt::Debug for SlotData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlotData")
            .field("len", &self.len)
            .field("segs", &self.segs())
            .finish_non_exhaustive()
    }
}

enum Owner {
    /// No buffer leased (the resting state between commands).
    Empty,
    /// A single owned page-aligned allocation (drops itself).
    Owned(#[allow(dead_code)] AlignedBuf),
    /// Pages leased from a [`BufPool`]; returned on drop.
    Pool(Rc<BufPool>),
    /// A retained region of a recv-ring sub-buffer (zero-copy write receive):
    /// the segment points into ring memory the `provider` keeps borrowed until
    /// this drops, when `provider.release(bid)` runs.
    Ring {
        provider: Rc<dyn RingProvider>,
        bid: u16,
    },
}

const NULL_SEG: Seg = Seg {
    ptr: std::ptr::null_mut(),
    len: 0,
};

impl Drop for SlotData {
    fn drop(&mut self) {
        match &self.owner {
            Owner::Pool(pool) => pool.free_segs(&self.segs[..self.nsegs as usize]),
            // SAFETY: `SlotData::ring`'s caller handed this value one borrow
            // of `bid`, released only here; the segments die with `self`.
            Owner::Ring { provider, bid } => unsafe { provider.release(*bid) },
            Owner::Empty | Owner::Owned(_) => {}
        }
    }
}

#[allow(missing_docs)] // accessor names mirror the field semantics
impl SlotData {
    /// No buffer leased. Accessors that need bytes panic until a lease
    /// replaces this (the recv path / dispatch lease before use).
    pub fn empty() -> SlotData {
        SlotData {
            segs: [NULL_SEG; MAX_SEGS],
            nsegs: 0,
            len: 0,
            owner: Owner::Empty,
        }
    }

    /// A single owned buffer of `len` bytes (rounded up to a page).
    pub fn owned(len: usize) -> SlotData {
        let buf = AlignedBuf::zeroed(len);
        let n = buf.len();
        let ptr = buf.as_ptr().cast_mut();
        let mut segs = [NULL_SEG; MAX_SEGS];
        segs[0] = Seg { ptr, len: n };
        SlotData {
            segs,
            nsegs: 1,
            len: n,
            owner: Owner::Owned(buf),
        }
    }

    /// A zero-copy lease of one contiguous region `ptr..ptr+len` of recv-ring
    /// sub-buffer `bid`. The caller must have already taken the borrow
    /// (`provider`-side `borrow(bid)`); the matching release runs on drop.
    ///
    /// # Safety
    /// The caller hands this `SlotData` one borrow of `bid` that it holds and
    /// will not release itself: the drop releases it through
    /// [`RingProvider::release`]. `ptr..ptr+len` must be a valid region of
    /// sub-buffer `bid` that this borrow keeps alive for this `SlotData`'s
    /// whole lifetime.
    pub unsafe fn ring(
        provider: Rc<dyn RingProvider>,
        bid: u16,
        ptr: *mut u8,
        len: usize,
    ) -> SlotData {
        let mut segs = [NULL_SEG; MAX_SEGS];
        segs[0] = Seg { ptr, len };
        SlotData {
            segs,
            nsegs: 1,
            len,
            owner: Owner::Ring { provider, bid },
        }
    }

    /// Logical capacity in bytes (sum of segment lengths).
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// True when the buffer is one contiguous run.
    pub fn is_contiguous(&self) -> bool {
        self.nsegs == 1
    }

    /// The physical segments backing this buffer (1 entry when contiguous).
    pub fn segs(&self) -> &[Seg] {
        &self.segs[..self.nsegs as usize]
    }

    /// Whether the backing is a registered pool lease (vs owned/empty/ring).
    /// The NVMe/RDMA transport RDMA-READs host write-data straight into the slot
    /// using the pool arena's MR key, which is valid only for pool-leased
    /// segments; an owned fallback (pool momentarily full) must take another path.
    pub fn is_pool(&self) -> bool {
        matches!(self.owner, Owner::Pool(_))
    }

    /// The io_uring fixed-buffer index covering these segments, when this is a
    /// registered pool lease (`None` for owned/admin buffers). The backend
    /// uses it to pick `READV_FIXED`/`WRITEV_FIXED` over plain readv/writev.
    pub fn buf_index(&self) -> Option<u16> {
        match &self.owner {
            Owner::Pool(pool) => pool.buf_index(),
            Owner::Ring { provider, bid } => provider.buf_index(*bid),
            Owner::Owned(_) | Owner::Empty => None,
        }
    }

    /// Contiguous read view.
    ///
    /// # Panics
    ///
    /// Always, if the buffer is scattered -- not just in debug builds.
    /// The assert is what makes the slice sound, so it cannot be
    /// compiled out; check [`Self::is_contiguous`] first when a lease may
    /// span segments, or use [`Self::segs`] to walk them.
    pub fn as_slice(&self) -> &[u8] {
        // A hard assert, not debug-only: on a scattered buffer `seg[0]` is
        // one page but `self.len` may be larger, so the slice would read
        // past it. Contiguity guarantees `self.len <= segs[0].len`.
        assert!(self.is_contiguous(), "as_slice on a scattered buffer");
        // SAFETY: seg[0] is our exclusively-owned run of `self.len` bytes,
        // alive for as long as `self` (and thus this borrow).
        unsafe { std::slice::from_raw_parts(self.segs[0].ptr, self.len) }
    }

    /// Contiguous write view.
    ///
    /// # Panics
    ///
    /// Always, if the buffer is scattered -- see [`Self::as_slice`].
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // Hard assert for the same reason as [`Self::as_slice`].
        assert!(self.is_contiguous(), "as_mut_slice on a scattered buffer");
        // SAFETY: as `as_slice`, plus `&mut self` gives exclusivity.
        unsafe { std::slice::from_raw_parts_mut(self.segs[0].ptr, self.len) }
    }

    /// Copy `src` into the buffer at logical offset `off`, crossing
    /// segment boundaries as needed.
    ///
    /// What fits is copied. If the range goes past the end of the buffer, a
    /// debug build then panics, and a release build drops the rest.
    pub fn write_at(&mut self, off: usize, mut src: &[u8]) {
        let segs = self.segs();
        let mut left = Left {
            seg: 0,
            off,
            len: src.len(),
        };
        while let Some((i, o, n)) = next_piece(segs, &mut left) {
            let (piece, rest) = src.split_at(n);
            // SAFETY: ptr.add(o)..+n stays within this owned segment (the
            // contract of `next_piece`); `piece` holds n bytes and is disjoint.
            unsafe { std::ptr::copy_nonoverlapping(piece.as_ptr(), segs[i].ptr.add(o), n) };
            src = rest;
        }
        debug_assert!(left.len == 0, "write_at past end of buffer");
    }

    /// Invoke `f` with each contiguous sub-slice of the logical range
    /// `[off, off+len)`, in order.
    ///
    /// What is inside the buffer is visited. If the range goes past the end,
    /// a debug build then panics, and a release build skips the rest.
    pub fn for_each_seg(&self, off: usize, len: usize, mut f: impl FnMut(&[u8])) {
        let segs = self.segs();
        let mut left = Left { seg: 0, off, len };
        while let Some((i, o, n)) = next_piece(segs, &mut left) {
            // SAFETY: ptr.add(o)..+n stays within this owned segment (the
            // contract of `next_piece`).
            f(unsafe { std::slice::from_raw_parts(segs[i].ptr.add(o), n) });
        }
        debug_assert_eq!(left.len, 0, "for_each_seg past end of buffer");
    }
}

/// What is left of a logical range: `len` bytes, the first one `off` bytes
/// into segment `seg` or beyond it.
struct Left {
    seg: usize,
    off: usize,
    len: usize,
}

/// The next contiguous piece of `left`, as (segment index, offset in that
/// segment, length), taken off the front of `left`. `None` when no byte of
/// `left` lies in `segs`: then `left.len` counts the bytes past the end.
#[cfg_attr(feature = "verify", vstd::prelude::verus_spec(piece => ensures proof::next(segs, *vstd::prelude::old(left), piece, *final(left))))]
#[inline]
fn next_piece(segs: &[Seg], left: &mut Left) -> Option<(usize, usize, usize)> {
    #[cfg_attr(verus_only, vstd::prelude::verus_spec(invariant proof::skipped(segs, *vstd::prelude::old(left), *left), decreases proof::to_skip(segs, *left)))]
    while left.len > 0 && left.seg < segs.len() {
        let seg_len = segs[left.seg].len;
        if left.off >= seg_len {
            left.off -= seg_len;
            left.seg += 1;
            continue;
        }
        let take = (seg_len - left.off).min(left.len);
        let piece = (left.seg, left.off, take);
        left.seg += 1;
        left.off = 0;
        left.len -= take;
        return Some(piece);
    }
    None
}

/// A free run of contiguous pages (page units, not bytes).
#[derive(Clone, Copy)]
struct Run {
    start: u32,
    len: u32,
}

/// A per-queue contiguous data-buffer arena with a coalescing free-run
/// allocator. Hands out [`SlotData`] leases — contiguous when a single
/// run fits, otherwise a scatter list of up to [`MAX_SEGS`] runs. Single
/// threaded (`Cell`/`RefCell`, no atomics), like the rest of core.
pub struct BufPool {
    base: AlignedBuf,
    npages: u32,
    /// Free runs, kept sorted by `start` and coalesced.
    free: RefCell<Vec<Run>>,
    free_pages: Cell<u32>,
    /// Tasks parked waiting for pages; woken on any free.
    waiters: RefCell<Vec<Waker>>,
    /// Set by [`Self::close`] at queue teardown: an [`Self::alloc_await`]
    /// that cannot be served at once returns `None` instead of parking.
    closed: Cell<bool>,
    /// io_uring fixed-buffer index for the whole arena, set once the
    /// transport registers it (`None` until then, or if that failed). Pool
    /// leases carry it to the backend so disk IO can use
    /// `READV_FIXED`/`WRITEV_FIXED`.
    buf_index: Cell<Option<u16>>,
    /// Page-aligned region carved from the arena for the send path's header
    /// gather (`reserve_arena`), shared with payloads under one `buf_index` so
    /// a vectored fixed-buffer ZC send needs no per-send page map. Never freed
    /// back to `free`; lives as long as the pool.
    send_arena: Cell<Option<(*mut u8, usize)>>,
}

impl std::fmt::Debug for BufPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BufPool")
            .field("npages", &self.npages)
            .field("free_pages", &self.free_pages.get())
            .field("closed", &self.closed.get())
            .field("buf_index", &self.buf_index.get())
            .finish_non_exhaustive()
    }
}

/// The first page of `run`.
#[cfg_attr(feature = "verify", vstd::prelude::verus_spec(start => ensures start == run.start))]
fn start_of(run: &Run) -> u32 {
    run.start
}

/// The index of the first run in `free`, sorted by start, that starts at
/// `start` or later.
#[cfg_attr(feature = "verify", vstd::prelude::verus_spec(pos => ensures proof::found(free, start, pos)))]
fn first_from(free: &[Run], start: u32) -> usize {
    #[cfg(feature = "verify")]
    vstd::prelude::proof!(proof::lemma_starts_are_ordered());
    match free.binary_search_by_key(&start, start_of) {
        Ok(pos) | Err(pos) => pos,
    }
}

/// Insert `run` into the sorted free list, coalescing with neighbors.
#[cfg_attr(feature = "verify", vstd::prelude::verus_spec(requires proof::can_insert(*vstd::prelude::old(free), run), ensures proof::released(*vstd::prelude::old(free), run, *final(free))))]
fn insert_run(free: &mut Vec<Run>, run: Run) {
    #[cfg(feature = "verify")]
    vstd::prelude::proof!(proof::lemma_release(free, run));
    let pos = first_from(free, run.start);
    free.insert(pos, run);
    // Merge with the following run, then the preceding one.
    if pos + 1 < free.len() && free[pos].start + free[pos].len == free[pos + 1].start {
        free[pos].len += free[pos + 1].len;
        free.remove(pos + 1);
    }
    if pos > 0 && free[pos - 1].start + free[pos - 1].len == free[pos].start {
        free[pos - 1].len += free[pos].len;
        free.remove(pos);
    }
}

/// The index of the first run in `free` that has `pages` pages or more.
#[cfg_attr(feature = "verify", vstd::prelude::verus_spec(found => ensures proof::fit(free, pages, found)))]
#[allow(clippy::needless_range_loop, clippy::manual_find)] // Verus has no contract for `position`
fn first_fit(free: &[Run], pages: u32) -> Option<usize> {
    #[cfg_attr(verus_only, vstd::prelude::verus_spec(invariant proof::none_fits(free, pages, i)))]
    for i in 0..free.len() {
        if free[i].len >= pages {
            return Some(i);
        }
    }
    None
}

/// Take `pages` pages in one piece: the front of the first run that has
/// them. Gives their first page, or `None` and leaves `free` as it is.
#[cfg_attr(feature = "verify", vstd::prelude::verus_spec(start => requires proof::can_take(*vstd::prelude::old(free), pages), ensures proof::took_run(*vstd::prelude::old(free), pages, start, *final(free))))]
fn take_run(free: &mut Vec<Run>, pages: u32) -> Option<u32> {
    #[cfg(feature = "verify")]
    vstd::prelude::proof!(proof::lemma_take_run(free, pages));
    let i = first_fit(free, pages)?;
    let start = free[i].start;
    free[i].start += pages;
    free[i].len -= pages;
    if free[i].len == 0 {
        free.remove(i);
    }
    Some(start)
}

/// Take `pages` pages as the runs at the front of `free`, the last one
/// maybe in part. Gives the runs and their number, or `None` and leaves
/// `free` as it is: when it has too few pages, or they are in more than
/// [`MAX_SEGS`] runs.
#[cfg_attr(feature = "verify", vstd::prelude::verus_spec(lease => requires proof::can_take(*vstd::prelude::old(free), pages), ensures proof::took_scattered(*vstd::prelude::old(free), pages, lease, *final(free))))]
fn take_scattered(free: &mut Vec<Run>, pages: u32) -> Option<([Run; MAX_SEGS], usize)> {
    #[cfg(feature = "verify")]
    vstd::prelude::proof!(proof::lemma_take_scattered(free, pages));
    // Confirm it fits in ≤ MAX_SEGS runs before mutating.
    let mut need = pages;
    let mut count = 0;
    #[cfg_attr(verus_only, vstd::prelude::verus_spec(iter => invariant proof::counting(*vstd::prelude::old(free), pages, *free, iter.index(), count, need), ensures proof::counted(*vstd::prelude::old(free), pages, *free, count, need), proof::at_end(*free, count, need)))]
    for r in free.iter() {
        if need == 0 {
            break;
        }
        count += 1;
        if count > MAX_SEGS {
            return None;
        }
        need = need.saturating_sub(r.len);
    }
    if need > 0 {
        return None;
    }

    // Carve from the front; every taken run is whole except the last.
    let mut runs = [Run { start: 0, len: 0 }; MAX_SEGS];
    let mut need = pages;
    let mut nsegs = 0usize;
    #[cfg_attr(verus_only, vstd::prelude::verus_spec(invariant proof::carving(*vstd::prelude::old(free), pages, *free, runs, nsegs, need), decreases need))]
    while need > 0 {
        let take = need.min(free[0].len);
        runs[nsegs] = Run {
            start: free[0].start,
            len: take,
        };
        nsegs += 1;
        free[0].start += take;
        free[0].len -= take;
        need -= take;
        if free[0].len == 0 {
            free.remove(0);
        }
    }
    Some((runs, nsegs))
}

#[allow(missing_docs)] // method names mirror the semantics
impl BufPool {
    /// A pool of `bytes` rounded up to a whole number of pages (min 1).
    pub fn new(bytes: usize) -> Rc<BufPool> {
        let npages = u32::try_from(bytes.div_ceil(PAGE).max(1)).expect("pool page count fits u32");
        let base = AlignedBuf::zeroed(npages as usize * PAGE);
        Rc::new(BufPool {
            base,
            npages,
            free: RefCell::new(vec![Run {
                start: 0,
                len: npages,
            }]),
            free_pages: Cell::new(npages),
            waiters: RefCell::new(Vec::new()),
            closed: Cell::new(false),
            buf_index: Cell::new(None),
            send_arena: Cell::new(None),
        })
    }

    /// The whole arena as `(ptr, len)` — what the transport registers as one
    /// io_uring fixed buffer.
    pub fn arena(&self) -> (*const u8, usize) {
        (self.base.as_ptr(), self.npages as usize * PAGE)
    }

    /// Record the fixed-buffer index the transport registered the arena under.
    pub(crate) fn set_buf_index(&self, idx: u16) {
        self.buf_index.set(Some(idx));
    }

    /// The arena's fixed-buffer index, if registered.
    pub fn buf_index(&self) -> Option<u16> {
        self.buf_index.get()
    }

    /// Clear and return the fixed-buffer index (teardown, before unregister).
    pub(crate) fn take_buf_index(&self) -> Option<u16> {
        self.buf_index.take()
    }

    /// Permanently reserve `bytes` (rounded up to whole pages) of contiguous
    /// arena for non-slot use — the send-path header arena — returning its
    /// `(ptr, len)`. Unlike [`Self::alloc`] the pages are never returned to
    /// the free list; the region lives as long as the pool. Because it lies
    /// inside the one registered fixed buffer, iovecs into it share the pool's
    /// `buf_index`, so a vectored fixed-buffer ZC send can cover arena headers
    /// and slot payloads in one op. `None` when the pool is not registered
    /// (no `buf_index`) or has no contiguous run that large.
    pub fn reserve_arena(&self, bytes: usize) -> Option<(*mut u8, usize)> {
        self.buf_index.get()?;
        let pages = u32::try_from(bytes.div_ceil(PAGE).max(1)).ok()?;
        let start = take_run(&mut self.free.borrow_mut(), pages)?;
        self.free_pages.set(self.free_pages.get() - pages);
        let region = (self.page_ptr(start), pages as usize * PAGE);
        self.send_arena.set(Some(region));
        Some(region)
    }

    /// The reserved send-arena region, if [`Self::reserve_arena`] has run.
    pub fn send_arena(&self) -> Option<(*mut u8, usize)> {
        self.send_arena.get()
    }

    pub fn capacity_pages(&self) -> u32 {
        self.npages
    }

    pub fn free_pages(&self) -> u32 {
        self.free_pages.get()
    }

    // TRUSTED: Verus does not read this body, one pointer addition. It gives
    // the address `page * PAGE` bytes into the arena, so runs that share no
    // page share no byte. The arena holds that page: `new` asked
    // `AlignedBuf::zeroed` for `npages` pages, and the runs stay below that.
    // `page_ptr_is_the_page_of_the_arena` runs it.
    fn page_ptr(&self, page: u32) -> *mut u8 {
        // SAFETY: `page < npages`; the result stays within the slab.
        unsafe { self.base.as_ptr().cast_mut().add(page as usize * PAGE) }
    }

    fn make_lease(self: &Rc<Self>, segs: [Seg; MAX_SEGS], nsegs: u8, pages: u32) -> SlotData {
        self.free_pages.set(self.free_pages.get() - pages);
        SlotData {
            segs,
            nsegs,
            len: pages as usize * PAGE,
            owner: Owner::Pool(Rc::clone(self)),
        }
    }

    /// Lease `len` bytes (rounded up to whole pages): a contiguous run if
    /// one is free, else a scatter list, else `None` (insufficient free
    /// space, or the request would need more than [`MAX_SEGS`] runs).
    pub fn alloc(self: &Rc<Self>, len: usize) -> Option<SlotData> {
        let pages = u32::try_from(len.div_ceil(PAGE).max(1)).ok()?;
        if self.free_pages.get() < pages {
            return None;
        }
        let mut free = self.free.borrow_mut();
        let mut segs = [NULL_SEG; MAX_SEGS];

        // Fast path: a single run that fits (keeps the buffer contiguous).
        if let Some(start) = take_run(&mut free, pages) {
            segs[0] = Seg {
                ptr: self.page_ptr(start),
                len: pages as usize * PAGE,
            };
            drop(free);
            return Some(self.make_lease(segs, 1, pages));
        }

        // Scatter path.
        let (runs, nsegs) = take_scattered(&mut free, pages)?;
        drop(free);
        for (seg, run) in segs.iter_mut().zip(&runs[..nsegs]) {
            *seg = Seg {
                ptr: self.page_ptr(run.start),
                len: run.len as usize * PAGE,
            };
        }
        #[allow(clippy::cast_possible_truncation)] // nsegs <= MAX_SEGS (32)
        Some(self.make_lease(segs, nsegs as u8, pages))
    }

    /// Lease `len` bytes, parking until enough pages free up. Backpressure
    /// for an oversubscribed pool; never deadlocks while the queue's send
    /// path runs, because frees never depend on the parked task.
    ///
    /// `None` once the pool is [closed](Self::close) and cannot serve
    /// `len` at once: the send path that would free pages is gone or going.
    pub async fn alloc_await(self: &Rc<Self>, len: usize) -> Option<SlotData> {
        std::future::poll_fn(|cx| match self.alloc(len) {
            Some(d) => Poll::Ready(Some(d)),
            None if self.closed.get() => Poll::Ready(None),
            None => {
                self.waiters.borrow_mut().push(cx.waker().clone());
                Poll::Pending
            }
        })
        .await
    }

    /// Queue teardown: stop waiting for pages. Every task parked in
    /// [`Self::alloc_await`], and every later call that cannot be served
    /// at once, gets `None` instead of parking. The pages it waits for are
    /// leased by commands whose responses the send path holds; once that
    /// path has failed, or is about to be aborted, nothing returns them.
    ///
    /// Frees nothing: leases already handed out stay valid until dropped,
    /// and free pages are still handed out. Like
    /// [`SendList::close`](crate::engine::slotq::SendList::close), which still
    /// delivers queued work. Irreversible.
    pub fn close(&self) {
        self.closed.set(true);
        let woken = std::mem::take(&mut *self.waiters.borrow_mut());
        for w in woken {
            w.wake();
        }
    }

    /// Return leased pages to the free list (called from `SlotData::drop`).
    fn free_segs(&self, segs: &[Seg]) {
        let base = self.base.as_ptr() as usize;
        let mut free = self.free.borrow_mut();
        let mut freed = 0u32;
        for seg in segs {
            let start = u32::try_from((seg.ptr as usize - base) / PAGE).expect("page index");
            let len = u32::try_from(seg.len / PAGE).expect("page count");
            freed += len;
            insert_run(&mut free, Run { start, len });
        }
        drop(free);
        self.free_pages.set(self.free_pages.get() + freed);
        // Wake everyone parked; they re-contend (bounded by queue depth).
        let woken: Vec<Waker> = self.waiters.borrow_mut().drain(..).collect();
        for w in woken {
            w.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_is_contiguous_and_page_sized() {
        let d = SlotData::owned(8 * 1024);
        assert!(d.is_contiguous());
        assert_eq!(d.segs().len(), 1);
        assert_eq!(d.len(), 8 * 1024);
        assert_eq!(d.segs()[0].len, 8 * 1024);
    }

    #[test]
    fn owned_rounds_up_to_page() {
        let d = SlotData::owned(100);
        assert_eq!(d.len(), 4096);
    }

    #[test]
    fn write_at_then_read_back_via_slice() {
        let mut d = SlotData::owned(4096);
        d.write_at(10, &[1, 2, 3, 4]);
        assert_eq!(&d.as_slice()[10..14], &[1, 2, 3, 4]);
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)] // 0..256 fits u8 exactly
    fn for_each_seg_visits_requested_range_contiguous() {
        let mut d = SlotData::owned(4096);
        for i in 0..256u32 {
            d.write_at(i as usize, &[i as u8]);
        }
        let mut seen = Vec::new();
        d.for_each_seg(64, 32, |chunk| seen.extend_from_slice(chunk));
        let want: Vec<u8> = (64u32..96).map(|i| i as u8).collect();
        assert_eq!(seen, want);
    }

    #[test]
    fn contiguous_view_matches_manual_slice() {
        let mut d = SlotData::owned(4096);
        d.as_mut_slice()[..5].copy_from_slice(b"hello");
        let mut viaseg = Vec::new();
        d.for_each_seg(0, 5, |c| viaseg.extend_from_slice(c));
        assert_eq!(&viaseg, b"hello");
        assert_eq!(&d.as_slice()[..5], b"hello");
    }

    /// The pieces of the range, and how much of it lies past the end.
    fn pieces(off: usize, len: usize) -> (Vec<(usize, usize, usize)>, usize) {
        let segs = [10, 20].map(|len| Seg { len, ..NULL_SEG });
        let mut left = Left { seg: 0, off, len };
        let pieces = std::iter::from_fn(|| next_piece(&segs, &mut left)).collect();
        (pieces, left.len)
    }

    #[test]
    fn next_piece_walks_the_range_and_leaves_what_is_past_the_end() {
        assert_eq!(pieces(5, 12), (vec![(0, 5, 5), (1, 0, 7)], 0));
        assert_eq!(pieces(25, 12), (vec![(1, 15, 5)], 7));
        assert_eq!(pieces(30, 4), (vec![], 4));
        assert_eq!(pieces(5, 0), (vec![], 0));
    }

    /// A lease of two pages that do not touch.
    fn scattered() -> SlotData {
        let p = BufPool::new(4 * PAGE);
        let pages: Vec<_> = (0..4).map(|_| p.alloc(PAGE).unwrap()).collect();
        let mut pages = pages.into_iter();
        drop(pages.next());
        let _held = pages.next();
        drop(pages.next());
        p.alloc(2 * PAGE).unwrap()
    }

    #[test]
    fn write_at_goes_on_in_the_source_after_a_seam() {
        let mut d = scattered();
        assert_eq!(d.segs().len(), 2);
        d.write_at(PAGE - 2, &[1, 2, 3, 4, 5]);
        let mut back = Vec::new();
        d.for_each_seg(PAGE - 2, 5, |chunk| back.push(chunk.to_vec()));
        assert_eq!(back, [vec![1, 2], vec![3, 4, 5]]);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "write_at past end of buffer")]
    fn write_at_past_the_end_panics_in_a_debug_build() {
        SlotData::owned(PAGE).write_at(PAGE - 1, &[1, 2]);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "for_each_seg past end of buffer")]
    fn for_each_seg_past_the_end_panics_in_a_debug_build() {
        SlotData::owned(PAGE).for_each_seg(PAGE - 1, 2, |_| {});
    }

    fn poll<T>(fut: std::pin::Pin<&mut impl Future<Output = T>>) -> Poll<T> {
        let waker = Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        fut.poll(&mut cx)
    }
    use std::future::Future;

    #[test]
    fn pool_rounds_to_pages() {
        let p = BufPool::new(4 * 1024 * 1024);
        assert_eq!(p.capacity_pages(), 1024);
        assert_eq!(p.free_pages(), 1024);
        let p2 = BufPool::new(100);
        assert_eq!(p2.capacity_pages(), 1);
    }

    #[test]
    fn first_from_is_the_first_run_at_or_after() {
        let free = [Run { start: 2, len: 1 }, Run { start: 6, len: 2 }];
        assert_eq!(first_from(&free, 0), 0);
        assert_eq!(first_from(&free, 2), 0);
        assert_eq!(first_from(&free, 3), 1);
        assert_eq!(first_from(&free, 6), 1);
        assert_eq!(first_from(&free, 9), 2);
        assert_eq!(first_from(&[], 4), 0);
    }

    fn list(runs: &[(u32, u32)]) -> Vec<Run> {
        runs.iter()
            .map(|&(start, len)| Run { start, len })
            .collect()
    }

    fn pairs(runs: &[Run]) -> Vec<(u32, u32)> {
        runs.iter().map(|r| (r.start, r.len)).collect()
    }

    #[test]
    fn take_run_takes_the_front_of_the_first_run_that_fits() {
        let mut free = list(&[(0, 2), (5, 3), (10, 3)]);
        assert_eq!(first_fit(&free, 3), Some(1));
        assert_eq!(take_run(&mut free, 3), Some(5));
        assert_eq!(pairs(&free), [(0, 2), (10, 3)], "a run taken whole is gone");
        assert_eq!(take_run(&mut free, 1), Some(0));
        assert_eq!(pairs(&free), [(1, 1), (10, 3)]);
        assert_eq!(take_run(&mut free, 4), None);
        assert_eq!(
            pairs(&free),
            [(1, 1), (10, 3)],
            "no run fits: nothing changed"
        );
    }

    #[test]
    fn take_scattered_takes_from_the_front_and_splits_the_last_run() {
        let mut free = list(&[(0, 2), (5, 3)]);
        let (runs, n) = take_scattered(&mut free, 4).unwrap();
        assert_eq!(pairs(&runs[..n]), [(0, 2), (5, 2)]);
        assert_eq!(pairs(&free), [(7, 1)]);
        assert!(take_scattered(&mut free, 2).is_none());
        assert_eq!(pairs(&free), [(7, 1)], "too few pages: nothing changed");
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)] // MAX_SEGS is 32
    fn take_scattered_takes_at_most_max_segs_runs() {
        let max = MAX_SEGS as u32;
        // One run more than a lease may have, of one page each.
        let mut free: Vec<Run> = (0..=max)
            .map(|i| Run {
                start: 2 * i,
                len: 1,
            })
            .collect();
        assert!(take_scattered(&mut free, max + 1).is_none());
        assert_eq!(free.len(), MAX_SEGS + 1, "too many runs: nothing changed");
        let (runs, n) = take_scattered(&mut free, max).unwrap();
        assert_eq!(n, MAX_SEGS);
        assert_eq!(pairs(&runs[MAX_SEGS - 1..]), [(2 * (max - 1), 1)]);
        assert_eq!(pairs(&free), [(2 * max, 1)]);
    }

    #[test]
    fn alloc_fails_when_the_pages_are_in_more_than_max_segs_runs() {
        let p = BufPool::new(2 * (MAX_SEGS + 1) * PAGE);
        let mut pages: Vec<_> = (0..2 * (MAX_SEGS + 1)).map(|_| p.alloc(PAGE)).collect();
        // Free every other page: MAX_SEGS + 1 runs of one page.
        pages.iter_mut().step_by(2).for_each(|page| *page = None);
        assert_eq!(p.free_pages() as usize, MAX_SEGS + 1);
        assert!(p.alloc((MAX_SEGS + 1) * PAGE).is_none());
        assert_eq!(
            p.free_pages() as usize,
            MAX_SEGS + 1,
            "a failed lease takes nothing"
        );
        let d = p.alloc(MAX_SEGS * PAGE).unwrap();
        assert_eq!(d.segs().len(), MAX_SEGS);
        assert_eq!(p.free_pages(), 1);
    }

    #[test]
    fn a_scattered_lease_has_a_segment_for_each_run() {
        let p = BufPool::new(6 * PAGE);
        let a = p.alloc(2 * PAGE).unwrap(); // pages 0 and 1
        let _b = p.alloc(PAGE).unwrap(); // page 2
        drop(a);
        let d = p.alloc(4 * PAGE).unwrap(); // 3 pages are left behind page 2
        let base = p.arena().0 as usize;
        let segs: Vec<_> = d
            .segs()
            .iter()
            .map(|s| (s.ptr as usize - base, s.len))
            .collect();
        assert_eq!(segs, [(0, 2 * PAGE), (3 * PAGE, 2 * PAGE)]);
        assert_eq!((d.len(), p.free_pages()), (4 * PAGE, 1));
    }

    #[test]
    fn page_ptr_is_the_page_of_the_arena() {
        let p = BufPool::new(3 * PAGE);
        let (base, len) = p.arena();
        assert_eq!(len, 3 * PAGE);
        for page in 0..3u32 {
            assert_eq!(
                p.page_ptr(page) as usize,
                base as usize + page as usize * PAGE
            );
        }
    }

    /// The pages of the free runs: the counter is to equal them.
    fn pages_in_runs(p: &BufPool) -> u32 {
        p.free.borrow().iter().map(|r| r.len).sum()
    }

    #[test]
    fn the_send_arena_is_never_leased_and_the_counter_follows_the_runs() {
        let p = BufPool::new(4 * PAGE);
        assert!(p.reserve_arena(PAGE).is_none(), "not registered");
        p.set_buf_index(0);
        assert!(p.reserve_arena(5 * PAGE).is_none(), "no run that large");
        assert_eq!((p.free_pages(), pages_in_runs(&p)), (4, 4));
        let (arena, len) = p.reserve_arena(PAGE + 1).unwrap();
        assert_eq!(len, 2 * PAGE);
        assert_eq!(p.send_arena(), Some((arena, len)));
        assert_eq!((p.free_pages(), pages_in_runs(&p)), (2, 2));
        let outside = |d: &SlotData| {
            d.segs().iter().all(|s| {
                s.ptr as usize + s.len <= arena as usize || arena as usize + len <= s.ptr as usize
            })
        };
        for _ in 0..3 {
            let a = p.alloc(PAGE).unwrap();
            let b = p.alloc(PAGE).unwrap();
            assert!(outside(&a) && outside(&b));
            assert!(p.alloc(PAGE).is_none(), "the arena is not handed out");
            assert_eq!((p.free_pages(), pages_in_runs(&p)), (0, 0));
            drop(a);
            assert_eq!((p.free_pages(), pages_in_runs(&p)), (1, 1));
        }
        assert_eq!((p.free_pages(), pages_in_runs(&p)), (2, 2));
    }

    #[test]
    fn alloc_contiguous_then_free_coalesces() {
        let p = BufPool::new(4 * PAGE);
        {
            let d = p.alloc(2 * PAGE).unwrap();
            assert!(d.is_contiguous());
            assert_eq!(d.len(), 2 * PAGE);
            assert_eq!(p.free_pages(), 2);
        }
        // Drop returned the pages and coalesced back to one full run.
        assert_eq!(p.free_pages(), 4);
        let d = p.alloc(4 * PAGE).unwrap();
        assert!(d.is_contiguous(), "fully coalesced run is contiguous again");
    }

    #[test]
    fn alloc_returns_scatter_when_fragmented() {
        let p = BufPool::new(4 * PAGE);
        let a = p.alloc(PAGE).unwrap(); // page 0
        let b = p.alloc(PAGE).unwrap(); // page 1
        let c = p.alloc(PAGE).unwrap(); // page 2
        let _d = p.alloc(PAGE).unwrap(); // page 3
        assert_eq!(p.free_pages(), 0);
        // Free pages 0 and 2 → two 1-page holes, non-adjacent.
        drop(a);
        drop(c);
        let _ = b; // keep page 1 held so the holes stay split
        assert_eq!(p.free_pages(), 2);
        let scattered = p.alloc(2 * PAGE).unwrap();
        assert!(!scattered.is_contiguous());
        assert_eq!(scattered.segs().len(), 2);
        assert_eq!(scattered.len(), 2 * PAGE);
    }

    #[test]
    fn alloc_none_when_exhausted() {
        let p = BufPool::new(2 * PAGE);
        let _a = p.alloc(2 * PAGE).unwrap();
        assert!(p.alloc(PAGE).is_none());
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)] // i % 256 fits u8
    fn scatter_roundtrips_bytes_across_segments() {
        let p = BufPool::new(4 * PAGE);
        let a = p.alloc(PAGE).unwrap();
        let b = p.alloc(PAGE).unwrap();
        let c = p.alloc(PAGE).unwrap();
        let _d = p.alloc(PAGE).unwrap();
        drop(a);
        drop(c);
        let _ = b;
        let mut s = p.alloc(2 * PAGE).unwrap();
        assert!(!s.is_contiguous());
        // Write a pattern spanning the seam and read it back.
        let src: Vec<u8> = (0..2 * PAGE).map(|i| (i % 256) as u8).collect();
        s.write_at(0, &src);
        let mut back = Vec::new();
        s.for_each_seg(0, 2 * PAGE, |chunk| back.extend_from_slice(chunk));
        assert_eq!(back, src);
    }

    #[test]
    fn alloc_await_wakes_on_free() {
        let p = BufPool::new(PAGE);
        let held = p.alloc(PAGE).unwrap();
        assert_eq!(p.free_pages(), 0);

        let fut = p.alloc_await(PAGE);
        let mut fut = std::pin::pin!(fut);
        assert!(poll(fut.as_mut()).is_pending());

        drop(held); // frees the page and wakes waiters
        assert!(matches!(poll(fut.as_mut()), Poll::Ready(Some(d)) if d.len() == PAGE));
    }

    /// A waker that counts its wakes.
    struct CountWake(std::sync::atomic::AtomicUsize);

    impl std::task::Wake for CountWake {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[test]
    fn close_fails_waiters_but_still_serves_free_pages() {
        let p = BufPool::new(2 * PAGE);
        let held = p.alloc(2 * PAGE).unwrap();
        let wakes = std::sync::Arc::new(CountWake(std::sync::atomic::AtomicUsize::new(0)));
        let waker = Waker::from(std::sync::Arc::clone(&wakes));
        let mut cx = std::task::Context::from_waker(&waker);

        let parked = p.alloc_await(PAGE);
        let mut parked = std::pin::pin!(parked);
        assert!(parked.as_mut().poll(&mut cx).is_pending());

        p.close();
        assert_eq!(
            wakes.0.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "close wakes the parked waiter"
        );
        assert!(
            matches!(poll(parked.as_mut()), Poll::Ready(None)),
            "the woken waiter gives up"
        );
        let late = p.alloc_await(PAGE);
        let mut late = std::pin::pin!(late);
        assert!(
            matches!(poll(late.as_mut()), Poll::Ready(None)),
            "a later wait gives up at once"
        );

        // Closing frees nothing, and free pages are still handed out.
        assert_eq!(held.len(), 2 * PAGE);
        assert_eq!(p.free_pages(), 0);
        drop(held);
        let fresh = p.alloc_await(PAGE);
        let mut fresh = std::pin::pin!(fresh);
        assert!(matches!(poll(fresh.as_mut()), Poll::Ready(Some(d)) if d.len() == PAGE));
    }

    // A ring-backed SlotData reports the provider's fixed-buffer index and
    // returns the borrowed sub-buffer (release(bid)) exactly on drop.
    #[test]
    fn ring_slotdata_reports_index_and_releases_on_drop() {
        struct MockProvider {
            released: Cell<Option<u16>>,
            idx: Option<u16>,
        }
        impl RingProvider for MockProvider {
            fn buf_index(&self, _bid: u16) -> Option<u16> {
                self.idx
            }
            unsafe fn release(&self, bid: u16) {
                self.released.set(Some(bid));
            }
        }
        let provider = Rc::new(MockProvider {
            released: Cell::new(None),
            idx: Some(3),
        });
        let mut buf = vec![0u8; 4096];
        // SAFETY: `buf` outlives `d` below; the mock's borrow is notional,
        // and `d` is its only releaser.
        let d = unsafe {
            SlotData::ring(
                Rc::clone(&provider) as Rc<dyn RingProvider>,
                1,
                buf.as_mut_ptr(),
                4096,
            )
        };
        assert_eq!(d.buf_index(), Some(3), "ring buf_index comes from provider");
        assert!(d.is_contiguous());
        assert_eq!(d.len(), 4096);
        assert_eq!(provider.released.get(), None, "no release while alive");
        drop(d);
        assert_eq!(provider.released.get(), Some(1), "release(bid) ran on drop");
    }
}
