//! What Verus proves about the grouping, from
//! [`spread_cpus`](super::spread_cpus) down. Only the feature `verify` compiles
//! this file; `scripts/verus.sh` runs the proofs.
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

/// The first `i` CPUs of a node are in `present` or in `absent`.
pub open spec fn parted(present: Vec<usize>, absent: Vec<usize>, i: int) -> bool {
    present@.len() + absent@.len() == i
}

/// `fill` and `quota` have a count for each of the groups.
pub open spec fn seated(fill: Vec<usize>, quota: Vec<usize>, groups: Vec<super::CpuSet>, seats: usize) -> bool {
    fill@.len() == quota@.len() == groups@.len() == seats
}

/// No group is filled beyond its quota.
pub open spec fn fits(fill: Vec<usize>, quota: Vec<usize>) -> bool {
    &&& fill@.len() == quota@.len()
    &&& forall|j: int| 0 <= j < fill@.len() ==> #[trigger] fill@[j] <= quota@[j]
}

/// The present pass placed `i` CPUs: the groups before `g` are at their
/// present quota, and none is beyond it, nor beyond its total quota.
pub open spec fn packing(fill: Vec<usize>, quota: Vec<usize>, total: Vec<usize>, groups: Vec<super::CpuSet>, seats: usize, g: usize, i: int, present: Vec<usize>) -> bool {
    &&& seated(fill, quota, groups, seats)
    &&& fits(fill, quota)
    &&& fits(quota, total)
    &&& sum(quota@) == present@.len()
    &&& sum(total@) <= usize::MAX
    &&& sum(fill@) == i
    &&& g < fill@.len()
    &&& forall|j: int| 0 <= j < g ==> #[trigger] fill@[j] == quota@[j]
}

/// A CPU is still to be placed.
pub open spec fn more(i: int, present: Vec<usize>) -> bool {
    i < present@.len()
}

/// How many groups the present pass has not filled yet.
pub open spec fn seats_left(fill: Vec<usize>, g: usize) -> int {
    fill@.len() - g
}

/// The pass over the other CPUs placed `i` of them: no group is beyond its
/// total quota, and the quotas have room for the rest.
pub open spec fn topping(fill: Vec<usize>, total: Vec<usize>, groups: Vec<super::CpuSet>, seats: usize, i: int, present: Vec<usize>, absent: Vec<usize>) -> bool {
    &&& seated(fill, total, groups, seats)
    &&& fits(fill, total)
    &&& sum(fill@) == present@.len() + i
    &&& sum(total@) == present@.len() + absent@.len()
    &&& sum(total@) <= usize::MAX
}

/// `room`, if found, is a group below its quota; if not, none of the first
/// `j` groups is.
pub open spec fn looking(room: Option<usize>, fill: Vec<usize>, total: Vec<usize>, groups: Vec<super::CpuSet>, seats: usize, j: int) -> bool {
    &&& seated(fill, total, groups, seats)
    &&& match room {
        Some(r) => r < fill@.len() && fill@[r as int] < total@[r as int],
        None => forall|i: int| 0 <= i < j ==> #[trigger] fill@[i] >= total@[i],
    }
}

/// `room` is the group found, and there is none only if no group has room.
pub open spec fn looked(room: Option<usize>, fill: Vec<usize>, total: Vec<usize>, groups: Vec<super::CpuSet>, seats: usize) -> bool {
    looking(room, fill, total, groups, seats, seats as int)
}

/// If no group from `g` on has room, they hold at least their quotas.
proof fn lemma_room_from(fill: Seq<usize>, quota: Seq<usize>, g: int)
    requires
        fill.len() == quota.len(),
        0 <= g <= fill.len(),
        forall|j: int| g <= j < fill.len() ==> #[trigger] fill[j] >= quota[j],
    ensures
        sum_from(fill, g) >= sum_from(quota, g),
    decreases fill.len() - g,
{
    if g < fill.len() {
        lemma_room_from(fill, quota, g + 1);
    }
}

