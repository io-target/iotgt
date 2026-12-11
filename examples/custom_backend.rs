//! A storage backend defined by the frontend, next to the built-in ones.
//!
//! `iotgt::engine::backend::Backend` is an open trait: the library's null, memory
//! and file backends are ordinary implementations of it, and a frontend
//! can add its own. This example
//!
//! 1. implements `PatternBackend`, a synthetic check device: every 8-byte
//!    word of a block reads back as that block's LBA, and a write must
//!    carry exactly that pattern, so misdirected or corrupted IO fails;
//! 2. serves it beside the built-in backends through the frontend's own
//!    enum, `Namespace` (`AnyBackend` is closed, and the trait is not
//!    dyn-compatible, so an enum is how one frontend mixes kinds);
//! 3. drives a few IOs through each on a queue-thread runtime, the way a
//!    frontend's slot tasks would.
//!
//! Run:   cargo run --example custom_backend
//! Check: cargo test --example custom_backend (plain `cargo test` runs
//!        these checks too: the example is `test = true` in Cargo.toml)

use std::sync::Arc;

use iotgt::backend::{AnyBackend, MemoryBackend};
use iotgt::engine::backend::{Backend, BackendError, LbaRange, Topology};
use iotgt::engine::pool::Seg;
use iotgt::uring::{QueueRuntime, RingConfig};

const BLOCK_SHIFT: u8 = 9;

/// Fill `buf` with the pattern of the blocks starting at `slba`.
fn fill_pattern(slba: u64, block_shift: u8, buf: &mut [u8]) {
    for (block, lba) in buf.chunks_mut(1 << block_shift).zip(slba..) {
        for word in block.chunks_mut(8) {
            word.copy_from_slice(&lba.to_le_bytes()[..word.len()]);
        }
    }
}

/// Whether `buf` holds the pattern of the blocks starting at `slba`.
fn is_pattern(slba: u64, block_shift: u8, buf: &[u8]) -> bool {
    buf.chunks(1 << block_shift)
        .zip(slba..)
        .all(|(block, lba)| {
            block
                .chunks(8)
                .all(|word| word == &lba.to_le_bytes()[..word.len()])
        })
}

/// See the module docs. Stateless, so `Send + Sync` for free: one instance
/// serves every queue thread without locks.
struct PatternBackend {
    block_shift: u8,
    nr_blocks: u64,
}

impl Backend for PatternBackend {
    fn block_shift(&self) -> u8 {
        self.block_shift
    }

    fn nr_blocks(&self) -> u64 {
        self.nr_blocks
    }

    async fn read(&self, slba: u64, buf: &mut [u8]) -> Result<(), BackendError> {
        self.check_range(slba, (buf.len() as u64) >> self.block_shift)?;
        fill_pattern(slba, self.block_shift, buf);
        Ok(())
    }

    async fn write(&self, slba: u64, buf: &[u8]) -> Result<(), BackendError> {
        self.check_range(slba, (buf.len() as u64) >> self.block_shift)?;
        if is_pattern(slba, self.block_shift, buf) {
            Ok(())
        } else {
            Err(BackendError::Io(libc::EIO))
        }
    }

    async fn flush(&self) -> Result<(), BackendError> {
        Ok(())
    }

    /// Zeroes are not the pattern: refuse rather than pretend.
    async fn write_zeroes(&self, _range: LbaRange) -> Result<(), BackendError> {
        Err(BackendError::Unsupported)
    }

    // `topology`, `discard`, `check_range`, `read_segs` and `write_segs`
    // keep their defaults: no topology, discard accepted and ignored, the
    // bounds check above, one `read` / `write` per segment.
}

/// The frontend's store for one namespace: a built-in backend or its own.
enum Namespace {
    Builtin(AnyBackend),
    Pattern(PatternBackend),
}

/// `$body` for whichever variant `$ns` is, with `$b` bound to its backend.
macro_rules! each {
    ($ns:expr, $b:ident => $body:expr) => {
        match $ns {
            Namespace::Builtin($b) => $body,
            Namespace::Pattern($b) => $body,
        }
    };
}

/// Forward every method, the defaulted ones too: a variant that overrides
/// `topology`, `discard` or the `_segs` pair (as `FileBackend` does for
/// fixed-buffer IO) would otherwise silently lose that behind the enum.
impl Backend for Namespace {
    fn block_shift(&self) -> u8 {
        each!(self, b => b.block_shift())
    }

