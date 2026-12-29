//! Runtime feature probing for the running kernel.

use std::io;

use io_uring::{IoUring, Probe, opcode};

use crate::uring::common::Features;

/// Probe the running kernel.
pub fn probe() -> io::Result<Features> {
    let defer_taskrun = IoUring::<io_uring::squeue::Entry>::builder()
        .setup_single_issuer()
        .setup_defer_taskrun()
        .build(8)
        .is_ok();

    let ring = IoUring::new(8)?;
    let mut probe = Probe::new();
    ring.submitter().register_probe(&mut probe)?;

    let buf_ring = probe.is_supported(opcode::ProvideBuffers::CODE);
    let recv_multi = probe.is_supported(opcode::RecvMulti::CODE);

    Ok(Features {
        defer_taskrun,
        recv: probe.is_supported(opcode::Recv::CODE),
        send: probe.is_supported(opcode::Send::CODE),
        sendmsg: probe.is_supported(opcode::SendMsg::CODE),
        send_zc: probe.is_supported(opcode::SendZc::CODE),
        sendmsg_zc: probe.is_supported(opcode::SendMsgZc::CODE),
        accept: probe.is_supported(opcode::Accept::CODE),
        accept_multi: probe.is_supported(opcode::AcceptMulti::CODE),
        read: probe.is_supported(opcode::Read::CODE),
        write: probe.is_supported(opcode::Write::CODE),
        readv: probe.is_supported(opcode::Readv::CODE),
        writev: probe.is_supported(opcode::Writev::CODE),
        readv_fixed: probe.is_supported(opcode::ReadvFixed::CODE),
        writev_fixed: probe.is_supported(opcode::WritevFixed::CODE),
        fsync: probe.is_supported(opcode::Fsync::CODE),
        fallocate: probe.is_supported(opcode::Fallocate::CODE),
        timeout: probe.is_supported(opcode::Timeout::CODE),
        async_cancel: probe.is_supported(opcode::AsyncCancel::CODE),
        buf_ring,
        recv_multi,
    })
}
