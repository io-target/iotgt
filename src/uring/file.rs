//! A backend's open file, as the fixed-file tables identify it.

use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::uring::reactor::Reactor;

/// Bumped each time a [`BackendFile`] is dropped, in any thread. A reactor
/// that sees it move looks for closed files in its own fixed-file table.
static CLOSED_FILES: AtomicU64 = AtomicU64::new(0);

/// The current value of [`CLOSED_FILES`]. Every file whose drop it counts
/// reads as closed afterwards.
pub(in crate::uring) fn closed_files() -> u64 {
    CLOSED_FILES.load(Ordering::Acquire)
}

struct FileState {
    /// `Some` until dropped.
    fd: Option<OwnedFd>,
    closed: AtomicBool,
}

impl FileState {
    fn fd(&self) -> &OwnedFd {
        self.fd.as_ref().expect("taken only in drop")
    }
}

impl Drop for FileState {
    /// Close the fd, but not on a queue thread. A close can take long (a
    /// buffered block device writes back its page cache, a deleted file
    /// frees its blocks), and a queue thread has connections to serve.
    fn drop(&mut self) {
        let fd = self.fd.take();
        if Reactor::on_this_thread() {
            // If no thread can be started, this drops the closure, and so
            // closes the fd here.
            let _ = std::thread::Builder::new()
                .name("iotgt-close".into())
                .spawn(move || {
                    unpin_current_thread();
                    drop(fd);
                });
        }
    }
}

/// Let the current thread run on every CPU its cpuset allows: a new thread
/// inherits the affinity of the one that started it, here a queue thread
/// pinned to its own core. Best effort.
fn unpin_current_thread() {
    let all = [u64::MAX; size_of::<libc::cpu_set_t>() / size_of::<u64>()];
    // SAFETY: 0 names the calling thread; `all` is a readable CPU mask of
    // the size given, aligned at least as a `cpu_set_t` is.
    let _ = unsafe { libc::sched_setaffinity(0, size_of_val(&all), all.as_ptr().cast()) };
}

/// What a reactor keeps of a file it has registered: enough to recognize
/// the file, and to learn that it was dropped. It also keeps the fd open: a
/// reactor clears its slot first and drops this after, so that the last
/// close is [`FileState`]'s and not the ring's.
pub(in crate::uring) struct FileId(Arc<FileState>);

impl FileId {
    /// Whether this is `file`'s id. Compares addresses: this reference keeps
    /// the allocation alive, so no later file can have the same one.
    pub(in crate::uring) fn is(&self, file: &BackendFile) -> bool {
        Arc::ptr_eq(&self.0, &file.0)
    }

    /// Whether the [`BackendFile`] has been dropped.
    pub(in crate::uring) fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::Relaxed)
    }
}

/// An open file that disk ops may address through each queue thread's
/// fixed-file table (see [`Reactor::fixed_file_index`]).
///
/// A table slot belongs to one `BackendFile`, not to its fd number, which
/// the kernel gives to another file once this one is closed. Each reactor
/// that registered the file also holds it open. After the `BackendFile` is
/// dropped, in any thread, a reactor releases it when it next parks with no
/// abandoned disk op in flight (an idle queue thread parks at least once a
/// second). Whoever lets go last closes the fd, and a queue thread does so
/// on a short-lived thread.
///
/// [`Reactor::fixed_file_index`]: crate::uring::Reactor::fixed_file_index
pub struct BackendFile(Arc<FileState>);

impl BackendFile {
    /// Take ownership of `fd`: an `OwnedFd`, or a file that converts into
    /// one.
    pub fn new(fd: impl Into<OwnedFd>) -> BackendFile {
        BackendFile(Arc::new(FileState {
            fd: Some(fd.into()),
            closed: AtomicBool::new(false),
        }))
    }

    pub(in crate::uring) fn id(&self) -> FileId {
        FileId(Arc::clone(&self.0))
    }
}

impl Drop for BackendFile {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::Relaxed);
        // Release, paired with the Acquire in `closed_files`: a reactor that
        // sees this count also sees the store above.
        CLOSED_FILES.fetch_add(1, Ordering::Release);
    }
}

impl AsFd for BackendFile {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.fd().as_fd()
    }
}

impl AsRawFd for BackendFile {
    fn as_raw_fd(&self) -> RawFd {
        self.0.fd().as_raw_fd()
    }
}

impl std::fmt::Debug for BackendFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("BackendFile")
            .field(&self.as_raw_fd())
            .finish()
    }
}
