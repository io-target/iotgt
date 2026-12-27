//! What Verus takes on trust to prove that the word operations of
//! [`CpuSet`](super::CpuSet) cannot panic or overflow. Only the feature
//! `verify` compiles this file; `scripts/verus.sh` runs the proofs.

use vstd::prelude::*;

verus! {

// TRUSTED: vstd has no contract for this std function. `Some(x)` calls `f(x)`,
// so the caller must show that `f` may be called with it; `None` calls
// nothing. Nothing is said about the result.
#[verus::trusted]
pub assume_specification<T, F: FnOnce(T) -> bool>[ Option::<T>::is_some_and ](o: Option<T>, f: F) -> bool
    requires
        o is Some ==> f.requires((o->0,)),
;

// TRUSTED: `write!` ends in this std function, and vstd has no contract for
// it. It is assumed not to panic, whatever `args` holds, so check by hand each
// `Display` and `Debug` that a proven function prints with. Now that is only
// the `Display` of `CpuSet`: its `hi + 1` cannot wrap, because the CPU it is
// compared with is above `hi`; nor can the CPU numbers of `iter`, because no
// set has more words than CPU `usize::MAX` needs. The writer behind the
// `Formatter`, which the caller picks, is trusted not to panic, too. Nothing is
// said about the result.
#[verus::trusted]
pub assume_specification<'a>[ std::fmt::Formatter::<'a>::write_fmt ](f: &mut std::fmt::Formatter<'a>, args: std::fmt::Arguments<'_>) -> std::fmt::Result
;

} // verus!
