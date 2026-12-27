//! What Verus proves about [`split_even`](super::split_even) and
//! [`apportion`](super::apportion). Only the feature `verify` compiles this
//! file; `scripts/verus.sh` runs the proofs.
#![allow(dead_code, reason = "only Verus reads the proof tests")]

use std::cmp::Reverse;
use vstd::pervasive::runtime_assert;
use vstd::prelude::*;

verus! {

// TRUSTED: a type of std that Verus has no specification for: a tuple struct
// with one public field, as its documentation shows.
#[verus::trusted]
#[verifier::external_type_specification]
#[verifier::reject_recursive_types(T)]
pub struct ExReverse<T>(Reverse<T>);

// TRUSTED: std documents `Reverse` as the order of its content turned around,
// and `usize` has a total order. `sort_by_key` asks for one; which way it goes
// is not stated here.
#[verus::trusted]
pub axiom fn reverse_obeys_cmp()
    ensures
        vstd::laws_cmp::obeys_cmp::<Reverse<usize>>(),
;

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

/// What part `i` of `n` split into `k` holds.
pub open spec fn part(n: usize, k: usize, i: int) -> int {
    n / k + if i < n % k { 1int } else { 0 }
}

/// Part `i` can be computed.
pub open spec fn has_part(n: usize, k: usize, i: usize) -> bool {
    i < k && part(n, k, i as int) <= usize::MAX
}

/// Every part can be computed: one that is a remainder larger than `n / k`
/// means at least two parts, so it is at most `n`.
pub proof fn lemma_parts_fit(n: usize, k: usize)
    ensures
        forall|i: usize| i < k ==> #[trigger] has_part(n, k, i),
{
    assert forall|i: usize| i < k implies #[trigger] has_part(n, k, i) by {
        assert(n / k + 1 <= n || n % k == 0) by (nonlinear_arith)
            requires k > 0;
    }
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
    &&& all_parts(parts, n, k)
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

/// `seats` can go to nodes of these `weights`: a seat for each node, a
/// positive total weight, and the spare seats times the total weight fit in
/// a `usize`.
pub open spec fn can_apportion(seats: usize, weights: &[usize]) -> bool {
    &&& weights@.len() <= seats
    &&& 0 < sum(weights@) <= usize::MAX
    &&& (seats - weights@.len()) * sum(weights@) <= usize::MAX
}

/// `out` gives each node at least one seat, and `seats` in all.
pub open spec fn apportioned(out: Vec<usize>, seats: usize, weights: &[usize]) -> bool {
    &&& out@.len() == weights@.len()
    &&& sum(out@) == seats
    &&& forall|j: int| 0 <= j < out@.len() ==> #[trigger] out@[j] >= 1
}

/// `total` is the sum of the first `i` of `s`.
pub open spec fn summed(s: &[usize], i: int, total: usize) -> bool {
    total + sum_from(s@, i) == sum(s@)
}

/// `assigned` is the sum of the first `i` floor shares, which are at most `seats`.
pub open spec fn floors_summed(out: Vec<usize>, seats: usize, i: int, assigned: usize) -> bool {
    &&& sum(out@) <= seats
    &&& assigned + sum_from(out@, i) == sum(out@)
}

/// The floor share of a node of weight `w`: one seat, and its part of the spare ones.
pub open spec fn floor_share(seats: usize, weights: &[usize], w: usize) -> int {
    1 + (seats - weights@.len()) * w / (sum(weights@) as int)
}

/// The floor shares can be computed in `usize`.
pub open spec fn floors_fit(seats: usize, weights: &[usize]) -> bool {
    &&& can_apportion(seats, weights)
    &&& forall|j: int| 0 <= j < weights@.len() ==> {
        &&& (seats - weights@.len()) * #[trigger] weights@[j] <= usize::MAX
        &&& floor_share(seats, weights, weights@[j]) <= usize::MAX
    }
}

/// Some node has the weight `w`.
pub open spec fn is_weight(w: usize, weights: &[usize]) -> bool {
    weights@.contains(w)
}

/// `share` is the floor share of a node of weight `w`.
pub open spec fn is_floor(share: usize, seats: usize, weights: &[usize], w: usize) -> bool {
    share == floor_share(seats, weights, w)
}

/// `out` holds the floor share of each node.
pub open spec fn floors(out: Vec<usize>, seats: usize, weights: &[usize]) -> bool {
    &&& floors_fit(seats, weights)
    &&& out@.len() == weights@.len()
    &&& forall|j: int| 0 <= j < out@.len() ==> #[trigger] out@[j] == floor_share(seats, weights, weights@[j])
}

/// The first `i` nodes of `order` have got one seat more.
pub open spec fn topped_up(out: Vec<usize>, order: Vec<usize>, weights: &[usize], assigned: usize, i: int) -> bool {
    &&& out@.len() == weights@.len()
    &&& indices(order, weights)
    &&& forall|j: int| 0 <= j < out@.len() ==> #[trigger] out@[j] >= 1
    &&& sum(out@) == assigned + i
}

proof fn lemma_at_most_sum(s: Seq<usize>, i: int, j: int)
    requires
        0 <= i <= j < s.len(),
    ensures
        s[j] <= sum_from(s, i),
    decreases j - i,
{
    if i < j {
        lemma_at_most_sum(s, i + 1, j);
    }
}

pub proof fn lemma_floors_fit(seats: usize, weights: &[usize])
    requires
        can_apportion(seats, weights),
    ensures
        floors_fit(seats, weights),
{
    let spare = seats - weights@.len();
    let total = sum(weights@) as int;
    assert forall|j: int| 0 <= j < weights@.len() implies {
        &&& spare * #[trigger] weights@[j] <= usize::MAX
        &&& floor_share(seats, weights, weights@[j]) <= usize::MAX
    } by {
        let w = weights@[j] as int;
        lemma_at_most_sum(weights@, 0, j);
        assert(spare * w <= spare * total) by (nonlinear_arith)
            requires 0 <= spare, 0 <= w <= total;
        assert(spare * w / total <= spare) by (nonlinear_arith)
            requires 0 <= spare * w <= spare * total, 0 < total;
    }
}

proof fn lemma_floor_sum_from(out: Vec<usize>, seats: usize, weights: &[usize], i: int)
    requires
        floors(out, seats, weights),
        0 <= i <= weights@.len(),
    ensures
        ({
            let spare = seats - weights@.len();
            let total = sum(weights@) as int;
            let over = sum_from(out@, i) - (weights@.len() - i);
            &&& total * over <= spare * sum_from(weights@, i)
            &&& spare * sum_from(weights@, i) <= total * over + (weights@.len() - i) * (total - 1)
        }),
    decreases weights@.len() - i,
{
    let spare = seats - weights@.len();
    let total = sum(weights@) as int;
    let left = weights@.len() - i;
    if i < weights@.len() {
        lemma_floor_sum_from(out, seats, weights, i + 1);
        let w = weights@[i] as int;
        let x = spare * w;
        let f = x / total;
        let rest_w = sum_from(weights@, i + 1) as int;
        let rest_over = sum_from(out@, i + 1) - (left - 1);
        assert(total * f <= x && x <= total * f + (total - 1)) by (nonlinear_arith)
            requires f == x / total, 0 < total, 0 <= x;
        assert(spare * (w + rest_w) == x + spare * rest_w) by (nonlinear_arith)
            requires x == spare * w;
        assert(total * (f + rest_over) == total * f + total * rest_over) by (nonlinear_arith);
        assert(left * (total - 1) == (left - 1) * (total - 1) + (total - 1)) by (nonlinear_arith);
    } else {
        assert(spare * 0 == 0 && total * 0 == 0 && 0 * (total - 1) == 0);
    }
}

pub proof fn lemma_floors_sum(out: Vec<usize>, seats: usize, weights: &[usize])
    requires
        floors(out, seats, weights),
    ensures
        sum(out@) <= seats <= sum(out@) + weights@.len(),
{
    let spare = seats - weights@.len();
    let total = sum(weights@) as int;
    let len = weights@.len() as int;
    let over = sum(out@) - len;
    lemma_floor_sum_from(out, seats, weights, 0);
    assert(over <= spare) by (nonlinear_arith)
        requires total * over <= spare * total, 0 < total;
    assert(spare - over <= len) by (nonlinear_arith)
        requires spare * total <= total * over + len * (total - 1), 0 < total, 0 <= len;
}

proof fn lemma_one_more_from(s: Seq<usize>, i: int, from: int)
    requires
        0 <= from <= i < s.len(),
        s[i] < usize::MAX,
    ensures
        sum_from(s.update(i, (s[i] + 1) as usize), from) == sum_from(s, from) + 1,
    decreases i - from,
{
    let t = s.update(i, (s[i] + 1) as usize);
    if from < i {
        lemma_one_more_from(s, i, from + 1);
    } else {
        lemma_same_from(s, t, i + 1);
    }
}

proof fn lemma_same_from(s: Seq<usize>, t: Seq<usize>, from: int)
    requires
        s.len() == t.len(),
        forall|j: int| from <= j < s.len() ==> s[j] == t[j],
    ensures
        sum_from(s, from) == sum_from(t, from),
    decreases s.len() - from,
{
    if from < s.len() {
        lemma_same_from(s, t, from + 1);
    }
}

pub proof fn lemma_one_more(out: Vec<usize>, i: usize)
    requires
        i < out@.len(),
        sum(out@) < usize::MAX,
    ensures
        out@[i as int] < usize::MAX,
        sum(out@.update(i as int, (out@[i as int] + 1) as usize)) == sum(out@) + 1,
{
    lemma_at_most_sum(out@, 0, i as int);
    lemma_one_more_from(out@, i as int, 0);
}

/// `order` has one entry per node, and each is a node index.
pub open spec fn indices(order: Vec<usize>, weights: &[usize]) -> bool {
    &&& order@.len() == weights@.len()
    &&& forall|j: int| 0 <= j < order@.len() ==> #[trigger] order@[j] < weights@.len()
}

/// `i` is the index of a node.
pub open spec fn is_index(i: usize, weights: &[usize]) -> bool {
    i < weights@.len()
}

/// `key` sorts node `i` by its remainder, the largest first, then by index.
pub open spec fn is_key(key: (Reverse<usize>, usize), i: usize, weights: &[usize], spare: usize, total: usize) -> bool {
    key == (Reverse(((spare * weights@[i as int]) % (total as int)) as usize), i)
}

/// Every entry that `order` holds, in whatever place, is a node index. A
/// sort keeps this, because it keeps the entries.
pub open spec fn holds_indices(order: Vec<usize>, weights: &[usize]) -> bool {
    &&& order@.len() == weights@.len()
    &&& forall|e: usize| #[trigger] order@.to_multiset().count(e) > 0 ==> e < weights@.len()
}

pub proof fn lemma_can_sort(order: Vec<usize>, weights: &[usize])
    requires
        indices(order, weights),
    ensures
        holds_indices(order, weights),
        vstd::laws_cmp::obeys_cmp::<(Reverse<usize>, usize)>(),
{
    broadcast use vstd::laws_cmp::group_laws_cmp;
    reverse_obeys_cmp();
    order@.to_multiset_ensures();
    assert forall|e: usize| #[trigger] order@.to_multiset().count(e) > 0 implies e < weights@.len() by {
        assert(order@.contains(e));
        let j = choose|j: int| 0 <= j < order@.len() && order@[j] == e;
    }
}

