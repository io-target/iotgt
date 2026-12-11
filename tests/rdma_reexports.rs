//! A frontend names the verbs types in `iotgt::rdma`'s API through
//! `iotgt::rdma::{sideway, rdma_mummy_sys}`, with no dependency of its own.
//! Each coercion below type-checks only if the re-exported path is the very
//! type iotgt's signature uses, so a missing or mismatched re-export fails
//! to compile. Nothing here needs an RDMA device.
#![cfg(feature = "rdma")]

use std::io;
use std::ptr::NonNull;

use iotgt::engine::pool::{MAX_SEGS, SlotData};
use iotgt::rdma::rdma_mummy_sys::{ibv_qp_ex, ibv_sge, rdma_cm_id};
use iotgt::rdma::sideway::ibverbs::completion::{CompletionChannel, GenericCompletionQueue};
use iotgt::rdma::sideway::ibverbs::queue_pair::GenericQueuePair;
use iotgt::rdma::{cm, cq, wr};

#[test]
fn rdma_api_types_resolve_through_the_reexports() {
    let _: fn(&GenericCompletionQueue) -> io::Result<()> = cq::arm;
    let _: fn(&CompletionChannel, &GenericCompletionQueue) -> io::Result<u32> = cq::drain_events;
    let _: fn(&GenericQueuePair) -> io::Result<NonNull<ibv_qp_ex>> = wr::qp_ex_of;
    let _: fn(&SlotData, usize, u32, &mut [ibv_sge; MAX_SEGS]) -> usize = wr::fill_sges;
    let _: fn(&cm::Event) -> *mut rdma_cm_id = cm::Event::raw_id;
}
