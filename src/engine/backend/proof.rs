//! What Verus proves about [`range_fits`](super::range_fits). Only the
//! feature `verify` compiles this file; `scripts/verus.sh` runs the proofs.
#![allow(dead_code, reason = "only Verus reads the proof tests")]

use vstd::pervasive::runtime_assert;
use vstd::prelude::*;

verus! {

/// The `nlb` blocks from `slba` on end within the device. The sum is a plain
/// number here, so it cannot wrap.
pub open spec fn in_device(slba: u64, nlb: u64, nr_blocks: u64) -> bool {
    slba + nlb <= nr_blocks
}

// The proof tests. Verus derives each answer from the contract alone. Each
// has a twin `refute_*` with the wrong answer, which Verus must reject.

fn in_range() {
    let fits = super::range_fits(8, 8, 100);
    runtime_assert(fits);
}

#[cfg(pdd_refute)]
fn refute_in_range() {
    let fits = super::range_fits(8, 8, 100);
    runtime_assert(!fits);
}

fn ends_at_the_device_size() {
    let fits = super::range_fits(92, 8, 100);
    runtime_assert(fits);
}

#[cfg(pdd_refute)]
fn refute_ends_at_the_device_size() {
    let fits = super::range_fits(92, 8, 100);
    runtime_assert(!fits);
}

fn one_block_past_the_end() {
    let fits = super::range_fits(93, 8, 100);
    runtime_assert(!fits);
}

#[cfg(pdd_refute)]
fn refute_one_block_past_the_end() {
    let fits = super::range_fits(93, 8, 100);
    runtime_assert(fits);
}

fn sum_beyond_u64() {
    let fits = super::range_fits(u64::MAX, 1, u64::MAX);
    runtime_assert(!fits);
}

#[cfg(pdd_refute)]
fn refute_sum_beyond_u64() {
    let fits = super::range_fits(u64::MAX, 1, u64::MAX);
    runtime_assert(fits);
}

} // verus!
