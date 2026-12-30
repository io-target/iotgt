//! RAII ownership of one io_uring fixed-buffer table slot.

use std::rc::Rc;

use crate::reactor::Reactor;
use crate::register_error::RegisterError;

/// A registered fixed-buffer slot on the registering thread's reactor,
/// released (kernel pin cleared, index returned to the free list) on drop.
///
/// Holds its own `Rc<Reactor>` like [`crate::bufring::BufRing`]: `QueueRuntime::drop`
/// clears the thread-local reactor before the runtime's fields drop, so an
/// unregister routed through the thread-local would silently do nothing.
///
/// The index is valid only on the reactor that minted it; the guard is
/// `!Send` (it holds an `Rc`), so it can never reach another thread's ring.
///
/// [`FixedBuffer::leak`] is the teardown-timeout path, where the kernel may
/// still be using the pinned memory. Do not `mem::forget` the guard: that
/// would also leak its `Rc<Reactor>`, and with it the thread's whole ring.
pub struct FixedBuffer {
    reactor: Rc<Reactor>,
    idx: u16,
}

impl std::fmt::Debug for FixedBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FixedBuffer")
            .field("index", &self.idx)
            .finish_non_exhaustive()
    }
}

impl FixedBuffer {
    /// Pin `ptr..ptr+len` as one fixed buffer on `reactor`.
    ///
    /// # Safety
    ///
    /// As [`register_fixed_buffer`].
    pub(crate) unsafe fn register(
        reactor: &Rc<Reactor>,
        ptr: *mut u8,
        len: usize,
    ) -> Result<FixedBuffer, RegisterError> {
        // SAFETY: the caller's contract is `register_buffer`'s: the range
        // outlives the guard, whose drop is the unregister.
        let idx = unsafe { reactor.register_buffer(ptr, len) }?;
        Ok(FixedBuffer {
            reactor: Rc::clone(reactor),
            idx,
        })
    }

    /// The fixed-buffer table index, for `READV_FIXED`/`WRITEV_FIXED`. A plain
    /// `u16`, as the kernel takes it, and it stays one.
    pub fn index(&self) -> u16 {
        self.idx
    }

    /// Consume the guard WITHOUT unregistering: the kernel slot stays pinned
    /// and the index stays out of the free list, but the `Rc<Reactor>` is
    /// released. This is the teardown-timeout path; the registration lives
    /// until the ring closes when its thread exits.
    pub fn leak(self) {
        let this = std::mem::ManuallyDrop::new(self);
        // SAFETY: `this` is never used or dropped again, so the `Rc` is read
        // out exactly once and dropped here; `Drop::drop` (the unregister) is
        // skipped by `ManuallyDrop`.
        drop(unsafe { std::ptr::read(&this.reactor) });
    }
}

impl Drop for FixedBuffer {
    fn drop(&mut self) {
        self.reactor.unregister_buffer(self.idx);
    }
}

/// Pin `ptr..ptr+len` as one fixed buffer on the current thread's reactor.
/// `Ok` means `READV_FIXED`/`WRITEV_FIXED` are usable against it.
///
/// # Errors
///
/// [`RegisterError::NoReactor`] without a reactor on this thread,
/// [`RegisterError::TableFull`] with every slot claimed,
/// [`RegisterError::Refused`] with the kernel's errno if it refuses this
/// buffer (`ENOMEM` past `RLIMIT_MEMLOCK`) or refused the table at ring
/// setup, [`RegisterError::Unsupported`] if it lacks the ops.
///
/// # Safety
///
/// `ptr..ptr+len` must stay valid, unmoved and not freed until the guard is
/// dropped (and forever if the guard is [`FixedBuffer::leak`]ed), because the
/// kernel may DMA into it. All ops naming the index must have drained
/// before the guard is dropped. If a fixed read will name the index, the range
/// must also be writable, and no Rust reference may cover the bytes that the
/// kernel writes while that op is in flight.
pub unsafe fn register_fixed_buffer(
    ptr: *mut u8,
    len: usize,
) -> Result<FixedBuffer, RegisterError> {
    let reactor = Reactor::current().map_err(|_| RegisterError::NoReactor)?;
    // SAFETY: the caller's contract is the same.
    unsafe { FixedBuffer::register(&reactor, ptr, len) }
}

/// Free slots left in the current thread's fixed-buffer table; 0 with no
/// reactor or no table.
pub fn fixed_buffers_free() -> usize {
    Reactor::current().map_or(0, |r| r.fixed_buffers_free())
}

#[cfg(test)]
mod tests {
    use super::register_fixed_buffer;
    use crate::{QueueRuntime, RingConfig};

    // A `FixedBuffer` guard returns its table slot on drop: churn far past the
    // table size without leaking.
    #[test]
    fn fixed_buffer_guard_returns_slot_on_drop() {
        let rt = QueueRuntime::new(RingConfig::default()).unwrap();
        rt.block_on(async {
            if rt.reactor().fixed_buffer_table().is_err() {
                eprintln!("kernel lacks fixed buffers; skipping");
                return;
            }
            let mut buf = vec![0u8; 4096];
            let base = rt.reactor().fixed_buffers_free();
            for _ in 0..200 {
                // SAFETY: `buf` outlives the guard, which is dropped each iteration.
                let g = unsafe { register_fixed_buffer(buf.as_mut_ptr(), buf.len()) }
                    .expect("slot available");
                drop(g);
            }
            assert_eq!(rt.reactor().fixed_buffers_free(), base);
        });
    }

    // `leak()` keeps the kernel slot pinned (index not returned) but releases the
    // guard's reactor reference, unlike `mem::forget`.
    #[test]
    fn leaked_fixed_buffer_keeps_slot_and_releases_reactor() {
        let rt = QueueRuntime::new(RingConfig::default()).unwrap();
        rt.block_on(async {
            if rt.reactor().fixed_buffer_table().is_err() {
                eprintln!("kernel lacks fixed buffers; skipping");
                return;
            }
            // Leaked on purpose: the registration must outlive the guard.
            let buf: &'static mut [u8] = Box::leak(vec![0u8; 4096].into_boxed_slice());
            let strong = rt.reactor_refs();
            let base = rt.reactor().fixed_buffers_free();
            // SAFETY: `buf` is leaked, so it outlives the leaked registration.
            let g = unsafe { register_fixed_buffer(buf.as_mut_ptr(), buf.len()) }
                .expect("slot available");
            assert_eq!(rt.reactor_refs(), strong + 1);
            g.leak();
            assert_eq!(rt.reactor().fixed_buffers_free(), base - 1);
            assert_eq!(rt.reactor_refs(), strong);
        });
    }
}
