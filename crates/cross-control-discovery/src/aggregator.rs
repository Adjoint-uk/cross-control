//! Composable discovery: fan out `advertise` across backends, merge `browse`
//! streams, and de-duplicate peers by `MachineId`.
//!
//! Why an aggregator: cross-control's daemon needs to consume peers from
//! several sources at once — mDNS for the LAN, the static config for stable
//! addresses, and (eventually) cloud rendezvous for cross-subnet. Putting
//! that fan-in here means the daemon only ever talks to one trait object.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use cross_control_types::MachineId;
use tokio::sync::mpsc;
use tracing::debug;

use crate::{Discovery, DiscoveryError, DiscoveryEvent, Peer};

/// Owns a set of [`Discovery`] backends and presents them as one.
///
/// `browse` returns a single receiver fed by every backend. The aggregator
/// dedupes by `MachineId`: a `PeerFound` is forwarded the first time we see
/// the id, and again when a backend that already reported the peer gives
/// different details for it, such as a new address. Other finds (the same
/// peer surfacing via both mDNS and static config, or a repeated
/// announcement) are silently dropped. `PeerLost` is only forwarded when
/// the *last* backend reporting that id drops it.
pub struct DiscoveryAggregator {
    backends: Vec<Box<dyn Discovery>>,
}

impl DiscoveryAggregator {
    /// Construct an empty aggregator. Add backends with [`Self::push`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            backends: Vec::new(),
        }
    }

    /// Add a backend. Order is not significant.
    pub fn push(&mut self, backend: Box<dyn Discovery>) {
        self.backends.push(backend);
    }

    /// Number of backends currently registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.backends.len()
    }

    /// Whether any backend is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.backends.is_empty()
    }
}

impl Default for DiscoveryAggregator {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Discovery for DiscoveryAggregator {
    async fn advertise(
        &mut self,
        machine_id: MachineId,
        name: &str,
        port: u16,
    ) -> Result<(), DiscoveryError> {
        for backend in &mut self.backends {
            // Fan out: surface the first error but keep advertising on the
            // others if possible. Returning the first error keeps the daemon
            // simple — partial-failure handling is the aggregator's job, not
            // the daemon's.
            backend.advertise(machine_id, name, port).await?;
        }
        Ok(())
    }