proof fn lemma_same_until(fill: Seq<usize>, quota: Seq<usize>, g: int, from: int)
    requires
        fill.len() == quota.len(),
        0 <= from <= g <= fill.len(),
        forall|j: int| 0 <= j < g ==> #[trigger] fill[j] == quota[j],
    ensures
        sum_from(fill, from) - sum_from(fill, g) == sum_from(quota, from) - sum_from(quota, g),
    decreases g - from,
{
    if from < g {
        lemma_same_until(fill, quota, g, from + 1);
    }
}

/// No CPU is placed yet.
pub proof fn lemma_none_placed(fill: Vec<usize>)
    requires
        forall|j: int| 0 <= j < fill@.len() ==> fill@[j] == 0,
    ensures
        sum(fill@) == 0,
{
    lemma_at_most_zero(fill@, 0);
}

proof fn lemma_at_most_zero(s: Seq<usize>, i: int)
    requires
        0 <= i <= s.len(),
        forall|j: int| 0 <= j < s.len() ==> s[j] == 0,
    ensures
        sum_from(s, i) == 0,
    decreases s.len() - i,
{
    if i < s.len() {
        lemma_at_most_zero(s, i + 1);
    }
}

/// The groups before `g` are full and a CPU is still to be placed, so `g` is
/// a group.
pub proof fn lemma_room(fill: Vec<usize>, quota: Vec<usize>, g: usize)
    requires
        fits(fill, quota),
        g <= fill@.len(),
        forall|j: int| 0 <= j < g ==> #[trigger] fill@[j] == quota@[j],
        sum(fill@) < sum(quota@),
    ensures
        g < fill@.len(),
{
    lemma_same_until(fill@, quota@, g as int, 0);
}

/// Fewer are placed than the quotas hold, so some group has room.
pub proof fn lemma_some_room(fill: Vec<usize>, quota: Vec<usize>)
    requires
        fits(fill, quota),
        sum(fill@) < sum(quota@),
    ensures
        exists|j: int| 0 <= j < fill@.len() && #[trigger] fill@[j] < quota@[j],
{
    if forall|j: int| 0 <= j < fill@.len() ==> #[trigger] fill@[j] >= quota@[j] {
        lemma_room_from(fill@, quota@, 0);
    }
}

/// The quotas of the present CPUs are within those of all CPUs of the node.
pub proof fn lemma_quotas(present: Vec<usize>, order: Vec<usize>)
    requires
        present@.len() <= order@.len(),
    ensures
        forall|quota: Vec<usize>, total: Vec<usize>|
            quota@.len() > 0 && split_evenly(quota, present.len(), quota.len()) && split_evenly(total, order.len(), quota.len())
                ==> #[trigger] fits(quota, total),
{
    let (a, b) = (present@.len() as int, order@.len() as int);
    assert forall|quota: Vec<usize>, total: Vec<usize>|
        quota@.len() > 0 && split_evenly(quota, present.len(), quota.len()) && split_evenly(total, order.len(), quota.len())
        implies #[trigger] fits(quota, total) by {
        let k = quota@.len() as int;
        assert(a / k < b / k || (a / k == b / k && a % k <= b % k)) by (nonlinear_arith)
            requires 0 <= a <= b, k > 0;
    }
}

/// `ngroups` groups can be made of `topo`: the group count times the node
/// count times the room of the possible mask, which is a multiple of 64, fits
/// in a `usize`. So the weights can be summed and apportioned.
pub open spec fn can_spread(ngroups: usize, topo: &super::CpuTopology) -> bool {
    ngroups * topo.node_to_cpus@.len() * topo.possible.span() <= usize::MAX
}