    fn nr_blocks(&self) -> u64 {
        each!(self, b => b.nr_blocks())
    }

    fn topology(&self) -> Topology {
        each!(self, b => b.topology())
    }

    async fn read(&self, slba: u64, buf: &mut [u8]) -> Result<(), BackendError> {
        each!(self, b => b.read(slba, buf).await)
    }

    async fn write(&self, slba: u64, buf: &[u8]) -> Result<(), BackendError> {
        each!(self, b => b.write(slba, buf).await)
    }

    async unsafe fn read_segs(
        &self,
        slba: u64,
        segs: &[Seg],
        total: usize,
        buf_index: Option<u16>,
    ) -> Result<(), BackendError> {
        // SAFETY: forwarded verbatim under this fn's own contract.
        each!(self, b => unsafe { b.read_segs(slba, segs, total, buf_index) }.await)
    }

    async unsafe fn write_segs(
        &self,
        slba: u64,
        segs: &[Seg],
        total: usize,
        buf_index: Option<u16>,
    ) -> Result<(), BackendError> {
        // SAFETY: forwarded verbatim under this fn's own contract.
        each!(self, b => unsafe { b.write_segs(slba, segs, total, buf_index) }.await)
    }

    async fn flush(&self) -> Result<(), BackendError> {
        each!(self, b => b.flush().await)
    }

    async fn discard(&self, ranges: &[LbaRange]) -> Result<(), BackendError> {
        each!(self, b => b.discard(ranges).await)
    }

    async fn write_zeroes(&self, range: LbaRange) -> Result<(), BackendError> {
        each!(self, b => b.write_zeroes(range).await)
    }
}

/// What a slot task does with a few commands, minus the protocol. Generic
/// over `Backend`, so each instantiation compiles to direct calls.
async fn exercise<B: Backend>(ns: &B) {
    let shift = ns.block_shift();
    let bs = 1usize << shift;

    let mut data = vec![0u8; 2 * bs];
    fill_pattern(8, shift, &mut data);
    println!("  write pattern @8   -> {:?}", ns.write(8, &data).await);

    let mut back = vec![0u8; 2 * bs];
    let res = ns.read(8, &mut back).await;
    println!(
        "  read back @8       -> {res:?}, same data: {}",
        back == data
    );

    println!(
        "  write junk @8      -> {:?}",
        ns.write(8, &vec![0xa5; bs]).await
    );

    let range = LbaRange { slba: 0, nlb: 4 };
    println!("  write zeroes @0..4 -> {:?}", ns.write_zeroes(range).await);

    let last = ns.nr_blocks() - 1;
    println!(
        "  read past the end  -> {:?}",
        ns.read(last, &mut back).await
    );

    println!("  flush              -> {:?}", ns.flush().await);
}

