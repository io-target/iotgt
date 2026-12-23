//! A complete iotgt target in one process: the `blk` block frontend
//! (`tests/blk_common/mod.rs`, the smallest complete `Transport`) served by
//! the harness on a real TCP port, driven by its client, and inspected over
//! the control socket.
//!
//! Run:   cargo run --example blk_target
//! Check: cargo test --example blk_target (plain `cargo test` runs it too:
//!        the example is `test = true` in Cargo.toml)
//!
//! What runs where:
//! - `harness::spawn` starts the control thread. It binds, accepts, runs
//!   `BlkTransport::handshake`, and routes each connection (`Route::Any`)
//!   to an IO thread.
//! - On that IO thread, the frontend's `run_queue` installs a
//!   `Queue<BlkReq, BlkReply>`: a recv loop fills slots, one task per slot
//!   runs the command on a `MemoryBackend`, and a send loop replies in
//!   request order.
//! - The control socket answers `GET_STATS` with every queue's counters,
//!   and `PING`, the blk protocol's own op.
//!
//! The frontend lives under tests/ because `tests/blk_frontend.rs` tests it
//! in depth, and because it takes shortcuts a production frontend must not
//! (its header lists them). The harness has no stop API: the target's
//! threads end with the process.

#[path = "../tests/blk_common/mod.rs"]
mod blk_common;

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;

use blk_common::{BLOCK, BlkClient, BlkConfig, BlkTransport, STATUS_RANGE, status_of};
use iotgt::harness::client::ctl_request;
use iotgt::harness::{DEFAULT_HANDSHAKE_TIMEOUT, TargetConfig};
use serde_json::Value;

/// Store size in MiB.
const SIZE_MB: u64 = 16;

fn main() -> io::Result<()> {
    run().map(drop)
}

/// Start a target and run one client session against it. Returns that
/// connection's queue counters as `GET_STATS` reported them.
fn run() -> io::Result<Value> {
    let target = start()?;
    println!(
        "blk target on {}, control socket {}",
        target.addr,
        target.socket.display()
    );
    session(&target)
}

/// A running blk target.
struct Target {
    addr: SocketAddr,
    socket: PathBuf,
    /// Holds the control socket.
    _dir: tempfile::TempDir,
}

/// Spawn a blk target on an ephemeral localhost port.
fn start() -> io::Result<Target> {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("ctl.sock");
    let addr = iotgt::harness::spawn::<BlkTransport>(TargetConfig {
        listen: SocketAddr::from(([127, 0, 0, 1], 0)),
        io_threads: 2,
        pin_threads: false,
        // Per connection: two maximum transfers. Small, because the pool is
        // registered as fixed buffers and counts against RLIMIT_MEMLOCK.
        queue_buf_bytes: 256 * 1024,
        control_socket: Some(socket.clone()),
        idle_teardown: None,
        handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
        proto: BlkConfig {
            size_mb: SIZE_MB,
            queue_depth: 8,
            hello_len: 0,
        },
    })?;
    Ok(Target {
        addr,
        socket,
        _dir: dir,
    })
}

/// One client session: IO through the queue, then the control socket.
/// Returns the connection's queue counters from `GET_STATS`.
fn session(target: &Target) -> io::Result<Value> {
    let mut client = BlkClient::connect(target.addr)?;

    // Each block holds its own index, so a misplaced block shows.
    let data: Vec<u8> = (0..8u8).flat_map(|i| [i; BLOCK]).collect();
    client.write(16, &data)?;
    client.flush()?;
    ensure(
        client.read(16, 8)? == data,
        "read back differs from the write",
    )?;
    println!("write 8 blocks at lba 16, flush, read them back: ok");

    // Past the end of the store: a status reply, and the connection stays
    // usable.
    let past_end = (SIZE_MB << 20) / BLOCK as u64;
    match client.read(past_end, 1) {
        Err(err) if status_of(&err) == Some(STATUS_RANGE) => {
            println!("read at lba {past_end}, past the end: {err}");
        }
        other => return Err(io::Error::other(format!("read past the end: {other:?}"))),
    }

    let pong = ctl(target, r#"{"op":"PING"}"#)?;
    ensure(pong["data"]["pong"] == true, "PING not answered")?;
    println!("PING over the control socket: {}", pong["data"]);

    // Ask while the client is still connected: a closed connection's queue
    // drops out of GET_STATS.
    let stats = ctl(target, r#"{"op":"GET_STATS"}"#)?;
    ensure(
        stats["data"]["proto"] == "blk",
        "GET_STATS lacks the blk field",
    )?;
    let me = u64::from(client.local_port());
    let (thread, queue) = stats["data"]["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|t| {
            let q = t["queues"].as_array()?.iter().find(|q| q["conn"] == me)?;
            Some((t["name"].as_str().unwrap_or("?").to_owned(), q.clone()))
        })
        .ok_or_else(|| io::Error::other(format!("no queue for this connection: {stats}")))?;
    println!("GET_STATS, this connection's queue on {thread}: {queue}");
    Ok(queue)
}

/// One control-socket request; the parsed JSON reply.
fn ctl(target: &Target, request: &str) -> io::Result<Value> {
    let line = ctl_request(&target.socket, request)?;
    serde_json::from_str(&line).map_err(io::Error::other)
}

/// `Err(what)` unless `ok`.
fn ensure(ok: bool, what: &str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(what.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything `main` does, plus a check that every request went
    /// through the queue to the backend: the counters match the session.
    #[test]
    fn session_reaches_the_backend_through_the_queue() {
        let queue = run().expect("blk target session");
        let bytes = 8 * BLOCK as u64;
        assert_eq!(queue["write_cmds"], 1, "{queue}");
        assert_eq!(queue["write_bytes"], bytes, "{queue}");
        assert_eq!(queue["flush_cmds"], 1, "{queue}");
        // The read-back and the read past the end; only the first moved data.
        assert_eq!(queue["read_cmds"], 2, "{queue}");
        assert_eq!(queue["read_bytes"], bytes, "{queue}");
        assert_eq!(queue["errors"], 1, "{queue}");
    }
}
