//! The RDMA-CM listener: bind a CM event channel, accept connect requests,
//! and pump (ack) the lifecycle events of already-accepted connections in
//! between. Generic over the protocol's admission rule ([`CmAdmit`]), which
//! parses the connect private data or names the reject private data. Meant
//! for its own CM reactor thread, with zero coupling to the queues' reactors.

use std::io;
use std::marker::PhantomData;
use std::net::SocketAddr;
use std::sync::Arc;

use tokio::sync::Notify;

use crate::rdma::cm::{CmChannel, EventType, Identifier};
use crate::rdma::oerr;

/// Decides, on the CM thread, whether a connect request is admitted.
pub trait CmAdmit: Send + 'static {
    /// What an admitted request carries to the handshake.
    type Req: Send + 'static;
    /// `Ok` admits; `Err` is the private data sent with the reject.
    fn admit(private_data: &[u8]) -> Result<Self::Req, Vec<u8>>;
}

/// A freshly accepted connection request, pre-QP-build: the cm_id plus the
/// request [`CmAdmit::admit`] parsed from the host's private data. The
/// CM-thread half of accepting; [`RdmaListener::accept`] produces it and the
/// caller turns it into its per-connection state.
pub struct RdmaRaw<R> {
    /// The accepted CM identifier.
    pub id: Identifier,
    /// The admitted request (the protocol's parsed connect private data).
    pub req: R,
    /// Fired by the listener when this connection's `Disconnected` arrives; the
    /// queue's reap loop ends on it.
    pub stop: Arc<Notify>,
}

impl<R> std::fmt::Debug for RdmaRaw<R> {
    // No `R: Debug` bound: the protocol's request is not printed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RdmaRaw")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// A live accepted connection the listener tracks: its cm_id (kept alive +
/// matched against later CM events) and the stop signal to end its queue.
struct ConnSlot {
    id: Identifier,
    stop: Arc<Notify>,
}

/// The RDMA-CM listener: a bound CM event channel that yields one accepted
/// connection per [`accept`](Self::accept), pumping (acking) the lifecycle events
/// of already-accepted connections in between. This is the connection-source seam
/// (the harness `Transport::bind`/`accept`); it owns the CM channel and holds
/// accepted cm_ids alive (best-effort teardown: an entry is pruned only on a
/// graceful `Disconnected`; an abrupt host loss leaves it until the listener
/// drops).
/// `A` admits or rejects each connect request.
pub struct RdmaListener<A: CmAdmit> {
    ch: CmChannel,
    /// The listening cm_id — kept alive for the channel's lifetime.
    _listen_id: Identifier,
    /// Live accepted connections; entries are pruned on `Disconnected` (which
    /// also fires the connection's stop signal), bounding this across reconnects.
    conns: Vec<ConnSlot>,
    _admit: PhantomData<fn() -> A>,
}

impl<A: CmAdmit> std::fmt::Debug for RdmaListener<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RdmaListener")
            .field("ch", &self.ch)
            .field("conns", &self.conns.len())
            .finish_non_exhaustive()
    }
}

impl<A: CmAdmit> RdmaListener<A> {
    /// Bind a CM event channel + listen cm_id to `listen` and start listening.
    pub async fn bind(listen: SocketAddr) -> io::Result<RdmaListener<A>> {
        let ch = CmChannel::new()?;
        let listen_id = ch.create_id()?;
        // The RDMA device's GID/IP association is populated asynchronously after a
        // soft-RoCE (rxe) netdev is added, so `rdma_bind_addr` on the concrete IP
        // can transiently fail with ENODEV even once the port is ACTIVE. Retry.
        // (Binding the unspecified address would skip GID resolution but does not
        // receive connects on rxe, so we bind the concrete IP.)
        let mut attempt = 0;
        loop {
            match listen_id.bind_addr(listen) {
                Ok(()) => break,
                Err(e) if attempt < 120 => {
                    attempt += 1;
                    if attempt % 8 == 0 {
                        tracing::info!(
                            "rdma-cm bind {listen} not ready (attempt {attempt}): {e:?}"
                        );
                    }
                    crate::uring::ops::sleep(std::time::Duration::from_millis(250))?.await?;
                }
                Err(e) => return Err(e),
            }
        }
        listen_id.listen(128)?;
        Ok(RdmaListener {
            ch,
            _listen_id: listen_id,
            conns: Vec::new(),
            _admit: PhantomData,
        })
    }