fn main() -> std::io::Result<()> {
    // Backends are `Send + Sync`: a frontend holds one `Arc` per namespace
    // and hands a clone to every queue thread that serves it.
    let memory = MemoryBackend::new(1 << 20, BLOCK_SHIFT);
    let pattern = PatternBackend {
        block_shift: BLOCK_SHIFT,
        nr_blocks: 2048,
    };
    let namespaces = [
        (
            "memory",
            Arc::new(Namespace::Builtin(AnyBackend::Memory(memory))),
        ),
        ("pattern", Arc::new(Namespace::Pattern(pattern))),
    ];

    // One queue thread's runtime: a `FileBackend` issues its IO on this ring.
    let rt = QueueRuntime::new(RingConfig::default())?;
    rt.block_on(async {
        for (name, ns) in &namespaces {
            let blocks = ns.nr_blocks();
            println!("{name}: {blocks} blocks of {} B", 1u32 << ns.block_shift());
            exercise(ns.as_ref()).await;
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use iotgt::backend::FileBackend;
    use iotgt::engine::buf::AlignedBuf;

    use super::*;

    fn pattern(nr_blocks: u64) -> PatternBackend {
        PatternBackend {
            block_shift: BLOCK_SHIFT,
            nr_blocks,
        }
    }

    fn scratch_file(len: u64) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(len).unwrap();
        file
    }

    #[test]
    fn pattern_backend_answers() {
        let rt = QueueRuntime::new(RingConfig::default()).unwrap();
        let be = pattern(64);
        rt.block_on(async {
            let bs = 1usize << BLOCK_SHIFT;
            let mut buf = vec![0u8; 2 * bs];
            be.read(5, &mut buf).await.unwrap();
            assert_eq!(buf[..8], 5u64.to_le_bytes());
            assert_eq!(buf[bs..bs + 8], 6u64.to_le_bytes());

            // Its own pattern is accepted; the same data one block off is not.
            be.write(5, &buf).await.unwrap();
            assert_eq!(be.write(6, &buf).await, Err(BackendError::Io(libc::EIO)));

            let one = LbaRange { slba: 0, nlb: 1 };
            assert_eq!(be.write_zeroes(one).await, Err(BackendError::Unsupported));
            assert_eq!(be.read(63, &mut buf).await, Err(BackendError::OutOfRange));
        });
    }

    /// The path a frontend's slot tasks take: one buffer lease spread over
    /// segments of different lengths, through the enum into the trait's
    /// default per-segment split.
    #[test]
    fn segments_reach_the_pattern_backend() {
        let rt = QueueRuntime::new(RingConfig::default()).unwrap();
        let ns = Namespace::Pattern(pattern(64));
        rt.block_on(async {
            let bs = 1usize << BLOCK_SHIFT;
            let (mut a, mut b) = (vec![0u8; bs], vec![0u8; 3 * bs]);
            let segs = [
                Seg {
                    ptr: a.as_mut_ptr(),
                    len: a.len(),
                },
                Seg {
                    ptr: b.as_mut_ptr(),
                    len: b.len(),
                },
            ];

            // SAFETY: `a` and `b` outlive each awaited op, and nothing else
            // touches them while one runs.
            unsafe { ns.read_segs(10, &segs, 4 * bs, None) }
                .await
                .unwrap();
            assert!(is_pattern(10, BLOCK_SHIFT, &a));
            assert!(is_pattern(11, BLOCK_SHIFT, &b));

            // SAFETY: as above.
            unsafe { ns.write_segs(10, &segs, 4 * bs, None) }
                .await
                .unwrap();
            // SAFETY: as above.
            let off_by_one = unsafe { ns.write_segs(11, &segs, 4 * bs, None) }.await;
            assert_eq!(off_by_one, Err(BackendError::Io(libc::EIO)));
        });
    }

    /// Behind the enum a built-in backend keeps the methods it overrides,
    /// defaulted ones included: the same writes and discard through
    /// `Namespace` and on a bare `FileBackend` leave the same data. Were
    /// `discard` not forwarded, the enum would answer with the trait's
    /// no-op and keep data the bare backend punched out.
    #[test]
    fn file_backend_keeps_its_overrides_behind_the_enum() {
        const LEN: usize = 64 << 10;
        let rt = QueueRuntime::new(RingConfig::default()).unwrap();
        let (f1, f2) = (scratch_file(1 << 20), scratch_file(1 << 20));
        let ns = Namespace::Builtin(AnyBackend::File(
            FileBackend::open(f1.path(), false).unwrap(),
        ));
        let bare = FileBackend::open(f2.path(), false).unwrap();
        assert_eq!(ns.block_shift(), bare.block_shift());
        assert_eq!(ns.topology(), bare.topology());

        rt.block_on(async {
            let shift = ns.block_shift();
            // Aligned: the file may be open O_DIRECT.
            let mut data = AlignedBuf::zeroed(LEN);
            fill_pattern(0, shift, &mut data);
            ns.write(0, &data).await.unwrap();
            bare.write(0, &data).await.unwrap();

            let half = (LEN as u64 >> shift) / 2;
            let range = LbaRange {
                slba: 0,
                nlb: u32::try_from(half).unwrap(),
            };
            ns.discard(&[range]).await.unwrap();
            bare.discard(&[range]).await.unwrap();

            let (mut via_enum, mut direct) = (AlignedBuf::zeroed(LEN), AlignedBuf::zeroed(LEN));
            ns.read(0, &mut via_enum).await.unwrap();
            bare.read(0, &mut direct).await.unwrap();
            assert!(via_enum[..] == direct[..], "enum and bare backend disagree");
        });
    }
}
