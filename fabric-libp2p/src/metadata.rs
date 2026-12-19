//! Bounded, named-key LAN metadata exchange. No inventory or public DHT writes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::{AsyncReadExt, AsyncWriteExt, StreamExt};
use libp2p::{PeerId, StreamProtocol};

use crate::swarm::SwarmHandle;
pub use crate::swarm::abort::AbortOnDropHandle as LanMetadataServer;

pub(crate) const LAN_METADATA_FANOUT: usize = 8;
/// Concurrent metadata serve streams per node. A cold closure asks once per path.
pub(crate) const METADATA_SERVE_SLOTS: usize = 32;
/// Nix can request 25 narinfos concurrently from a single client.
const METADATA_SLOTS_PER_PEER: usize = 25;
/// The request is a single 32-byte hash, independent of lookup time.
const METADATA_HEADER_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const MAX_LAN_METADATA_ADDRESSES: usize = 8;

pub const MAX_LAN_NARINFO: usize = 64 * 1024;
pub const LAN_METADATA_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a LAN peer that failed a metadata exchange (no connection, no stream, or no
/// answer within [`LAN_METADATA_TIMEOUT`]) is skipped as a candidate. A frozen or asleep
/// peer keeps its connection open, so without this every cold narinfo would wait out the
/// full timeout again (TASK-309). A peer that answers, even "not held", is never backed off.
pub const LAN_METADATA_BACKOFF: Duration = Duration::from_secs(30);
/// When a peer with no RTT measurement yet becomes suspect on an unanswered request.
pub const LAN_SUSPECT_AFTER_UNMEASURED: Duration = Duration::from_millis(250);

/// Implemented by the composition root, which owns local Nix metadata and trust.
#[async_trait]
pub trait LanMetadataSource: Send + Sync {
    async fn lookup(&self, peer: PeerId, store_hash: &str) -> Option<Vec<u8>>;
}

pub fn valid_store_hash(hash: &str) -> bool {
    hash.len() == 32
        && hash
            .bytes()
            .all(|b| b"0123456789abcdfghijklmnpqrsvwxyz".contains(&b))
}

#[derive(Default)]
struct MetadataSlots(Mutex<HashMap<PeerId, usize>>);

struct MetadataPermit {
    slots: Arc<MetadataSlots>,
    peer: PeerId,
}

impl MetadataSlots {
    fn admit(self: &Arc<Self>, peer: PeerId) -> Option<MetadataPermit> {
        let mut active = self.0.lock().expect("metadata admission poisoned");
        // Only active identities are retained, so this sum visits at most 32 entries.
        if active.values().sum::<usize>() >= METADATA_SERVE_SLOTS {
            return None;
        }
        let count = active.entry(peer).or_default();
        if *count >= METADATA_SLOTS_PER_PEER {
            return None;
        }
        *count += 1;
        Some(MetadataPermit {
            slots: self.clone(),
            peer,
        })
    }
}

impl Drop for MetadataPermit {
    fn drop(&mut self) {
        let mut active = self.slots.0.lock().expect("metadata admission poisoned");
        let count = active.get_mut(&self.peer).expect("live metadata permit");
        *count -= 1;
        if *count == 0 {
            active.remove(&self.peer);
        }
    }
}

impl SwarmHandle {
    fn accept_lan_metadata(&self) -> Result<libp2p_stream::IncomingStreams, String> {
        let protocol = self.lan_metadata_protocol()?;
        // Hold one Nix client's burst while the accept task is unscheduled.
        // The channel's sole sender already owns one slot. Every queued
        // stream still needs LAN authorization and an active serve permit.
        self.metadata_control()
            .accept_with_backlog(protocol, METADATA_SLOTS_PER_PEER - 1)
            .map_err(|e| e.to_string())
    }

    /// Install only on a LAN-confined node. Each accepted stream is authorized
    /// by its actual connection, before spending a bounded concurrency slot.
    pub fn serve_lan_metadata(
        &self,
        source: Arc<dyn LanMetadataSource>,
    ) -> Result<LanMetadataServer, String> {
        let mut incoming = self.accept_lan_metadata()?;
        let handle = self.clone();
        // A cold closure's narinfo burst asks one metadata question per path (the
        // holdings-lag probe), so a single-digit slot count makes the peers queue
        // behind it; Nix's own fetch parallelism (http-connections, 25) is the ceiling.
        let slots = Arc::new(MetadataSlots::default());
        Ok(LanMetadataServer::new(tokio::spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
                    item = incoming.next() => {
                        let Some((peer, connection, mut stream)) = item else { break };
                        if !handle.metadata_connection_permitted(peer, connection) { continue; }
                        let Some(permit) = slots.admit(peer) else { continue };
                        let source = source.clone();
                        tasks.spawn(async move {
                            let _permit = permit;
                            let exchange = async {
                                let mut hash = [0u8; 32];
                                tokio::time::timeout(METADATA_HEADER_TIMEOUT, stream.read_exact(&mut hash))
                                    .await.ok()?.ok()?;
                                let hash = std::str::from_utf8(&hash).ok()?;
                                if !valid_store_hash(hash) { return None; }
                                let bytes = source.lookup(peer, hash).await.unwrap_or_default();
                                if bytes.len() > MAX_LAN_NARINFO { return None; }
                                stream.write_all(&(bytes.len() as u32).to_be_bytes()).await.ok()?;
                                stream.write_all(&bytes).await.ok()?;
                                stream.close().await.ok()
                            };
                            let _ = tokio::time::timeout(LAN_METADATA_TIMEOUT, exchange).await;
                        });
                    }
                }
            }
        })))
    }

    /// Query at most eight routing peers on the confined LAN, skipping peers that recently
    /// failed to answer ([`LAN_METADATA_BACKOFF`]). The caller verifies signatures and can
    /// continue past an invalid first answer.
    pub async fn lan_metadata_candidates(&self) -> Vec<PeerId> {
        if self.lan_metadata_protocol().is_err() {
            return Vec::new();
        }
        let mut peers = self.metadata_peers().await;
        peers.retain(|peer| !self.metadata_peer_backed_off(*peer));
        peers
    }

    /// Partition the candidate set into possible holders and peers whose
    /// advertised holdings exclude this store hash.
    pub async fn lan_metadata_candidates_for(&self, hash: &str) -> (Vec<PeerId>, Vec<PeerId>) {
        let holdings = self.lan_holdings();
        let page = self.lan_metadata_candidates().await;
        // A rotating routing page can miss the only connected holder. Give
        // live positives first choice, then fill unused slots from that page.
        let mut selected = Vec::with_capacity(LAN_METADATA_FANOUT);
        for peer in self.connected_store_routes(hash, &page) {
            // The current page already passed the liveness and backoff checks.
            if page.contains(&peer) || !self.metadata_peer_backed_off(peer) {
                selected.push(peer);
                if selected.len() == LAN_METADATA_FANOUT {
                    break;
                }
            }
        }
        for peer in page {
            if selected.len() == LAN_METADATA_FANOUT {
                break;
            }
            if !selected.contains(&peer) {
                selected.push(peer);
            }
        }
        selected
            .into_iter()
            .partition(|peer| holdings.may_hold_store(peer, hash).unwrap_or(true))
    }

    pub async fn fetch_lan_metadata(&self, peer: PeerId, hash: &str) -> Option<Vec<u8>> {
        if !valid_store_hash(hash) {
            return None;
        }
        let protocol: StreamProtocol = self.lan_metadata_protocol().ok()?;
        // Local overload is neither evidence of a failed peer nor a reply
        // that should clear a previous failure.
        enum Reply {
            LocalQueueFull,
            Answer(Option<Vec<u8>>),
        }
        let deadline = tokio::time::Instant::now() + LAN_METADATA_TIMEOUT;
        let watch = self.liveness().watch_metadata(peer);
        // Waiting for our own swarm worker is not peer latency. Keep it
        // inside the total deadline but outside the suspect timer.
        let (live, addresses) = tokio::time::timeout_at(deadline, self.metadata_peer_route(peer))
            .await
            .ok()?;
        let exchange = async {
            let connection = match live {
                Some(connection) => connection,
                None => self
                    .connect_lan_metadata(peer, addresses, LAN_METADATA_TIMEOUT)
                    .await
                    .map_err(drop)?,
            };
            let mut stream = match self
                .metadata_control()
                .open_stream_on_connection(peer, connection, protocol)
                .await
            {
                Ok(stream) => stream,
                Err(error) if crate::swarm::open_queue_full(&error) => {
                    return Ok(Reply::LocalQueueFull);
                }
                Err(_) => return Err(()),
            };
            let mut size = [0u8; 4];
            stream.write_all(hash.as_bytes()).await.map_err(drop)?;
            stream.flush().await.map_err(drop)?;
            stream.read_exact(&mut size).await.map_err(drop)?;
            let size = u32::from_be_bytes(size) as usize;
            if size == 0 {
                return Ok(Reply::Answer(None));
            }
            if size > MAX_LAN_NARINFO {
                return Err(());
            }
            let mut bytes = vec![0u8; size];
            stream.read_exact(&mut bytes).await.map_err(drop)?;
            let mut tail = [0u8; 1];
            if stream.read(&mut tail).await.map_err(drop)? != 0 {
                return Err(());
            }
            Ok(Reply::Answer(Some(bytes)))
        };
        // TASK-335: past the peer's RTT timeout an unanswered request marks it suspect (not
        // a candidate, not worth a raw rewrite) while the request keeps running; any answer
        // clears it. A peer frozen a moment ago is caught here, long before ping liveness.
        let rtt_timeout = self
            .lan_rtt_timeout(&peer)
            .unwrap_or(LAN_SUSPECT_AFTER_UNMEASURED);
        let exchange = async {
            tokio::pin!(exchange);
            tokio::select! {
                biased;
                done = &mut exchange => done,
                () = tokio::time::sleep(rtt_timeout) => {
                    if watch.timed_out() {
                        tracing::debug!(%peer, ?rtt_timeout, "LAN metadata peer slower than its RTT timeout; suspect");
                    }
                    exchange.await
                }
            }
        };
        let outcome = tokio::time::timeout_at(deadline, exchange).await;
        match outcome {
            Ok(Ok(Reply::LocalQueueFull)) => None,
            Ok(Ok(Reply::Answer(answer))) => {
                // Only overlapping requests need a new epoch allocation.
                drop(watch);
                self.clear_metadata_backoff(peer);
                answer
            }
            Ok(Err(())) | Err(_) => {
                self.back_off_metadata_peer(watch);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swarm::{Node, NodeConfig};

    struct EchoMetadata;
    #[async_trait]
    impl LanMetadataSource for EchoMetadata {
        async fn lookup(&self, _: PeerId, hash: &str) -> Option<Vec<u8>> {
            Some(format!("metadata-for-{hash}").into_bytes())
        }
    }

    struct SlowMetadata(Duration);
    #[async_trait]
    impl LanMetadataSource for SlowMetadata {
        async fn lookup(&self, _: PeerId, hash: &str) -> Option<Vec<u8>> {
            tokio::time::sleep(self.0).await;
            Some(hash.as_bytes().to_vec())
        }
    }

    /// TASK-335: a peer that does not answer within its RTT timeout (here unmeasured, so
    /// LAN_SUSPECT_AFTER_UNMEASURED) is unusable while the request keeps running; its late
    /// answer still arrives and clears it. A frozen peer is caught like this before ping
    /// liveness can notice it; a slow one is not cut off.
    #[tokio::test]
    async fn an_unanswered_request_makes_the_peer_suspect_until_it_answers() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let consumer = confined_node(133);
            let provider = confined_node(134);
            provider
                .handle
                .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
                .await
                .unwrap();
            let address = provider.handle.listen_addrs().await.remove(0);
            let peer = provider.peer_id;
            let _server = provider
                .handle
                .serve_lan_metadata(Arc::new(SlowMetadata(Duration::from_millis(600))))
                .unwrap();
            consumer.handle.add_address(peer, address).await;
            let hash = "00000000000000000000000000000000";
            let handle = consumer.handle.clone();
            let fetch = tokio::spawn(async move { handle.fetch_lan_metadata(peer, hash).await });
            // The provider is alive and still answers pings, and a ping answer clears the
            // mark (alive, merely slow), so look for the window instead of one instant.
            let mut seen_suspect = false;
            while !fetch.is_finished() {
                seen_suspect |= consumer.handle.peer_unusable(&peer);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(seen_suspect, "unanswered past its timeout: suspect");
            assert_eq!(
                fetch.await.unwrap(),
                Some(hash.as_bytes().to_vec()),
                "not cut off"
            );
            assert!(
                !consumer.handle.peer_unusable(&peer),
                "its answer clears it"
            );
        })
        .await
        .expect("bounded");
    }

    fn confined_node(seed: u8) -> Node {
        Node::start(
            NodeConfig::new([seed; 32])
                .with_network_scope("lan-metadata-reconnect-test")
                .with_lan_confinement(true)
                .with_relay_server(false),
        )
        .expect("confined test node")
    }

    async fn connected_pair() -> (Node, Node, libp2p::swarm::ConnectionId) {
        let provider = confined_node(151);
        let consumer = confined_node(152);
        provider
            .handle
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .unwrap();
        let address = provider.handle.listen_addrs().await.remove(0);
        consumer
            .handle
            .add_address(provider.peer_id, address.clone())
            .await;
        consumer
            .handle
            .connect_lan_metadata(provider.peer_id, vec![address], Duration::from_secs(5))
            .await
            .unwrap();
        let connection = consumer
            .handle
            .metadata_peer_route(provider.peer_id)
            .await
            .0
            .unwrap();
        (provider, consumer, connection)
    }

    fn fill_open_queue(
        handle: &SwarmHandle,
        peer: PeerId,
        connection: libp2p::swarm::ConnectionId,
    ) {
        use futures::FutureExt;
        // Poll and cancel without yielding to the handler. These requests
        // remain queued until its next poll on this current-thread runtime.
        let protocol = handle.lan_metadata_protocol().unwrap();
        let mut control = handle.metadata_control();
        for _ in 0..64 {
            assert!(
                control
                    .open_stream_on_connection(peer, connection, protocol.clone())
                    .now_or_never()
                    .is_none()
            );
        }
        assert!(matches!(
            control.open_stream_on_connection(peer, connection, protocol).now_or_never(),
            Some(Err(libp2p_stream::OpenStreamError::Io(error)))
                if error.kind() == std::io::ErrorKind::WouldBlock
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn perf55_full_local_queue_does_not_back_off_metadata_peer() {
        use futures::FutureExt;
        let (provider, consumer, connection) = connected_pair().await;
        let peer = provider.peer_id;
        let handle = &consumer.handle;
        let lookup = handle.fetch_lan_metadata(peer, "00000000000000000000000000000000");
        tokio::pin!(lookup);
        assert!(futures::poll!(&mut lookup).is_pending());
        // The worker answers commands in FIFO order. Complete route discovery
        // before filling the queue so the lookup's next poll attempts the open.
        assert_eq!(handle.metadata_peer_route(peer).await.0, Some(connection));
        fill_open_queue(handle, peer, connection);
        assert_eq!(lookup.now_or_never(), Some(None));
        assert!(!handle.liveness().is_suspect(&peer));
        assert!(
            !handle.metadata_peer_backed_off(peer),
            "local saturation penalized a remote peer"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn perf55_full_local_queue_does_not_trigger_nar_redial() {
        use crate::swarm::{NarFetchRequest, NarStreamOutcome};
        use futures::FutureExt;
        let (provider, consumer, connection) = connected_pair().await;
        let peer = provider.peer_id;
        let timeout = Duration::from_secs(5);
        let open = |id| {
            consumer
                .handle
                .open_nar_stream_attributed_on_connection(
                    peer,
                    id,
                    NarFetchRequest::new(
                        peer_fabric::Blake3Digest::from_raw_nar(b"test"),
                        None,
                        timeout,
                        timeout,
                        peer_fabric::ACCEPT_RAW,
                    ),
                    Arc::new(peer_fabric::InflightMeter::new()),
                    tokio::time::Instant::now() + timeout,
                )
                .now_or_never()
                .expect("queue rejection should be immediate")
        };
        // A genuine stale route still needs the fresh-dial retry.
        assert!(matches!(
            open(libp2p::swarm::ConnectionId::new_unchecked(usize::MAX)),
            NarStreamOutcome::NotOpened(_)
        ));
        fill_open_queue(&consumer.handle, peer, connection);
        // Transport maps NotOpened to NotReached, triggering a fresh dial.
        assert!(
            matches!(open(connection), NarStreamOutcome::LocalQueueFull(_)),
            "local queue saturation triggered the unreachable-provider retry"
        );
    }

    #[tokio::test]
    async fn perf53_late_transport_failure_cannot_back_off_a_responsive_peer() {
        const OLD: &str = "00000000000000000000000000000000";
        const LIVE: &str = "11111111111111111111111111111111";
        const FRESH: &str = "22222222222222222222222222222222";
        #[derive(Default)]
        struct OrderedReplies {
            started: tokio::sync::Notify,
            release: tokio::sync::Notify,
        }
        #[async_trait]
        impl LanMetadataSource for OrderedReplies {
            async fn lookup(&self, _: PeerId, hash: &str) -> Option<Vec<u8>> {
                if hash == LIVE {
                    return Some(b"answer".to_vec());
                }
                if hash == OLD {
                    self.started.notify_one();
                    self.release.notified().await;
                }
                // The server drops this stream without sending a size header.
                Some(vec![0; MAX_LAN_NARINFO + 1])
            }
        }
        tokio::time::timeout(Duration::from_secs(15), async {
            let consumer = confined_node(141);
            let provider = confined_node(142);
            let peer = provider.peer_id;
            provider
                .handle
                .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
                .await
                .unwrap();
            let address = provider.handle.listen_addrs().await.remove(0);
            let replies = Arc::new(OrderedReplies::default());
            let _server = provider.handle.serve_lan_metadata(replies.clone()).unwrap();
            let handle = &consumer.handle;
            handle.add_address(peer, address).await;
            let old = handle.fetch_lan_metadata(peer, OLD);
            let newer = async {
                replies.started.notified().await;
                assert_eq!(
                    handle.fetch_lan_metadata(peer, LIVE).await,
                    Some(b"answer".to_vec())
                );
                replies.release.notify_one();
            };
            let (failure, ()) = tokio::join!(old, newer);
            assert!(failure.is_none());
            let stale_backoff = handle.metadata_peer_backed_off(peer);
            assert!(handle.fetch_lan_metadata(peer, FRESH).await.is_none());
            assert!(
                handle.metadata_peer_backed_off(peer),
                "fresh failure must back off"
            );
            assert!(
                !stale_backoff,
                "old failure erased a newer successful reply"
            );
        })
        .await
        .expect("bounded concurrent metadata exchanges");
    }

    #[tokio::test]
    async fn security_sec63_metadata_permits_release_on_cancellation() {
        let slots = Arc::new(MetadataSlots::default());
        let peer = PeerId::random();
        let batch: Vec<_> = (0..25).map(|_| slots.admit(peer).unwrap()).collect();
        assert!(slots.admit(peer).is_none());
        let others: Vec<_> = (25..METADATA_SERVE_SLOTS)
            .map(|_| slots.admit(PeerId::random()).unwrap())
            .collect();
        assert!(slots.admit(PeerId::random()).is_none());
        let job = tokio::spawn(async move {
            let _batch = batch;
            std::future::pending::<()>().await;
        });
        job.abort();
        assert!(job.await.unwrap_err().is_cancelled());
        assert!(slots.admit(peer).is_some());
        drop(others);
        assert!(slots.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn perf54_metadata_burst_survives_a_paused_accept_loop() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let provider = confined_node(143);
            let consumer = confined_node(144);
            let mut incoming = provider.handle.accept_lan_metadata().unwrap();
            provider
                .handle
                .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
                .await
                .unwrap();
            let address = provider.handle.listen_addrs().await.remove(0);
            let peer = provider.peer_id;
            consumer.handle.add_address(peer, address.clone()).await;
            consumer
                .handle
                .connect_lan_metadata(peer, vec![address], Duration::from_secs(5))
                .await
                .unwrap();

            // Hold the real listener unpolled while separate queries open
            // on the same connection. No answer is possible until we drain it.
            let mut requests = Vec::new();
            for i in 0..METADATA_SLOTS_PER_PEER {
                let handle = consumer.handle.clone();
                let hash = format!("{i:032}");
                requests.push(tokio::spawn(async move {
                    let answer = handle.fetch_lan_metadata(peer, &hash).await;
                    (hash, answer)
                }));
            }
            while futures::Stream::size_hint(&incoming).0 < requests.len()
                && !requests.iter().any(|request| request.is_finished())
            {
                tokio::task::yield_now().await;
            }
            assert_eq!(
                futures::Stream::size_hint(&incoming).0,
                requests.len(),
                "metadata opens dropped before the per-peer admission gate"
            );
            for _ in &requests {
                let (client, connection, mut stream) = incoming.next().await.unwrap();
                assert_eq!(client, consumer.peer_id);
                assert!(
                    provider
                        .handle
                        .metadata_connection_permitted(client, connection)
                );
                let mut hash = [0; 32];
                stream.read_exact(&mut hash).await.unwrap();
                stream.write_all(&32u32.to_be_bytes()).await.unwrap();
                stream.write_all(&hash).await.unwrap();
                stream.close().await.unwrap();
            }
            for request in requests {
                let (hash, answer) = request.await.unwrap();
                assert_eq!(answer.as_deref(), Some(hash.as_bytes()));
            }
        })
        .await
        .expect("bounded concurrent metadata opens");
    }

    #[tokio::test]
    async fn security_sec63_one_peer_cannot_occupy_every_metadata_slot() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let provider = confined_node(135);
            let busy = confined_node(136);
            let healthy = confined_node(137);
            let _server = provider
                .handle
                .serve_lan_metadata(Arc::new(EchoMetadata))
                .unwrap();
            provider
                .handle
                .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
                .await
                .unwrap();
            let address = provider.handle.listen_addrs().await.remove(0);
            let peer = provider.peer_id;
            let hash = "00000000000000000000000000000000";
            let expected = format!("metadata-for-{hash}").into_bytes();
            for client in [&busy, &healthy] {
                client.handle.add_address(peer, address.clone()).await;
                assert_eq!(
                    client.handle.fetch_lan_metadata(peer, hash).await,
                    Some(expected.clone())
                );
            }
            let connection = busy.handle.metadata_peer_route(peer).await.0.unwrap();
            let protocol = busy.handle.lan_metadata_protocol().unwrap();
            let mut stalled = Vec::new();
            for _ in 0..METADATA_SERVE_SLOTS {
                let mut stream = busy
                    .handle
                    .metadata_control()
                    .open_stream_on_connection(peer, connection, protocol.clone())
                    .await
                    .unwrap();
                // A per-peer limit can close excess streams before this write.
                if stream.write_all(&hash.as_bytes()[..1]).await.is_ok() {
                    let _ = stream.flush().await;
                }
                stalled.push(stream);
            }
            // Wait for rejection of a subsequent stream on the same connection.
            // This orders the healthy probe after admission without a timing sleep.
            let mut excess = busy
                .handle
                .metadata_control()
                .open_stream_on_connection(peer, connection, protocol)
                .await
                .unwrap();
            let _ = excess.write_all(hash.as_bytes()).await;
            let _ = excess.flush().await;
            assert!(!matches!(excess.read(&mut [0u8; 1]).await, Ok(1)));
            assert_eq!(
                healthy.handle.fetch_lan_metadata(peer, hash).await,
                Some(expected.clone()),
                "one peer's partial requests blocked a distinct metadata client"
            );
            // A normal Nix batch of 25 concurrent requests must still fit.
            for mut stream in stalled.into_iter().take(25) {
                stream.write_all(&hash.as_bytes()[1..]).await.unwrap();
                stream.flush().await.unwrap();
                let mut answer = vec![0u8; 4 + expected.len()];
                stream.read_exact(&mut answer).await.unwrap();
                assert_eq!(&answer[4..], expected.as_slice());
            }
        })
        .await
        .expect("admission must not wait for the 20s metadata timeout");
    }

    #[tokio::test]
    async fn metadata_reconnects_to_known_lan_peer_after_connection_loss() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let consumer = confined_node(131);
            let provider = confined_node(132);
            provider
                .handle
                .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
                .await
                .unwrap();
            let address = provider.handle.listen_addrs().await.remove(0);
            let peer = provider.peer_id;
            let server = provider
                .handle
                .serve_lan_metadata(Arc::new(EchoMetadata))
                .unwrap();
            consumer.handle.add_address(peer, address.clone()).await;
            let hash = "00000000000000000000000000000000";
            let expected = format!("metadata-for-{hash}").into_bytes();
            assert!(
                consumer
                    .handle
                    .lan_metadata_candidates()
                    .await
                    .contains(&peer)
            );
            assert_eq!(
                consumer.handle.fetch_lan_metadata(peer, hash).await,
                Some(expected.clone())
            );
            assert!(consumer.handle.is_connected(peer).await);

            // Real transport closure, retaining only the consumer's known LAN route.
            // Mutating candidate selection back to live connections loses this peer.
            drop(server);
            drop(provider);
            while consumer.handle.is_connected(peer).await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                consumer
                    .handle
                    .lan_metadata_candidates()
                    .await
                    .contains(&peer),
                "a disconnected known LAN peer must remain a metadata candidate"
            );
            let (connection, addresses) = consumer.handle.metadata_peer_route(peer).await;
            assert!(connection.is_none());
            assert!(
                addresses
                    .iter()
                    .any(|known| known.to_string().starts_with(&address.to_string()))
            );

            // TASK-309: a failed exchange (nothing listens at the retained route) backs the
            // peer off, so later cold narinfos skip it instead of waiting for it again.
            assert_eq!(consumer.handle.fetch_lan_metadata(peer, hash).await, None);
            assert!(
                !consumer
                    .handle
                    .lan_metadata_candidates()
                    .await
                    .contains(&peer),
                "a peer that failed to answer must be skipped during its backoff"
            );

            let provider = confined_node(132);
            provider.handle.listen(address).await.unwrap();
            let _server = provider
                .handle
                .serve_lan_metadata(Arc::new(EchoMetadata))
                .unwrap();
            assert_eq!(
                consumer.handle.fetch_lan_metadata(peer, hash).await,
                Some(expected),
                "metadata lookup must reconnect using the retained LAN route"
            );
            assert!(
                consumer
                    .handle
                    .lan_metadata_candidates()
                    .await
                    .contains(&peer),
                "a successful answer must end the backoff"
            );
            let (connection, _) = consumer.handle.metadata_peer_route(peer).await;
            assert!(
                consumer
                    .handle
                    .metadata_connection_permitted(peer, connection.unwrap())
            );

            let rejected = consumer
                .handle
                .connect_lan_metadata(
                    peer,
                    vec!["/ip4/203.0.113.7/tcp/1234".parse().unwrap()],
                    Duration::from_secs(1),
                )
                .await;
            assert!(rejected.unwrap_err().contains("direct LAN addresses"));
        })
        .await
        .expect("metadata reconnect is bounded");
    }
}