pub proof fn lemma_sorted(order: Vec<usize>, weights: &[usize])
    requires
        holds_indices(order, weights),
    ensures
        indices(order, weights),
{
    order@.to_multiset_ensures();
    assert forall|j: int| 0 <= j < order@.len() implies #[trigger] order@[j] < weights@.len() by {
        assert(order@.to_multiset().count(order@[j]) > 0);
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

fn all_in_one_part() {
    let parts = super::split_even(usize::MAX, 1);
    runtime_assert(parts[0] == usize::MAX);
}

#[cfg(pdd_refute)]
fn refute_all_in_one_part() {
    let parts = super::split_even(usize::MAX, 1);
    runtime_assert(parts[0] == 0);
}

fn a_seat_for_each_node() {
    let weights = [5usize, 1];
    proof {
        reveal_with_fuel(sum_from, 3);
        assert(sum(weights@) == 6);
    }
    let seats = super::apportion(2, &weights);
    runtime_assert(seats.len() == 2);
    runtime_assert(seats[0] == 1 && seats[1] == 1);
}

#[cfg(pdd_refute)]
fn refute_a_seat_for_each_node() {
    let weights = [5usize, 1];
    proof {
        reveal_with_fuel(sum_from, 3);
        assert(sum(weights@) == 6);
    }
    let seats = super::apportion(2, &weights);
    runtime_assert(seats[0] == 2);
}

fn all_seats_given() {
    let weights = [4usize, 2];
    proof {
        reveal_with_fuel(sum_from, 3);
        assert(sum(weights@) == 6);
    }
    let seats = super::apportion(3, &weights);
    runtime_assert(seats[0] + seats[1] == 3);
}

#[cfg(pdd_refute)]
fn refute_all_seats_given() {
    let weights = [4usize, 2];
    proof {
        reveal_with_fuel(sum_from, 3);
        assert(sum(weights@) == 6);
    }
    let seats = super::apportion(3, &weights);
    runtime_assert(seats[0] + seats[1] != 3);
}

} // verus!