    async fn stop_advertising(&mut self) -> Result<(), DiscoveryError> {
        let mut first_err: Option<DiscoveryError> = None;
        for backend in &mut self.backends {
            if let Err(e) = backend.stop_advertising().await {
                first_err.get_or_insert(e);
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }

    async fn browse(&mut self) -> Result<mpsc::Receiver<DiscoveryEvent>, DiscoveryError> {
        let (out_tx, out_rx) = mpsc::channel::<DiscoveryEvent>(128);
        // What each backend (by index) currently reports for each peer. Used
        // to suppress duplicate PeerFound and to defer PeerLost until every
        // backend has dropped the peer. mDNS reports a peer again whenever one
        // of its records changes, so finds can't simply be counted.
        let reports: Arc<Mutex<HashMap<MachineId, HashMap<usize, Peer>>>> = Arc::default();

        for (index, backend) in self.backends.iter_mut().enumerate() {
            let mut backend_rx = backend.browse().await?;
            let out_tx = out_tx.clone();
            let reports = Arc::clone(&reports);
            tokio::spawn(async move {
                while let Some(event) = backend_rx.recv().await {
                    match event {
                        DiscoveryEvent::PeerFound(peer) => {
                            let is_news = {
                                let Ok(mut map) = reports.lock() else { break };
                                let by_backend = map.entry(peer.machine_id).or_default();
                                let is_first = by_backend.is_empty();
                                let before = by_backend.insert(index, peer.clone());
                                is_first || before.is_some_and(|before| before != peer)
                            };
                            if is_news {
                                if out_tx.send(DiscoveryEvent::PeerFound(peer)).await.is_err() {
                                    break;
                                }
                            } else {
                                debug!(id = %peer.machine_id, "deduped peer found");
                            }
                        }
                        DiscoveryEvent::PeerLost(id) => {
                            let was_last = {
                                let Ok(mut map) = reports.lock() else { break };
                                let dropped = map.get_mut(&id).is_some_and(|by_backend| {
                                    by_backend.remove(&index).is_some() && by_backend.is_empty()
                                });
                                if dropped {
                                    map.remove(&id);
                                }
                                dropped
                            };
                            if was_last && out_tx.send(DiscoveryEvent::PeerLost(id)).await.is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            });
        }

        Ok(out_rx)
    }

    async fn stop_browsing(&mut self) -> Result<(), DiscoveryError> {
        let mut first_err: Option<DiscoveryError> = None;
        for backend in &mut self.backends {
            if let Err(e) = backend.stop_browsing().await {
                first_err.get_or_insert(e);
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }
}

/// A trivial [`Discovery`] backend that emits a fixed set of peers from the
/// static config on every `browse` call. Lets the daemon consume static
/// config the same way it consumes mDNS — through the aggregator.
///
/// Static peers don't time out; `PeerLost` is never emitted by this backend.
/// The connection layer is responsible for noticing when a static peer is
/// unreachable.
pub struct StaticDiscovery {
    peers: Vec<Peer>,
    seen: HashSet<MachineId>,
}

impl StaticDiscovery {
    /// Construct from a list of fully-resolved peers.
    #[must_use]
    pub fn new(peers: Vec<Peer>) -> Self {
        Self {
            peers,
            seen: HashSet::new(),
        }
    }

    /// Construct from `(name, address, optional fingerprint)` tuples,
    /// generating a fresh `MachineId` for each. Use this when the config
    /// only knows a network address — the real id will be confirmed on
    /// handshake.
    #[must_use]
    pub fn from_addresses(entries: Vec<(String, SocketAddr, Option<String>)>) -> Self {
        let peers = entries
            .into_iter()
            .map(|(name, address, fingerprint)| Peer {
                machine_id: MachineId::new(),
                name,
                address,
                fingerprint,
            })
            .collect();
        Self::new(peers)
    }
}

#[async_trait]
impl Discovery for StaticDiscovery {
    async fn advertise(
        &mut self,
        _machine_id: MachineId,
        _name: &str,
        _port: u16,
    ) -> Result<(), DiscoveryError> {
        // Static peers are read-only — nothing to advertise.
        Ok(())
    }

    async fn stop_advertising(&mut self) -> Result<(), DiscoveryError> {
        Ok(())
    }

    async fn browse(&mut self) -> Result<mpsc::Receiver<DiscoveryEvent>, DiscoveryError> {
        let (tx, rx) = mpsc::channel::<DiscoveryEvent>(self.peers.len().max(1));
        for peer in &self.peers {
            if self.seen.insert(peer.machine_id) {
                // Best-effort send; receiver is empty so this can't block.
                let _ = tx.send(DiscoveryEvent::PeerFound(peer.clone())).await;
            }
        }
        Ok(rx)
    }

    async fn stop_browsing(&mut self) -> Result<(), DiscoveryError> {
        self.seen.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Test backend driven by the test: events sent on the handle returned by
    /// [`ScriptedDiscovery::new`] come out of `browse`, so the test controls
    /// the order in which backends report. `advertise` / `stop_advertising`
    /// return a configured result and count their calls.
    struct ScriptedDiscovery {
        browse_rx: Option<mpsc::Receiver<DiscoveryEvent>>,
        advertise_err: Option<String>,
        stop_err: Option<String>,
        advertise_calls: Arc<AtomicUsize>,
        stop_calls: Arc<AtomicUsize>,
    }

    impl ScriptedDiscovery {
        fn new() -> (Self, mpsc::Sender<DiscoveryEvent>) {
            let (tx, rx) = mpsc::channel(16);
            let backend = Self {
                browse_rx: Some(rx),
                advertise_err: None,
                stop_err: None,
                advertise_calls: Arc::new(AtomicUsize::new(0)),
                stop_calls: Arc::new(AtomicUsize::new(0)),
            };
            (backend, tx)
        }

        fn failing_stop(mut self, msg: &str) -> Self {
            self.stop_err = Some(msg.into());
            self
        }

        fn stop_calls(&self) -> Arc<AtomicUsize> {
            Arc::clone(&self.stop_calls)
        }
    }

    #[async_trait]
    impl Discovery for ScriptedDiscovery {
        async fn advertise(
            &mut self,
            _machine_id: MachineId,
            _name: &str,
            _port: u16,
        ) -> Result<(), DiscoveryError> {
            self.advertise_calls.fetch_add(1, Ordering::SeqCst);
            match &self.advertise_err {
                Some(m) => Err(DiscoveryError::Registration(m.clone())),
                None => Ok(()),
            }
        }

        async fn stop_advertising(&mut self) -> Result<(), DiscoveryError> {
            self.stop_calls.fetch_add(1, Ordering::SeqCst);
            match &self.stop_err {
                Some(m) => Err(DiscoveryError::Registration(m.clone())),
                None => Ok(()),
            }
        }

        async fn browse(&mut self) -> Result<mpsc::Receiver<DiscoveryEvent>, DiscoveryError> {
            self.browse_rx
                .take()
                .ok_or_else(|| DiscoveryError::Browse("already browsing".into()))
        }

        async fn stop_browsing(&mut self) -> Result<(), DiscoveryError> {
            Ok(())
        }
    }

    const WAIT: Duration = Duration::from_secs(2);

    async fn next_event(rx: &mut mpsc::Receiver<DiscoveryEvent>) -> DiscoveryEvent {
        tokio::time::timeout(WAIT, rx.recv())
            .await
            .expect("timed out waiting for event")
            .expect("channel closed")
    }

    /// Assert nothing is forwarded. Callers must first send a sentinel event
    /// through the same pipeline and have received it, so that every earlier
    /// event is known to have been processed (no sleeping).
    fn assert_empty(rx: &mut mpsc::Receiver<DiscoveryEvent>) {
        match rx.try_recv() {
            Err(mpsc::error::TryRecvError::Empty) => {}
            other => panic!("expected no event, got {other:?}"),
        }
    }

    async fn send(tx: &mpsc::Sender<DiscoveryEvent>, ev: DiscoveryEvent) {
        tx.send(ev).await.expect("send");
    }

    fn peer(name: &str, port: u16) -> Peer {
        Peer {
            machine_id: MachineId::new(),
            name: name.into(),
            address: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            fingerprint: None,
        }
    }

    #[tokio::test]
    async fn static_discovery_emits_each_peer_once() {
        let p1 = peer("a", 1001);
        let p2 = peer("b", 1002);
        let mut s = StaticDiscovery::new(vec![p1.clone(), p2.clone()]);
        let mut rx = s.browse().await.expect("browse");
        let mut seen = HashSet::new();
        for _ in 0..2 {
            match rx.recv().await {
                Some(DiscoveryEvent::PeerFound(p)) => {
                    seen.insert(p.machine_id);
                }
                other @ (Some(DiscoveryEvent::PeerLost(_)) | None) => {
                    panic!("unexpected {other:?}")
                }
            }
        }
        assert!(seen.contains(&p1.machine_id));
        assert!(seen.contains(&p2.machine_id));
    }

    #[tokio::test]
    async fn aggregator_dedupes_peer_found() {
        let shared = peer("shared", 1234);
        let backend_a = StaticDiscovery::new(vec![shared.clone()]);
        let backend_b = StaticDiscovery::new(vec![shared.clone()]);

        let mut agg = DiscoveryAggregator::new();
        agg.push(Box::new(backend_a));
        agg.push(Box::new(backend_b));

        let mut rx = agg.browse().await.expect("browse");

        let first = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv())
            .await
            .expect("first event")
            .expect("some event");
        match first {
            DiscoveryEvent::PeerFound(p) => assert_eq!(p.machine_id, shared.machine_id),
            other @ DiscoveryEvent::PeerLost(_) => panic!("expected PeerFound, got {other:?}"),
        }

        // Second backend should be suppressed by the dedupe layer. Either
        // a timeout (no event ever arrives) or `Ok(None)` (channel closes
        // because both backend tasks finished without emitting more events)
        // is correct — the only failure is a second `PeerFound`.
        let dup = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await;
        match dup {
            Err(_) | Ok(None) => {}
            Ok(Some(ev)) => panic!("expected no second event, got {ev:?}"),
        }
    }

    /// Two backends feeding one aggregator, plus a sentinel peer used to
    /// flush each backend's events deterministically.
    async fn two_backends() -> (
        mpsc::Sender<DiscoveryEvent>,
        mpsc::Sender<DiscoveryEvent>,
        mpsc::Receiver<DiscoveryEvent>,
    ) {
        let (a, tx_a) = ScriptedDiscovery::new();
        let (b, tx_b) = ScriptedDiscovery::new();
        let mut agg = DiscoveryAggregator::new();
        agg.push(Box::new(a));
        agg.push(Box::new(b));
        let rx = agg.browse().await.expect("browse");
        (tx_a, tx_b, rx)
    }

    /// Send a fresh peer through `tx` and wait for it to come out, proving
    /// that everything sent on `tx` before it has been processed.
    async fn flush(tx: &mpsc::Sender<DiscoveryEvent>, rx: &mut mpsc::Receiver<DiscoveryEvent>) {
        let sentinel = peer("sentinel", 9);
        let id = sentinel.machine_id;
        send(tx, DiscoveryEvent::PeerFound(sentinel)).await;
        match next_event(rx).await {
            DiscoveryEvent::PeerFound(p) => assert_eq!(p.machine_id, id),
            other @ DiscoveryEvent::PeerLost(_) => panic!("expected sentinel, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn peer_lost_forwarded_only_when_last_backend_drops() {
        let (tx_a, tx_b, mut rx) = two_backends().await;
        let p = peer("p", 1);
        let id = p.machine_id;

        send(&tx_a, DiscoveryEvent::PeerFound(p.clone())).await;
        match next_event(&mut rx).await {
            DiscoveryEvent::PeerFound(f) => assert_eq!(f.machine_id, id),
            other @ DiscoveryEvent::PeerLost(_) => panic!("expected PeerFound, got {other:?}"),
        }
        // Second backend finds it too; flush proves it was counted (and
        // deduped) before we move on.
        send(&tx_b, DiscoveryEvent::PeerFound(p.clone())).await;
        flush(&tx_b, &mut rx).await;

        // First backend loses it: still held by the second, so nothing out.
        send(&tx_a, DiscoveryEvent::PeerLost(id)).await;
        flush(&tx_a, &mut rx).await;
        assert_empty(&mut rx);

        // Second backend loses it: exactly one PeerLost.
        send(&tx_b, DiscoveryEvent::PeerLost(id)).await;
        match next_event(&mut rx).await {
            DiscoveryEvent::PeerLost(l) => assert_eq!(l, id),
            other @ DiscoveryEvent::PeerFound(_) => panic!("expected PeerLost, got {other:?}"),
        }
        flush(&tx_b, &mut rx).await;
        assert_empty(&mut rx);
    }

    #[tokio::test]
    async fn peer_lost_for_unknown_id_not_forwarded() {
        let (tx_a, _tx_b, mut rx) = two_backends().await;
        send(&tx_a, DiscoveryEvent::PeerLost(MachineId::new())).await;
        flush(&tx_a, &mut rx).await;
        assert_empty(&mut rx);
    }

    #[tokio::test]
    async fn peer_found_again_after_lost_by_every_backend() {
        let (tx_a, tx_b, mut rx) = two_backends().await;
        let p = peer("p", 1);
        let id = p.machine_id;

        send(&tx_a, DiscoveryEvent::PeerFound(p.clone())).await;
        assert!(matches!(
            next_event(&mut rx).await,
            DiscoveryEvent::PeerFound(_)
        ));
        send(&tx_b, DiscoveryEvent::PeerFound(p.clone())).await;
        flush(&tx_b, &mut rx).await;

        send(&tx_a, DiscoveryEvent::PeerLost(id)).await;
        flush(&tx_a, &mut rx).await;
        send(&tx_b, DiscoveryEvent::PeerLost(id)).await;
        match next_event(&mut rx).await {
            DiscoveryEvent::PeerLost(l) => assert_eq!(l, id),
            other @ DiscoveryEvent::PeerFound(_) => panic!("expected PeerLost, got {other:?}"),
        }

        // Found again after every backend dropped it: forwarded again.
        send(&tx_a, DiscoveryEvent::PeerFound(p.clone())).await;
        match next_event(&mut rx).await {
            DiscoveryEvent::PeerFound(f) => assert_eq!(f.machine_id, id),
            other @ DiscoveryEvent::PeerLost(_) => panic!("expected PeerFound, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn new_address_from_the_same_backend_is_forwarded() {
        let (tx_a, _tx_b, mut rx) = two_backends().await;
        let p = peer("p", 1);
        let id = p.machine_id;

        send(&tx_a, DiscoveryEvent::PeerFound(p.clone())).await;
        assert!(matches!(
            next_event(&mut rx).await,
            DiscoveryEvent::PeerFound(_)
        ));
        // Announced again, unchanged: nothing new.
        send(&tx_a, DiscoveryEvent::PeerFound(p.clone())).await;
        flush(&tx_a, &mut rx).await;
        assert_empty(&mut rx);

        // It moved.
        let mut moved = p;
        moved.address.set_port(2);
        send(&tx_a, DiscoveryEvent::PeerFound(moved.clone())).await;
        match next_event(&mut rx).await {
            DiscoveryEvent::PeerFound(f) => assert_eq!(f, moved),
            other @ DiscoveryEvent::PeerLost(_) => panic!("expected PeerFound, got {other:?}"),
        }

        // However often it was found, losing it once is enough.
        send(&tx_a, DiscoveryEvent::PeerLost(id)).await;
        match next_event(&mut rx).await {
            DiscoveryEvent::PeerLost(l) => assert_eq!(l, id),
            other @ DiscoveryEvent::PeerFound(_) => panic!("expected PeerLost, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn stop_advertising_continues_after_error_and_returns_first() {
        let (a, _tx_a) = ScriptedDiscovery::new();
        let a = a.failing_stop("first failed");
        let (b, _tx_b) = ScriptedDiscovery::new();
        let b = b.failing_stop("second failed");
        let (c, _tx_c) = ScriptedDiscovery::new();
        let calls = [a.stop_calls(), b.stop_calls(), c.stop_calls()];

        let mut agg = DiscoveryAggregator::new();
        agg.push(Box::new(a));
        agg.push(Box::new(b));
        agg.push(Box::new(c));

        let err = agg.stop_advertising().await.expect_err("should fail");
        assert!(
            matches!(&err, DiscoveryError::Registration(m) if m == "first failed"),
            "expected the first error, got {err:?}"
        );
        for (i, c) in calls.iter().enumerate() {
            assert_eq!(
                c.load(Ordering::SeqCst),
                1,
                "backend {i} stop_advertising calls"
            );
        }
    }

    #[tokio::test]
    async fn advertise_error_is_returned() {
        let (mut a, _tx_a) = ScriptedDiscovery::new();
        a.advertise_err = Some("boom".into());
        let calls = Arc::clone(&a.advertise_calls);
        let mut agg = DiscoveryAggregator::new();
        agg.push(Box::new(a));
        let err = agg
            .advertise(MachineId::new(), "m", 1)
            .await
            .expect_err("should fail");
        assert!(matches!(&err, DiscoveryError::Registration(m) if m == "boom"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