/// `nodes` holds those of the first `i` nodes that have a possible CPU,
/// each clipped to the possible mask.
pub open spec fn clipped(nodes: Vec<super::CpuSet>, topo: &super::CpuTopology, i: int) -> bool {
    &&& nodes@.len() <= i <= topo.node_to_cpus@.len()
    &&& forall|k: int| 0 <= k < nodes@.len() ==> (#[trigger] nodes@[k]).within(topo.possible) && !nodes@[k].none()
}

/// `weights` holds a weight for each of the first `i` nodes, none above
/// the room of the possible mask.
pub open spec fn weighed(weights: Vec<usize>, nodes: Vec<super::CpuSet>, topo: &super::CpuTopology, i: int) -> bool {
    &&& clipped(nodes, topo, topo.node_to_cpus@.len() as int)
    &&& topo.possible.bounded()
    &&& weights@.len() == i
    &&& forall|k: int| 0 <= k < i ==> #[trigger] weights@[k] <= topo.possible.span()
}

/// A node has a weight.
pub open spec fn some_weight(weights: Vec<usize>) -> bool {
    exists|k: int| 0 <= k < weights@.len() && weights@[k] > 0
}

/// No weight is zero.
pub open spec fn positive(weights: Vec<usize>) -> bool {
    forall|k: int| 0 <= k < weights@.len() ==> #[trigger] weights@[k] > 0
}

/// Each node can be packed, and has its seats.
pub open spec fn seating(nodes: Vec<super::CpuSet>, seats: Vec<usize>, topo: &super::CpuTopology) -> bool {
    &&& nodes@.len() == seats@.len()
    &&& forall|k: int| 0 <= k < nodes@.len() ==> (#[trigger] nodes@[k]).bounded()
}

/// The first `i` nodes are packed into the seats they got.
pub open spec fn seated_so_far(groups: Vec<super::CpuSet>, seats: Vec<usize>, ngroups: usize, i: int) -> bool {
    groups@.len() + sum_from(seats@, i) == ngroups == sum(seats@)
}

/// Whole nodes can be packed into `ngroups` groups: there is a group, a
/// weight for each node, and the node count times any weight fits in a
/// `usize`, so no load overflows.
pub open spec fn can_pack(ngroups: usize, nodes: &[super::CpuSet], weights: &[usize]) -> bool {
    &&& ngroups > 0
    &&& nodes@.len() == weights@.len()
    &&& forall|k: int| 0 <= k < weights@.len() ==> weights@.len() * #[trigger] weights@[k] <= usize::MAX
}

/// `key` sorts node `i` by its weight, the heaviest first, then by index.
pub open spec fn is_weight_key(key: (Reverse<usize>, usize), i: usize, weights: &[usize]) -> bool {
    key == (Reverse(weights@[i as int]), i)
}

/// `g` is a group.
pub open spec fn is_group(g: usize, loads: Vec<usize>, ngroups: usize) -> bool {
    g < ngroups == loads@.len()
}

/// What a load can be at most after `i` nodes: `i` times the largest weight
/// that fits with the node count.
pub open spec fn load_cap(weights: &[usize], i: int) -> int {
    i * (usize::MAX as int / weights@.len() as int)
}

/// The first `i` nodes of `order` are packed: no load is above `i` times the
/// largest weight that fits with the node count.
pub open spec fn loading(loads: Vec<usize>, groups: Vec<super::CpuSet>, ngroups: usize, nodes: &[super::CpuSet], weights: &[usize], order: Vec<usize>, i: int) -> bool {
    &&& can_pack(ngroups, nodes, weights)
    &&& indices(order, weights)
    &&& loads@.len() == groups@.len() == ngroups
    &&& 0 <= i <= order@.len()
    &&& forall|g: int| 0 <= g < loads@.len() ==> #[trigger] loads@[g] <= load_cap(weights, i)
}

/// A load has room for the weight of node `i`.
pub proof fn lemma_load(weights: &[usize], i: usize)
    requires
        i < weights@.len(),
        weights@.len() * weights@[i as int] <= usize::MAX,
    ensures
        forall|k: int| 0 <= k < weights@.len() ==> #[trigger] load_cap(weights, k) + weights@[i as int] <= load_cap(weights, k + 1) <= usize::MAX,
{
    let (n, w, max) = (weights@.len() as int, weights@[i as int] as int, usize::MAX as int);
    assert(w <= max / n) by (nonlinear_arith)
        requires n > 0, n * w <= max;
    assert forall|k: int| 0 <= k < n implies #[trigger] load_cap(weights, k) + w <= load_cap(weights, k + 1) <= max by {
        assert((k + 1) * (max / n) <= n * (max / n) <= max) by (nonlinear_arith)
            requires 0 <= k < n, max >= 0;
        assert((k + 1) * (max / n) == k * (max / n) + max / n) by (nonlinear_arith);
    }
}

proof fn lemma_sum_at_most(s: Seq<usize>, cap: nat, i: int)
    requires
        0 <= i <= s.len(),
        forall|k: int| 0 <= k < s.len() ==> #[trigger] s[k] <= cap,
    ensures
        sum_from(s, i) <= (s.len() - i) * cap,
    decreases s.len() - i,
{
    if i < s.len() {
        lemma_sum_at_most(s, cap, i + 1);
        assert((s.len() - i) * cap == (s.len() - (i + 1)) * cap + cap) by (nonlinear_arith);
    } else {
        assert((s.len() - i) * cap == 0) by (nonlinear_arith)
            requires i == s.len();
    }
}

/// There is a node, so the room of the possible mask fits in a `usize`:
/// each node is bounded.
pub proof fn lemma_bounded(ngroups: usize, topo: &super::CpuTopology, nodes: Vec<super::CpuSet>)
    requires
        can_spread(ngroups, topo),
        ngroups > 0,
        nodes@.len() > 0,
        clipped(nodes, topo, topo.node_to_cpus@.len() as int),
    ensures
        forall|w: Vec<usize>| w@.len() == 0 ==> #[trigger] weighed(w, nodes, topo, 0),
{
    let (g, n, cap) = (ngroups as int, topo.node_to_cpus@.len() as int, topo.possible.span() as int);
    assert(cap <= g * n * cap) by (nonlinear_arith)
        requires g >= 1, n >= 1, cap >= 0;
}

/// The weights can be apportioned, or packed as whole nodes.
pub proof fn lemma_weights(ngroups: usize, topo: &super::CpuTopology, nodes: Vec<super::CpuSet>, weights: Vec<usize>)
    requires
        can_spread(ngroups, topo),
        ngroups > 0,
        nodes@.len() > 0,
        weighed(weights, nodes, topo, nodes@.len() as int),
        some_weight(weights) || positive(weights),
    ensures
        seating(nodes, weights, topo),
        forall|n: &[super::CpuSet], w: &[usize]| n@ == nodes@ && w@ == weights@ ==> #[trigger] can_pack(ngroups, n, w),
        forall|w: &[usize]| w@ == weights@ && nodes@.len() <= ngroups ==> #[trigger] can_apportion(ngroups, w),
{
    let (g, n, len, cap) = (ngroups as int, topo.node_to_cpus@.len() as int, nodes@.len() as int, topo.possible.span() as int);
    let k = choose|k: int| 0 <= k < weights@.len() && weights@[k] > 0;
    assert(weights@[0] > 0 || some_weight(weights));
    lemma_at_most_sum(weights@, 0, k);
    lemma_sum_at_most(weights@, cap as nat, 0);
    let total = sum(weights@) as int;
    assert(len * cap <= g * n * cap && (g - len) * total <= g * n * cap) by (nonlinear_arith)
        requires g >= 1, 1 <= len <= n, 0 <= total <= len * cap, cap >= 0;
    assert forall|k: int| 0 <= k < weights@.len() implies weights@.len() * #[trigger] weights@[k] <= usize::MAX by {
        assert(len * weights@[k] <= len * cap) by (nonlinear_arith)
            requires weights@[k] <= cap, len >= 0;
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
