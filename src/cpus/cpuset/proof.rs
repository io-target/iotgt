//! What Verus proves about [`CpuSet`](super::CpuSet): what `set`, `clear` and
//! `test` do, that the word operations cannot panic or overflow, and that they
//! keep a set short enough to count and to walk; and what it takes on trust for
//! that. Only the feature `verify` compiles this file; `scripts/verus.sh` runs
//! the proofs.
#![allow(dead_code, reason = "only Verus reads the proof tests")]

use super::CpuSet;
use crate::cpus::{CpuTopology, spread_cpus};
use vstd::pervasive::runtime_assert;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::std_specs::iter::IteratorSpec;

verus! {

// TRUSTED: vstd has no contract for this std function. `Some(x)` calls `f(x)`,
// so the caller must show that `f` may be called with it, and answers what `f`
// answers; `None` calls nothing and answers `false`. That is what std
// documents. The unit tests of `cpuset` and `spread` run the real one.
#[verus::trusted]
pub assume_specification<T, F: FnOnce(T) -> bool>[ Option::<T>::is_some_and ](o: Option<T>, f: F) -> (yes: bool)
    requires
        o is Some ==> f.requires((o->0,)),
    ensures
        match o {
            Some(x) => f.ensures((x,), yes),
            None => !yes,
        },
;

// TRUSTED: `write!` ends in this std function, and vstd has no contract for
// it. It is assumed not to panic, whatever `args` holds, so check by hand each
// `Display` and `Debug` that a proven function prints with. Now those are
// `usize`, `str` and the `Display` of `CpuSet`, which is proven. The writer
// behind the `Formatter`, which the caller picks, is trusted not to panic,
// too. Nothing is said about the result.
#[verus::trusted]
pub assume_specification<'a>[ std::fmt::Formatter::<'a>::write_fmt ](f: &mut std::fmt::Formatter<'a>, args: std::fmt::Arguments<'_>) -> std::fmt::Result
;

/// Whether the bit of `cpu` is set in its word `w`.
pub open spec fn bit(w: u64, cpu: usize) -> bool {
    w & (1u64 << (cpu % 64)) != 0
}

/// Whether `cpu` is in the set. Closed, because the words are private and the
/// contracts of public functions name it: outside this file, only
/// [`lemma_words`] says what it means.
pub closed spec fn has(set: CpuSet, cpu: usize) -> bool {
    cpu / 64 < set.words@.len() && bit(set.words@[(cpu / 64) as int], cpu)
}

/// What `set` promises: `cpu` is in the set, every other CPU as before.
pub open spec fn added(old: CpuSet, cpu: usize, new: CpuSet) -> bool {
    forall|c: usize| #[trigger] has(new, c) == (c == cpu || has(old, c))
}

/// What `clear` promises: `cpu` is not in the set, every other CPU as before.
pub open spec fn removed(old: CpuSet, cpu: usize, new: CpuSet) -> bool {
    forall|c: usize| #[trigger] has(new, c) == (c != cpu && has(old, c))
}

/// `has` in terms of the words; that a zero word, as `set` appends, holds no
/// CPU; and what the word operations of `set` and `clear` do to the bits: they
/// change the one of `cpu` and no other.
pub(super) proof fn lemma_words(cpu: usize)
    ensures
        forall|s: CpuSet, c: usize| #[trigger]
            has(s, c) == (c / 64 < s.words@.len() && bit(s.words@[(c / 64) as int], c)),
        forall|c: usize| !#[trigger] bit(0, c),
        forall|w: u64, c: usize| c / 64 == cpu / 64 ==>
            #[trigger] bit(w | (1u64 << (cpu % 64)), c) == (c == cpu || bit(w, c)),
        forall|w: u64, c: usize| c / 64 == cpu / 64 ==>
            #[trigger] bit(w & !(1u64 << (cpu % 64)), c) == (c != cpu && bit(w, c)),
{
    assert forall|c: usize| !#[trigger] bit(0, c) by {
        let b = c % 64;
        assert(0u64 & (1u64 << b) == 0) by (bit_vector);
    }
    assert forall|w: u64, c: usize| c / 64 == cpu / 64 implies
        #[trigger] bit(w | (1u64 << (cpu % 64)), c) == (c == cpu || bit(w, c)) by {
        let (a, b) = (cpu % 64, c % 64);
        assert(((w | (1u64 << a)) & (1u64 << b) != 0) == (b == a || w & (1u64 << b) != 0)) by (bit_vector)
            requires a < 64, b < 64;
    }
    assert forall|w: u64, c: usize| c / 64 == cpu / 64 implies
        #[trigger] bit(w & !(1u64 << (cpu % 64)), c) == (c != cpu && bit(w, c)) by {
        let (a, b) = (cpu % 64, c % 64);
        assert(((w & !(1u64 << a)) & (1u64 << b) != 0) == (b != a && w & (1u64 << b) != 0)) by (bit_vector)
            requires a < 64, b < 64;
    }
}

