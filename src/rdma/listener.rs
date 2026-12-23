//! The RDMA-CM listener: bind a CM event channel, accept connect requests,
//! and pump (ack) the lifecycle events of already-accepted connections in
//! between. Generic over the protocol's admission rule ([`CmAdmit`]), which
//! parses the connect private data or names the reject private data. Meant
//! for its own CM reactor thread, with zero coupling to the queues' reactors.

use std::io;
use std::marker::PhantomData;
use std::net::SocketAddr;
use std::sync::Arc;

use rdma_mummy_sys::rdma_cm_id;
use tokio::sync::Notify;

use crate::rdma::cm::{CmChannel, EventType, Identifier, WeakIdentifier};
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
    /// Fired by the listener when an event ends this connection: its host
    /// disconnected, rejected the target's reply, or could not be reached.
    /// The queue's reap loop ends on it.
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

/// An accepted connection the listener tracks: its cm_id, to match later CM
/// events against, and the stop signal to end its queue. The handle is weak:
/// the transport owns the connection, and dropping its last [`Identifier`]
/// closes it, which rejects a request that was never accepted.
struct ConnSlot {
    id: WeakIdentifier,
    stop: Arc<Notify>,
}

/// The RDMA-CM listener: a bound CM event channel that yields one accepted
/// connection per [`accept`](Self::accept), pumping (acking) the lifecycle events
/// of already-accepted connections in between. This is the connection-source seam
/// (the harness `Transport::bind`/`accept`); it owns the CM channel, and
/// tracks each accepted connection until an event ends it or its transport
/// drops it. It does not keep a connection's cm_id alive.
/// `A` admits or rejects each connect request.
pub struct RdmaListener<A: CmAdmit> {
    ch: CmChannel,
    /// The listening cm_id — kept alive for the channel's lifetime.
    _listen_id: Identifier,
    /// Accepted connections. An entry goes when an event ends its connection
    /// (which also fires the stop signal), or, once its transport has dropped
    /// the connection, at the next connect request or ending event.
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
                            // No event tells of a connection that its
                            // transport dropped: forget those here.
                            self.conns.retain(|c| c.id.is_alive());
                            self.conns.push(ConnSlot {
                                id: id.downgrade(),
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
                // The connection is over: its host disconnected, rejected
                // the target's reply, could not be reached, or the device is
                // going away. Forget it and fire its stop signal, so that its
                // queue's reap loop ends (our manually-built QP isn't
                // cm_id-associated, so the QP is not flushed for us).
                kind @ (EventType::Disconnected
                | EventType::Rejected
                | EventType::Unreachable
                | EventType::ConnectError
                | EventType::DeviceRemoval) => {
                    // The ack comes first: looking the connection up can
                    // drop its last cm_id clone, and `rdma_destroy_id` waits
                    // until every event of the id is acked. With this one
                    // outstanding, it would never return.
                    let raw = event.raw_id();
                    event.ack().map_err(oerr)?;
                    if let Some((id, stop)) = self.take_conn(raw) {
                        if kind == EventType::Disconnected {
                            // Answer the host's DREQ with the DREP.
                            let _ = id.disconnect();
                        }
                        stop.notify_one();
                    }
                }
                other => {
                    tracing::debug!("rdma-cm event {other:?}");
                    event.ack().map_err(oerr)?;
                }
            }
        }
    }

    /// Remove the connection whose cm_id is `raw` (an event's id pointer,
    /// never dereferenced), and the ones their transport has dropped. Only a
    /// cm_id that is still alive can compare equal: a dead one's address may
    /// have been reused. Call it only with every retrieved event acked.
    fn take_conn(&mut self, raw: *mut rdma_cm_id) -> Option<(Identifier, Arc<Notify>)> {
        let mut found = None;
        self.conns.retain(|c| match c.id.upgrade() {
            Some(id) if id.is_raw(raw) => {
                found = Some((id, Arc::clone(&c.stop)));
                false
            }
            Some(_) => true,
            None => false,
        });
        found
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::net::SocketAddr;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use tokio::sync::Notify;

    use sideway::ibverbs::queue_pair::{GenericQueuePair, QueuePair};

    use super::{CmAdmit, RdmaListener};
    use crate::rdma::cm::{CmChannel, EventType, Identifier};
    use crate::rdma::verbs::Rdma;
    use crate::uring::{QueueRuntime, RingConfig, ops};

    /// Admits a request whose private data starts with [`ADMIT`].
    struct FirstByte;
    const ADMIT: u8 = 1;
    const REJECT: u8 = 2;
    /// The status of a reject that the target's side asked for
    /// (`IB_CM_REJ_CONSUMER_DEFINED`): by `rdma_reject`, or by destroying the
    /// cm_id of a request it has not accepted. The kernel's other rejects
    /// (a stale connection, no listener) have other statuses.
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

    /// What a host does with the target's reply.
    #[derive(Clone, Copy)]
    enum Answer {
        Establish,
        Reject,
    }

    /// The host half of a connection.
    struct Host {
        id: Identifier,
        _qp: GenericQueuePair,
        ch: CmChannel,
    }

    impl Host {
        /// Connect to `dst` with `first` as private data, and give `answer`
        /// to the target's reply; `None` when the request is rejected.
        async fn connect(dst: SocketAddr, first: u8, answer: Answer) -> io::Result<Option<Host>> {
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
                        match answer {
                            Answer::Establish => id.establish()?,
                            Answer::Reject => id.reject(&[])?,
                        }
                        return Ok(Some(Host { id, _qp: qp, ch }));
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

    /// `port` on the rxe netdev's IP (`IOTGT_RXE_IP`), or `None`, a skip,
    /// without that or an rxe device.
    fn rxe_addr(port: u16) -> io::Result<Option<SocketAddr>> {
        let ip = std::env::var("IOTGT_RXE_IP")
            .ok()
            .filter(|ip| !ip.is_empty());
        let (Some(_), Some(ip)) = (Rdma::open_rxe()?, ip) else {
            eprintln!("skip an rxe_listener test: no active rxe device or IOTGT_RXE_IP unset");
            return Ok(None);
        };
        Ok(Some(format!("{ip}:{port}").parse().expect("addr")))
    }

    /// Whether `stop` fires within 5 s. Polled: a wake from the listener's
    /// thread does not interrupt this thread's parked reactor.
    async fn stopped(stop: &Notify) -> io::Result<bool> {
        for _ in 0..100 {
            tokio::select! {
                biased;
                () = stop.notified() => return Ok(true),
                r = ops::sleep(Duration::from_millis(50))? => r?,
            }
        }
        Ok(false)
    }

    /// [`Host::connect`], given up after 5 s: a blocked listener does not
    /// answer.
    async fn connect(
        dst: SocketAddr,
        first: u8,
        answer: Answer,
        round: u32,
    ) -> io::Result<Option<Host>> {
        tokio::select! {
            r = Host::connect(dst, first, answer) => r,
            r = ops::sleep(Duration::from_secs(5))? => {
                r?;
                Err(io::Error::other(format!("round {round}: the listener does not answer")))
            }
        }
    }

    /// The listener goes on accepting after a rejected request, and after
    /// the target has closed a connection first. Dropping the target's cm_id
    /// closes the connection, so its host is told at once; the listener holds
    /// no cm_id that a later event could make it destroy unacknowledged.
    ///
    /// Skips as [`rxe_addr`] says.
    #[test]
    fn rxe_listener_accepts_after_a_close_by_the_target() -> io::Result<()> {
        let Some(addr) = rxe_addr(18519)? else {
            return Ok(());
        };
        // On a thread of its own, as in a target, so that a listener that
        // blocks does not block the test. It is never joined.
        let (ready_tx, ready_rx) = mpsc::channel();
        let (closed_tx, closed_rx) = mpsc::channel();
        let (up_tx, up_rx) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            let rt = QueueRuntime::new(RingConfig::default()).unwrap();
            rt.block_on(async move {
                let mut listener = RdmaListener::<FirstByte>::bind(addr).await.unwrap();
                let _ = ready_tx.send(());
                loop {
                    let raw = listener.accept().await.unwrap();
                    let qp = queue_pair().unwrap();
                    raw.id.accept(qp.qp_number(), &[], 1, 1).unwrap();
                    // Once its host has the connection, the target closes
                    // it: this was the connection's only cm_id.
                    up_rx
                        .recv_timeout(Duration::from_secs(5))
                        .expect("the host has established");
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
                let rejected = connect(addr, REJECT, Answer::Establish, round).await?;
                assert!(rejected.is_none(), "round {round}: not admitted");
                let host = connect(addr, ADMIT, Answer::Establish, round).await?;
                let host = host.unwrap_or_else(|| panic!("round {round}: rejected"));
                up_tx.send(()).expect("the listener runs");
                closed_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("the target has closed its side");
                // The host is told: a disconnect, or a reject when the close
                // overtook the host's last handshake message.
                let told = tokio::select! {
                    event = host.ch.next_event() => {
                        let event = event?;
                        let kind = event.event_type();
                        event.ack()?;
                        Some(kind)
                    }
                    r = ops::sleep(Duration::from_secs(5))? => {
                        r?;
                        None
                    }
                };
                assert!(
                    matches!(told, Some(EventType::Disconnected | EventType::Rejected)),
                    "round {round}: the host was told {told:?}"
                );
                host.id.disconnect()?;
                // Let the listener see whatever that sends before the next
                // request arrives.
                ops::sleep(Duration::from_millis(200))?.await?;
            }
            Ok(())
        })
    }

    /// A request the target drops without accepting it is rejected, and
    /// leaves no slot behind: the listener must not keep its cm_id alive.
    ///
    /// Skips as [`rxe_addr`] says.
    #[test]
    fn rxe_listener_rejects_a_request_the_target_dropped() -> io::Result<()> {
        let Some(addr) = rxe_addr(18520)? else {
            return Ok(());
        };
        let (ready_tx, ready_rx) = mpsc::channel();
        let (slots_tx, slots_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let rt = QueueRuntime::new(RingConfig::default()).unwrap();
            rt.block_on(async move {
                let mut listener = RdmaListener::<FirstByte>::bind(addr).await.unwrap();
                let _ = ready_tx.send(());
                loop {
                    // As the harness does over its connection limit, or
                    // when the handshake fails.
                    drop(listener.accept().await.unwrap());
                    let _ = slots_tx.send(listener.conns.len());
                }
            });
        });

        let rt = QueueRuntime::new(RingConfig::default())?;
        ready_rx
            .recv_timeout(Duration::from_secs(40))
            .expect("the listener is bound");
        rt.block_on(async move {
            for round in 0..3 {
                let host = connect(addr, ADMIT, Answer::Establish, round).await?;
                assert!(host.is_none(), "round {round}: not rejected");
                let slots = slots_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("the listener took the request");
                // This request's own; those before it are gone.
                assert_eq!(slots, 1, "round {round}");
            }
            Ok(())
        })
    }

    /// A host that rejects the target's reply ends the connection: its
    /// `stop` fires and its slot is removed.
    ///
    /// Skips as [`rxe_addr`] says.
    #[test]
    fn rxe_listener_stops_a_connection_its_host_rejected() -> io::Result<()> {
        let Some(addr) = rxe_addr(18521)? else {
            return Ok(());
        };
        let (ready_tx, ready_rx) = mpsc::channel();
        let (conn_tx, conn_rx) = mpsc::channel::<(usize, Arc<Notify>)>();
        std::thread::spawn(move || {
            let rt = QueueRuntime::new(RingConfig::default()).unwrap();
            rt.block_on(async move {
                let mut listener = RdmaListener::<FirstByte>::bind(addr).await.unwrap();
                let _ = ready_tx.send(());
                // The queues: each keeps its connection until it is stopped,
                // which this test never does.
                let mut queues = Vec::new();
                loop {
                    let raw = listener.accept().await.unwrap();
                    let qp = queue_pair().unwrap();
                    raw.id.accept(qp.qp_number(), &[], 1, 1).unwrap();
                    let _ = conn_tx.send((listener.conns.len(), Arc::clone(&raw.stop)));
                    queues.push((raw, qp));
                }
            });
        });

        let rt = QueueRuntime::new(RingConfig::default())?;
        ready_rx
            .recv_timeout(Duration::from_secs(40))
            .expect("the listener is bound");
        rt.block_on(async move {
            for round in 0..3 {
                let host = connect(addr, ADMIT, Answer::Reject, round).await?;
                assert!(host.is_some(), "round {round}: the target accepts");
                let (slots, stop) = conn_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("the target has accepted");
                assert!(stopped(&stop).await?, "round {round}: stop did not fire");
                // Only this connection's: the rejected ones before it are gone.
                assert_eq!(slots, 1, "round {round}");
            }
            Ok(())
        })
    }
}
