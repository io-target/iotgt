//! What Verus proves about [`next_piece`](super::next_piece), the segment
//! walk behind `SlotData::write_at` and `SlotData::for_each_seg`. Only the
//! feature `verify` compiles this file; `scripts/verus.sh` runs the proofs.
#![allow(dead_code, reason = "only Verus reads the proof tests")]

use super::{Left, Seg, next_piece};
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

} // verus!
