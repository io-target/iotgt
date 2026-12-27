# Verification targets: facts and costs

Research for the next proof targets (#49). Written 2026-12-27, at commit
`f6ec274`. Not to be merged. It builds on `docs/research/verus-reach.md` (branch `research/verus-reach`) and
does not repeat it. No ranking and no order of targets is given here.

**Release:** Verus `0.2026.11.29.f823b28`, `vstd` `0.0.0-2026-11-29-0413`,
`verus_builtin_macros` `0.0.0-2026-11-22-0344` (`scripts/verus.env`,
`Cargo.lock`).

**How claims are marked.** *ran*: a probe run with the installed release;
the probe name (`a1`, `e3`, ..) is its file in a scratch directory. The
probe files are not kept with this document, so a result marked *ran* can
be checked again only by writing the probe anew. *read*: read from the
source at the file and line given. Probes are single files in the crate's
attribute style, run as
`verus <probe>.rs --crate-type=lib --cfg 'feature="verify"' --no-cheating '-Zcrate-attr=feature(proc_macro_hygiene)'`.
One of them (`e3`) was also run in a scratch cargo crate with the command of
`scripts/verus.sh` (`cargo verus focus --no-default-features --features
verify -- --no-cheating ..`): same result, 17 verified. Nothing was run on
this crate's own `src/`.

## Summary

- **A.** Of the 29 functions of `src/cpus` without a contract, 10 verify
  today with a bare contract and the body unchanged (*ran*): `new`, `set`,
  `clear`, `is_empty`, `and`, `or`, `andnot`, `intersects`, plus `test` and
  `Debug::fmt` after one trusted declaration each. Real contracts for
  `set`, `clear` and `test` were proven in a probe (bit-vector lemmas, 17
  verified). The other 19 cannot get even a bare contract with their body
  as it is: Verus refuses the body (iterator methods `sum`, `flat_map`,
  `min_by_key`, `partition`, `copied`, which cannot be declared from
  outside `vstd`; `str` parsing; `io::Error`; sysfs; libc), or reads it and
  cannot prove it free of overflow (`last`).
- **A, the two open questions.** Verus accepts a bare `verus_spec` line on
  a trait impl method (`Debug::fmt`, `FromIterator::from_iter`; *ran*). On
  `Drop::drop` it does not accept a bare line: the line must say
  `opens_invariants none no_unwind`, and then the body is proven. For
  `ConnPermit` that still fails, because `vstd`'s contract for
  `AtomicUsize::fetch_sub` is not `opens_invariants none`.
- **A, three facts that change the cost of "proved whole".** (1) A `for`
  loop in a function Verus reads needs its own attribute line, and a `for`
  over an iterator Verus knows nothing about (a generic `T: IntoIterator`,
  the `impl Iterator` of `CpuSet::iter`) fails Verus's built-in loop
  invariant. (2) A function Verus reads cannot call a function of this
  crate that Verus does not read, unless that function carries
  `verus::trusted` and `external_body` lines in the shipped code, which the
  trust gate of `scripts/verus.sh` refuses today. So a `// TRUSTED:` comment
  is free only on a function that no proven function calls. (3) A contract
  on a `pub fn` over a private field (`CpuSet::words`) cannot be stated
  with `open` spec functions in a child proof module.
- **B.** The arithmetic that reaches `unsafe` outside `engine` and `cpus`
  is in about a dozen functions of `uring/bufring.rs`, `uring/sendbatch.rs`,
  `stream/reader.rs`, `stream/mod.rs` and `rdma/wr.rs`; `fixed.rs`, `ops.rs`
  and `rdma/stats.rs` have none. No test in this repository runs
  `fill_sges` or `post_sge_runs`. Three things read off the code and not
  reproduced: `GatherBatch::push_arena` has no bound check, `BufRing::build`
  truncates `buf_size` from 4 GiB per buffer, and `Mailbox::recv` loses its
  read buffer if its future is dropped mid-read.
- **C.** Both existing replays record from the test, through public API and
  `Debug` text, with no hook in `src/`. For `Teardown.model` the same
  mechanism reaches 9 of its 11 variables in whole or in part from a test
  like `tests/queue_lifecycle.rs` without touching shipped code; `work`
  and `sendWaker` have no accessor, and the position of `shutdown` (`td`)
  shows only at the `unwedge` callbacks and at the end, so its other steps
  must be hidden steps, as `Enter`/`Reap` are in `ReactorTrace.tla`.

## A. What it would cost to prove `src/cpus` whole

### A.1 What Verus does with each construct `cpus` uses

| Construct | Result at this release | Evidence |
|---|---|---|
| `u64` shifts and masks: `1u64 << (cpu % 64)`, `\|=`, `&= !(..)`, `a & b`, `a & !b` | Read. The default solver proves the shift amount in range and `cpu / 64 + 1` free of overflow with no help. Facts about the result (`(w \| 1 << a) & (1 << a) != 0`, other bits unchanged, `0 & x == 0`) need `by (bit_vector)` in a lemma; five such asserts verified | *ran* `a1`, `a2`, `a8`, `a10`, `a11`, `e3` |
| `count_ones`, `leading_zeros`, `trailing_zeros` on `u64` | `vstd` has a contract for each: `count_ones` returns `nat_count_ones(i)` (`std_specs/bits.rs` 1075), `leading_zeros` (650) and `trailing_zeros` (638) return `u64_leading_zeros` / `u64_trailing_zeros`. `cpuset.rs` uses `count_ones` (49) and `leading_zeros` (69), not `trailing_zeros` | *read* `vstd`; *ran* `a6`, `b3` (both calls accepted) |
| Indexing the word array: `self.words[word] \|= ..`, `.get(i)`, `.get_mut(i)`, `.get(i).copied().unwrap_or(0)`, `resize`, `vec![0u64; n]`, `iter_mut().enumerate()` | Read and proven in bounds | *ran* `a1`, `a2`, `a9`, `a10` |
| Iterator chains with a closure: `iter().all(..)`, `zip(..).any(..)`, `zip(..).map(..).collect()`, `enumerate().map(..).collect()`, `enumerate().rev().find(..).map(..)` | Read; a bare contract verifies for the first four. `vstd` specifies `enumerate`, `filter`, `map`, `rev`, `skip`, `take`, `zip` (`std_specs/iter.rs` 704-1215) | *ran* `a5`, `a11`, `a8`, `a10`, `a6` |
| `Iterator::sum`, `flat_map`, `min_by_key`, `partition`, `copied` | Refused: "not supported". They are provided methods of `Iterator` that `vstd`'s trait specification leaves out, and they cannot be added from this crate: `assume_specification` answers "cannot be used to specify generic specifications of trait methods; consider using `external_trait_specification`", and a second `external_trait_specification` for `Iterator` ends in "found a cyclic self-reference" inside `vstd` | *ran* `a4`, `a7`, `f1` (refusals); `f5`, `f5b`, `f5d` (for `sum`; the other four were not tried one by one) |
| `Option::is_some_and`, `Option::or_else`, `Ordering::then` | Refused until declared; they are inherent methods, so one `assume_specification` each works. `is_some_and` with an empty contract: bare verifies. With `requires`/`ensures` over the closure: a real contract verifies | *ran* `a3`, `b1`, `e3` (`is_some_and`); `f1` (refusal of the other two; their declaration was not tried) |
| A function that returns `impl Iterator<Item = usize> + '_` | Accepted, with a contract on the returned value (`ensures` that it obeys `vstd`'s iterator laws verified for `iter().enumerate().map(..)`). `FlatMap` as the hidden type is refused ("`FlatMap` is not supported") | *ran* `b4`, `c3`, `a7` |
| A `for` loop, in a function with a `verus_spec` line | Needs a line of its own, or the build fails with "cannot find attribute `verus_spec` in this scope": the macro adds a bare unqualified `#[verus_spec]` to every `for` that has none (`verus_builtin_macros` `attr_rewrite.rs` 333-345, 428-446). `#[cfg_attr(verus_only, vstd::prelude::verus_spec)]` is enough and passes the trust gate | *ran* `a9` before and after; gate *ran* on the line |
| A `for` over an iterator Verus has no laws for: a generic `T: IntoIterator`, or the `impl Iterator` returned by a method | The loop is rewritten around `VerusForLoopWrapper` with invariants of its own (`syntax.rs` 4117-4175; `std_specs/iter.rs` 1282-1357). They fail: "invariant not satisfied before loop", "loop invariant not satisfied". Still failing with `ensures` on the method that the iterator obeys the laws and has a `decrease()`, with `#[verifier::no_auto_loop_invariant]`, and with `exec_allows_no_decreases_clause`. Cause not found | *ran* `a13`, `b4`, `c2`, `c3`, `e1`, `e4` |
| `while let Some(x) = it.next()` over the same iterators | Verifies, but only with `#[verifier::exec_allows_no_decreases_clause]` on the function ("loop must have a `decreases` clause" without). That line is not one the trust gate allows in shipped code, and it gives up termination | *ran* `b5`, `c1`, `d3`; gate *ran* |
| A closure that assigns to a captured variable (`first = false` in `Display::fmt`, 164) | Refused: "Verus does not currently support closures capturing a mutable reference" | *ran* `a14` |
| `write!(f, ..)` on `fmt::Formatter` | `Formatter::write_fmt` is refused until declared; one trusted line, which Verus prints as a suggestion. `vstd` already has the pieces `write!` expands to (`std_specs/fmt.rs` 103-291). `{self}` with a `Display` impl that Verus does not read is accepted | *ran* `a15`, `b7`, `g1` |
| `write!(out, ..)` on a `String` (`thread.rs` 43-45) | Refused: `fmt::Write::write_fmt` for `String`, a provided trait method | *ran* `f2`; declaration not tried |
| `#[derive(Clone, Default, PartialEq, Eq)]` on a `verus_verify` struct; `.clone()`, `==`, `default()` | Accepted | *ran* `g1` |
| `str::trim`, `split`, `split_once`, `parse`; `str::Split`, `ParseIntError`, `io::Error`, `io::ErrorKind`; traits `Pattern`, `FromStr` | All refused; `vstd` has `str::len`, `is_empty`, `as_bytes`, `chars`, slicing (`vstd/string.rs` 112-883) and nothing for splitting or parsing. `io::Error::new` cannot be declared at all: "Verus does not currently support dyn with more than one trait". `split` needs the unstable trait `Pattern` (`#![feature(pattern)]`) | *ran* `a12`, `d4`, `e2` (three rounds) |
| `Path`, `PathBuf`, `Path::join`, `fs::read_to_string`, `fs::read_dir`, `ReadDir`, `DirEntry` | All refused | *ran* `f3` |
| A foreign function (`gettid`), `mem::zeroed`, `mem::forget` | Foreign function: "cannot use function .. which is ignored". `mem::zeroed`, `mem::forget`: refused until declared; `forget` declared with an empty contract works | *ran* `f2` (with a local `extern "C"` block, not the `libc` crate), `c4` |
| A trait impl method (`Debug::fmt`, `FromIterator::from_iter`) under `verus_verify` | A bare `verus_spec` line is accepted and the body is proven. For `FromIterator` the proof file must also implement `vstd`'s `FromIteratorSpecImpl` for the type (`std_specs/iter.rs` 645-662), or the trait's postcondition fails | *ran* `b7`, `g1`, `a13`, `c1` |
| `Drop::drop` under `verus_verify` | A bare line is refused: "a `Drop` implementation must be marked `opens_invariants none`". With `verus_spec(opens_invariants none no_unwind)` it is accepted and the body proven (an underflow in it is reported). The line passes the trust gate | *ran* `b8`, `d1`; gate *ran* |
| `AtomicUsize::fetch_sub` inside `drop` (`engine/permit.rs` 38) | "callee may open invariants that caller cannot": `vstd` declares `fetch_sub` with `no_unwind` only (`std_specs/atomic.rs` 92). The same `fetch_add`/`load` in ordinary functions verify bare, once the `static` has a `verus_spec` line | *ran* `c4` (5 verified, 1 error) |
| A function Verus reads calls a function of this crate that it does not read | Three ways tried under `--no-cheating`. `assume_specification[ crate fn ]` unmarked: "`external_body`/`assume_specification` not allowed with `--no-cheating`". The same marked `#[verus::trusted]`: "trusted code may not reference an untrusted item in the same crate". Marks on the function itself, `#[cfg_attr(feature = "verify", verus::trusted)]` and `.. verifier::external_body)]` above its `verus_spec` line: verifies, and its contract may name only spec functions that are `#[verus::trusted]` too. The trust gate refuses both mark lines | *ran* `f4`, `f4b`, `f4c`, `f4d`, `e2`; gate *ran* |
| A contract on a `pub fn` whose spec reads a private field | With `closed` spec functions in the child proof module the body cannot see their text (postcondition fails); `pub(super) open` is refused ("in `ensures` clause of public function, cannot refer to private function"); `pub open` cannot name a private field. The probe verified with the field made `pub`. Not tried: `closed` spec functions plus `pub(super)` lemmas that restate them | *ran* `e3`, four variants |

### A.2 Each function of `src/cpus` without a contract

"Bare" means the line `verus_spec` with no `requires`/`ensures`: no panic,
no overflow. "As written" means the body unchanged; attribute lines on
loops and closures do not count as a change. Lines are in
`src/cpus/cpuset.rs` unless a file is named.

| Function | As written | What a contract needs | Evidence |
|---|---|---|---|
| `CpuSet::new` (20) | bare verifies | real: not probed (one `ensures`) | *ran* `c1` |
| `set` (25) | bare verifies | real ("`cpu` is in, every other CPU as before") verified with two lemma calls in the body | *ran* `a1`, `e3` |
| `clear` (34) | bare verifies | real verified with one lemma call | *ran* `a2`, `e3` |
| `test` (41) | bare verifies after a trusted declaration of `Option::is_some_and` | real verified with that declaration given a contract and one contract line on the closure. Written as a `match`, bare verifies with no declaration | *ran* `a3`, `b1`, `e3`, `b2` |
| `weight` (48) | refused (`sum`); cannot be declared | trusted entry as written. As a `for` loop: "possible arithmetic underflow/overflow" at `n += ..`, because nothing bounds `words.len() * 64`; `set(usize::MAX)` makes 2^58 words, so the bound must come from a precondition or an invariant of the type | *ran* `a4`, `f5*`, `b3` |
| `is_empty` (53) | bare verifies | real: not probed | *ran* `a5` |
| `first` (58) | depends on `iter` | with an `iter` that Verus reads, bare verifies | *ran* `b4` |
| `last` (63) | read, but bare fails: two overflow errors in the `map` closure (`i * 64`, and `63 - leading_zeros` since `w != 0` is not known there) | a `requires` on the closure does not help: `find`'s contract does not hand it on ("precondition not satisfied"). Needs a loop, or a trusted entry | *ran* `a6`, `d2` |
| `iter` (73) | refused (`FlatMap`, `flat_map`) | trusted entry as written, and then every reader of it that Verus reads needs the two mark lines of A.1's last-but-one row. `impl Iterator` itself is no obstacle | *ran* `a7`, `b4` |
| `and` (82) | bare verifies | real: not probed | *ran* `a8` |
| `or` (94) | bare verifies, with one bare line on its `for` | real: not probed | *ran* `a9` |
| `andnot` (103) | bare verifies | real: not probed | *ran* `a10` |
| `intersects` (115) | bare verifies | real: not probed | *ran* `a11` |
| `from_cpulist` (121) | refused: 8 items in the first round, then `Pattern`, `FromStr`; after three rounds of declarations it stopped at an error of Verus's trait-conflict checker ("cannot find associated type `A86_Searcher` in trait `T37_Pattern`"). `io::Error::new` cannot be declared, so the `bad` closure would have to become a function with the two mark lines | trusted entry as written. A real contract means a parser over bytes, for which `vstd` has `as_bytes`; not probed | *ran* `a12`, `d4`, `e2` |
| `FromIterator::from_iter` (148) | line accepted; the `for` over `T` fails | verifies as `while let` with `exec_allows_no_decreases_clause` and a `FromIteratorSpecImpl` in the proof file | *ran* `a13`, `b6`, `c1` |
| `Display::fmt` (159) | refused: the `flush` closure assigns to `first`; `write_fmt`; `iter` | with `flush` as a function, `while let`, and `write_fmt` declared: one error left, `hi + 1` may overflow (173), because nothing says `iter` ascends. Verified with a guard added | *ran* `a14`, `d3` twice |
| `Debug::fmt` (189) | bare verifies after the trusted declaration of `Formatter::write_fmt` | nothing more to say about it | *ran* `g1` |
| `thread::current_tid` (`thread.rs` 5) | refused (foreign function) | trusted entry; a declaration of `libc::gettid` was not tried with the real crate | *ran* `f2` |
| `thread::current_cpus` (11) | calls `cpus_of` | trusted entry, or the mark lines on `cpus_of` | *read* |
| `thread::cpus_of` (19), its `flush` (37) | refused: `mem::zeroed`, libc calls and `cpu_set_t`, `write!` on `String` | trusted entry. The run-forming loop (51-63) is the same logic as `Display::fmt` | *ran* `f2` |
| `topology::read_cpulist` (`topology.rs` 38), `read_cpulist_opt` (45), `from_sysfs` (55), `from_sysfs_root` (61) | refused: 10 items in two small shapes (`Path`, `PathBuf`, `join`, `read_to_string`, `read_dir`, `ReadDir`, `DirEntry`, `io::Error`) | trusted entries. The part of `from_sysfs_root` after the reads (88-102: fold, `sibling[cpu]`, `cluster[cpu]`) indexes by what `possible.iter()` gives; its bounds need a contract on `iter` and `last` | *ran* `f3`; lines *read* |
| `spread::spread_cpus` (`spread.rs` 38) | refused (`flat_map`) | trusted entry as written | *ran* `f1` |
| `spread::pack_whole_nodes` (122) | refused (`Ordering::then`, `min_by_key`) | trusted entry as written; `then` can be declared, `min_by_key` cannot | *ran* `f1` |
| `spread::pack_node` (140) | refused (`copied`, `partition`, `Option::or_else`) | trusted entry as written. If rewritten: `fill[g]`, `quota_present[g]` in the `while` at 157 stay in bounds only because the quotas sum to `present.len()`, which is the proven postcondition of `split_even`; so here a bare contract is a real proof | *ran* `f1`; *read* |
| `spread::fill_order` (197) | no refusal in the first round; not taken further. Its three `for` loops run over `CpuSet::iter` | at least the loop problem of A.1 | *ran* `f1` (with `CpuSet` stubbed, without `--no-cheating`) |

Count: 10 bare as written (two of them after one trusted declaration),
3 of those 10 also with a real contract in a probe, 19 not as written.

What the trusted declarations for the 10 would be: `Option::is_some_and`
and `Formatter::write_fmt`, both of std, both in a proof file, both with
`// TRUSTED:`. A `cpuset/proof.rs` does not exist yet; the proof module is
`mod proof;` under `#[cfg(feature = "verify")]`, as in `spread.rs` 31-32.

### A.3 `Drop`, tried on `engine/permit.rs`

*Ran* `b8`, `c4`, `d1`.

- `ConnPermit::new`, `leak`, `record_leaked_connection`,
  `leaked_connections`: bare verifies, given a `verus_spec` line on the
  `static LEAKED_CONNECTIONS` ("cannot find constant" without) and a trusted
  empty declaration of `std::mem::forget`. `Arc<AtomicUsize>` and the
  tuple struct are accepted.
- `Drop::drop` (36-40): the line must be
  `verus_spec(opens_invariants none no_unwind)`. Then the only error is the
  `fetch_sub` call. `vstd` cannot be overridden from here, so under this
  release this `drop` is a trusted entry, or its one line moves into a
  function with the two mark lines.
- A `Drop` whose body is plain arithmetic verifies, and a possible
  underflow in it is reported.

### A.4 Costs that are not per function

- **The trust gate** (`scripts/verus.sh` 46-71) accepts today: a contract
  line, the marker, `mod proof;`, a lemma call whose arguments are plain
  identifiers (`proof::[a-z_]+\([a-z_, ]*\)`). It accepts the bare loop line
  and the `Drop` line. It refuses `verifier::exec_allows_no_decreases_clause`,
  `verus::trusted` and `verifier::external_body` in shipped code (*ran* the
  gate's `awk` on sample lines). Every route above that needs one of them
  needs a change of the gate first.
- **Lemma arguments.** `proof::lemma_set(self, cpu)` passes; an argument
  like `self.words[i]` or `*word` does not match the gate's pattern. The
  probe's lemmas were written to take `self`.
- **Private fields.** See A.1's last row: the choice is between widening
  `CpuSet::words`, or `closed` spec functions with lemmas (not probed).
- **`for` loops.** One bare line per `for` in every function that gets a
  `verus_spec` line: `cpuset.rs` has 5 `for` loops outside tests,
  `spread.rs` 6 outside the two proven functions, `topology.rs` 2,
  `thread.rs` 1 (*read*).

## B. Arithmetic that reaches `unsafe`, outside `engine` and `cpus`

Everything in this section is **read** from the source at the lines given,
except where it says **ran**. No Verus probe was run for B: "what blocks a
contract" applies the classes of the earlier research (`verus-reach.md`) to
what the body contains. Classes: **cell** (reads or writes `Cell`/`RefCell`),
**unsafe** (raw pointer operation: `ptr.add`, `*p`, `from_raw_parts`; no
`vstd` contract, refused until declared), **async**, **trait**, **io**
(syscall, FFI or reactor call), **ext-type** (a field or parameter of a type
from `libc`, `io_uring` or `rdma-mummy-sys`, which Verus needs declared in a
proof file, one `// TRUSTED:` line each).

`Cargo.toml` has no `[profile]` section and so no `overflow-checks`: a
release build wraps on integer overflow, a debug build panics. Where a line
below says "unchecked", that is the difference.

### B.1 Functions whose arithmetic reaches `unsafe`, the kernel or the HCA

"Move only" means: the arithmetic can go into a free `#[inline]` function
over plain integers with no new allocation, lock, atomic or branch; the
caller keeps the pointer operation and the cells.

#### `src/uring/bufring.rs`

| Function (lines) | What is computed | Where it reaches `unsafe` / shared memory | Test that runs it | Blocks a contract as it stands | Move only? |
|---|---|---|---|---|---|
| `BufRing::build` (184-249) | `half = (ring_bytes / 2) & !(PAGE - 1)` (191), `buf_size = half.max(PAGE)` (192), arena size `NBUFS as usize * buf_size` (194, unchecked multiply), sub-buffer offset `i * buf_size` (203), `buf_size as u32` (228, truncation allowed by a clippy `allow` at 227) | `data.ptr.add(i * buf_size)` (203), `FixedBuffer::register(.., ptr, buf_size)` (209), `register_buf_ring` (218) | unit `two_buffers_of_half_size` (638) and every other ring test | io (`Reactor::current`, registrations), unsafe, constructs cells | yes: `fn geometry(ring_bytes: usize) -> usize` (page-aligned, at least one page) and the offset `i * buf_size`. Setup path, not the IO path |
| `BufRing::buf` (280-293) | `(bid & BUF_MASK) as usize * self.buf_size as usize` (289, 292) | `self.data.ptr.add(..)` (292); the pointer goes to `StreamReader` (reader.rs 290, 338) and into the ring entry (314) | every ring test; unit tests of `stream/reader.rs` (408, 506) | unsafe only. Reads plain fields, no cell | yes: `fn buf_offset(bid: u16, buf_size: u32) -> usize` with `ensures r < NBUFS * buf_size` |
| `BufRing::kernel_provide` (297-341) | entry index `(tail & BUF_MASK) as usize` (308), `new_tail = tail.wrapping_add(1)` (317) | `&mut *base.add(idx)` (313), entry `addr`/`len`/`bid` written to memory the kernel reads (314-316), `AtomicU16::from_ptr(tail_ptr).store(new_tail, Release)` (321-323) | unit `register_provide_consume` (529), `buffer_held_until_recv_done_and_all_borrows_released` (648), `recv_done_with_no_borrows_provides_immediately` (721) | cell (`tail`, `pending`, `awaiting`, `recv_off`, `provide_gen`), `RefCell` waker, unsafe (`*p`), one atomic store | yes for `fn slot_and_next(tail: u16) -> (usize, u16)` with `idx < NBUFS`. The SAFETY comment at 310-312 ("the kernel has not been shown slot `idx` yet") is a fact across calls: see B.2 |
| `BufRing::borrow` (382-385), `release` (397-408), `recv_done` (428-435) | `pending[i] + 1`, `pending[i] - 1` (403; an extra release is caught by `debug_assert` only, 399-402, and wraps to `u32::MAX` in release), index `(bid & BUF_MASK) as usize` into `[_; 2]` | the counter decides whether `kernel_provide` runs (405-406, 430-431), that is whether the kernel may refill a buffer a write still reads | unit tests at 648, 678, 721 | cell | the index mask yes; the counter is state across calls, not arithmetic to move |
| `BufRing::recv_off` (414), `recv_advance` (420-423) | running offset `recv_off[i] + len` (422, unchecked; `len` comes from a CQE) | read back at reader.rs 323 and added to the pointer at reader.rs 338 | unit tests of `stream/reader.rs` (408, 506), `enobufs_when_ring_drained_then_rearm` (560) | cell | no arithmetic worth a function; the bound `off + len <= buf_size` is nowhere checked (see `fill_bid` below) |

Other `unsafe` in this file without arithmetic: `AlignedMem::zeroed` (65,
`len.max(1)` at 63), `AlignedMem::drop` (74).

Read, not tested: `build` puts no upper bound on `ring_bytes`. With
`ring_bytes / 2` of 4 GiB or more, the `u32` field `buf_size` (228) holds
the truncated value while the arena was allocated with the full one (194);
`buf()` and the ring entries then use the truncated size. For exactly 8 GiB
the field is 0 and both buffers get the same address and length 0.

#### `src/uring/sendbatch.rs`

`GatherBatch` has no cell. Its fields are a `*mut u8`, integers, a
`Vec<libc::iovec>` and a `Box<libc::msghdr>` (18-40), so the blocker for
every method is **ext-type** (`libc::iovec`, `libc::msghdr`) plus the
`unsafe` named in the row.

| Function (lines) | What is computed | Where it reaches `unsafe` / the kernel | Test that runs it | Blocks | Move only? |
|---|---|---|---|---|---|
| `fits` (150-153) | `arena_used + arena_need <= arena_len`, `iovs.len() + iovs_need <= iov_cap` (unchecked adds) | the only guard before `arena_tail` and `push_arena`; called from `stream/mod.rs` 154, 520 | unit `stream::tests::stage_batch_splits_tag_release_classes` (mod.rs 672); `tests/stream_sender_fallback.rs` | ext-type only | yes: `fn fits(used, need, len, n, n_need, cap) -> bool` |
| `arena_tail` (157-167) | pointer offset `arena_used`, length `arena_len - arena_used` (164) | `self.arena_ptr.add(self.arena_used)`, `slice::from_raw_parts_mut` (162-165) | unit `contiguous_arena_chunks_merge` (282), `short_send_advances_in_place` (294) | unsafe, ext-type | yes: `fn tail(used, len) -> (usize, usize)` with `requires used <= len` |
| `push_arena` (171-180) | `arena_used += len` (173), no comparison with `arena_len` in the body | `self.arena_ptr.add(start)` (175), then `push_raw` (179) puts `ptr, len` in an iovec the kernel reads | same two unit tests | unsafe, ext-type | yes, but the missing fact is a precondition (`arena_used + len <= arena_len`), not a computation |
| `push_raw` (214-231) | end of the last entry `iov_base + iov_len` (221), merge `last.iov_len += len` (223) | `ptr.add` for the comparison (221); the iovec list goes to the kernel through `msghdr()` / `live_iov()` | unit tests at 282, 294, 311 | unsafe fn, unsafe, ext-type | the merge decision yes (`end == ptr`), on addresses as `usize` |
| `live_iov` (195-199) | `&self.iovs[self.live..]` (safe slice), `live.len() as u32` (198) | pointer and count to `ops::send_zc_vec_fixed_raw` (`stream/mod.rs` 571-572) | `tests/stream_sender_fallback.rs` `refused_fixed_buffer_send_goes_on_as_plain_zero_copy` (183) | ext-type | nothing to move |
| `msghdr` (235-239) | `self.iovs[self.live..].as_mut_ptr()`, `msg_iovlen = self.iovs.len() - self.live` (236-237) | the `msghdr` goes to `sendmsg_zc_raw` / `sendmsg_raw` (`stream/mod.rs` 574, 617) | `tests/stream_sender_fallback.rs` (121, 145, 183); `tests/blk_frontend.rs` | ext-type | nothing to move |
| `advance` (244-246) with the free function `advance_iovecs` (262-275) | per entry: `sent < e.iov_len`, `iov_base + sent` (267), `e.iov_len -= sent` (268), `sent -= e.iov_len` (271), `*live += 1` (272) | `e.iov_base.cast::<u8>().add(sent)` (267); the rewritten iovec is what the re-issued send gives the kernel | unit `short_send_advances_in_place` (294), `advance_walks_partial_entry_twice` (311) | unsafe (`ptr.add`), ext-type. It is already a free function over `&mut [iovec]`, `&mut usize`, `usize` | already moved. A contract needs `libc::iovec` declared and either a trusted contract for the pointer step or the loop restated over lengths |

Read, not tested: `push_arena` is a safe `pub fn` and nothing in it or in
`arena_tail` checks `arena_used <= arena_len`; the SAFETY comments at
158-160 and 174 state it as given. A `len` larger than the tail makes
`arena_len - arena_used` (164) underflow on the next `arena_tail` and lets
the iovec name bytes past the arena. The callers in `stream/mod.rs` stage
only after `fits()` (520).

Also in this file, not reaching `unsafe`: `note_payload` (123-126),
`avg_payload` (140-145), which only steer the copy-or-zero-copy choice.
`build` (86-109) has one `unsafe` (`mem::zeroed`, 105) and the clamps
`arena_bytes.max(4096)` (61), `iov_cap.min(UIO_MAXIOV)` (93).

#### `src/uring/fixed.rs`, `ops.rs`, `op.rs`, `reactor.rs`, `mailbox.rs`, `file.rs`

No function in these files computes an index, length or offset with
arithmetic before `unsafe`. What there is:

| File | `unsafe` sites outside tests | Integer handling that reaches the kernel |
|---|---|---|
| `fixed.rs` | 2 `unsafe fn` (40, 88), 3 blocks (47, 68, 94) | none: `ptr`, `len` passed through |
| `ops.rs` | 14 `unsafe fn` (449-968), 2 blocks (295, 334: `OwnedFd::from_raw_fd(fd as RawFd)` on a CQE result) | `buf_len` (136-139): `u32::try_from(buf.len())`, the SQE length of `read_at` (177), `write_at` (194), `recv` (211), `send` (228). A checked conversion in a free function already. Every `*_raw` op passes the caller's `ptr`/`len`/`iov`/`n` through. `result.result as u32 & NOTIF_ZC_COPIED` (724) is a flag test |
| `op.rs` | 2 (64, 144) | `MsgResources::new_send` (61-82) fills two iovecs from `bufs[i].as_ptr()`, `.len()`; `msg_iovlen = 2` |
| `reactor.rs` | 2 `unsafe fn` (683, 841), 6 blocks (458, 468, 548, 691, 729, 857) | slab key to `user_data`: `key as u64` (445), back with `usize::try_from` (630) and a checked `slab.get_mut(key)` (634): a safe lookup, and the key's life is what `Reactor.model` covers. `u32::try_from(n).unwrap_or(u32::MAX)` (541) is the submit count of `enter` (548-555) |
| `mailbox.rs` | 3 (66, 139, 144) | constant length 8 |
| `file.rs` | 1 (57) | constant array length `size_of::<cpu_set_t>() / size_of::<u64>()` (54) |

#### `src/stream/reader.rs`

| Function (lines) | What is computed | Where it reaches `unsafe` | Test that runs it | Blocks | Move only? |
|---|---|---|---|---|---|
| `RingMode::fill_bid` (277-358) | rest of the chunk in hand: `start = cur.off + cur.pos` (284), `len = cur.len - cur.pos` (285, after `cur.pos < cur.len` at 283); new chunk: `len = chunk.len as usize` (317), `off = ring.recv_off(bid)` (323) | `self.ring.buf(cur.bid).add(start)`, `from_raw_parts(.., len)` (289-290); `self.ring.buf(chunk.bid).add(off)`, `from_raw_parts(.., len)` (337-339) | unit `ring_drain_calls_recv_done_not_provide` (408), `ring_matches_classic_byte_stream` (506); **ran**, pass. No file in `tests/` builds a ring reader | async, cell (through `BufRing`), unsafe | yes for `fn rest(off, pos, len) -> (usize, usize)` with `requires pos < len`. The fact the SAFETY comments rest on, `off + len <= buf_size`, is the kernel's and is not checked; checking it would be a new branch on the IO path |
| `StreamReader::consume` (178-190) | `c.pos += n` (182), `cur.pos += n` (187); bound by `debug_assert` only (181, 186) | none directly: in ring mode 283 guards the subtraction at 285; in classic mode the window is a checked slice (268) | `tests/stream_reader.rs` `fill_returns_window_then_consume_advances` (27), `fill_refills_after_full_consume` (83) | not `unsafe`; listed because it feeds 284-285 | n/a |
| `StreamReader::read_direct_vectored` (207-250) | `total = sum of iov_len` (216), `iovs[idx..].as_mut_ptr()`, `msg_iovlen = iovs.len() - idx` (224-225), `done += n` (233), resume loop: `iovs[idx]` (237, checked index), `adv -= v.iov_len`, `idx += 1` (239-240), `iov_base + adv` (243), `v.iov_len -= adv` (244), `done as u32` (249, truncation allowed at 206) | `ops::recvmsg_raw(fd, &raw mut msg)` (229); `v.iov_base.cast::<u8>().add(adv)` (243) | `tests/stream_reader.rs` `read_direct_vectored_scatters_into_segments` (121), `read_direct_vectored_short_on_close` (186); **ran**, pass | async, `unsafe fn`, unsafe, ext-type | yes: the loop at 235-247 is the same walk as `advance_iovecs` in `sendbatch.rs` (262-275), written a second time; as a free function it takes `(&mut [iovec], &mut usize, usize)` |

`ClassicMode::fill` (254-269) has no `unsafe`: `res? as usize` and a checked
slice `&buf[self.pos..self.filled]` (268).

#### `src/stream/mod.rs`

| Function (lines) | What is computed | Where it reaches `unsafe` | Test that runs it | Blocks | Move only? |
|---|---|---|---|---|---|
| `StreamSender::new` (247-291) | `half = usize::from(sqsize) * arena_per_item` (254, unchecked) | `ptr.add(half)` (272): start of the second batch's arena | `tests/stream_sender_fallback.rs` `refused_fixed_buffer_send_goes_on_as_plain_zero_copy` (183, with `sqsize` 1 at 192) | `unsafe fn`, unsafe | yes; setup path |
| `GatherSendBatch::with_pool_arena` (105-123), `new` (87-95) | arena length `n * arena_per_item` (117, 90), iovec cap `n * iovs_per_item + iovs_per_item` (119, 90) | `GatherBatch::from_pool_arena(arena_ptr, len, ..)` (114-121) | same test; `new` by all three tests of that file | `unsafe fn` | yes; setup path |
| `ship_batch` (547-627) | `n as usize` from the send CQE (583, 618) into `gather.advance(n)` (623) | `ops::send_zc_vec_fixed_raw` / `sendmsg_zc_raw` (568-576), `sendmsg_raw` (617) | `tests/stream_sender_fallback.rs` (121, 145, 183); **ran**, pass | async, unsafe | the arithmetic is `advance_iovecs` |

The other 6 `unsafe` lines of the file are these call sites and
declarations. `stage_batch` (508-542) is safe code over `fits()`.

#### `src/rdma/wr.rs`

Already proven (contract lines, checked by `scripts/verus.sh rdma`):
`WrKind::code` (39), `WrKind::from_id` (52), `WrKind::name` (64, bare),
`WrId::new` (89), `WrId::encode` (96), `WrId::decode` (105).

| Function (lines) | What is computed | Where it reaches the HCA | Test that runs it | Blocks | Move only? |
|---|---|---|---|---|---|
| `fill_sges` (124-146) | `take = remaining.min(seg.len)` (136), `sges[n]` (137, checked index into `[_; MAX_SEGS]`), `seg.ptr as u64` (138), `take as u32` (139, truncation allowed at 122), `n += 1`, `remaining -= take` (142-143) | the `ibv_sge { addr, length, lkey }` it writes is what `post_sge_runs` hands to `setup_sge` (202) | **none runs it**: `tests/rdma_reexports.rs` 22 only checks its type; the unit test of the file (256) is the wr_id round trip | no cell, no `unsafe` in the body. ext-type (`ibv_sge`), and `SlotData` with `segs()` (`engine/pool.rs` 80, 198), which no proof file declares (`Seg` is, `pool/proof.rs` 18) | yes: the loop over `&[Seg]` and `len`, writing `(addr, length)` pairs. What a contract could say: `n <= segs.len()`, each `length <= seg.len`, the lengths sum to `min(len, total)` |
| `post_sge_runs` (179-206) | remote address `remote += u64::from(sge.length)` (203, unchecked; `base` comes from the host), last-run test `i + 1 == sges.len()` (190), `sges.len() as u64` (205) | `wr.setup_read(rkey, remote)` / `setup_write` (197-198): an address in the host's memory; `h.setup_sge(lkey, sge.addr, sge.length)` (202) | **none runs it**: type-checked in `tests/rdma_reexports.rs` 31-33 and a `compile_fail` doc test (`src/lib.rs` 222-231) | `unsafe fn`, trait (`G: PostSendGuard`, a trait of `sideway`), ext-type | yes: `fn remote_of(base: u64, lens) -> u64` or the running sum; a contract needs `base + total` not to wrap as a precondition |

`qp_ex_of` (212-218) and `wr_send_with_inv` (233-246): 3 `unsafe` sites, no
arithmetic.

#### `src/rdma/cq.rs`, `stats.rs`, and a glance at `cm.rs`, `verbs.rs`, `listener.rs`

- `cq.rs` `drain_events` (77-102): `count += 1` per event taken (94), then
  `ibv_ack_cq_events(cq, count)` (99). A count that reaches FFI: the comment
  at 73-75 says `ibv_destroy_cq` blocks until every delivered event is
  acked. Blocked by io and unsafe; nothing to move. Run only by
  `rxe_reactor_event_send_recv` (184), which needs an rxe device. The other
  3 `unsafe` sites (50, 61, 86) have no arithmetic.
- `stats.rs`: no `unsafe` at all (0 lines). Its arithmetic is `Cell`
  counters (`post_n` 25-28 with `n as i64`, `complete` 38-41) and the bucket
  of `BatchHist::record` (54-65), a `match` to 0..=5 used as a checked array
  index. Nothing reaches `unsafe` or the HCA. Class: cell. The bucket
  mapping is move-only (`fn bucket(n: usize) -> Option<usize>`).
- `cm.rs` (31 `unsafe` lines, all FFI): no arithmetic. Lengths are checked
  conversions: `u8::try_from(private_data.len())` (264) for
  `rdma_accept`/`rdma_connect`, the same for `rdma_reject` (410),
  `i32::try_from(timeout.as_millis())` (328, 348). One length comes the
  other way: `conn.private_data_len as usize` from librdmacm's event into
  `slice::from_raw_parts` (614-617).
- `verbs.rs`: `register` passes `ptr`, `len` through to `reg_mr` (118-126).
- `listener.rs`: no `unsafe`.

### B.2 Three candidate TLA+ models

How the existing replays get their traces, as far as it matters here
(read): there are no recording hooks in `src/`. `tests/uring_drop_stress.rs`
wraps each op in a `Recorded<T>` and writes, per event, what the public API
shows (`Reactor::pending_ops()`, `Reactor::stats()` at reactor.rs 379, 384,
and the slab key parsed out of the op's `Debug` text, lines 45-72), as a TLA+
module when `IOTGT_TRACE_DIR` is set (75-87). `tests/slotq_trace.rs` does
the same through `SlotArray`'s public accessors under `SLOTQ_TRACES` (1-7).
Integration tests always build the crate with `test-helpers`
(`Cargo.toml` 72). So "observable today" below means: through a public or
`test-helpers` item from `tests/`, or through any private field from a unit
test inside the module.

#### Mailbox (`src/uring/mailbox.rs`, 161 lines)

State: `items: VecDeque<T>` and `closed: bool` under one `Mutex` (18-21,
24), the eventfd counter (the kernel's), the receiver's `read_buf:
Option<Box<[u8]>>` (76), and whether a doorbell read is in flight in the
reactor.

Transitions:

- sender, any thread, `send` (54-70): lock; if `closed` return the value
  (57-58); push (60); unlock; `write(eventfd, 1)` (66-68), result ignored.
- receiver, queue thread, `recv` (99-113), in a loop: `try_recv` (101, lock
  and pop); if empty take `read_buf` (107), submit a read of the eventfd
  (109), await its CQE, put the buffer back (110), go round.
- kernel: the read completes when the counter is not zero and resets it.
- receiver `Drop` (121-133): lock, set `closed`, take the items, unlock,
  drop them.

What a unit test would not find (each needs one interleaving out of many):

1. Lost wake-up between the empty check (101) and arming the read (109)
   against push (60) then write (66). The comment at 104-106 gives the
   argument: the counter stays non-zero. A model checks it for every order
   of the four steps and for several senders, whose writes merge into one
   read.
2. `recv` is not cancellation safe, and nothing in the type says so. If the
   future is dropped while the read is in flight (109), `read_buf` stays
   `None`: the next `recv` on an empty queue panics at 107. The orphaned
   read stays in the kernel and takes the next doorbell. The same loss of
   the buffer happens when the submit at 109 fails (`?` after the buffer
   moved into `read_at`). The two callers in the harness await `recv` in a
   plain loop, not in a `select!` (`harness/mod.rs` 449, 505), so they do
   not drop it; `recv` is `pub`.
3. Close against send: a send that pushes before `Drop` takes the lock
   returns `Ok`, and `Drop` then drops the message (128-131). The doc
   promise (16-17) is "never strand", not "delivered". What the harness
   does with a connection lost this way is outside this file.
4. The write at 66 happens after the unlock, so the receiver can pop the
   item first; the counter then causes one read that finds nothing. Harmless
   by the loop, and a property a model states as "no item left while the
   receiver is parked with the counter at zero".
5. The eventfd is blocking (`EFD_CLOEXEC` only, 139): the comment at 63-65
   rules out counter overflow as unreachable.

Traces: `tests/uring_mailbox.rs` has four tests (9, 25, 49, 56; **ran**,
pass). From outside, a test sees the result of each `send`, the value and
order of each `recv`, and on the queue thread the reactor's counters
(`stats().sqes/cqes/parks`, `pending_ops()`), the same ones the Reactor
replay records. Not observable: `items`, `closed` and the eventfd counter
(no accessor), and the moment between unlock and write inside `send`. A
recorded trace would therefore be sends and receives as atomic events; the
interleavings in 1 and 4 happen inside one call and only the model's own
exploration reaches them. The existing tests place sends with `sleep`
(18, 40, 42), so they record one schedule each.

#### Buffer ring (`src/uring/bufring.rs`, with its reader in `src/stream/reader.rs`)

State per ring: cached `tail: u16` (116) and the kernel's head; per buffer
(two of them): where it is (with the kernel, being filled incrementally,
with the reader, retired and waiting for borrows), `pending` borrows (118),
`awaiting` (121), `recv_off` (126); `provide_gen` (130) and one
`provide_waker` (135). In the reader: the multishot op armed or not, `cur`
chunk, `armed_gen` (reader.rs 71-81).

Transitions:

- kernel: fills the buffer at its head and posts a CQE `(bid, len,
  BUF_MORE, MORE)`; advances the head when the buffer is full (flag clear);
  posts `-ENOBUFS` and ends the multishot when no buffer is provided.
- reader (queue thread), `fill_bid` (reader.rs 277-358): takes a chunk,
  reads `recv_off`, advances it if `buf_more` (323-326); when a chunk
  without `buf_more` is drained calls `recv_done` (300); on `ENOBUFS` drops
  the op and waits for a provide newer than `armed_gen` (347-352); re-arms
  with a new snapshot (308-309).
- `recv_done` (428-435): provide now if `pending == 0`, else set `awaiting`.
- a write, same thread, `borrow` (382-385) and later `release` (397-408),
  which provides if `pending` reaches 0 and `awaiting` is set. In this crate
  the release is `SlotData`'s drop (`engine/pool.rs` 123).
- `kernel_provide` (297-341): write entry `tail & 1`, publish `tail + 1`,
  clear `awaiting`, reset `recv_off`, bump `provide_gen`, wake the waiter.

What a unit test would not find:

1. At most two entries may be between the kernel's head and our tail. The
   write at 313 takes `&mut` to slot `tail & 1` on the ground that the
   kernel has not been shown it (310-312). A buffer provided twice without
   the kernel consuming it in between (a second `recv_done` for a retired
   bid, or `recv_done` and a late `release` both providing) breaks that, and
   nothing in `BufRing` counts outstanding entries. Whether any order of
   reader and write calls can do it is a question over all interleavings of
   `recv_done`, `borrow`, `release` and kernel CQEs.
2. Borrow after retire: `fill_with_bid` returns a window and its bid; a
   write that calls `borrow` (a safe `pub fn`, 382) only after the reader's
   next `fill` has run `recv_done` borrows a buffer the kernel already has
   again. The guard at 302-306 is a `debug_assert` on the provide side and
   cannot see this order.
3. The `ENOBUFS` park: the kernel can post `ENOBUFS` before user space has
   drained the CQEs in front of it; the fix is the arm-time snapshot
   (comment 356-364). `wait_for_provide_does_not_miss_a_reprovide_since_arm`
   (678) pins one order by hand; a model has all of them, with both buffers
   and with borrows held.
4. `recv_off` against the kernel's own offset: advanced at observe time
   only while `BUF_MORE` is set (reader.rs 324-326), reset at provide (328).
   A desync shows as a window at the wrong offset (reader.rs 338), which is
   data corruption, not a crash.
5. One waker slot (135, set at 370): correct only with one waiting task per
   ring, which the module doc states (19-28) and nothing enforces.
6. Teardown order: `Drop` (448-458) unregisters the ring; fixed-buffer
   slots drop before `data` by field order (110-113). That no recv or
   write is still in flight then is the owning connection's contract (204-208).

Traces: from `tests/`, only `kernel_provided_count(bid)` (441-445,
`test-helpers`), `buf_size`, `nbufs`, `buf_index`, and the calls `borrow`
and `release` are reachable; `recv_done`, `recv_advance`, `recv_off`,
`provide_gen` are `pub(crate)`, and `tail`, `pending`, `awaiting` have no
accessor. No file in `tests/` builds a ring reader. The unit tests inside
the crate can read every field: `bufring.rs` 529-734 (8 tests) and
`stream/reader.rs` 408 and 506, of which `ring_matches_classic_byte_stream`
(506) and `enobufs_when_ring_drained_then_rearm` (560) drive a real kernel
ring through fill, drain and re-arm. **Ran**: all 10 pass. So a recorder
written the way `uring_drop_stress.rs` writes one would have to sit in
those unit tests (or the test-only accessors would have to grow), and the
kernel's head is observable to neither: the trace would show our side
(provides, CQEs seen, borrows), with the kernel as the model's free actor.

#### RDMA CM listener (`src/rdma/listener.rs`, `cm.rs`)

State: the CM event channel (librdmacm's queue of events, each unacked
until `rdma_ack_cm_event`); `conns: Vec<ConnSlot>` (73), each a
`WeakIdentifier` and an `Arc<Notify>` stop signal (54-57); per connection
the strong count of its `Identifier` (`Arc<IdentifierInner>`, cm.rs
214-217), whose last drop calls `rdma_destroy_id` (cm.rs 202-209).

Transitions, in `accept` (125-193), on the CM thread:

- `ConnectRequest`: `A::admit` on the private data, adopt the child cm_id
  (134-135). Admitted: prune dead slots (140), push a slot (141-144), ack
  (145), return the `Identifier` to the caller. Not admitted: ack (151),
  `rdma_reject`, drop the id (152-154).
- `Established` and unknown events: ack (162, 187-190).
- `Disconnected`, `Rejected`, `Unreachable`, `ConnectError`,
  `DeviceRemoval`: read the raw id, ack first (177-178), then `take_conn`
  (179, 199-210) removes the slot whose live id has that address and the
  dead ones; on `Disconnected` answer with `rdma_disconnect` (182); fire
  `stop` (184).
- the transport, on a queue thread: drops its `Identifier` at any time,
  which destroys the cm_id when it was the last one. No event tells the
  listener; the slot goes at the next connect request or ending event.
- the host: connects, establishes, rejects the reply, disconnects.

What a unit test would not find:

1. `rdma_destroy_id` waits until every event of the id is acked (comment
   173-176). The destroy can run on a queue thread (transport drops the
   last clone) or on the CM thread (the upgrade in `take_conn` at 201 makes
   it the last holder). Each arm acks before it can drop; a model checks
   that no path holds an unacked event of an id while that id's last clone
   drops, on either thread. A violation is a hang, not a failure.
2. Address reuse. Events carry a raw `rdma_cm_id` pointer that is compared,
   never dereferenced (cm.rs 21-25, `is_raw` 297-299), and only live ids can
   match (listener.rs 196-198). Candidate order: connection A is destroyed
   by its transport, a new request B is adopted at the same address, then an
   ending event that still carries A's pointer arrives: `take_conn` would
   stop B. Whether librdmacm can deliver such an event after
   `rdma_destroy_id` returned was not checked; the module doc says a late
   `TimewaitExit` can (cm.rs 24-25), and that one falls in the `other` arm.
3. Stop before wait: `stop.notify_one()` (184) on a `Notify` keeps one
   permit, so a reap loop that starts waiting later still sees it. That the
   queue waits with `notified()` and not in a way that loses the permit is
   the transport's code, outside this crate.
4. A slot is forgotten only lazily (140, 207): between the transport's drop
   and the next request or ending event the list holds dead entries. Bounded
   by the connections ever live at once; `rxe_listener_rejects_a_request_the_target_dropped`
   (457) checks the count after each round.
5. `accept` is used inside a `select!` (`harness/mod.rs` 126, 1100-1101).
   Its only await is `next_event` (127), and `next_event` (cm.rs 160-184)
   takes an event synchronously and awaits only the poll (175), so a drop at
   the await holds no event. This is by reading; a model would state it as
   "no event is taken and then lost".

Traces: the three unit tests in `listener.rs` (398, 457, 487) drive a real
listener against a host over soft-RoCE and, being in the module, read
`listener.conns.len()` (463, 495) and hold the `stop` signals. They need an
active rxe device and skip without one (doc comments at 396, 455, 485);
**not run** here. There is no recorder and no `test-helpers` accessor for
`conns`; `tests/` has only `rdma_reexports.rs`, a type check. Observable in
those unit tests without changing shipped code: each event the host side
receives (it has its own `CmChannel`), each request the listener hands out,
the slot count, and each `stop`. Not observable: the order of events inside
librdmacm's queue before `accept` takes them, and when the kernel sends
what; the events the listener itself consumes are seen only by their
effects, since `accept` returns only on an admitted request.

### Not checked for B

- No Verus probe was run for any function of B. In particular: whether
  `libc::iovec`, `libc::msghdr` and `ibv_sge` are accepted through an
  `external_type_specification`, and whether a `verus_spec` line on a method
  of `GatherBatch` verifies with them declared, are inferences from the
  earlier research, not results.
- "Move only" was judged by reading. No function was moved, built or
  measured, so "no new branch" and "inlinable" are not confirmed by the
  compiler's output.
- The rxe tests (`rdma/listener.rs`, `rdma/cq.rs`, `rdma/verbs.rs`) were not
  run, and nothing was built with the feature `rdma`.
- The two edge cases read off the code (`ring_bytes` of 8 GiB and more in
  `BufRing::build`; `push_arena` past the arena) were not reproduced in a
  test.
- The address-reuse order for the CM listener (item 2) depends on what
  librdmacm delivers after `rdma_destroy_id`; its source was not read.
- Callers outside this repository (`iotgt-nvme`) were not read: how it
  calls `BufRing::borrow`, `fill_sges`, `post_sge_runs` and
  `GatherBatch::push_arena`, and its tests of them, are unknown here.
- `src/uring/reactor.rs` and `op.rs` were read only at their `unsafe` sites
  and the slab key path, not in full; `src/harness`, `src/backend`,
  `src/queue` and `src/control` are outside the directive and were not
  inventoried.

## C. Trace replay for the Teardown model

All of C is *read* from the files and lines named; nothing was run for it.

### C.1 How the two existing replays are wired

Neither has a hook in `src/`: `grep` for the two environment variables and
for a recorder finds them only in `tests/`. What the tests read is public
API of the crate, plus `Debug` text.

**Slotq.**

- *Recording*, `tests/slotq_trace.rs`: `run(script)` (47-83) makes a
  `SlotArray` of `NSLOTS = 2` and performs one public call per script step
  (53-63). The two async calls, `await_tag` and `await_command`, are polled
  once each by hand with a waker that clears a flag (28-44), so the test
  knows which task is parked. After every call it writes one TLA+ record
  (64-80): `op`, `tag`, `state` of each slot (`a.slot(t).state()`),
  `executing` (`a.executing()`), `free` (`a.free_tags()`), `parked` (the
  recv task, then each slot task), `viol` (`a.violation()`). 3 legal
  scripts (114-145), 20 refused calls (158-176), one more (178-186). With
  `SLOTQ_TRACES` set it writes module `SlotqTraces` with `Traces`, and
  `wrong/SlotqTraces.tla`: the first legal trace with its `begin_respond`
  step removed (151-155, 188-197).
- *Replay module*, `src/engine/Slotq.model/replay/SlotqReplay.tla`:
  `EXTENDS Slotq, SlotqTraces`. `Do(e)` maps each `op` to one action of the
  model (14-23); `ReplayNext` takes that action, restricted to `LegalNext`
  or `RogueNext` by the trace's `legal` flag, and requires `Seen(e)` of the
  new state (35-41). A trace the model cannot follow deadlocks TLC.
  `Replay.cfg`: `NSlots = 2`, `Cmds = {"a"}`.
- *Compared* (`Seen`, 26-33): `state`, `executing`, `Len(free)`, `recv =
  "parked"`, `pc[t] = "parked"`, `violation`. The model's header says the
  same and that the quoted lines are the rest (`Slotq.tla` 27-32).
- *Steps*, `testing/tlc.sh` 73-83: `SLOTQ_TRACES=$tmp cargo test
  --no-default-features --test slotq_trace`; TLC on `SlotqReplay.tla` with
  `$tmp` on the library path must end with "No error has been found"; then
  with `$tmp/wrong` it must end with "Deadlock reached".

**Reactor.**

- *Recording*, `tests/uring_drop_stress.rs`: a `Recorder` (27-87) holds the
  `Rc<Reactor>` and a list of events. `Recorder::op` (57-72) wraps a newly
  built op in `Recorded<T>` and writes a `submit` event with the op's
  number, its slab `key` and whether it is multishot, both parsed out of
  the op's `Debug` text (60-63). `Recorded::poll_with` (104-117) writes a
  `park` event if the last poll was pending, polls, and writes a `poll`
  event with `ready` and `done` (`done` again from `Debug` text, 112).
  `Drop` writes a `drop` event (135-141). Every event carries
  `pending` (`reactor.pending_ops()`, `reactor.rs` 379) and `sqes`, `cqes`,
  `parks` (`reactor.stats()`, 384) as they are after it (45-55). `save`
  (75-86) writes module `Trace` with `SqEntries` and `Recorded` into
  `$IOTGT_TRACE_DIR/<test>/Trace.tla`; 4 tests call it (243, 269, 296, 420).
- *Replay module*, `src/uring/Reactor.model/ReactorTrace.tla`: `EXTENDS
  Reactor, Trace`, with three counters of its own (`sqes`, `cqes`,
  `parks`). `Event` (44-65) takes one recorded event as `Submit`,
  `PollSingle`/`PollNext` or `Drop` of the model and compares. `Hidden`
  (67-74) lets the model take what the test cannot see (`Enter`, `Reap`,
  the kernel's `KComplete`/`KMore`), only in front of a `park` event and
  no further than that event's counters. The model's constants come from
  the trace (`trace/*.cfg`: `Ops <- TraceOps`, `Keys <- TraceKeys`, ..).
- *Compared*: the slab key of each submit (49), `Ready(op) = ev.ready`
  and `fut' = "done"` against `ev.done` (53-54), the number of non-empty
  slab entries against `pending` (62), and `sqes`, `cqes`, `parks` (63-65).
- *Steps*, `testing/tlc.sh` 85-104: `IOTGT_TRACE_DIR=$tmp/traces cargo test
  --no-default-features --test uring_drop_stress`; for each trace directory
  and each of `trace/Replay.cfg`, `FreedAtDrop.cfg`, `KeyReused.cfg`: with
  `Replay.cfg` TLC must report "Invariant Unfinished is violated" (a run
  reached the last event); with the other two, which falsify the recording
  through `Change` (22-31), it must report no error (no run reaches it).

Both replays also have a negative control: a wrong trace, or a falsified
one, that must be refused. Integration tests are built with the feature
`test-helpers` in any case (`Cargo.toml` 72, the crate as its own
dev-dependency), so "only under `test-helpers`" costs a replay nothing.

### C.2 `Teardown.model`: variables and actions

`src/queue/Teardown.model/Teardown.tla` extends `Slotq` (53) and adds 11
variables (57-71). Its header says "Nothing replays the Rust against the
model" (42-43).

| Variable | Stands for | Observable from a test in `tests/` today? |
|---|---|---|
| `work` | `SendList::work` (`engine/slotq.rs` 470) | **No.** No length accessor; `try_next` (506) pops. A sender written by the test sees each item as it takes it, so the order is seen, the length is not |
| `sendWaker` | `SendList::waker` (471) | **No.** No accessor, not in `Debug` |
| `sendClosed` | `SendList::closed` (475) | Yes, as text: `Debug` prints `closed` (478-484). Also by effect: `poll_next` gives `None` (518-519) |
| `sender` | synth: where the send loop is | Yes: the sender is the test's own future (`echo_sender`, `tests/queue_lifecycle.rs` 140-149). `SendList::poll_next` is public (514), so a recording sender sees `Some`, `None` and `Pending` of each poll, and its own return or panic |
| `cur` | synth: the reply in hand | Yes: the same sender |
| `freePages` | `BufPool::free_pages` | Yes: `free_pages()` (`engine/pool.rs` 548), reached through `q.core().slots().pool()` (`queue/mod.rs` 190, `engine/queue.rs` 200, `slotq.rs` 245) |
| `held` | synth: slot `t` holds a lease | In part: `exec` is the test's closure and knows what `lease_await` returned (as `pool_waiter_does_not_hold_up_teardown` logs, 918-925); `freePages` shows the release |
| `poolClosed` | `BufPool::closed` | Yes, as text: `Debug` prints `closed` (`pool.rs` 356-364). No accessor |
| `ex` | synth: where `exec` of slot `t` is | In part: `exec` is the test's closure, so start and return are seen. `lease` against `leaseParked` needs the test to poll `BufPool::alloc_await` (612) itself; inside `SlotArray::lease_await` (`slotq.rs` 260) the poll is not seen |
| `td` | synth: where `shutdown` is | **Only at three points**: each `unwedge` call (`teardown.rs` 109, 121) and the returned `Teardown` (133-142). `shutdown` closes the pool, may pass the first wait, closes the send list and calls `unwedge(Signal)` inside one poll (106-109), so `q1`, `close` and `signal` cannot be told apart from outside except through `poolClosed` and `sendClosed` read inside the callback |
| `unwedge` | synth: the last `unwedge` call | Yes: the callback is the test's (as in `stuck_sender_is_aborted_after_the_grace`, 570-578) |

Of the variables of `Slotq` that the model keeps: `state`, `executing`,
`free` and `violation` are observable as in `slotq_trace.rs`. `pc` (the
slot task parked or not) is **not**: here the slot tasks are
`slot_loop`, spawned inside the crate by `Queue::start`
(`queue/slots.rs` 12-33, `queue/mod.rs` 213-220), not futures the test
polls. `recv` is observable only if the test polls `await_tag` itself;
`queue_lifecycle.rs` uses `claim_tag` (217).

| Action (`Teardown.tla`) | Rust | Seen from the test as |
|---|---|---|
| `TRecv` (121) | the test's own `claim_tag`/`submit` | its own call |
| `TSlotPoll(t)` (128) | `slot_loop` polls `await_command` (`slots.rs` 44) | only when it returns a command: `exec` starts. A poll that parks is hidden |
| `LeasePoll(t)` (136) | one poll of `alloc_await` (`pool.rs` 612-622) | `free_pages()` after it; the parked case only if the test polls `alloc_await` itself |
| `TSlotRespond(t)` (150) | `exec` returns, `begin_respond`, `send.push` (`slots.rs` 45-51) | `exec` returning is the test's; `begin_respond` and `push` follow inside the crate with no await between, visible after as `state = Responding` |
| `SenderPoll` (166) | `SendList::poll_next` (514-523) | the test's sender |
| `SendOk` (183) | `release_tag` (`slotq.rs` 435), which frees the lease | the test's sender; `free_pages()` |
| `SendFail` (196), `SenderPanic` (203) | the sender returns early or panics | the test's sender (`panicked_sender_leaks`, 630) |
| `TdStart` (218), `TdQ1` (225), `TdClose` (231) | `teardown.rs` 106-108 | hidden, see `td` above |
| `TdSignal` (238) | `unwedge(Signal)` (109) | the callback |
| `TdGrace` (245) | 118-122 | the `Abort` callback if it comes; hidden if it does not |
| `TdFinish` (253) | 127-142 | the returned `Teardown`, with `executing`, `sender_running`, `sender_panicked` of `Leaked` |
| `TdTick` (263) | a `quiesce` tick (`teardown.rs` 217-226) | hidden, and no state changes |

So a replay in the manner of `ReactorTrace.tla` (recorded events plus
hidden steps that TLC searches for) fits; one in the manner of
`SlotqReplay.tla` (every step recorded) does not, because the test does not
make every step. What it would take, each item read off the two existing
replays:

1. A recording test: a queue whose `exec`, sender and `unwedge` are
   recorders, and one record per event with `state` of each slot,
   `executing`, `free_tags()`, `free_pages()`, the two `closed` flags from
   `Debug` text, and the sender's and each exec's own position.
   `tests/queue_lifecycle.rs` has the scenarios (drain 382, late exec 422,
   wedged exec 484, wedged sender 522, abort after grace 553, panicked
   sender 630, parked lease 907) but no recorder; its execs use `sleep` and
   gates, so each test is one schedule.
2. A module `TeardownTrace.tla` next to the model: `Event` for the seen
   steps, `Hidden` for `TSlotPoll` that parks, `TdStart`, `TdQ1`,
   `TdClose`, `TdGrace` without abort, and the wakes.
3. A third block in `testing/tlc.sh` (the two replay blocks, 73-104, are
   written out per model, not generic), with a wrong or falsified trace
   that must be refused.
4. The model's constants: every `.cfg` has `NSlots = 2`, `Pages = 1`, and
   each lease takes one page (`Teardown.tla` 55). `queue_lifecycle.rs` runs
   `sqsize` 4 or 8 and a pool of 4 pages (`POOL_BYTES`, 32), and
   `pool_waiter_does_not_hold_up_teardown` leases all 4 at once. A recorded
   test has to use the model's sizes, or the constants come from the
   trace as in `trace/Replay.cfg`.
5. Things the model leaves out that the existing tests do (`Teardown.tla`
   26-38): a queue dropped without `shutdown` (314, 456), a cancelled or
   unpolled `shutdown` (760, 789), no sender task (the `with_sender =
   false` half of 907), the poison hook (856, 889). Traces of those tests
   are not behaviours of the model as it is.

Not observable without a change of shipped code, even under
`test-helpers`: the length of `work`, `sendWaker`, `pc`, and the waiters of
the pool. Each would be a read-only accessor of the kind `bufring.rs` has
for `kernel_provided_count` (439-445).

### C.3 Rust that only the Teardown model covers

By the `\* src:` quotes of `Teardown.tla` and the "Left out" list of
`Slotq.tla` (22-25: "the send list, waiting for pool pages and teardown:
they are in ../../queue/Teardown.model"). `Reactor.model` names none of
these.

| Function | File:line | Action that quotes it |
|---|---|---|
| `SendList::new` | `engine/slotq.rs` 489 | `TInit` (78-80) |
| `SendList::push` | 498 | `Push`, `WakeSender` (102-111) |
| `SendList::poll_next`, and `next` around it | 514, 527 | `SenderPoll` (166-180) |
| `SendList::close` | 534 | `TdClose` (231-236) |
| `BufPool::alloc_await` | `engine/pool.rs` 612 | `LeasePoll` (136-147) |
| `BufPool::close` | 634 | `TdStart` (218-223), `WakeLeases` (114) |
| the counter and the wake in `free_segs`; the counter in the lease path | `pool.rs` 654, 658; 563 | `SendOk` (189-191), `LeasePoll` (139) |
| `set_data` in `lease_await` and its siblings; `release_data` in `release_tag` | `slotq.rs` 263, 278, 295; 442 | `LeasePoll` (140), `SendOk` (188) |
| `send.push(work)` in `slot_loop` | `queue/slots.rs` 51 | `TSlotRespond` (155). The rest of `slot_loop` is in `Slotq` too |
| `Queue::shutdown` | `queue/teardown.rs` 95-144 | `TdStart` .. `TdFinish` |
| `Queue::drained` | 148 | `Drained` (99) |

In the same files and in no model: `SendList::try_next` (`slotq.rs` 506),
`Sender::running` and `detach` (`teardown.rs` 187, 207; the model has
`SenderRunning` as a fact, not the join), `quiesce` (217; time is left
out), `Queue::release` (156) and `leak` (`queue/mod.rs` 250; `TdFinish`
only names them), `Queue::drop` (264), `Queue::install`, `start`,
`spawn_sender`, and `queue/arena.rs`.

## Not verified

Section B ends with its own list. For A and C:

- Nothing was run on this crate's `src/`. Every Verus result is a probe
  file with the function's text copied in; `spread.rs` (`f1`) was probed
  with `CpuSet` replaced by stubs and without `--no-cheating`.
- Only `e3` was repeated under `cargo verus focus`; the others ran under
  `verus` directly with the same flags.
- Real contracts were probed for `set`, `clear` and `test` only, and with
  `CpuSet::words` made `pub`. Not probed: real contracts for `new`,
  `is_empty`, `and`, `or`, `andnot`, `intersects` (through `zip`, `map`,
  `collect` and their closure contracts), `weight` (what `nat_count_ones`
  lets one say), `first`/`last`; a `View` of `CpuSet` as a set; `closed`
  spec functions with lemmas for the private field; proof tests and twins.
- Why a `for` over a lawful opaque iterator still fails its invariant was
  not found (`c3`, `e1`, `e4`). It may have a cure I did not find.
- That `flat_map`, `min_by_key`, `partition` and `copied` cannot be
  declared is inferred from `sum`, which was tried three ways. `Option::
  or_else` and `Ordering::then` were seen refused and not declared.
- `from_cpulist` was left at the third round of declarations; whether a
  fourth gets through is unknown. No byte-wise parser was written.
- `thread.rs` was probed with a local `extern "C"` block, not with the
  `libc` crate; `cpu_set_t`, `sched_getaffinity`, `CPU_COUNT`, `CPU_ISSET`
  and `sysconf` were not probed. `fmt::Write::write_fmt` on `String` was
  seen refused and not declared.
- `topology.rs` was probed in two cut-down shapes, not function by
  function. `fill_order`, `pack_node` and `pack_whole_nodes` were not
  taken past the first round of refusals, so their index and overflow
  obligations are read, not run.
- The `Drop` probes used the shape of `ConnPermit`, in a file of their own.
  Whether a wrapper function with the two mark lines around `fetch_sub`
  verifies inside a `drop` was not run (the marks were run only on a plain
  function, `f4c`, `f4d`).
- No Verus issue tracker, release note or later release was consulted.
- For C nothing was built or run: no recorder, no `TeardownTrace.tla`, no
  TLC run. That the hidden steps keep TLC's search small enough for a
  recorded teardown is not known. `testing/tlc.sh` was not run.
- Line numbers are those of commit `f6ec274`.
