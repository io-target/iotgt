//! What Verus proves about [`split_even`](super::split_even). Only the
//! feature `verify` compiles this file; `scripts/verus.sh` runs the proofs.
#![allow(dead_code, reason = "only Verus reads the proof tests")]

use vstd::pervasive::runtime_assert;
use vstd::prelude::*;

verus! {

// TRUSTED: std documents that `false` converts to 0 and `true` to 1.
#[verus::trusted]
pub assume_specification[ <usize as From<bool>>::from ](b: bool) -> (n: usize)
    ensures
        n == if b { 1usize } else { 0 },
;

/// The sum of `s` from index `i` on.
pub open spec fn sum_from(s: Seq<usize>, i: int) -> nat
    decreases s.len() - i,
{
    if 0 <= i < s.len() {
        s[i] as nat + sum_from(s, i + 1)
    } else {
        0
    }
}

/// The sum of `s`.
pub open spec fn sum(s: Seq<usize>) -> nat {
    sum_from(s, 0)
}

/// `n` leaves room for one more. More than `split_even` needs: a remainder
/// means at least two parts, so `n / k + 1` always fits.
pub open spec fn below_max(n: usize) -> bool {
    n < usize::MAX
}

/// What part `i` of `n` split into `k` holds.
pub open spec fn part(n: usize, k: usize, i: int) -> int {
    n / k + if i < n % k { 1int } else { 0 }
}

/// Part `i` can be computed.
pub open spec fn has_part(n: usize, k: usize, i: usize) -> bool {
    below_max(n) && i < k
}

/// `size` is what part `i` holds.
pub open spec fn is_part(size: usize, n: usize, k: usize, i: usize) -> bool {
    size == part(n, k, i as int)
}

/// All `k` parts are there.
pub open spec fn all_parts(parts: Vec<usize>, n: usize, k: usize) -> bool {
    &&& parts.len() == k
    &&& forall|j: int| 0 <= j < k ==> #[trigger] parts@[j] == part(n, k, j)
}

/// `parts` are `k` parts of `n`: they sum to `n`, differ by at most one, and
/// the larger ones come first.
pub open spec fn split_evenly(parts: Vec<usize>, n: usize, k: usize) -> bool {
    &&& parts.len() == k
    &&& k > 0 ==> sum(parts@) == n
    &&& forall|i: int, j: int| 0 <= i <= j < k ==> #[trigger] parts@[j] <= #[trigger] parts@[i] <= parts@[j] + 1
}

proof fn lemma_part_sum(parts: Vec<usize>, n: usize, k: usize, i: int)
    requires
        k > 0,
        all_parts(parts, n, k),
        0 <= i <= k,
    ensures
        sum_from(parts@, i) == (k - i) * (n / k) + if i < n % k { n % k - i } else { 0 },
    decreases k - i,
{
    let q = (n / k) as int;
    if i < k {
        lemma_part_sum(parts, n, k, i + 1);
        assert((k - i) * q == (k - (i + 1)) * q + q) by (nonlinear_arith);
    } else {
        assert((k - i) * q == 0) by (nonlinear_arith) requires i == k;
    }
}

pub proof fn lemma_split_evenly(parts: Vec<usize>, n: usize, k: usize)
    requires
        all_parts(parts, n, k),
    ensures
        split_evenly(parts, n, k),
{
    if k > 0 {
        lemma_part_sum(parts, n, k, 0);
        assert(k * (n / k) + n % k == n) by (nonlinear_arith)
            requires k > 0;
    }
}

// The proof tests. Verus derives each answer from the contract alone. Each
// has a twin `refute_*` with the wrong answer, which Verus must reject.

fn ten_in_four() {
    let parts = super::split_even(10, 4);
    proof {
        reveal_with_fuel(sum_from, 5);
    }
    runtime_assert(parts.len() == 4);
    runtime_assert(parts[0] == 3 && parts[1] == 3 && parts[2] == 2 && parts[3] == 2);
}

#[cfg(pdd_refute)]
fn refute_ten_in_four() {
    let parts = super::split_even(10, 4);
    proof {
        reveal_with_fuel(sum_from, 5);
    }
    runtime_assert(parts[2] == 3);
}

fn fewer_than_parts() {
    let parts = super::split_even(2, 4);
    proof {
        reveal_with_fuel(sum_from, 5);
    }
    runtime_assert(parts[0] == 1 && parts[1] == 1 && parts[2] == 0 && parts[3] == 0);
}

#[cfg(pdd_refute)]
fn refute_fewer_than_parts() {
    let parts = super::split_even(2, 4);
    proof {
        reveal_with_fuel(sum_from, 5);
    }
    runtime_assert(parts[3] == 1);
}

fn no_parts() {
    let parts = super::split_even(7, 0);
    runtime_assert(parts.is_empty());
}

#[cfg(pdd_refute)]
fn refute_no_parts() {
    let parts = super::split_even(7, 0);
    runtime_assert(!parts.is_empty());
}

} // verus!
