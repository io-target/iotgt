# What the pinned Verus release can read

Research for [#50](https://github.com/io-target/iotgt/issues/50), a child of
the map [#49](https://github.com/io-target/iotgt/issues/49). Written
2026-12-27. Not merged: it lives on the branch `research/verus-reach`.

**Release:** Verus `0.2026.11.29.f823b28` with `vstd`
`0.0.0-2026-11-29-0413`, as `scripts/verus.env` and `Cargo.toml` name them.
Every source link below is a permalink into that commit,
[`f823b28`](https://github.com/verus-lang/verus/tree/f823b28ad5034dfc7cd88674241558cf543682e0).

**Question:** for code that uses `Cell`/`RefCell`, traits, raw pointers and
`async fn`: can the shipped code keep its std types under the crate's
attribute style (`#[cfg_attr(feature = "verify", vstd::prelude::verus_verify)]`
and `verus_spec` lines, no `verus!{}`), and does a build without the feature
`verify` change?

| Feature | Supported at this release? | std type kept? | Changes the normal build? |
|---|---|---|---|
| `Cell` / `RefCell` | Refused as they are. Accepted once a proof file declares the type and each method used (trusted, no promise). Verus then knows nothing about the value inside: every read gives an unknown value | yes | no. `vstd`'s own cells (`PCell`, `InvCell`) would: `vstd` becomes a normal dependency, the content is not dropped, the cell is `Send + Sync`, and `RefCell`'s borrow flag is gone |
| Trait methods and impls | yes: contract on a trait method, default body proven, each impl checked against it, generic callers use it. **Not** a trait with a method that returns `impl Future` or is `async fn`, which is what `Backend` is | yes | no. For `Backend`, a proof of `check_range` needs its body in a free function (one inlined call) |
| Raw pointers, `unsafe` | `unsafe` blocks and functions, and pointer-to-`usize` casts: yes. `*p`: refused. `ptr.add`, `copy_nonoverlapping`, `slice::from_raw_parts`: no contract in `vstd`, refused until the crate declares one (trusted). Proven memory safety needs `vstd`'s ghost permissions | `*mut T` yes | no for a trusted contract. The permission route adds ghost-only lines that the trust gate refuses today, and a proven `*p` must become a `vstd` call |
| `async fn` | yes: contract on an `async fn`, `.await` of another `async fn` uses its contract. **Not** an `async` block (so not `fn f() -> impl Future { async { .. } }`). `std::future::poll_fn` needs a declaration first | yes | no |

How this was found: Verus's own tests and refusal messages at that commit,
and probes run with the installed release in a scratch crate set up like this
one (`cargo verus focus --no-default-features --features verify --
'-Zcrate-attr=feature(proc_macro_hygiene)'`, contracts in `cfg_attr` lines,
spec text in a `proof` module). The hosted guide is not evidence by itself:
its feature table, last updated 2026-05-13, still says "Async functions: Not
supported"
([features.md L33](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/docs/guide/src/features.md#L33)),
and the release verifies them.

`docs/architecture.md` §11.1 says "Verus cannot read the trait". After this
research the more exact sentence is: Verus cannot read a trait that has a
method returning `impl Future`. It also implies that `Cell`/`RefCell` stop
Verus; they stop it only until they are declared, but what it can prove
through them is narrow (section 1).

## 1. `Cell` and `RefCell`

**As they are: refused.** A struct with a `Cell<u64>` field under
`verus_verify`, or a function that takes `&Cell<u64>`:

```
error: `core::cell::Cell` is not supported (note: you may be able to add a
Verus specification to this type with the `external_type_specification` attribute)
```

`vstd` has no specification for `core::cell` at this release: nothing under
[`vstd/std_specs/`](https://github.com/verus-lang/verus/tree/f823b28ad5034dfc7cd88674241558cf543682e0/source/vstd/std_specs)
names it, and the guide's table sends `Cell, RefCell` to "vstd alternatives"
([features.md L285](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/docs/guide/src/features.md#L285)).

**Declared in the proof file: accepted, std type kept.** Probe (verified, also
under `--no-cheating`):

```rust
// shipped code
#[cfg_attr(feature = "verify", vstd::prelude::verus_verify)]
pub struct Stats { pub n: Cell<u64>, pub cap: u64 }
#[cfg_attr(feature = "verify", vstd::prelude::verus_spec(r => ensures proof::le(r, cap)))]
pub fn clamp(cell: &Cell<u64>, cap: u64) -> u64 {
    let v = cell.get();
    let r = if v > cap { cap } else { v };
    cell.set(r);
    r
}
// proof file
#[verus::trusted]
#[verifier::external_type_specification]
#[verifier::external_body]
#[verifier::accept_recursive_types(T)]
pub struct ExCell<T: ?Sized>(Cell<T>);
#[verus::trusted]
pub assume_specification<T: Copy>[ Cell::<T>::get ](c: &Cell<T>) -> T;
#[verus::trusted]
pub assume_specification<T>[ Cell::<T>::set ](c: &Cell<T>, v: T);
```

Without `#[verus::trusted]`, `--no-cheating` refuses the type line:
"`external_type_specification` cannot be used with `external_body` in
untrusted code"
([rust_to_vir_adts.rs L556](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/rust_verify/src/rust_to_vir_adts.rs#L556)).
So each cell type and each method costs one `// TRUSTED:` line, but one that
promises nothing.

**What that buys, and what it cannot.** The declarations have no `ensures`, so
a read returns an unknown value. Proven in the probe: a result computed from
one read (`r <= cap`), no overflow, no panic. Rejected in the probe:
`cell.get() == cell.get()` ("postcondition not satisfied"). This is not a gap
that a better contract closes. Verus's encoding assumes that a value behind
`&T` never changes, so the value of a cell must not depend on its content
([interior_mutability.md](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/docs/guide/src/interior_mutability.md),
"Mutating stuff that can't mutate"). A contract that said "`get` returns what
the last `set` stored" would be unsound. So with std cells Verus cannot state
a fact that must hold from one call to the next: `executing <= depth`, a legal
slot state transition, `free_pages` equal to the pages in `free`.

**`RefCell`: same, plus one line.** With `RefCell` and `RefMut` declared the
same way and `borrow_mut` given an empty contract, the shape of
`BufferPool::free_segs` verifies, the proven helper's precondition included:

```rust
let mut free = self.free.borrow_mut();
let v: &mut Vec<u32> = &mut free;      // one reborrow
if v.len() < 10 { put(v, x); }         // `put` has requires/ensures on `&mut Vec`
```

Without the reborrow it fails: `free.len()` and `&mut free` are two derefs of
the guard, and Verus relates them to nothing. Also found: `std::mem::drop` has
no contract (use a block to end the borrow, or declare it), and
`RefCell::get_mut` on `&mut self` is accepted with an empty contract. What
Verus knows of the `Vec` starts at the reborrow: nothing carries over from an
earlier borrow.

**The `vstd` types.** `vstd::cell::pcell::PCell<T>` gives exact values through
a ghost permission `PointsTo<T>` that the caller passes to every `read`,
`write`, `borrow`
([pcell.rs L141-L232](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/vstd/cell/pcell.rs#L141-L232));
`vstd::cell::invcell::InvCell<T, Pred>` gives `get`/`set` through `&self` with
a fixed predicate on the content
([invcell.rs L12-L17](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/vstd/cell/invcell.rs#L12-L17)).
The attribute style can pass ghost arguments
(`verus_spec(with Tracked(p): ..)`, test `test_with`,
[syntax_attr.rs L420](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/rust_verify_test/tests/syntax_attr.rs#L420)).
Switching would change the normal build, by the source:

- `vstd` becomes a dependency of every build. §11.1 promises the opposite, and
  `tests/layering.rs` allows `vstd` in `engine` only under `verify`.
- `PCell<T>` is `ManuallyDrop<UnsafeCell<T>>` and "does not call the
  destructor of `T` when it goes out of scope"
  ([pcell.rs L39-L48](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/vstd/cell/pcell.rs#L39-L48)).
  A slot's `Waker` or `SlotData` would leak unless taken out by hand.
- `PCell<T>` is always `Send + Sync`
  ([pcell.rs L92-L94](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/vstd/cell/pcell.rs#L92-L94)).
  `engine/queue.rs` relies on `Cell` being `!Sync`.
- There is no runtime borrow flag: a double borrow that panics today would be
  a proof obligation instead.

Its methods are `#[inline(always)]` over the same memory layout, so the
machine code of a read or write should not get slower; that is read from the
source, not measured.

**For the map.** Keep std cells. Prove the logic in functions over plain
values or `&mut` (as `insert_run` does), declare the cells opaque so that the
method around the logic is at least checked for overflow and panics, and leave
facts that hold across calls to TLA+ (`Slotq.model`, `Teardown.model`).

## 2. Traits

**A trait without `impl Future` methods: fully readable in attribute style.**
Verus's tests show a `verus_spec` contract on a trait method, a proven default
body and a checked impl
([syntax_attr.rs L166-L295](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/rust_verify_test/tests/syntax_attr.rs#L166-L295)).
Probe with a cut-down `Backend` (`nr_blocks`, `check_range` with its default
body, `Send + Sync + 'static`): the default `check_range`, a generic
`fn admit<B: Backend>(b: &B, ..)` that relies on its contract, and an
overriding impl that returns `Ok(())` always (rejected) all behave as hoped.

One limit: the contract of `check_range` must name "the block count of
`self`", and a spec function cannot be added to a trait without `verus!`
syntax. A free `uninterp spec fn blocks<B>(b: &B)` works for the trait and its
callers, but then no impl can prove `nr_blocks() == blocks(self)`. The form
that verified end to end leaves the shipped trait with no Verus line at all
and describes it in the proof file:

```rust
#[verifier::external_trait_specification]
#[verifier::external_trait_extension(BackendSpec via BackendSpecImpl)]
pub trait ExBackend: Send + Sync + 'static {
    type ExternalTraitSpecificationFor: Backend;
    spec fn blocks_spec(&self) -> u64;
    fn nr_blocks(&self) -> (r: u64) ensures r == self.blocks_spec();
    fn check_range(&self, slba: u64, nlb: u64) -> (r: Result<(), BackendError>)
        ensures checked(slba, nlb, self.blocks_spec(), r);
}
impl BackendSpecImpl for Null { open spec fn blocks_spec(&self) -> u64 { self.n } }
```

(pattern from
[external_traits.rs L519-L543](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/rust_verify_test/tests/external_traits.rs#L519-L543)).
With it, a `verus_verify` impl is checked (a wrong `nr_blocks` and a wrong
override were both rejected). The default body of the external trait is not
read, so it has to be one call of a proven free function.

**`Backend` as it ships: not readable.** Its IO methods return `impl Future`.

- Under `verus_verify`: "Verus does not currently support `impl Trait` types
  in trait definitions"
  ([verifier.rs L2999](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/rust_verify/src/verifier.rs#L2999),
  test at
  [opaque_types.rs L122](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/rust_verify_test/tests/opaque_types.rs#L122)).
  `async fn` in a trait gets the same message.
- Through the external specification above, leaving the `impl Future` methods
  out: verifies while the crate has no impl of the trait (the generic
  `check` and `admit` were proven). With any impl in the crate, read or not,
  Verus panics: `rustc_middle/src/ty/assoc.rs: name of non-Rpitit assoc item`.
  This crate has three impls in `backend`.
- A verified impl cannot skip the IO methods either: "an individual item of a
  trait impl cannot be marked external"
  ([external.rs L315](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/rust_verify/src/external.rs#L315)),
  `external_body` still trips over the `async` block's type, and an `async fn`
  in the impl asks for a specification of that method in the trait
  ([traits.rs L285](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/vir/src/traits.rs#L285)).

**For the map.** `range_fits` as a free function is the right shape and stays.
To prove "`check_range` returns `OutOfRange` exactly when the range does not
fit", move the `if` into a free function that takes `nr_blocks: u64` (no trait
in sight) and have the default method call it: one inlined call, no trait
change. Proving something about every `B: Backend` waits for a later release
or for a trait split (a small supertrait without `impl Future` methods), which
is an API change and was not probed on the real crate.

A side note on the house rule "each function of such an impl needs a
`verus_spec` line": the cause is that `verus_verify` on an impl adds a bare
`#[verus_spec]` to a method that has none
([attr_rewrite.rs L428-L446](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/builtin_macros/src/attr_rewrite.rs#L428-L446)),
and this crate does not import that name.

## 3. Raw pointers and `unsafe`

Probes on a `Seg { ptr: *mut u8, len: usize }` under `verus_verify`:

| Construct | Result |
|---|---|
| `unsafe { .. }` block, `unsafe fn` | accepted ([unsafe.rs](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/rust_verify_test/tests/unsafe.rs)); `unsafe { *v.get_unchecked(0) }` verified, `vstd` gives it the contract of indexing ([slice.rs L371-L383](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/vstd/std_specs/slice.rs#L371-L383)) |
| `seg.ptr as usize`, then arithmetic | verified (the first line of `free_segs`) |
| `*seg.ptr` | refused: "Verus does not currently support dereferencing a raw pointer (Verus currently only supports raw pointers through the permissioned `raw_ptr` interface)" ([rust_to_vir_expr.rs L5021](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/rust_verify/src/rust_to_vir_expr.rs#L5021)) |
| `seg.ptr.add(o)` | refused: `core::ptr::mut_ptr::add` is not supported; the message offers an `assume_specification` |
| `std::ptr::copy_nonoverlapping(..)` | refused, same message |
| `std::slice::from_raw_parts(..)` | refused, same message |

`vstd::raw_ptr` at this release has contracts for pointer equality, `addr`,
`with_addr`, null pointers, casts, and its own `ptr_mut_write`, `ptr_mut_read`,
`ptr_ref`, `ptr_mut_ref`, `allocate`, `deallocate`, each taking a ghost
`PointsTo<T>` or `PointsToRaw`
([raw_ptr.rs L579-L640](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/vstd/raw_ptr.rs#L579-L640),
[L774-L850](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/vstd/raw_ptr.rs#L774-L850)).
It has none for `add`, `offset`, `copy_nonoverlapping` or `from_raw_parts`
(no match in `source/vstd`); `std_specs/ptr.rs` covers only `NonNull`.

Two routes for the loops in `SlotData::write_at` and `for_each_seg`:

1. **A trusted contract, std code unchanged.** Put the pointer call in a
   function Verus does not read and give it a contract in the proof file.
   Probe: `copy_piece(seg, o, src)` with `requires o + src.len() <= seg.len`
   verified around an unread `raw_copy`. This proves that the loop hands each
   piece of `next_piece` on once and in bounds of the segment's `len`. It
   assumes that a `Seg` is valid memory of that length, which is what the
   `// SAFETY:` comments say today. Normal build: one more inlinable function.
2. **Ghost permissions.** The attribute style has what this needs: ghost
   parameters (`verus_spec(with Tracked(p): Tracked<PointsToRaw>)`), ghost
   struct fields under `#[cfg(verus_keep_ghost_body)]`, `proof_with!` (test
   `test_proof_with_struct`,
   [syntax_attr.rs L1898-L1952](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/rust_verify_test/tests/syntax_attr.rs#L1898-L1952)).
   `Tracked<T>` is a `PhantomData`, so the layout does not change. But the
   pool would have to own a `PointsToRaw` for its mapping and split it per
   lease, the contracts for `add`/`copy_nonoverlapping`/`from_raw_parts` over
   those permissions would still be this crate's own trusted lines, and the
   shipped code would carry `proof_with!` and `cfg` lines that the trust gate
   of `scripts/verus.sh` refuses today. Not probed end to end.

**For the map.** Route 1 fits a coverage target ("the two loops around
`next_piece`"). Route 2 is a project of its own and moves the trust rather
than removing it.

## 4. `async fn`

**Supported, std types kept.** `vstd/future.rs` specifies `Future` and what
`.await` returns
([future.rs L13-L80](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/vstd/future.rs#L13-L80));
[async_functions.rs](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/rust_verify_test/tests/async_functions.rs)
has 32 tests. Probes in attribute style:

| Construct | Result |
|---|---|
| `async fn one() -> usize` with `ensures r == 1`; `async fn two()` that awaits it and proves `r == 2` | 2 verified; a wrong `ensures` is rejected |
| `async fn through<F: Future<Output = u32>>(f: F) -> u32 { f.await }` | verified: awaiting an unknown future is accepted, its value is unknown |
| `fn poll_next(n: usize, cx: &mut Context<'_>) -> Poll<usize>` with a contract | verified; `vstd` declares `Poll` and `Context` ([task.rs](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/vstd/std_specs/task.rs)) |
| `async fn wait() { std::future::poll_fn(\|_cx\| ..).await }` | refused: `core::future::poll_fn::PollFn` is not supported. With `PollFn` and `poll_fn` declared in the proof file (trusted, no promise): verified, result unknown |
| `fn block() -> impl Future<Output = u32> { async { 1 } }` | refused: "Verus does not currently support coroutine types" ([rust_to_vir_base.rs L1346](https://github.com/verus-lang/verus/blob/f823b28ad5034dfc7cd88674241558cf543682e0/source/rust_verify/src/rust_to_vir_base.rs#L1346)) |
| `async fn` in a trait | refused, see section 2 |

Other limits from the tests: `async` only on exec functions, not with
`allow_in_spec`, and a future held across threads must be `Send`. A contract
on an `async fn` speaks about the value that `.await` gives; whether and when
the future is polled, wakers, and what happens if it is dropped are outside
it. Verus proves no liveness.

**For the map.** The engine's async functions (`await_tag`, `await_command`,
`next`, `alloc_await`) are all `async fn` around `poll_fn(closure).await`, and
the closure reads `Cell`s. Verus can take them after the declarations above,
but the result of `poll_fn` is unknown to it and so is every cell. The useful
proof target is the synchronous poll body (`poll_next` is already one); the
wake-up protocol stays with TLA+.

## Not verified

- Nothing was run on this crate itself: every probe is a scratch crate with
  the same Verus, `vstd`, flags and attribute style. Only the `Cell` probe was
  also run with `--no-cheating`.
- `PCell`/`InvCell` in a normal build (drop, `Send`/`Sync`, inlining) is read
  from the `vstd` source, not built or measured.
- The ghost-permission route for raw pointers is taken from Verus's tests. A
  probe contract for `<*mut T>::add` was accepted as a declaration, but my
  proof on top of it failed and I did not chase why.
- The Verus panic on an external specification of a trait with `impl Future`
  methods plus an impl: reproduced twice, not reduced further, and not looked
  up in the Verus issue tracker. No release notes or upstream issues were
  searched; the claims rest on the source, the tests and the probes.
- `RefMut`'s `Deref`/`DerefMut` were accepted without a declaration of ours
  (through `vstd`'s general `Deref` trait specification); I did not look into
  what that assumes.
