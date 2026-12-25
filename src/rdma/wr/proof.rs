//! What Verus proves about [`WrId`]. Only the feature `verify` compiles this
//! file; `scripts/verus.sh rdma` runs the proofs.
#![allow(dead_code, reason = "only Verus reads the proof tests")]

use super::{WrId, WrKind};
use vstd::pervasive::runtime_assert;
use vstd::prelude::*;

verus! {

/// The class byte of `kind`.
pub open spec fn code(kind: WrKind) -> u64 {
    match kind {
        WrKind::Recv => 1,
        WrKind::Send => 2,
        WrKind::Write => 3,
        WrKind::Read => 4,
    }
}

/// The class that bits 40..48 of `id` name, or `None` for an unknown one.
pub open spec fn kind_of(id: u64) -> Option<WrKind> {
    match (id >> 40) & 0xff {
        1 => Some(WrKind::Recv),
        2 => Some(WrKind::Send),
        3 => Some(WrKind::Write),
        4 => Some(WrKind::Read),
        _ => None,
    }
}

/// The raw id of `w`: its class byte from bit 40 on, its tag in the low 32 bits.
pub open spec fn packed(w: WrId) -> u64 {
    (code(w.kind) << 40) | w.low as u64
}

/// What the raw `id` stands for: nothing if its class byte is unknown.
pub open spec fn unpacked(id: u64) -> Option<WrId> {
    match kind_of(id) {
        Some(kind) => Some(WrId { kind, low: (id & 0xffff_ffff) as u32 }),
        None => None,
    }
}

/// Unpacking what was packed gives it back.
pub proof fn round_trip(w: WrId)
    ensures
        unpacked(packed(w)) == Some(w),
{
    let (class, low) = (code(w.kind), w.low as u64);
    assert(((class << 40 | low) >> 40) & 0xff == class && (class << 40 | low) & 0xffff_ffff == low)
        by (bit_vector)
        requires
            class <= 4,
            low <= 0xffff_ffff,
    ;
}

// The proof tests. Verus derives each answer from the contracts alone. Each
// has a twin `refute_*` with the wrong answer, which Verus must reject.

fn every_id_round_trips(kind: WrKind, low: u32) -> (back: Option<WrId>)
    ensures
        back == Some(WrId { kind, low }),
{
    WrId::decode(WrId::new(kind, low).encode())
}

#[cfg(pdd_refute)]
fn refute_every_id_round_trips(kind: WrKind, low: u32) -> (back: Option<WrId>)
    ensures
        back == Some(WrId { kind, low: 0 }),
{
    WrId::decode(WrId::new(kind, low).encode())
}

fn legacy_layout() {
    let id = WrId::new(WrKind::Send, 7).encode();
    assert(2u64 << 40 | 7 == 0x200_0000_0007) by (compute);
    runtime_assert(id == 0x200_0000_0007);
}

#[cfg(pdd_refute)]
fn refute_legacy_layout() {
    let id = WrId::new(WrKind::Send, 7).encode();
    assert(2u64 << 40 | 7 == 0x200_0000_0007) by (compute);
    runtime_assert(id == 0x100_0000_0007);
}

/// Every id whose class byte is not one of the four.
fn unknown_class(id: u64) -> (decoded: Option<WrId>)
    requires
        (id >> 40) & 0xff == 0 || (id >> 40) & 0xff > 4,
    ensures
        decoded is None,
{
    WrId::decode(id)
}

#[cfg(pdd_refute)]
fn refute_unknown_class(id: u64) -> (decoded: Option<WrId>)
    requires
        (id >> 40) & 0xff == 0 || (id >> 40) & 0xff > 4,
    ensures
        decoded is Some,
{
    WrId::decode(id)
}

} // verus!