impl CpuSet {
    /// One more than the highest CPU number that the set has room for.
    pub open(super) spec fn span(&self) -> nat {
        self.words@.len() * 64
    }

    /// The set has no more room than `other`.
    pub open spec fn within(&self, other: CpuSet) -> bool {
        self.span() <= other.span()
    }

    /// The set has no word past the one of CPU `usize::MAX - 64`, so the
    /// number of its bits fits in a `usize`.
    pub open spec fn bounded(&self) -> bool {
        self.span() <= usize::MAX
    }

    /// No CPU is in the set.
    pub open(super) spec fn none(&self) -> bool {
        forall|i: int| 0 <= i < self.words@.len() ==> self.words@[i] == 0
    }

    /// `n` can be the number of CPUs in the set: zero exactly when there is
    /// none, and no more than there is room for.
    pub open spec fn counted(&self, n: usize) -> bool {
        &&& n <= self.span()
        &&& n == 0 <==> self.none()
    }

    /// `n` counts the CPUs of the first `i` words.
    pub open(super) spec fn weighed(&self, i: int, n: usize) -> bool {
        &&& self.bounded()
        &&& n <= i * 64
        &&& n == 0 <==> forall|j: int| 0 <= j < i ==> self.words@[j] == 0
    }

    /// What a walk with `after` has left when `next` is its next CPU. It goes
    /// down with each step, because the CPUs go up.
    pub open spec fn left(next: Option<usize>) -> nat {
        match next {
            Some(cpu) => (usize::MAX - cpu + 1) as nat,
            None => 0,
        }
    }
}

/// A set that is bounded can hold `cpu`.
pub open spec fn is_cpu(cpu: usize) -> bool {
    cpu <= usize::MAX - 64
}

/// `new` is bounded if `old` was and `cpu` fits in a bounded set.
pub open spec fn set_keeps(old: CpuSet, cpu: usize, new: CpuSet) -> bool {
    old.bounded() && is_cpu(cpu) ==> new.bounded()
}

/// `cpu`, if there is one, fits in a bounded set.
pub open spec fn is_cpu_or_none(cpu: Option<usize>) -> bool {
    cpu matches Some(cpu) ==> is_cpu(cpu)
}

/// `next`, if there is one, is `from` or higher.
pub open spec fn at_least(next: Option<usize>, from: usize) -> bool {
    next matches Some(cpu) ==> cpu >= from
}

/// `next`, if there is one, is higher than `cpu`.
pub open spec fn above(next: Option<usize>, cpu: usize) -> bool {
    next matches Some(n) ==> n > cpu
}

/// The run that is open ends below the next CPU.
pub open spec fn run_below(run: Option<(usize, usize)>, next: Option<usize>) -> bool {
    run matches Some((_, hi)) ==> above(next, hi)
}

pub(super) proof fn lemma_count(w: &u64)
    ensures
        w.count_ones() <= 64,
        *w == 0 <==> w.count_ones() == 0,
{
    vstd::arithmetic::power2::lemma2_to64();
    lemma_ones(*w as nat, 64);
}

/// A number below `2^k` has at most `k` one bits, and none only if it is zero.
proof fn lemma_ones(n: nat, k: nat)
    requires
        n < vstd::arithmetic::power2::pow2(k),
    ensures
        vstd::std_specs::bits::nat_count_ones(n) <= k,
        n == 0 <==> vstd::std_specs::bits::nat_count_ones(n) == 0,
    decreases n,
{
    if n != 0 {
        vstd::arithmetic::power2::lemma2_to64();
        vstd::arithmetic::power2::lemma_pow2_unfold(k);
        lemma_ones(n / 2, (k - 1) as nat);
    }
}

/// `vstd` asks what `from_iter` ensures. Nothing: its contract is bare.
#[cfg(verus_only)]
impl vstd::std_specs::iter::FromIteratorSpecImpl<usize> for CpuSet {
    open spec fn from_iter_ensures(remaining: Seq<usize>, produces: Seq<bool>, s: Self) -> bool {
        true
    }
}