    /// Await the next accepted connection. The CM channel multiplexes all cm_ids,
    /// so this also acks the lifecycle events of already-accepted connections
    /// (Established, Disconnected, …) and rejects the connect requests `A`
    /// does not admit, returning only on an admitted CONNECT_REQUEST.
    pub async fn accept(&mut self) -> io::Result<RdmaRaw<A::Req>> {
        loop {
            let event = self.ch.next_event().await?;
            match event.event_type() {
                EventType::ConnectRequest => {
                    // Reject with the protocol's reject private data so the
                    // host logs the reason instead of a bare reject. Adopt
                    // even when rejecting: ownership of the child cm_id is
                    // ours either way; dropping it destroys it.
                    let admitted = A::admit(&event.private_data());
                    match (admitted, self.ch.adopt(&event)) {
                        (Ok(req), Ok(id)) => {
                            let stop = Arc::new(Notify::new());
                            self.conns.push(ConnSlot {
                                id: id.clone(),
                                stop: Arc::clone(&stop),
                            });
                            event.ack().map_err(oerr)?;
                            return Ok(RdmaRaw { id, req, stop });
                        }
                        (Err(reject), id) => {
                            // Ack first here too: `id` is dropped, and so
                            // destroyed, at the end of this arm.
                            event.ack().map_err(oerr)?;
                            if let Ok(id) = id {
                                let _ = id.reject(&reject);
                            }
                        }
                        (Ok(_), Err(e)) => {
                            tracing::warn!("rdma-cm connect request without cm_id: {e}");
                            event.ack().map_err(oerr)?;
                        }
                    }
                }
                EventType::Established => event.ack().map_err(oerr)?,
                // The host tore the connection down: drop our keep-alive cm_id
                // clone so it isn't retained for the process lifetime (bounds
                // `conns` across reconnect churn — a reconnect-soak leak fix). The
                // queue's own clone (in the transport's connection) drops when its
                // reap loop ends on the flushed completions, so the cm_id is
                // destroyed then.
                EventType::Disconnected => {
                    // Match by raw pointer (never dereferenced): only a cm_id we
                    // still hold alive can compare equal. Send the DREP, fire the
                    // connection's stop signal so its reap loop ends (our
                    // manually-built QP isn't cm_id-associated, so
                    // rdma_disconnect doesn't flush it), and drop the slot —
                    // bounding `conns` across reconnects.
                    //
                    // The ack comes first. When the queue ended before the host
                    // did, the slot's clone is the last one, and
                    // `rdma_destroy_id` waits until every event of the id is
                    // acked: with this one outstanding, it would never return.
                    let raw = event.raw_id();
                    event.ack().map_err(oerr)?;
                    if let Some(pos) = self.conns.iter().position(|c| c.id.is_raw(raw)) {
                        let slot = self.conns.swap_remove(pos);
                        let _ = slot.id.disconnect();
                        slot.stop.notify_one();
                    }
                }
                other => {
                    tracing::debug!("rdma-cm event {other:?}");
                    event.ack().map_err(oerr)?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::net::SocketAddr;
    use std::sync::mpsc;
    use std::time::Duration;

    use sideway::ibverbs::queue_pair::{GenericQueuePair, QueuePair};

    use super::{CmAdmit, RdmaListener};
    use crate::rdma::cm::{CmChannel, EventType, Identifier};
    use crate::rdma::verbs::Rdma;
    use crate::uring::{QueueRuntime, RingConfig, ops};

    /// Admits a request whose private data starts with [`ADMIT`].
    struct FirstByte;
    const ADMIT: u8 = 1;
    const REJECT: u8 = 2;
    /// The status of a reject that `rdma_reject` sent (`IB_CM_REJ_CONSUMER_DEFINED`);
    /// the kernel's own rejects have others.
    const REJECTED_BY_LISTENER: i32 = 28;

    impl CmAdmit for FirstByte {
        type Req = ();
        fn admit(private_data: &[u8]) -> Result<(), Vec<u8>> {
            match private_data.first() {
                Some(&ADMIT) => Ok(()),
                _ => Err(vec![REJECT]),
            }
        }
    }

    /// A queue pair that gives a connection its number. It carries no data:
    /// only the CM exchange is under test. The number has to be a real one,
    /// as the kernel rejects a request that repeats a number in use as stale.
    fn queue_pair() -> io::Result<GenericQueuePair> {
        let rdma = Rdma::open_rxe()?.ok_or_else(|| io::Error::other("no active rxe device"))?;
        let cq = rdma.create_cq(1)?;
        rdma.create_rc_qp(&cq, &cq, 1, 1)
    }

    /// The host half of a connection.
    struct Host {
        id: Identifier,
        _qp: GenericQueuePair,
        _ch: CmChannel,
    }

    impl Host {
        /// Connect to `dst` with `first` as private data; `None` when the
        /// request is rejected.
        async fn connect(dst: SocketAddr, first: u8) -> io::Result<Option<Host>> {
            let ch = CmChannel::new()?;
            let id = ch.create_id()?;
            let qp = queue_pair()?;
            let src = SocketAddr::new(dst.ip(), 0);
            // A fresh rxe GID can lag: retry the synchronous failure.
            let mut tries = 0;
            while let Err(e) = id.resolve_addr(Some(src), dst, Duration::from_secs(5)) {
                tries += 1;
                if tries > 20 {
                    return Err(e);
                }
                ops::sleep(Duration::from_millis(250))?.await?;
            }
            loop {
                let event = ch.next_event().await?;
                let kind = event.event_type();
                let status = event.status();
                event.ack()?;
                match kind {
                    EventType::AddressResolved => id.resolve_route(Duration::from_secs(5))?,
                    EventType::RouteResolved => id.connect(qp.qp_number(), &[first], 1, 1)?,
                    EventType::ConnectResponse => {
                        id.establish()?;
                        return Ok(Some(Host {
                            id,
                            _qp: qp,
                            _ch: ch,
                        }));
                    }
                    // The listener's own reject, not the kernel's.
                    EventType::Rejected if status == REJECTED_BY_LISTENER => return Ok(None),
                    other => {
                        return Err(io::Error::other(format!(
                            "host CM event {other:?}, status {status}"
                        )));
                    }
                }
            }
        }
    }

    /// [`Host::connect`], given up after 5 s: a blocked listener does not
    /// answer.
    async fn connect(dst: SocketAddr, first: u8, round: u32) -> io::Result<Option<Host>> {
        tokio::select! {
            r = Host::connect(dst, first) => r,
            r = ops::sleep(Duration::from_secs(5))? => {
                r?;
                Err(io::Error::other(format!("round {round}: the listener does not answer")))
            }
        }
    }

    /// The listener goes on accepting after a rejected request, and after a
    /// host has disconnected from a connection that the target closed first:
    /// the listener then holds the connection's last cm_id, and destroying
    /// it with the event not yet acknowledged never returns.
    ///
    /// Skips without an rxe device or `IOTGT_RXE_IP` (the rxe netdev's IP).
    #[test]
    fn rxe_listener_accepts_after_a_close_by_the_target() -> io::Result<()> {
        let ip = std::env::var("IOTGT_RXE_IP")
            .ok()
            .filter(|ip| !ip.is_empty());
        let (Some(_), Some(ip)) = (Rdma::open_rxe()?, ip) else {
            eprintln!("skip rxe_listener_accepts: no active rxe device or IOTGT_RXE_IP unset");
            return Ok(());
        };
        let addr: SocketAddr = format!("{ip}:18519").parse().expect("addr");
        // On a thread of its own, as in a target, so that a listener that
        // blocks does not block the test. It is never joined.
        let (ready_tx, ready_rx) = mpsc::channel();
        let (closed_tx, closed_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let rt = QueueRuntime::new(RingConfig::default()).unwrap();
            rt.block_on(async move {
                let mut listener = RdmaListener::<FirstByte>::bind(addr).await.unwrap();
                let _ = ready_tx.send(());
                loop {
                    let raw = listener.accept().await.unwrap();
                    let qp = queue_pair().unwrap();
                    raw.id.accept(qp.qp_number(), &[], 1, 1).unwrap();
                    // The target closes first: from here on the listener
                    // has the only cm_id.
                    drop(raw);
                    let _ = closed_tx.send(());
                }
            });
        });

        let rt = QueueRuntime::new(RingConfig::default())?;
        // `bind` itself retries for 30 s while the rxe GID is missing.
        ready_rx
            .recv_timeout(Duration::from_secs(40))
            .expect("the listener is bound");
        rt.block_on(async move {
            for round in 0..3 {
                let rejected = connect(addr, REJECT, round).await?;
                assert!(rejected.is_none(), "round {round}: not admitted");
                let host = connect(addr, ADMIT, round).await?;
                let host = host.unwrap_or_else(|| panic!("round {round}: rejected"));
                closed_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("the target has closed its side");
                host.id.disconnect()?;
                // Let the listener handle the disconnect before the next
                // request arrives.
                ops::sleep(Duration::from_millis(200))?.await?;
            }
            Ok(())
        })
    }
}
