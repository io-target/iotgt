//! What this driver can do.

use std::io;

use crate::uring::common::Features;

/// What iotgt can do on this driver. It does not depend on the kernel.
pub fn probe() -> io::Result<Features> {
    Ok(Features {
        // Only what the phase-1 check asks for: this driver has no such ring.
        defer_taskrun: true,
        recv: true,
        send: true,
        sendmsg: true,
        send_zc: false,
        sendmsg_zc: false,
        accept: true,
        accept_multi: true,
        read: true,
        write: true,
        readv: true,
        writev: true,
        readv_fixed: true,
        writev_fixed: true,
        fsync: true,
        fallocate: true,
        timeout: true,
        async_cancel: true,
        buf_ring: false,
        recv_multi: false,
    })
}