/// What `iter` gives: an iterator that keeps the laws of `vstd` and comes to
/// an end, and only CPUs that fit in a bounded set.
#[verifier::prophetic]
pub open spec fn walks<I: Iterator<Item = usize>>(cpus: I) -> bool {
    &&& cpus.obeys_prophetic_iter_laws()
    &&& cpus.decrease() is Some
    &&& forall|i: int| 0 <= i < cpus.remaining().len() ==> is_cpu(#[trigger] cpus.remaining()[i])
}

impl CpuSet {
    /// The invariant that a `for` over `iter` needs, here and in other files. A
    /// loop knows only what its invariants say, and the type that `iter` returns
    /// is hidden, so without this the loop forgets that the iterator keeps the
    /// laws.
    #[verifier::prophetic]
    pub open spec fn walking<I: Iterator<Item = usize>>(it: vstd::std_specs::iter::VerusForLoopWrapper<I>) -> bool {
        &&& it.iter.obeys_prophetic_iter_laws()
        &&& walks(it.snapshot@)
    }
}

// The proof tests. Verus derives each answer from the contracts alone. Each
// has a twin `refute_*` with one wrong answer, which Verus must reject.

fn set_adds_only_its_cpu(set: &mut CpuSet, cpu: usize, other: usize) {
    let before = set.test(other);
    set.set(cpu);
    runtime_assert(set.test(cpu));
    runtime_assert(other == cpu || set.test(other) == before);
}

#[cfg(pdd_refute)]
fn refute_set_adds_only_its_cpu(set: &mut CpuSet, cpu: usize, other: usize) {
    let before = set.test(other);
    set.set(cpu);
    runtime_assert(set.test(cpu));
    runtime_assert(set.test(other) == before);
}

fn clear_removes_only_its_cpu(set: &mut CpuSet, cpu: usize, other: usize) {
    let before = set.test(other);
    set.clear(cpu);
    runtime_assert(!set.test(cpu));
    runtime_assert(other == cpu || set.test(other) == before);
}

#[cfg(pdd_refute)]
fn refute_clear_removes_only_its_cpu(set: &mut CpuSet, cpu: usize, other: usize) {
    let before = set.test(other);
    set.clear(cpu);
    runtime_assert(!set.test(cpu));
    runtime_assert(set.test(other) == before);
}

fn test_tells_cpus_apart(set: &mut CpuSet) {
    set.set(1);
    set.clear(65);
    runtime_assert(set.test(1) && !set.test(65));
}

#[cfg(pdd_refute)]
fn refute_test_tells_cpus_apart(set: &mut CpuSet) {
    set.set(1);
    set.clear(65);
    runtime_assert(set.test(1) && set.test(65));
}

/// Each CPU of a walk can be added to a bounded set, which stays bounded.
fn walk_gives_cpus(set: &CpuSet) -> (copy: CpuSet)
    requires
        set.bounded(),
    ensures
        copy.bounded(),
{
    let mut copy = CpuSet::new();
    for cpu in it: set.iter()
        invariant
            CpuSet::walking(it),
            copy.bounded(),
    {
        assert(cpu <= usize::MAX - 64);
        copy.set(cpu);
    }
    copy
}

// The loop is not isolated, or Verus would count it as one more verified item.
#[cfg(pdd_refute)]
#[verifier::loop_isolation(false)]
fn refute_walk_gives_cpus(set: &CpuSet)
    requires
        set.bounded(),
{
    for cpu in it: set.iter()
        invariant
            CpuSet::walking(it),
    {
        assert(cpu < usize::MAX - 64);
    }
}

fn weight_of_one_word() {
    let set = CpuSet { words: vec![0b101] };
    let n = set.weight();
    runtime_assert(0 < n && n <= 64);
    runtime_assert(!set.is_empty());
}

#[cfg(pdd_refute)]
fn refute_weight_of_one_word() {
    let set = CpuSet { words: vec![0b101] };
    runtime_assert(set.weight() == 0);
}

fn after_goes_up(set: CpuSet) {
    if let Some(next) = set.after(7) {
        runtime_assert(next > 7);
    }
}

#[cfg(pdd_refute)]
fn refute_after_goes_up(set: CpuSet) {
    if let Some(next) = set.after(7) {
        runtime_assert(next == 7);
    }
}

fn two_groups_of_one_node() {
    let node = CpuSet { words: vec![0b1111] };
    let topo = CpuTopology {
        nr_cpu_ids: 4,
        possible: node.clone(),
        present: node.clone(),
        online: node.clone(),
        node_to_cpus: vec![node],
        sibling: Vec::new(),
        cluster: Vec::new(),
    };
    assert(2 * 1 * 64 <= usize::MAX);
    let groups = spread_cpus(2, &topo);
    runtime_assert(groups.len() == 2);
}

#[cfg(pdd_refute)]
fn refute_two_groups_of_one_node() {
    let node = CpuSet { words: vec![0b1111] };
    let topo = CpuTopology {
        nr_cpu_ids: 4,
        possible: node.clone(),
        present: node.clone(),
        online: node.clone(),
        node_to_cpus: vec![node],
        sibling: Vec::new(),
        cluster: Vec::new(),
    };
    assert(2 * 1 * 64 <= usize::MAX);
    let groups = spread_cpus(2, &topo);
    runtime_assert(groups.len() == 1);
}

} // verus!
