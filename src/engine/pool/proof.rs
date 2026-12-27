//! What Verus proves about the pool: about [`next_piece`](super::next_piece),
//! the segment walk behind `SlotData::write_at` and `SlotData::for_each_seg`;
//! and about the free-run list, with its invariant [`run_list`]: what
//! [`take_run`](super::take_run) and [`take_scattered`](super::take_scattered)
//! take from it and [`insert_run`](super::insert_run) gives back. Only the
//! feature `verify` compiles this file; `scripts/verus.sh` runs the proofs.
#![allow(dead_code, reason = "only Verus reads the proof tests")]

use super::{Left, MAX_SEGS, Run, Seg, next_piece};
use vstd::pervasive::runtime_assert;
use vstd::prelude::*;

verus! {

// TRUSTED: no assumption, only the fields of `Seg` as they are declared, so
// that a contract can name `len`. Nothing here reads through `ptr`.
#[verifier::external_type_specification]
pub struct ExSeg(Seg);

// TRUSTED: no assumption, only the fields of `Left` as they are declared.
#[verifier::external_type_specification]
pub struct ExLeft(Left);

/// The bytes in the segments from `i` on. A plain number, so the sum cannot
/// wrap.
pub(super) open spec fn tail(segs: Seq<Seg>, i: int) -> nat
    decreases segs.len() - i,
{
    if 0 <= i < segs.len() {
        segs[i].len as nat + tail(segs, i + 1)
    } else {
        0
    }
}

/// Where the byte `p` bytes after the start of segment `i` is: (segment
/// index, offset in it). Meant for a byte inside the buffer.
pub(super) open spec fn place(segs: Seq<Seg>, i: int, p: int) -> (int, int)
    decreases segs.len() - i,
{
    if 0 <= i < segs.len() && p >= segs[i].len {
        place(segs, i + 1, p - segs[i].len)
    } else {
        (i, p)
    }
}

/// How many bytes of `left` lie in the buffer.
pub(super) open spec fn inside(segs: &[Seg], left: Left) -> int {
    let room = tail(segs@, left.seg as int) - left.off;
    if room <= 0 {
        0
    } else if left.len <= room {
        left.len as int
    } else {
        room
    }
}

/// The bytes of `left` that lie in the buffer, in order, each as (segment
/// index, offset in it).
pub(super) open spec fn bytes(segs: &[Seg], left: Left) -> Seq<(int, int)> {
    Seq::new(inside(segs, left) as nat, |k: int| place(segs@, left.seg as int, left.off + k))
}

/// The `n` bytes from offset `o` of segment `i` on.
pub(super) open spec fn run(i: usize, o: usize, n: usize) -> Seq<(int, int)> {
    Seq::new(n as nat, |k: int| (i as int, o + k))
}

/// What `next_piece` promises: it turns `old` into `piece` and `new`.
pub(super) open spec fn next(segs: &[Seg], old: Left, piece: Option<(usize, usize, usize)>, new: Left) -> bool {
    match piece {
        Some((i, o, n)) => {
            // A piece is not empty and lies in its segment.
            &&& 0 < n
            &&& i < segs@.len()
            &&& o + n <= segs@[i as int].len
            // It is the first `n` bytes that are left, starting with the
            // very first (which the line after says too; this one is for
            // the proof tests), and `new` is all the rest in the same
            // order: nothing is lost, doubled or moved.
            &&& n <= bytes(segs, old).len()
            &&& bytes(segs, old)[0] == (i as int, o as int)
            &&& bytes(segs, old).take(n as int) =~= run(i, o, n)
            &&& bytes(segs, new) =~= bytes(segs, old).skip(n as int)
            // So the bytes past the end stay what they were.
            &&& new.len == old.len - n
            // It ends only where its segment or the range ends.
            &&& o + n == segs@[i as int].len || new.len == 0
        },
        None => {
            // No byte of `old` lies in the buffer: all that is left is past
            // its end, and stays so.
            &&& inside(segs, old) == 0
            &&& inside(segs, new) == 0
            &&& new.len == old.len
        },
    }
}

/// The loop of `next_piece` only skips segments before the range.
pub(super) open spec fn skipped(segs: &[Seg], old: Left, cur: Left) -> bool {
    &&& bytes(segs, old) =~= bytes(segs, cur)
    &&& cur.len == old.len
}

/// How many segments that loop can still skip.
pub(super) open spec fn to_skip(segs: &[Seg], cur: Left) -> int {
    segs@.len() - cur.seg
}

/// The whole range `[off, off+len)`, before any piece is taken.
pub(super) open spec fn whole(off: usize, len: usize) -> Left {
    Left { seg: 0, off, len }
}

/// A loop of the shape of the two in `SlotData`, for every buffer and range:
/// the pieces it gets, one after the other (`seen`), are exactly the bytes of
/// the range that lie in the buffer, each once and in order, and what is left
/// at the end is the number of bytes past the end.
#[allow(unused_variables, reason = "only the proof reads a piece")]
fn pieces_are_the_range(segs: &[Seg], off: usize, len: usize) -> (r: (usize, Ghost<Seq<(int, int)>>))
    ensures
        r.1@ == bytes(segs, whole(off, len)),
        r.0 == len - inside(segs, whole(off, len)),
{
    let mut left = Left { seg: 0, off, len };
    let ghost mut seen = Seq::<(int, int)>::empty();
    while let Some((i, o, n)) = next_piece(segs, &mut left)
        invariant
            seen + bytes(segs, left) =~= bytes(segs, whole(off, len)),
            left.len - inside(segs, left) == len - inside(segs, whole(off, len)),
        ensures
            inside(segs, left) == 0,
        decreases left.len,
    {
        proof {
            seen = seen + run(i, o, n);
        }
    }
    assert(seen + bytes(segs, left) =~= seen);
    (left.len, Ghost(seen))
}

// The proof tests. Verus derives each answer from the contract alone. Each
// has a twin `refute_*` with one wrong answer, which Verus must reject. The
// buffer has a segment of 10 bytes and one of 20; a test never reads through
// `ptr`. `reveal_with_fuel` lets Verus add up the two lengths, and the
// `assert` before the first call spells the range out for it.

fn two_segs(ptr: *mut u8) -> (segs: [Seg; 2])
    ensures
        segs[0].len == 10,
        segs[1].len == 20,
{
    [Seg { ptr, len: 10 }, Seg { ptr, len: 20 }]
}

fn is(piece: Option<(usize, usize, usize)>, i: usize, o: usize, n: usize) -> (yes: bool)
    ensures
        yes == (piece == Some((i, o, n))),
{
    match piece {
        Some((a, b, c)) => a == i && b == o && c == n,
        None => false,
    }
}

fn piece_stays_in_its_segment(segs: &[Seg], left: Left) {
    let mut left = left;
    if let Some((i, o, n)) = next_piece(segs, &mut left) {
        runtime_assert(i < segs.len());
        runtime_assert(0 < n && o < segs[i].len && n <= segs[i].len - o);
    }
}

#[cfg(pdd_refute)]
fn refute_piece_stays_in_its_segment(segs: &[Seg], left: Left) {
    let mut left = left;
    if let Some((i, o, n)) = next_piece(segs, &mut left) {
        runtime_assert(i < segs.len());
        runtime_assert(0 < n && o < segs[i].len && n < segs[i].len - o);
    }
}

fn range_across_the_seam(ptr: *mut u8) {
    let segs = two_segs(ptr);
    let mut left = Left { seg: 0, off: 5, len: 12 };
    reveal_with_fuel(tail, 3);
    reveal_with_fuel(place, 3);
    assert(bytes(&segs, left) =~= run(0, 5, 5) + run(1, 0, 7));
    let first = next_piece(&segs, &mut left);
    runtime_assert(is(first, 0, 5, 5));
    let second = next_piece(&segs, &mut left);
    runtime_assert(is(second, 1, 0, 7));
    let end = next_piece(&segs, &mut left);
    runtime_assert(end.is_none() && left.len == 0);
}

#[cfg(pdd_refute)]
fn refute_range_across_the_seam(ptr: *mut u8) {
    let segs = two_segs(ptr);
    let mut left = Left { seg: 0, off: 5, len: 12 };
    reveal_with_fuel(tail, 3);
    reveal_with_fuel(place, 3);
    assert(bytes(&segs, left) =~= run(0, 5, 5) + run(1, 0, 7));
    let first = next_piece(&segs, &mut left);
    runtime_assert(is(first, 0, 5, 5));
    let second = next_piece(&segs, &mut left);
    runtime_assert(is(second, 1, 0, 8));
}

fn range_ends_past_the_buffer(ptr: *mut u8) {
    let segs = two_segs(ptr);
    let mut left = Left { seg: 0, off: 25, len: 12 };
    reveal_with_fuel(tail, 3);
    reveal_with_fuel(place, 3);
    assert(bytes(&segs, left) =~= run(1, 15, 5));
    let first = next_piece(&segs, &mut left);
    runtime_assert(is(first, 1, 15, 5));
    let end = next_piece(&segs, &mut left);
    runtime_assert(end.is_none() && left.len == 7);
}

#[cfg(pdd_refute)]
fn refute_range_ends_past_the_buffer(ptr: *mut u8) {
    let segs = two_segs(ptr);
    let mut left = Left { seg: 0, off: 25, len: 12 };
    reveal_with_fuel(tail, 3);
    reveal_with_fuel(place, 3);
    assert(bytes(&segs, left) =~= run(1, 15, 5));
    let first = next_piece(&segs, &mut left);
    runtime_assert(is(first, 1, 15, 5));
    let end = next_piece(&segs, &mut left);
    runtime_assert(end.is_none() && left.len == 0);
}

fn range_starts_past_the_buffer(ptr: *mut u8) {
    let segs = two_segs(ptr);
    let mut left = Left { seg: 0, off: 30, len: 4 };
    reveal_with_fuel(tail, 3);
    let end = next_piece(&segs, &mut left);
    runtime_assert(end.is_none() && left.len == 4);
}

#[cfg(pdd_refute)]
fn refute_range_starts_past_the_buffer(ptr: *mut u8) {
    let segs = two_segs(ptr);
    let mut left = Left { seg: 0, off: 30, len: 4 };
    reveal_with_fuel(tail, 3);
    let end = next_piece(&segs, &mut left);
    runtime_assert(end.is_none() && left.len == 0);
}

fn empty_range(ptr: *mut u8) {
    let segs = two_segs(ptr);
    let mut left = Left { seg: 0, off: 5, len: 0 };
    let end = next_piece(&segs, &mut left);
    runtime_assert(end.is_none() && left.len == 0);
}

#[cfg(pdd_refute)]
fn refute_empty_range(ptr: *mut u8) {
    let segs = two_segs(ptr);
    let mut left = Left { seg: 0, off: 5, len: 0 };
    let end = next_piece(&segs, &mut left);
    runtime_assert(end.is_some());
}

// The free-run list.

// TRUSTED: `Run` is declared outside `verus!`, so this line tells Verus its
// two fields. Verus checks them against the struct.
#[verifier::external_type_specification]
pub(super) struct ExRun(Run);

/// The first `pos` runs start before `start`, and no other run does.
pub(super) open spec fn split(runs: Seq<Run>, start: u32, pos: int) -> bool {
    &&& 0 <= pos <= runs.len()
    &&& forall|i: int| 0 <= i < runs.len() ==> ((#[trigger] runs[i]).start < start <==> i < pos)
}

/// What `first_from` answers, for a list with rising starts.
pub(super) open spec fn found(free: &[Run], start: u32, pos: usize) -> bool {
    (forall|i: int, j: int|
        0 <= i < j < free@.len() ==> (#[trigger] free@[i]).start < (#[trigger] free@[j]).start)
        ==> split(free@, start, pos as int)
}

// TRUSTED: vstd has no contract for this std function. It is what std
// documents, for a slice sorted by a key with a total order: `Ok(i)` is an
// element whose key is `b`; `Err(i)` is where such an element would go in, so
// the key before it is smaller and the key at it greater. `i <= j` takes in
// `i == j`: `f` gives one element always the same key. Of any other slice or
// `f` it says nothing. The unit test `first_from_is_the_first_run_at_or_after`
// runs the real one.
#[verus::trusted]
pub assume_specification<'a, T, B: Ord, F: FnMut(&'a T) -> B>[ <[T]>::binary_search_by_key ](
    s: &'a [T],
    b: &B,
    f: F,
) -> (r: Result<usize, usize>)
    requires
        forall|i: int| 0 <= i < s@.len() ==> #[trigger] f.requires((&s@[i],)),
    ensures
        vstd::laws_cmp::obeys_cmp::<B>() && (forall|i: int, j: int, x: B, y: B|
            0 <= i <= j < s@.len() && #[trigger] f.ensures((&s@[i],), x) && #[trigger] f.ensures((&s@[j],), y)
                ==> vstd::std_specs::cmp::OrdSpec::cmp_spec(&x, &y) != core::cmp::Ordering::Greater) ==> match r {
            Ok(i) => i < s@.len() && exists|x: B| #[trigger]
                f.ensures((&s@[i as int],), x)
                    && vstd::std_specs::cmp::OrdSpec::cmp_spec(&x, b) == core::cmp::Ordering::Equal,
            Err(i) => {
                &&& i <= s@.len()
                &&& i > 0 ==> exists|x: B| #[trigger]
                    f.ensures((&s@[i - 1],), x)
                        && vstd::std_specs::cmp::OrdSpec::cmp_spec(&x, b) == core::cmp::Ordering::Less
                &&& i < s@.len() ==> exists|x: B| #[trigger]
                    f.ensures((&s@[i as int],), x)
                        && vstd::std_specs::cmp::OrdSpec::cmp_spec(&x, b) == core::cmp::Ordering::Greater
            },
        },
;

/// `u32` has the total order that the search needs of a key.
pub(super) proof fn lemma_starts_are_ordered()
    ensures
        vstd::laws_cmp::obeys_cmp::<u32>(),
{
    broadcast use vstd::laws_cmp::group_laws_cmp;
}

/// The page after the last one of `r`. A plain number, so it cannot wrap.
pub(super) open spec fn end(r: Run) -> int {
    r.start + r.len
}

/// The run-list invariant of a pool of `npages` pages: no run is empty or
/// reaches past the pool, and each run ends before the next one starts,
/// with at least one page between them. So the list is sorted by start,
/// no two runs overlap, and no two touch.
pub(super) open spec fn run_list(runs: Seq<Run>, npages: int) -> bool {
    &&& forall|i: int| 0 <= i < runs.len() ==> (#[trigger] runs[i]).len > 0 && end(runs[i]) <= npages
    &&& forall|i: int, j: int|
        0 <= i < j < runs.len() ==> end(#[trigger] runs[i]) < (#[trigger] runs[j]).start
}

/// Page `p` is in `run`.
pub(super) open spec fn in_run(run: Run, p: int) -> bool {
    run.start <= p < end(run)
}

/// Page `p` is free: one of the runs holds it.
pub(super) open spec fn has_page(runs: Seq<Run>, p: int) -> bool {
    exists|i: int| 0 <= i < runs.len() && in_run(#[trigger] runs[i], p)
}

/// The free pages of a run list.
pub(super) open spec fn free_pages(runs: Seq<Run>) -> ISet<int> {
    ISet::new(|p: int| has_page(runs, p))
}

/// The pages of one run.
pub(super) open spec fn pages_of(run: Run) -> ISet<int> {
    ISet::new(|p: int| in_run(run, p))
}

/// The two runs share no page.
pub(super) open spec fn apart(a: Run, b: Run) -> bool {
    end(a) <= b.start || end(b) <= a.start
}

/// What `insert_run` needs: a list that holds the invariant, and a run of
/// at least one page that shares no page with it. The list has room for one
/// more run: a `Vec` of runs cannot hold `usize::MAX` of them.
pub(super) open spec fn can_insert(runs: Vec<Run>, run: Run) -> bool {
    &&& runs@.len() < usize::MAX
    &&& run_list(runs@, u32::MAX as int)
    &&& run.len > 0
    &&& end(run) <= u32::MAX
    &&& forall|i: int| 0 <= i < runs@.len() ==> apart(#[trigger] runs@[i], run)
}

/// The run at `i` ends where the next one starts.
pub(super) open spec fn touch(s: Seq<Run>, i: int) -> bool {
    0 <= i && i + 1 < s.len() && end(s[i]) == s[i + 1].start
}

/// `s`, with the runs at `i` and `i + 1` as one run if they touch.
pub(super) open spec fn merge_next(s: Seq<Run>, i: int) -> Seq<Run> {
    if touch(s, i) {
        s.update(i, Run { start: s[i].start, len: (s[i].len + s[i + 1].len) as u32 }).remove(i + 1)
    } else {
        s
    }
}

/// `runs` with `run` at index `pos`, then made one run with the run after
/// it, and with the run before it, where they touch.
pub(super) open spec fn inserted_at(runs: Seq<Run>, run: Run, pos: int) -> Seq<Run> {
    merge_next(merge_next(runs.insert(pos, run), pos), pos - 1)
}

/// What `insert_run` leaves: `run` went in where the starts stay sorted,
/// and was made one run with each neighbor that it touches.
/// [`released`] says what that means for the invariant and for the free pages.
pub(super) open spec fn inserted(old: Vec<Run>, run: Run, new: Vec<Run>) -> bool {
    exists|pos: int| #[trigger] split(old@, run.start, pos) && new@ =~= inserted_at(old@, run, pos)
}

/// `run_list` before the merges: neighbors may still touch.
spec fn chain(s: Seq<Run>, n: int) -> bool {
    &&& forall|i: int| 0 <= i < s.len() ==> (#[trigger] s[i]).len > 0 && end(s[i]) <= n
    &&& forall|i: int, j: int| 0 <= i < j < s.len() ==> end(#[trigger] s[i]) <= (#[trigger] s[j]).start
}

proof fn lemma_inserted_at(old: Seq<Run>, run: Run, pos: int, n: int)
    requires
        run_list(old, n),
        n <= u32::MAX,
        run.len > 0,
        end(run) <= n,
        forall|i: int| 0 <= i < old.len() ==> apart(#[trigger] old[i], run),
        split(old, run.start, pos),
    ensures
        run_list(inserted_at(old, run, pos), n),
        forall|p: int| #![auto] has_page(inserted_at(old, run, pos), p) <==> has_page(old, p) || in_run(run, p),
{
    let s1 = old.insert(pos, run);
    let s2 = merge_next(s1, pos);
    let new = merge_next(s2, pos - 1);
    lemma_insert_chain(old, run, pos, n);
    lemma_insert_pages(old, run, pos);
    if touch(s1, pos) {
        lemma_merge_next(s1, pos, n);
        lemma_merge_touch(s1, pos, n);
    }
    // After the first merge, only the run before `pos` may still touch.
    assert forall|j: int| #[trigger] touch(s2, j) implies j == pos - 1 by {
        if touch(s1, pos) {
            assert(if j < pos { touch(s1, j) } else { touch(s1, j + 1) });
        }
    }
    if touch(s2, pos - 1) {
        lemma_merge_next(s2, pos - 1, n);
        lemma_merge_touch(s2, pos - 1, n);
    }
    assert forall|j: int| !#[trigger] touch(new, j) by {
        if touch(new, j) && touch(s2, pos - 1) {
            assert(if j < pos - 1 { touch(s2, j) } else { touch(s2, j + 1) });
        }
    }
    lemma_no_touch(new, n);
}

/// Runs in order, of which no two touch, hold the invariant.
proof fn lemma_no_touch(s: Seq<Run>, n: int)
    requires
        chain(s, n),
        forall|j: int| !#[trigger] touch(s, j),
    ensures
        run_list(s, n),
{
    assert forall|i: int, j: int| 0 <= i < j < s.len() implies end(#[trigger] s[i]) < (#[trigger] s[j]).start by {
        assert(!touch(s, i));
        assert(s[i + 1].len > 0);
    }
}

/// Where `run` goes in, every run before it ends at its start or earlier,
/// and every run after it starts at its end or later.
proof fn lemma_neighbors(old: Seq<Run>, run: Run, pos: int, n: int)
    requires
        run_list(old, n),
        run.len > 0,
        forall|i: int| 0 <= i < old.len() ==> apart(#[trigger] old[i], run),
        split(old, run.start, pos),
    ensures
        forall|i: int| 0 <= i < pos ==> end(#[trigger] old[i]) <= run.start,
        forall|i: int| pos <= i < old.len() ==> end(run) <= (#[trigger] old[i]).start,
{
    assert forall|i: int| 0 <= i < pos implies end(#[trigger] old[i]) <= run.start by {
        assert(apart(old[i], run));
    }
    assert forall|i: int| pos <= i < old.len() implies end(run) <= (#[trigger] old[i]).start by {
        assert(apart(old[i], run));
    }
}

proof fn lemma_insert_chain(old: Seq<Run>, run: Run, pos: int, n: int)
    requires
        run_list(old, n),
        run.len > 0,
        end(run) <= n,
        forall|i: int| 0 <= i < old.len() ==> apart(#[trigger] old[i], run),
        split(old, run.start, pos),
    ensures
        chain(old.insert(pos, run), n),
        forall|i: int| #[trigger] touch(old.insert(pos, run), i) ==> i == pos - 1 || i == pos,
{
    let s1 = old.insert(pos, run);
    lemma_neighbors(old, run, pos, n);
    assert forall|i: int| 0 <= i < s1.len() implies (#[trigger] s1[i]).len > 0 && end(s1[i]) <= n by {
        if i < pos {
            assert(s1[i] == old[i]);
        } else if i > pos {
            assert(s1[i] == old[i - 1]);
        }
    }
    assert forall|i: int, j: int| 0 <= i < j < s1.len() implies end(#[trigger] s1[i]) <= (#[trigger] s1[j]).start by {
        if i < pos {
            assert(s1[i] == old[i]);
        } else if i > pos {
            assert(s1[i] == old[i - 1]);
        }
        if j < pos {
            assert(s1[j] == old[j]);
        } else if j > pos {
            assert(s1[j] == old[j - 1]);
        }
    }
    assert forall|i: int| #[trigger] touch(s1, i) implies i == pos - 1 || i == pos by {
        if i < pos - 1 {
            assert(s1[i] == old[i] && s1[i + 1] == old[i + 1]);
        } else if i > pos {
            assert(s1[i] == old[i - 1] && s1[i + 1] == old[i]);
        }
    }
}

proof fn lemma_insert_pages(old: Seq<Run>, run: Run, pos: int)
    requires
        0 <= pos <= old.len(),
    ensures
        forall|p: int| #![auto] has_page(old.insert(pos, run), p) <==> has_page(old, p) || in_run(run, p),
{
    let s1 = old.insert(pos, run);
    assert forall|p: int| has_page(s1, p) implies has_page(old, p) || in_run(run, p) by {
        let k = choose|k: int| 0 <= k < s1.len() && in_run(#[trigger] s1[k], p);
        if k != pos {
            let i = if k < pos { k } else { k - 1 };
            assert(in_run(old[i], p));
        }
    }
    assert forall|p: int| has_page(old, p) || in_run(run, p) implies has_page(s1, p) by {
        if in_run(run, p) {
            assert(in_run(s1[pos], p));
        } else {
            let i = choose|i: int| 0 <= i < old.len() && in_run(#[trigger] old[i], p);
            let k = if i < pos { i } else { i + 1 };
            assert(in_run(s1[k], p));
        }
    }
}

/// A merge, run by run.
proof fn lemma_merge_shape(s: Seq<Run>, i: int, n: int)
    requires
        chain(s, n),
        n <= u32::MAX,
        touch(s, i),
    ensures
        merge_next(s, i).len() == s.len() - 1,
        forall|j: int| 0 <= j < i ==> #[trigger] merge_next(s, i)[j] == s[j],
        merge_next(s, i)[i].start == s[i].start,
        end(merge_next(s, i)[i]) == end(s[i + 1]),
        merge_next(s, i)[i].len > 0,
        forall|j: int| i < j < s.len() - 1 ==> #[trigger] merge_next(s, i)[j] == s[j + 1],
{
    assert(s[i].len + s[i + 1].len == end(s[i + 1]) - s[i].start);
}

/// A merge keeps the order and the pages.
proof fn lemma_merge_next(s: Seq<Run>, i: int, n: int)
    requires
        chain(s, n),
        n <= u32::MAX,
        touch(s, i),
    ensures
        chain(merge_next(s, i), n),
        forall|p: int| #![auto] has_page(merge_next(s, i), p) <==> has_page(s, p),
{
    hide(merge_next);
    let m = merge_next(s, i);
    lemma_merge_shape(s, i, n);
    assert forall|j: int| 0 <= j < m.len() implies (#[trigger] m[j]).len > 0 && end(m[j]) <= n by {
        if j == i {
            assert(end(s[i + 1]) <= n);
        } else if j > i {
            assert(m[j] == s[j + 1]);
        }
    }
    assert forall|j: int, k: int| 0 <= j < k < m.len() implies end(#[trigger] m[j]) <= (#[trigger] m[k]).start by {
        let j0 = if j < i { j } else { j + 1 };
        let k0 = if k <= i { k } else { k + 1 };
        assert(end(m[j]) == end(s[j0]));
        assert(m[k].start == s[k0].start);
    }
    assert forall|p: int| has_page(m, p) implies has_page(s, p) by {
        let k = choose|k: int| 0 <= k < m.len() && in_run(#[trigger] m[k], p);
        let j = if k < i { k } else if k > i { k + 1 } else if p < end(s[i]) { i } else { i + 1 };
        assert(in_run(s[j], p));
    }
    assert forall|p: int| has_page(s, p) implies has_page(m, p) by {
        let j = choose|j: int| 0 <= j < s.len() && in_run(#[trigger] s[j], p);
        let k = if j <= i { j } else { j - 1 };
        assert(in_run(m[k], p));
    }
}

/// An insertion adds the pages of the run to the total.
proof fn lemma_inserted_total(old: Seq<Run>, run: Run, pos: int, n: int)
    requires
        run_list(old, n),
        n <= u32::MAX,
        run.len > 0,
        end(run) <= n,
        forall|i: int| 0 <= i < old.len() ==> apart(#[trigger] old[i], run),
        split(old, run.start, pos),
    ensures
        total(inserted_at(old, run, pos)) == total(old) + run.len,
{
    let s1 = old.insert(pos, run);
    let s2 = merge_next(s1, pos);
    lemma_insert_chain(old, run, pos, n);
    lemma_total_insert(old, pos, run);
    if touch(s1, pos) {
        lemma_merge_next(s1, pos, n);
        lemma_merge_total(s1, pos, n);
    }
    if touch(s2, pos - 1) {
        lemma_merge_total(s2, pos - 1, n);
    }
}

/// A merge keeps the number of pages.
proof fn lemma_merge_total(s: Seq<Run>, i: int, n: int)
    requires
        chain(s, n),
        n <= u32::MAX,
        touch(s, i),
    ensures
        total(merge_next(s, i)) == total(s),
{
    let merged = Run { start: s[i].start, len: (s[i].len + s[i + 1].len) as u32 };
    assert(s[i].len + s[i + 1].len == end(s[i + 1]) - s[i].start);
    lemma_total_update(s, i, merged);
    lemma_total_remove(s.update(i, merged), i + 1);
}

/// A merge makes no two runs touch that did not touch before.
proof fn lemma_merge_touch(s: Seq<Run>, i: int, n: int)
    requires
        chain(s, n),
        n <= u32::MAX,
        touch(s, i),
    ensures
        forall|j: int| #[trigger] touch(merge_next(s, i), j) ==> if j < i { touch(s, j) } else { touch(s, j + 1) },
{
    hide(merge_next);
    let m = merge_next(s, i);
    lemma_merge_shape(s, i, n);
    assert forall|j: int| #[trigger] touch(m, j) implies if j < i { touch(s, j) } else { touch(s, j + 1) } by {
        if j < i - 1 {
            assert(m[j] == s[j] && m[j + 1] == s[j + 1]);
        } else if j == i - 1 {
            assert(m[j] == s[j]);
        } else if j == i {
            assert(m[i + 1] == s[i + 2]);
        } else {
            assert(m[j] == s[j + 1] && m[j + 1] == s[j + 2]);
        }
    }
}

// Taking pages from the free-run list, and giving them back.

/// The pages in all the runs. A plain number, so the sum cannot wrap. The
/// pool's counter of free pages is to equal this of its free list.
pub(super) open spec fn total(runs: Seq<Run>) -> nat
    decreases runs.len(),
{
    if runs.len() == 0 {
        0
    } else {
        total(runs.drop_last()) + runs.last().len as nat
    }
}

/// No two of the runs share a page.
pub(super) open spec fn all_apart(runs: Seq<Run>) -> bool {
    forall|i: int, j: int| 0 <= i < j < runs.len() ==> apart(#[trigger] runs[i], #[trigger] runs[j])
}

/// What a take needs: at least one page asked for, and a list that holds
/// the invariant.
pub(super) open spec fn can_take(runs: Vec<Run>, pages: u32) -> bool {
    &&& pages > 0
    &&& run_list(runs@, u32::MAX as int)
}

/// What every take promises: the runs of `lease` left the free list `old`,
/// and `new` is what stays.
pub(super) open spec fn taken(old: Seq<Run>, pages: u32, lease: Seq<Run>, new: Seq<Run>) -> bool {
    // The lease has exactly the pages asked for, in runs that are not empty
    // and share no page.
    &&& forall|k: int| 0 <= k < lease.len() ==> (#[trigger] lease[k]).len > 0
    &&& all_apart(lease)
    &&& total(lease) == pages
    // It is made only of pages that were free.
    &&& free_pages(lease).subset_of(free_pages(old))
    // The free pages are the old ones without the lease: so the lease shares
    // no page with the free runs, and none with anything that held no free
    // page before, which is every other lease and the send arena.
    &&& free_pages(new) == free_pages(old).difference(free_pages(lease))
    // The total went down by the pages of the lease.
    &&& total(new) + pages == total(old)
    // The invariant holds again, for a pool of any size that held the list.
    &&& forall|n: int| run_list(old, n) ==> #[trigger] run_list(new, n)
}

/// The run at `i` is the first with `pages` pages or more.
pub(super) open spec fn fits_first(runs: Seq<Run>, pages: u32, i: int) -> bool {
    &&& 0 <= i < runs.len()
    &&& runs[i].len >= pages
    &&& none_before(runs, pages, i)
}

/// None of the first `n` runs has `pages` pages.
pub(super) open spec fn none_before(runs: Seq<Run>, pages: u32, n: int) -> bool {
    forall|j: int| 0 <= j < n && j < runs.len() ==> (#[trigger] runs[j]).len < pages
}

/// The invariant of the loop of `first_fit`.
pub(super) open spec fn none_fits(free: &[Run], pages: u32, i: usize) -> bool {
    none_before(free@, pages, i as int)
}

/// What `first_fit` answers.
pub(super) open spec fn fit(free: &[Run], pages: u32, found: Option<usize>) -> bool {
    match found {
        Some(i) => fits_first(free@, pages, i as int),
        None => none_before(free@, pages, free@.len() as int),
    }
}

/// `runs` without the first `pages` pages of the run at `i`.
pub(super) open spec fn cut(runs: Seq<Run>, i: int, pages: u32) -> Seq<Run> {
    if runs[i].len == pages {
        runs.remove(i)
    } else {
        runs.update(i, Run { start: (runs[i].start + pages) as u32, len: (runs[i].len - pages) as u32 })
    }
}

/// The one run of a lease in one piece.
pub(super) open spec fn one(start: u32, pages: u32) -> Seq<Run> {
    seq![Run { start, len: pages }]
}

/// What `take_run` does to the list.
pub(super) open spec fn cut_run(old: Vec<Run>, pages: u32, start: Option<u32>, new: Vec<Run>) -> bool {
    match start {
        // It took the front of the first run that fits.
        Some(s) => exists|i: int| #[trigger] fits_first(old@, pages, i) && s == old@[i].start && new@ =~= cut(old@, i, pages),
        // No run fits, and nothing changed.
        None => new@ =~= old@ && none_before(old@, pages, old@.len() as int),
    }
}

/// What `take_run` promises: `cut_run`, and with it all of `taken`.
pub(super) open spec fn took_run(old: Vec<Run>, pages: u32, start: Option<u32>, new: Vec<Run>) -> bool {
    &&& cut_run(old, pages, start, new)
    &&& match start {
        Some(s) => taken(old@, pages, one(s, pages), new@),
        None => true,
    }
}

/// The pages in the first `k` runs. Opaque: the loops of `take_scattered`
/// need only what `sums` says of it.
#[verifier::opaque]
pub(super) open spec fn prefix(runs: Seq<Run>, k: int) -> nat {
    total(runs.take(k))
}

/// How the pages of the prefixes of a list add up.
pub(super) open spec fn sums(runs: Seq<Run>) -> bool {
    &&& prefix(runs, 0) == 0
    &&& forall|k: int| 0 <= k < runs.len() ==> prefix(runs, k + 1) == prefix(runs, k) + (#[trigger] runs[k]).len
    &&& forall|a: int, b: int| 0 <= a <= b <= runs.len() ==> #[trigger] prefix(runs, a) <= #[trigger] prefix(runs, b)
}

/// How many runs from the front a lease may take.
pub(super) open spec fn reach(runs: Seq<Run>) -> int {
    if runs.len() < MAX_SEGS {
        runs.len() as int
    } else {
        MAX_SEGS as int
    }
}

/// The first `MAX_SEGS` runs have `pages` pages.
pub(super) open spec fn can_scatter(runs: Seq<Run>, pages: u32) -> bool {
    prefix(runs, reach(runs)) >= pages
}

/// The first `n` of `runs` are the first `n` runs of `old`, the last one
/// only its first pages, as many as make `pages` in all; `new` is the rest.
pub(super) open spec fn scattered(old: Seq<Run>, pages: u32, runs: Seq<Run>, n: int, new: Seq<Run>) -> bool {
    &&& 1 <= n <= MAX_SEGS
    &&& n <= old.len()
    &&& n <= runs.len()
    &&& forall|i: int| 0 <= i < n - 1 ==> #[trigger] runs[i] == old[i]
    &&& runs[n - 1].start == old[n - 1].start
    &&& 0 < runs[n - 1].len <= old[n - 1].len
    &&& prefix(old, n - 1) + runs[n - 1].len == pages
    &&& new =~= cut(old.skip(n - 1), 0, runs[n - 1].len)
}

/// What `take_scattered` does to the list.
pub(super) open spec fn carved(old: Vec<Run>, pages: u32, lease: Option<([Run; MAX_SEGS], usize)>, new: Vec<Run>) -> bool {
    match lease {
        // At most `MAX_SEGS` runs from the front.
        Some((runs, n)) => scattered(old@, pages, runs@, n as int, new@),
        // The first `MAX_SEGS` runs have too few pages, and nothing changed.
        None => new@ =~= old@ && !can_scatter(old@, pages),
    }
}

/// What `take_scattered` promises: `carved`, and with it all of `taken`.
pub(super) open spec fn took_scattered(old: Vec<Run>, pages: u32, lease: Option<([Run; MAX_SEGS], usize)>, new: Vec<Run>) -> bool {
    &&& carved(old, pages, lease, new)
    &&& match lease {
        Some((runs, n)) => taken(old@, pages, runs@.take(n as int), new@),
        None => true,
    }
}

/// The first loop of `take_scattered`, after `index` runs: `count` of them
/// counted, `need` pages still missing.
pub(super) open spec fn counting(old: Vec<Run>, pages: u32, free: Vec<Run>, index: int, count: usize, need: u32) -> bool {
    &&& counted(old, pages, free, count, need)
    &&& count <= index <= free@.len()
    &&& need > 0 ==> count == index
}

/// `need` is what the first `count` runs lack of `pages`. Holds during that
/// loop and after it.
pub(super) open spec fn counted(old: Vec<Run>, pages: u32, free: Vec<Run>, count: usize, need: u32) -> bool {
    &&& free == old
    &&& sums(free@)
    &&& count <= MAX_SEGS
    &&& count <= free@.len()
    &&& need == if prefix(free@, count as int) >= pages { 0 } else { pages - prefix(free@, count as int) }
}

/// It ended at the end of the list, if pages are still missing.
pub(super) open spec fn at_end(free: Vec<Run>, count: usize, need: u32) -> bool {
    need > 0 ==> count == free@.len()
}

/// The second loop of `take_scattered`, after `n` runs.
pub(super) open spec fn carving(old: Vec<Run>, pages: u32, free: Vec<Run>, runs: [Run; MAX_SEGS], n: usize, need: u32) -> bool {
    &&& can_take(old, pages)
    &&& sums(old@)
    &&& can_scatter(old@, pages)
    &&& n <= old@.len()
    &&& forall|i: int| 0 <= i < n - 1 ==> #[trigger] runs@[i] == old@[i]
    &&& if need > 0 {
        &&& free@ =~= old@.skip(n as int)
        &&& prefix(old@, n as int) + need == pages
        &&& n > 0 ==> runs@[n - 1] == old@[n - 1]
    } else {
        scattered(old@, pages, runs@, n as int, free@)
    }
}

/// What `insert_run` promises: `inserted`, and with it that the run is back.
pub(super) open spec fn released(old: Vec<Run>, run: Run, new: Vec<Run>) -> bool {
    &&& inserted(old, run, new)
    // The free pages are the old ones and those of the run: giving back
    // what a take took restores the free pages.
    &&& free_pages(new@) == free_pages(old@).union(pages_of(run))
    // The total went up by the pages of the run.
    &&& total(new@) == total(old@) + run.len
    // The invariant holds again, for a pool of any size that held both.
    &&& forall|n: int| run_list(old@, n) && end(run) <= n <= u32::MAX ==> #[trigger] run_list(new@, n)
}

proof fn lemma_total_update(s: Seq<Run>, i: int, r: Run)
    requires
        0 <= i < s.len(),
    ensures
        total(s.update(i, r)) + s[i].len == total(s) + r.len,
    decreases s.len(),
{
    if i == s.len() - 1 {
        assert(s.update(i, r).drop_last() =~= s.drop_last());
    } else {
        assert(s.update(i, r).drop_last() =~= s.drop_last().update(i, r));
        lemma_total_update(s.drop_last(), i, r);
    }
}

proof fn lemma_total_remove(s: Seq<Run>, i: int)
    requires
        0 <= i < s.len(),
    ensures
        total(s.remove(i)) + s[i].len == total(s),
    decreases s.len(),
{
    if i == s.len() - 1 {
        assert(s.remove(i) =~= s.drop_last());
    } else {
        assert(s.remove(i).drop_last() =~= s.drop_last().remove(i));
        lemma_total_remove(s.drop_last(), i);
    }
}

proof fn lemma_total_insert(s: Seq<Run>, i: int, r: Run)
    requires
        0 <= i <= s.len(),
    ensures
        total(s.insert(i, r)) == total(s) + r.len,
    decreases s.len(),
{
    if i == s.len() {
        assert(s.insert(i, r).drop_last() =~= s);
    } else {
        assert(s.insert(i, r).drop_last() =~= s.drop_last().insert(i, r));
        lemma_total_insert(s.drop_last(), i, r);
    }
}

/// The pages of a list are those of its first `k` runs and of the rest.
proof fn lemma_total_split(s: Seq<Run>, k: int)
    requires
        0 <= k <= s.len(),
    ensures
        total(s) == prefix(s, k) + total(s.skip(k)),
    decreases s.len(),
{
    reveal(prefix);
    if k == s.len() {
        assert(s.take(k) =~= s);
    } else {
        assert(s.take(k) =~= s.drop_last().take(k));
        assert(s.skip(k).drop_last() =~= s.drop_last().skip(k));
        lemma_total_split(s.drop_last(), k);
    }
}

/// One run more in a prefix adds its pages.
proof fn lemma_prefix_step(s: Seq<Run>, k: int)
    requires
        0 <= k < s.len(),
    ensures
        prefix(s, k + 1) == prefix(s, k) + s[k].len,
{
    reveal(prefix);
    assert(s.take(k + 1).drop_last() =~= s.take(k));
}

proof fn lemma_prefix_grows(s: Seq<Run>, a: int, b: int)
    requires
        0 <= a <= b <= s.len(),
    ensures
        prefix(s, a) <= prefix(s, b),
    decreases b - a,
{
    if a < b {
        lemma_prefix_step(s, b - 1);
        lemma_prefix_grows(s, a, b - 1);
    }
}

/// Cutting pages off the front of the run at `i` takes them off the total.
proof fn lemma_cut_total(s: Seq<Run>, i: int, pages: u32)
    requires
        run_list(s, u32::MAX as int),
        0 <= i < s.len(),
        0 < pages <= s[i].len,
    ensures
        total(cut(s, i, pages)) + pages == total(s),
{
    if s[i].len == pages {
        lemma_total_remove(s, i);
    } else {
        lemma_total_update(s, i, cut(s, i, pages)[i]);
    }
}

/// It keeps the invariant.
proof fn lemma_cut_list(s: Seq<Run>, i: int, pages: u32, n: int)
    requires
        run_list(s, n),
        n <= u32::MAX,
        0 <= i < s.len(),
        0 < pages <= s[i].len,
    ensures
        run_list(cut(s, i, pages), n),
{
    let c = cut(s, i, pages);
    let whole = s[i].len == pages;
    assert forall|a: int| 0 <= a < c.len() implies (#[trigger] c[a]).len > 0 && end(c[a]) <= n by {
        let a0 = if whole && a >= i { a + 1 } else { a };
        assert(end(c[a]) == end(s[a0]));
    }
    assert forall|a: int, b: int| 0 <= a < b < c.len() implies end(#[trigger] c[a]) < (#[trigger] c[b]).start by {
        let a0 = if whole && a >= i { a + 1 } else { a };
        let b0 = if whole && b >= i { b + 1 } else { b };
        assert(end(c[a]) == end(s[a0]));
        assert(c[b].start >= s[b0].start);
        assert(end(s[a0]) < s[b0].start);
    }
}

/// The pages it leaves are all but the ones cut off.
proof fn lemma_cut_pages(s: Seq<Run>, i: int, pages: u32)
    requires
        run_list(s, u32::MAX as int),
        0 <= i < s.len(),
        0 < pages <= s[i].len,
    ensures
        forall|p: int|
            #![auto]
            has_page(cut(s, i, pages), p) <==> has_page(s, p) && !in_run(Run { start: s[i].start, len: pages }, p),
{
    let c = cut(s, i, pages);
    let whole = s[i].len == pages;
    let took = Run { start: s[i].start, len: pages };
    assert forall|p: int| has_page(c, p) implies has_page(s, p) && !in_run(took, p) by {
        let a = choose|a: int| 0 <= a < c.len() && in_run(#[trigger] c[a], p);
        let a0 = if whole && a >= i { a + 1 } else { a };
        assert(in_run(s[a0], p));
        if a0 < i {
            assert(end(s[a0]) < s[i].start);
        } else if a0 > i {
            assert(end(s[i]) < s[a0].start);
        }
    }
    assert forall|p: int| has_page(s, p) && !in_run(took, p) implies has_page(c, p) by {
        let a0 = choose|a: int| 0 <= a < s.len() && in_run(#[trigger] s[a], p);
        let a = if whole && a0 > i { a0 - 1 } else { a0 };
        assert(in_run(c[a], p));
    }
}

/// What cutting pages off the front of the run at `i` does.
proof fn lemma_cut(s: Seq<Run>, i: int, pages: u32)
    requires
        run_list(s, u32::MAX as int),
        0 <= i < s.len(),
        0 < pages <= s[i].len,
    ensures
        total(cut(s, i, pages)) + pages == total(s),
        forall|n: int| run_list(s, n) ==> #[trigger] run_list(cut(s, i, pages), n),
        forall|p: int|
            #![auto]
            has_page(cut(s, i, pages), p) <==> has_page(s, p) && !in_run(Run { start: s[i].start, len: pages }, p),
{
    lemma_cut_total(s, i, pages);
    lemma_cut_pages(s, i, pages);
    assert forall|n: int| run_list(s, n) implies #[trigger] run_list(cut(s, i, pages), n) by {
        if n <= u32::MAX {
            lemma_cut_list(s, i, pages, n);
        } else {
            lemma_cut_list(s, i, pages, u32::MAX as int);
        }
    }
}

/// The pages of a lease in one piece.
proof fn lemma_one(start: u32, pages: u32)
    ensures
        total(one(start, pages)) == pages,
        all_apart(one(start, pages)),
        forall|p: int| #![auto] has_page(one(start, pages), p) <==> in_run(Run { start, len: pages }, p),
{
    let l = one(start, pages);
    assert(l.drop_last() =~= Seq::<Run>::empty());
    assert(total(l.drop_last()) == 0);
    assert forall|p: int| #[trigger] in_run(Run { start, len: pages }, p) implies has_page(l, p) by {
        assert(in_run(l[0], p));
    }
}

/// Every take of `take_run` is a take as `taken` says.
pub(super) proof fn lemma_take_run(old: &Vec<Run>, pages: u32)
    requires
        can_take(*old, pages),
    ensures
        forall|start: Option<u32>, new: Vec<Run>|
            cut_run(*old, pages, start, new) ==> #[trigger] took_run(*old, pages, start, new),
{
    assert forall|start: Option<u32>, new: Vec<Run>| cut_run(*old, pages, start, new) implies #[trigger] took_run(
        *old,
        pages,
        start,
        new,
    ) by {
        if let Some(s) = start {
            let i = choose|i: int| #[trigger] fits_first(old@, pages, i) && s == old@[i].start && new@ =~= cut(old@, i, pages);
            let lease = one(s, pages);
            assert(new@ == cut(old@, i, pages));
            lemma_cut(old@, i, pages);
            lemma_one(s, pages);
            assert forall|p: int| #[trigger] has_page(lease, p) implies has_page(old@, p) by {
                assert(in_run(old@[i], p));
            }
            assert(free_pages(lease).subset_of(free_pages(old@)));
            assert(free_pages(new@) =~= free_pages(old@).difference(free_pages(lease)));
        }
    }
}

/// What the loops of `take_scattered` need of the list, and that what the
/// second one leaves is a take as `taken` says.
pub(super) proof fn lemma_take_scattered(old: &Vec<Run>, pages: u32)
    requires
        can_take(*old, pages),
    ensures
        sums(old@),
        forall|lease: Option<([Run; MAX_SEGS], usize)>, new: Vec<Run>|
            carved(*old, pages, lease, new) ==> #[trigger] took_scattered(*old, pages, lease, new),
{
    reveal(prefix);
    let o = old@;
    assert(o.take(0) =~= Seq::<Run>::empty());
    assert forall|k: int| 0 <= k < o.len() implies prefix(o, k + 1) == prefix(o, k) + (#[trigger] o[k]).len by {
        lemma_prefix_step(o, k);
    }
    assert forall|a: int, b: int| 0 <= a <= b <= o.len() implies #[trigger] prefix(o, a) <= #[trigger] prefix(o, b) by {
        lemma_prefix_grows(o, a, b);
    }
    assert forall|lease: Option<([Run; MAX_SEGS], usize)>, new: Vec<Run>| carved(*old, pages, lease, new) implies #[trigger] took_scattered(
        *old,
        pages,
        lease,
        new,
    ) by {
        if let Some((runs, n)) = lease {
            lemma_scattered(o, pages, runs@, n as int, new@);
        }
    }
}

proof fn lemma_scattered(o: Seq<Run>, pages: u32, runs: Seq<Run>, n: int, new: Seq<Run>)
    requires
        run_list(o, u32::MAX as int),
        scattered(o, pages, runs, n, new),
    ensures
        taken(o, pages, runs.take(n), new),
{
    lemma_scattered_lease(o, pages, runs, n, new);
    lemma_scattered_rest(o, pages, runs, n, new);
    lemma_scattered_pages(o, pages, runs, n, new);
}

/// A run of the lease lies at the start of the run of the old list at the
/// same place.
spec fn lies_in(o: Seq<Run>, lease: Seq<Run>) -> bool {
    forall|k: int|
        0 <= k < lease.len() ==> {
            &&& (#[trigger] lease[k]).start == o[k].start
            &&& 0 < lease[k].len <= o[k].len
        }
}

proof fn lemma_scattered_lease(o: Seq<Run>, pages: u32, runs: Seq<Run>, n: int, new: Seq<Run>)
    requires
        run_list(o, u32::MAX as int),
        scattered(o, pages, runs, n, new),
    ensures
        lies_in(o, runs.take(n)),
        forall|k: int| 0 <= k < n ==> (#[trigger] runs.take(n)[k]).len > 0,
        all_apart(runs.take(n)),
        total(runs.take(n)) == pages,
{
    reveal(prefix);
    let lease = runs.take(n);
    assert forall|k: int| 0 <= k < lease.len() implies (#[trigger] lease[k]).start == o[k].start && 0 < lease[k].len
        <= o[k].len by {
        if k < n - 1 {
            assert(runs[k] == o[k]);
        }
    }
    assert forall|i: int, j: int| 0 <= i < j < lease.len() implies apart(#[trigger] lease[i], #[trigger] lease[j]) by {
        assert(end(o[i]) < o[j].start);
    }
    assert(lease.drop_last() =~= o.take(n - 1)) by {
        assert forall|k: int| 0 <= k < n - 1 implies lease.drop_last()[k] == o.take(n - 1)[k] by {
            assert(runs[k] == o[k]);
        }
    }
}

/// The rest of a list that holds the invariant holds it too.
proof fn lemma_skip_list(o: Seq<Run>, k: int, m: int)
    requires
        run_list(o, m),
        0 <= k <= o.len(),
    ensures
        run_list(o.skip(k), m),
{
    let tail = o.skip(k);
    assert forall|a: int| 0 <= a < tail.len() implies (#[trigger] tail[a]).len > 0 && end(tail[a]) <= m by {
        assert(tail[a] == o[a + k]);
    }
    assert forall|a: int, b: int| 0 <= a < b < tail.len() implies end(#[trigger] tail[a]) < (#[trigger] tail[b]).start by {
        assert(tail[a] == o[a + k] && tail[b] == o[b + k]);
    }
}

proof fn lemma_scattered_rest(o: Seq<Run>, pages: u32, runs: Seq<Run>, n: int, new: Seq<Run>)
    requires
        run_list(o, u32::MAX as int),
        scattered(o, pages, runs, n, new),
    ensures
        total(new) + pages == total(o),
        forall|m: int| run_list(o, m) ==> #[trigger] run_list(new, m),
{
    reveal(prefix);
    let last = runs[n - 1].len;
    let tail = o.skip(n - 1);
    assert(new == cut(tail, 0, last));
    lemma_skip_list(o, n - 1, u32::MAX as int);
    lemma_cut_total(tail, 0, last);
    lemma_total_split(o, n - 1);
    assert forall|m: int| run_list(o, m) implies #[trigger] run_list(new, m) by {
        let m0 = if m <= u32::MAX { m } else { u32::MAX as int };
        lemma_skip_list(o, n - 1, m0);
        lemma_cut_list(tail, 0, last, m0);
    }
}

/// A page of the lease was free.
proof fn lemma_scattered_was_free(o: Seq<Run>, pages: u32, runs: Seq<Run>, n: int, new: Seq<Run>)
    requires
        run_list(o, u32::MAX as int),
        scattered(o, pages, runs, n, new),
        lies_in(o, runs.take(n)),
    ensures
        forall|p: int| #![auto] has_page(runs.take(n), p) ==> has_page(o, p),
{
    let lease = runs.take(n);
    assert forall|p: int| has_page(lease, p) implies has_page(o, p) by {
        let k = choose|k: int| 0 <= k < lease.len() && in_run(#[trigger] lease[k], p);
        assert(in_run(o[k], p));
    }
}

/// A page that is still free was free, and is not in the lease.
proof fn lemma_scattered_kept(o: Seq<Run>, pages: u32, runs: Seq<Run>, n: int, new: Seq<Run>)
    requires
        run_list(o, u32::MAX as int),
        scattered(o, pages, runs, n, new),
        lies_in(o, runs.take(n)),
    ensures
        forall|p: int| #![auto] has_page(new, p) ==> has_page(o, p) && !has_page(runs.take(n), p),
{
    let lease = runs.take(n);
    let last = runs[n - 1].len;
    let tail = o.skip(n - 1);
    let took = Run { start: o[n - 1].start, len: last };
    assert(lease[n - 1] == took);
    assert(new == cut(tail, 0, last));
    lemma_skip_list(o, n - 1, u32::MAX as int);
    lemma_cut_pages(tail, 0, last);
    assert forall|p: int| has_page(new, p) implies has_page(o, p) && !has_page(lease, p) by {
        assert(has_page(tail, p) && !in_run(took, p));
        let a = choose|a: int| 0 <= a < tail.len() && in_run(#[trigger] tail[a], p);
        let b = a + n - 1;
        assert(tail[a] == o[b]);
        assert(in_run(o[b], p));
        if has_page(lease, p) {
            let k = choose|k: int| 0 <= k < lease.len() && in_run(#[trigger] lease[k], p);
            assert(in_run(o[k], p));
            if k < b {
                assert(end(o[k]) < o[b].start);
            }
        }
    }
}

/// A free page that is not in the lease is still free.
proof fn lemma_scattered_left(o: Seq<Run>, pages: u32, runs: Seq<Run>, n: int, new: Seq<Run>)
    requires
        run_list(o, u32::MAX as int),
        scattered(o, pages, runs, n, new),
        lies_in(o, runs.take(n)),
    ensures
        forall|p: int| #![auto] has_page(o, p) && !has_page(runs.take(n), p) ==> has_page(new, p),
{
    let lease = runs.take(n);
    let last = runs[n - 1].len;
    let tail = o.skip(n - 1);
    let took = Run { start: o[n - 1].start, len: last };
    assert(lease[n - 1] == took);
    assert(new == cut(tail, 0, last));
    lemma_skip_list(o, n - 1, u32::MAX as int);
    lemma_cut_pages(tail, 0, last);
    assert forall|p: int| has_page(o, p) && !has_page(lease, p) implies has_page(new, p) by {
        let a = choose|a: int| 0 <= a < o.len() && in_run(#[trigger] o[a], p);
        if a < n - 1 {
            assert(runs[a] == o[a]);
            assert(in_run(lease[a], p));
        } else {
            assert(tail[a - (n - 1)] == o[a]);
            assert(in_run(tail[a - (n - 1)], p));
            assert(has_page(tail, p));
            assert(!in_run(lease[n - 1], p));
        }
    }
}

proof fn lemma_scattered_pages(o: Seq<Run>, pages: u32, runs: Seq<Run>, n: int, new: Seq<Run>)
    requires
        run_list(o, u32::MAX as int),
        scattered(o, pages, runs, n, new),
        lies_in(o, runs.take(n)),
    ensures
        free_pages(runs.take(n)).subset_of(free_pages(o)),
        free_pages(new) == free_pages(o).difference(free_pages(runs.take(n))),
{
    lemma_scattered_was_free(o, pages, runs, n, new);
    lemma_scattered_kept(o, pages, runs, n, new);
    lemma_scattered_left(o, pages, runs, n, new);
    assert(free_pages(new) =~= free_pages(o).difference(free_pages(runs.take(n))));
}

/// Every insertion of `insert_run` gives the run back as `released` says.
pub(super) proof fn lemma_release(old: &Vec<Run>, run: Run)
    requires
        can_insert(*old, run),
    ensures
        forall|new: Vec<Run>| inserted(*old, run, new) ==> #[trigger] released(*old, run, new),
{
    assert forall|new: Vec<Run>| inserted(*old, run, new) implies #[trigger] released(*old, run, new) by {
        let pos = choose|pos: int| #[trigger] split(old@, run.start, pos) && new@ =~= inserted_at(old@, run, pos);
        lemma_inserted_at(old@, run, pos, u32::MAX as int);
        lemma_inserted_total(old@, run, pos, u32::MAX as int);
        assert(free_pages(new@) =~= free_pages(old@).union(pages_of(run)));
        assert forall|n: int| run_list(old@, n) && end(run) <= n <= u32::MAX implies #[trigger] run_list(new@, n) by {
            lemma_inserted_at(old@, run, pos, n);
        }
    }
}

// The proof tests. Verus derives each answer from the contract alone. Each
// has a twin `refute_*` with a wrong answer, which Verus must reject.

fn into_an_empty_list() {
    let mut free: Vec<Run> = Vec::new();
    super::insert_run(&mut free, Run { start: 4, len: 2 });
    runtime_assert(free.len() == 1 && free[0].start == 4 && free[0].len == 2);
}

#[cfg(pdd_refute)]
fn refute_into_an_empty_list() {
    let mut free: Vec<Run> = Vec::new();
    super::insert_run(&mut free, Run { start: 4, len: 2 });
    runtime_assert(free.len() == 1 && free[0].start == 4 && free[0].len == 3);
}

fn merges_with_the_run_before() {
    let mut free: Vec<Run> = Vec::new();
    free.push(Run { start: 0, len: 2 });
    super::insert_run(&mut free, Run { start: 2, len: 3 });
    runtime_assert(free.len() == 1 && free[0].start == 0 && free[0].len == 5);
}

#[cfg(pdd_refute)]
fn refute_merges_with_the_run_before() {
    let mut free: Vec<Run> = Vec::new();
    free.push(Run { start: 0, len: 2 });
    super::insert_run(&mut free, Run { start: 2, len: 3 });
    runtime_assert(free.len() == 2);
}

fn merges_with_the_run_after() {
    let mut free: Vec<Run> = Vec::new();
    free.push(Run { start: 5, len: 3 });
    super::insert_run(&mut free, Run { start: 2, len: 3 });
    runtime_assert(free.len() == 1 && free[0].start == 2 && free[0].len == 6);
}

#[cfg(pdd_refute)]
fn refute_merges_with_the_run_after() {
    let mut free: Vec<Run> = Vec::new();
    free.push(Run { start: 5, len: 3 });
    super::insert_run(&mut free, Run { start: 2, len: 3 });
    runtime_assert(free.len() == 2);
}

fn merges_with_both() {
    let mut free: Vec<Run> = Vec::new();
    free.push(Run { start: 0, len: 2 });
    free.push(Run { start: 5, len: 3 });
    super::insert_run(&mut free, Run { start: 2, len: 3 });
    runtime_assert(free.len() == 1 && free[0].start == 0 && free[0].len == 8);
}

#[cfg(pdd_refute)]
fn refute_merges_with_both() {
    let mut free: Vec<Run> = Vec::new();
    free.push(Run { start: 0, len: 2 });
    free.push(Run { start: 5, len: 3 });
    super::insert_run(&mut free, Run { start: 2, len: 3 });
    runtime_assert(free.len() == 1 && free[0].start == 0 && free[0].len == 7);
}

// The same on the invariant and the pages, for a pool of 16 pages.
fn keeps_the_invariant_and_adds_the_pages() {
    let mut free: Vec<Run> = Vec::new();
    free.push(Run { start: 0, len: 2 });
    let ghost old = free;
    let run = Run { start: 4, len: 2 };
    super::insert_run(&mut free, run);
    proof {
        assert(run_list(free@, 16));
        assert(free_pages(free@).contains(5) && !free_pages(free@).contains(3));
    }
}

#[cfg(pdd_refute)]
fn refute_keeps_the_invariant_and_adds_the_pages() {
    let mut free: Vec<Run> = Vec::new();
    free.push(Run { start: 0, len: 2 });
    let ghost old = free;
    let run = Run { start: 4, len: 2 };
    super::insert_run(&mut free, run);
    proof {
        assert(free_pages(free@).contains(3));
    }
}

// The same for the takes. The list has pages 0 and 1, and 5 to 7.

fn two_runs() -> (free: Vec<Run>)
    ensures
        free@ =~= seq![Run { start: 0, len: 2 }, Run { start: 5, len: 3 }],
        can_take(free, 1),
{
    let mut free: Vec<Run> = Vec::new();
    free.push(Run { start: 0, len: 2 });
    free.push(Run { start: 5, len: 3 });
    free
}

fn starts_at(start: Option<u32>, at: u32) -> (yes: bool)
    ensures
        yes == (start == Some(at)),
{
    match start {
        Some(s) => s == at,
        None => false,
    }
}

fn takes_the_front_of_the_first_run_that_fits() {
    let mut free = two_runs();
    let start = super::take_run(&mut free, 3);
    runtime_assert(starts_at(start, 5));
    runtime_assert(free.len() == 1 && free[0].start == 0 && free[0].len == 2);
    let start = super::take_run(&mut free, 1);
    runtime_assert(starts_at(start, 0));
    runtime_assert(free.len() == 1 && free[0].start == 1 && free[0].len == 1);
}

#[cfg(pdd_refute)]
fn refute_takes_the_front_of_the_first_run_that_fits() {
    let mut free = two_runs();
    let start = super::take_run(&mut free, 3);
    runtime_assert(starts_at(start, 0));
}

fn no_run_fits_and_nothing_changes() {
    let mut free = two_runs();
    let start = super::take_run(&mut free, 4);
    runtime_assert(start.is_none());
    runtime_assert(free.len() == 2 && free[0].len == 2 && free[1].start == 5 && free[1].len == 3);
}

#[cfg(pdd_refute)]
fn refute_no_run_fits_and_nothing_changes() {
    let mut free = two_runs();
    let start = super::take_run(&mut free, 4);
    runtime_assert(start.is_some());
}

fn scatter_takes_runs_from_the_front() {
    let mut free = two_runs();
    let ghost old = free@;
    reveal(prefix);
    reveal_with_fuel(total, 3);
    assert(old.take(0) =~= Seq::<Run>::empty() && old.take(1) =~= seq![old[0]]);
    match super::take_scattered(&mut free, 4) {
        Some((runs, n)) => {
            runtime_assert(n == 2);
            runtime_assert(runs[0].start == 0 && runs[0].len == 2 && runs[1].start == 5 && runs[1].len == 2);
            runtime_assert(free.len() == 1 && free[0].start == 7 && free[0].len == 1);
        },
        None => runtime_assert(false),
    }
}

#[cfg(pdd_refute)]
fn refute_scatter_takes_runs_from_the_front() {
    let mut free = two_runs();
    let ghost old = free@;
    reveal(prefix);
    reveal_with_fuel(total, 3);
    assert(old.take(0) =~= Seq::<Run>::empty() && old.take(1) =~= seq![old[0]]);
    match super::take_scattered(&mut free, 4) {
        Some((runs, n)) => runtime_assert(runs[1].len == 3),
        None => {},
    }
}

fn scatter_of_too_many_pages_changes_nothing() {
    let mut free = two_runs();
    let ghost old = free@;
    reveal(prefix);
    reveal_with_fuel(total, 3);
    assert(old.take(0) =~= Seq::<Run>::empty() && old.take(1) =~= seq![old[0]]);
    let lease = super::take_scattered(&mut free, 6);
    runtime_assert(lease.is_none());
    runtime_assert(free.len() == 2 && free[0].len == 2 && free[1].start == 5 && free[1].len == 3);
}

#[cfg(pdd_refute)]
fn refute_scatter_of_too_many_pages_changes_nothing() {
    let mut free = two_runs();
    let ghost old = free@;
    reveal(prefix);
    reveal_with_fuel(total, 3);
    assert(old.take(0) =~= Seq::<Run>::empty() && old.take(1) =~= seq![old[0]]);
    let lease = super::take_scattered(&mut free, 6);
    runtime_assert(lease.is_some());
}

// For every list that holds the invariant, and every number of pages.

fn a_lease_has_at_most_max_segs_runs(free: Vec<Run>, pages: u32)
    requires
        can_take(free, pages),
{
    let mut free = free;
    if let Some((_runs, n)) = super::take_scattered(&mut free, pages) {
        runtime_assert(1 <= n && n <= MAX_SEGS);
    }
}

#[cfg(pdd_refute)]
fn refute_a_lease_has_at_most_max_segs_runs(free: Vec<Run>, pages: u32)
    requires
        can_take(free, pages),
{
    let mut free = free;
    if let Some((_runs, n)) = super::take_scattered(&mut free, pages) {
        runtime_assert(n < MAX_SEGS);
    }
}

/// A loop of the shape of the one in `BufPool::free_segs`, for every list
/// and lease: it gives the runs of the lease back one by one. The free
/// pages are then the old ones and those of the lease, and the total went
/// up by the pages of the lease.
fn give_back(free: &mut Vec<Run>, runs: &[Run; MAX_SEGS], n: usize)
    requires
        run_list(old(free)@, u32::MAX as int),
        old(free)@.len() + n < usize::MAX,
        n <= MAX_SEGS,
        forall|k: int| 0 <= k < n ==> (#[trigger] runs@[k]).len > 0 && end(runs@[k]) <= u32::MAX,
        all_apart(runs@.take(n as int)),
        free_pages(runs@.take(n as int)).disjoint(free_pages(old(free)@)),
    ensures
        run_list(final(free)@, u32::MAX as int),
        free_pages(final(free)@) == free_pages(old(free)@).union(free_pages(runs@.take(n as int))),
        total(final(free)@) == total(old(free)@) + total(runs@.take(n as int)),
{
    let ghost lease = runs@.take(n as int);
    assert(lease.take(0) =~= Seq::<Run>::empty());
    assert(free_pages(free@) =~= free_pages(old(free)@).union(free_pages(lease.take(0))));
    for i in 0..n
        invariant
            n <= MAX_SEGS,
            lease == runs@.take(n as int),
            run_list(free@, u32::MAX as int),
            free@.len() <= old(free)@.len() + i,
            old(free)@.len() + n < usize::MAX,
            forall|k: int| 0 <= k < n ==> (#[trigger] lease[k]).len > 0 && end(lease[k]) <= u32::MAX,
            all_apart(lease),
            free_pages(lease).disjoint(free_pages(old(free)@)),
            free_pages(free@) == free_pages(old(free)@).union(free_pages(lease.take(i as int))),
            total(free@) == total(old(free)@) + total(lease.take(i as int)),
    {
        let run = runs[i];
        proof {
            assert(run == lease[i as int]);
            assert forall|p: int| #[trigger] in_run(run, p) implies !has_page(free@, p) by {
                assert(free_pages(lease).contains(p));
                if has_page(lease.take(i as int), p) {
                    let k = choose|k: int| 0 <= k < i && in_run(#[trigger] lease.take(i as int)[k], p);
                    assert(apart(lease[k], lease[i as int]));
                }
                assert(!free_pages(free@).contains(p));
            }
            lemma_disjoint_apart(free@, run);
        }
        super::insert_run(free, run);
        proof {
            let part = lease.take(i as int);
            let more = lease.take(i + 1);
            assert(more.drop_last() =~= part);
            assert forall|p: int| has_page(more, p) <==> has_page(part, p) || in_run(run, p) by {
                if has_page(more, p) {
                    let k = choose|k: int| 0 <= k < more.len() && in_run(#[trigger] more[k], p);
                    if k < i {
                        assert(in_run(part[k], p));
                    }
                }
                if has_page(part, p) {
                    let k = choose|k: int| 0 <= k < part.len() && in_run(#[trigger] part[k], p);
                    assert(in_run(more[k], p));
                }
                if in_run(run, p) {
                    assert(in_run(more[i as int], p));
                }
            }
            assert(free_pages(free@) =~= free_pages(old(free)@).union(free_pages(more)));
        }
    }
    assert(lease.take(n as int) =~= lease);
}

fn a_lease_given_back_restores_the_free_pages(free: Vec<Run>, pages: u32)
    requires
        can_take(free, pages),
        free@.len() + MAX_SEGS < usize::MAX,
{
    let mut free = free;
    let ghost old = free@;
    if let Some((runs, n)) = super::take_scattered(&mut free, pages) {
        proof {
            lemma_lease_fits(old, runs@.take(n as int));
            assert(free_pages(runs@.take(n as int)).disjoint(free_pages(free@)));
            assert(n < 2 || free@.len() < old.len());
        }
        give_back(&mut free, &runs, n);
        proof {
            assert(free_pages(free@) =~= free_pages(old));
            assert(total(free@) == total(old));
        }
    }
}

/// The same for a lease in one piece.
fn give_one_back(free: &mut Vec<Run>, start: u32, pages: u32)
    requires
        run_list(old(free)@, u32::MAX as int),
        old(free)@.len() < usize::MAX,
        pages > 0,
        start + pages <= u32::MAX,
        free_pages(one(start, pages)).disjoint(free_pages(old(free)@)),
    ensures
        run_list(final(free)@, u32::MAX as int),
        free_pages(final(free)@) == free_pages(old(free)@).union(free_pages(one(start, pages))),
        total(final(free)@) == total(old(free)@) + pages,
{
    proof {
        lemma_one(start, pages);
        lemma_one_apart(free@, start, pages);
        assert(free_pages(one(start, pages)) =~= pages_of(Run { start, len: pages }));
    }
    super::insert_run(free, Run { start, len: pages });
}

fn a_run_given_back_restores_the_free_pages(free: Vec<Run>, pages: u32)
    requires
        can_take(free, pages),
        free@.len() < usize::MAX,
{
    let mut free = free;
    let ghost old = free@;
    if let Some(start) = super::take_run(&mut free, pages) {
        proof {
            lemma_lease_fits(old, one(start, pages));
            assert(one(start, pages)[0].len == pages);
        }
        give_one_back(&mut free, start, pages);
        proof {
            assert(free_pages(free@) =~= free_pages(old));
            assert(total(free@) == total(old));
        }
    }
}

#[cfg(pdd_refute)]
fn refute_a_run_given_back_restores_the_free_pages(free: Vec<Run>, pages: u32)
    requires
        can_take(free, pages),
        free@.len() < usize::MAX,
{
    let mut free = free;
    let ghost old = free@;
    if let Some(start) = super::take_run(&mut free, pages) {
        proof {
            lemma_lease_fits(old, one(start, pages));
            assert(one(start, pages)[0].len == pages);
        }
        give_one_back(&mut free, start, pages);
        assert(total(free@) + pages == total(old));
    }
}

#[cfg(pdd_refute)]
fn refute_a_lease_given_back_restores_the_free_pages(free: Vec<Run>, pages: u32)
    requires
        can_take(free, pages),
        free@.len() + MAX_SEGS < usize::MAX,
{
    let mut free = free;
    let ghost old = free@;
    if let Some((runs, n)) = super::take_scattered(&mut free, pages) {
        proof {
            lemma_lease_fits(old, runs@.take(n as int));
            assert(free_pages(runs@.take(n as int)).disjoint(free_pages(free@)));
            assert(n < 2 || free@.len() < old.len());
        }
        give_back(&mut free, &runs, n);
        proof {
            assert(total(free@) + pages == total(old));
        }
    }
}

/// A run that shares no page with a list is apart from each of its runs.
proof fn lemma_disjoint_apart(runs: Seq<Run>, run: Run)
    requires
        run.len > 0,
        forall|i: int| 0 <= i < runs.len() ==> (#[trigger] runs[i]).len > 0,
        forall|p: int| #[trigger] in_run(run, p) ==> !has_page(runs, p),
    ensures
        forall|i: int| 0 <= i < runs.len() ==> apart(#[trigger] runs[i], run),
{
    assert forall|i: int| 0 <= i < runs.len() implies apart(#[trigger] runs[i], run) by {
        if !apart(runs[i], run) {
            let p = if runs[i].start >= run.start { runs[i].start as int } else { run.start as int };
            assert(in_run(runs[i], p) && in_run(run, p));
        }
    }
}

/// The same for a lease in one piece.
proof fn lemma_one_apart(runs: Seq<Run>, start: u32, pages: u32)
    requires
        pages > 0,
        forall|i: int| 0 <= i < runs.len() ==> (#[trigger] runs[i]).len > 0,
        free_pages(one(start, pages)).disjoint(free_pages(runs)),
    ensures
        forall|i: int| 0 <= i < runs.len() ==> apart(#[trigger] runs[i], Run { start, len: pages }),
{
    let run = Run { start, len: pages };
    lemma_one(start, pages);
    assert forall|p: int| #[trigger] in_run(run, p) implies !has_page(runs, p) by {
        assert(free_pages(one(start, pages)).contains(p));
        assert(!free_pages(runs).contains(p));
    }
    lemma_disjoint_apart(runs, run);
}

/// A run of a lease that came out of a list ends where the list may end.
proof fn lemma_lease_fits(old: Seq<Run>, lease: Seq<Run>)
    requires
        run_list(old, u32::MAX as int),
        forall|k: int| 0 <= k < lease.len() ==> (#[trigger] lease[k]).len > 0,
        free_pages(lease).subset_of(free_pages(old)),
    ensures
        forall|k: int| 0 <= k < lease.len() ==> end(#[trigger] lease[k]) <= u32::MAX,
{
    assert forall|k: int| 0 <= k < lease.len() implies end(#[trigger] lease[k]) <= u32::MAX by {
        let p = end(lease[k]) - 1;
        assert(in_run(lease[k], p));
        assert(free_pages(lease).contains(p));
        assert(free_pages(old).contains(p));
    }
}

// A second lease shares no page with the first, and none with a region
// taken before both, like the send arena.
#[allow(unused_variables, reason = "only the proof reads the leases")]
fn leases_and_the_send_arena_share_no_page(free: Vec<Run>, arena: u32, a: u32, b: u32)
    requires
        can_take(free, arena),
        a > 0,
        b > 0,
{
    let mut free = free;
    let Some(at) = super::take_run(&mut free, arena) else { return };
    let ghost kept = free_pages(one(at, arena));
    let Some(start) = super::take_run(&mut free, a) else { return };
    let ghost first = free_pages(one(start, a));
    if let Some((runs, n)) = super::take_scattered(&mut free, b) {
        let ghost second = free_pages(runs@.take(n as int));
        assert(first.disjoint(kept) && second.disjoint(kept) && second.disjoint(first));
    }
}

#[cfg(pdd_refute)]
#[allow(unused_variables, reason = "only the proof reads the leases")]
fn refute_leases_and_the_send_arena_share_no_page(free: Vec<Run>, arena: u32, a: u32, b: u32)
    requires
        can_take(free, arena),
        a > 0,
        b > 0,
{
    let mut free = free;
    let Some(at) = super::take_run(&mut free, arena) else { return };
    let ghost kept = free_pages(one(at, arena));
    let Some(start) = super::take_run(&mut free, a) else { return };
    if let Some((runs, n)) = super::take_scattered(&mut free, b) {
        assert(!free_pages(runs@.take(n as int)).disjoint(kept));
    }
}

// The region stays out of reach after a lease came back.
#[allow(unused_variables, reason = "only the proof reads the leases")]
fn the_send_arena_stays_reserved_after_a_release(free: Vec<Run>, arena: u32, a: u32, b: u32)
    requires
        can_take(free, arena),
        a > 0,
        b > 0,
        free@.len() < usize::MAX,
{
    let mut free = free;
    let Some(at) = super::take_run(&mut free, arena) else { return };
    let ghost kept = free_pages(one(at, arena));
    let ghost before = free@;
    let Some(start) = super::take_run(&mut free, a) else { return };
    proof {
        lemma_lease_fits(before, one(start, a));
        assert(one(start, a)[0].len == a);
    }
    give_one_back(&mut free, start, a);
    assert(free_pages(free@) =~= free_pages(before));
    if let Some((runs, n)) = super::take_scattered(&mut free, b) {
        assert(free_pages(runs@.take(n as int)).disjoint(kept));
    }
}

#[cfg(pdd_refute)]
#[allow(unused_variables, reason = "only the proof reads the leases")]
fn refute_the_send_arena_stays_reserved_after_a_release(free: Vec<Run>, arena: u32, a: u32)
    requires
        can_take(free, arena),
        a > 0,
        free@.len() < usize::MAX,
{
    let mut free = free;
    let Some(at) = super::take_run(&mut free, arena) else { return };
    let ghost before = free@;
    let Some(start) = super::take_run(&mut free, a) else { return };
    proof {
        lemma_lease_fits(before, one(start, a));
        assert(one(start, a)[0].len == a);
    }
    give_one_back(&mut free, start, a);
    assert(has_page(free@, at as int));
}

fn the_total_goes_down_by_the_lease(free: Vec<Run>, pages: u32)
    requires
        can_take(free, pages),
{
    let mut free = free;
    let ghost old = free@;
    if super::take_run(&mut free, pages).is_some() {
        assert(total(free@) == total(old) - pages);
    } else {
        assert(total(free@) == total(old));
    }
}

#[cfg(pdd_refute)]
fn refute_the_total_goes_down_by_the_lease(free: Vec<Run>, pages: u32)
    requires
        can_take(free, pages),
{
    let mut free = free;
    let ghost old = free@;
    if super::take_run(&mut free, pages).is_some() {
        assert(total(free@) == total(old));
    }
}

} // verus!
