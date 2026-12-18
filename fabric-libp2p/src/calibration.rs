//! LAN peer bandwidth calibration (TASK-341, owner 2026-12-04).
//!
//! The peer-or-upstream rule ([`peer_fabric::transfer_stats`]) may only call a peer slower
//! than the upstream from a measured bandwidth, and a closure's narinfos are all decided
//! before its first NAR arrives. Each node rotates through connected peers under a
//! shared budget and waits at least [`INTERVAL`] between probes of the same peer.
//! It asks for [`PROBE_BYTES`] of
//! pseudo-random bytes and records request-to-first-byte and the body rate with
//! [`TransferStats::record_calibration`](peer_fabric::transfer_stats::TransferStats::record_calibration)
//! under the peer's provider key. The bytes are pseudo-random so no layer could compress
//! them; they are not authenticated (a peer lying about its speed only moves the choice).
//!
//! LAN-confined only, on LAN-provenance connections, like the holdings exchange.
//!
//! Wire: request `len:u32` (big endian, at most [`PROBE_BYTES`]); response `len` bytes.
//!
//! Cost: [`PROBE_BYTES`] per peer per [`INTERVAL`] in each direction a node calibrates
//! (1 MiB / 60 s, about 17 KiB/s per peer pair and direction). Serving is bounded by the
//! same allowance: at most one serve per peer per [`INTERVAL`], whatever it asks.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::{AsyncReadExt, AsyncWriteExt, StreamExt};
use libp2p::{PeerId, StreamProtocol};
use peer_fabric::transfer_stats::Sample;
use tokio::sync::Semaphore;

use crate::swarm::SwarmHandle;

/// Bytes asked for per calibration (owner bound: at most 1 MB).
pub const PROBE_BYTES: u32 = 1_000_000;
/// How often an already calibrated peer is measured again.
pub const INTERVAL: Duration = Duration::from_secs(60);
/// One calibration gives up after this long (the peer is then simply not calibrated).
pub const TIMEOUT: Duration = Duration::from_secs(20);
/// How often new LAN connections are looked for.
const TICK: Duration = Duration::from_millis(250);
/// Calibrations served at once; one more request is refused (stream dropped).
const SERVE_SLOTS: usize = 2;
/// At most two outbound probes in flight and 64 starts per rolling
/// minute (64 MB requested), even when every connection uses a new identity.
const MEASURE_SLOTS: usize = 2;
const MEASURE_STARTS: usize = 64;
/// Independently cap serve starts across identities. Each admitted identity
/// consumes its full allowance even if it abandons the request early.
const SERVE_STARTS: usize = 64;
/// The per-peer serve allowance: at most one served calibration per [`INTERVAL`], the
/// measure side's cadence. Each serve is up to [`PROBE_BYTES`] of filler egress for a
/// ~5-byte request, so a peer looping requests must not turn the LAN into its pipe.
/// Keyed on the peer alone: a reconnect earns no fresh allowance.
const SERVE_ALLOWANCE: Duration = INTERVAL;
/// Write size when serving.
const CHUNK: usize = 64 * 1024;

/// The calibration loop; dropping it stops it.
pub use crate::swarm::abort::AbortOnDropHandle as LanCalibrationTask;

/// Deterministic, incompressible filler (xorshift64*), seeded per request.
fn fill(buf: &mut [u8], state: &mut u64) {
    for chunk in buf.chunks_mut(8) {
        *state ^= *state >> 12;
        *state ^= *state << 25;
        *state ^= *state >> 27;
        let word = state.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
        chunk.copy_from_slice(&word[..chunk.len()]);
    }
}

/// The sample of one calibration: time to the first body byte and to the last.
fn sample(started: Instant, first_byte: Instant, done: Instant, bytes: u64) -> Sample {
    Sample {
        ttfb_ms: first_byte.duration_since(started).as_millis() as u64,
        bytes,
        total_ms: done.duration_since(started).as_millis() as u64,
    }
}

async fn serve(mut stream: libp2p::Stream) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).await.map_err(io)?;
    let mut left = u32::from_be_bytes(len).min(PROBE_BYTES) as usize;
    let mut state = 0x9e37_79b9_7f4a_7c15 ^ left as u64;
    let mut buf = vec![0u8; CHUNK];
    while left > 0 {
        let n = left.min(CHUNK);
        fill(&mut buf[..n], &mut state);
        stream.write_all(&buf[..n]).await.map_err(io)?;
        left -= n;
    }
    stream.close().await.map_err(io)
}

async fn measure(
    mut control: libp2p_stream::Control,
    peer: PeerId,
    connection: libp2p::swarm::ConnectionId,
    protocol: StreamProtocol,
) -> Result<Sample, String> {
    let io = |e: std::io::Error| e.to_string();
    let started = Instant::now();
    let mut stream = control
        .open_stream_on_connection(peer, connection, protocol)
        .await
        .map_err(|e| e.to_string())?;
    stream
        .write_all(&PROBE_BYTES.to_be_bytes())
        .await
        .map_err(io)?;
    stream.flush().await.map_err(io)?;
    let mut buf = vec![0u8; CHUNK];
    let mut first_byte = None;
    let mut got = 0u64;
    while got < u64::from(PROBE_BYTES) {
        let n = stream.read(&mut buf).await.map_err(io)?;
        if n == 0 {
            return Err(format!("calibration stream ended after {got} bytes"));
        }
        first_byte.get_or_insert_with(Instant::now);
        got += n as u64;
    }
    let done = Instant::now();
    let _ = stream.close().await;
    Ok(sample(started, first_byte.unwrap_or(done), done, got))
}

/// Reconnecting does not reset a peer's allowance. A rotating cursor gives
/// later entries a turn even when the connected set exceeds the minute budget.
#[derive(Default)]
struct ProbeBudget {
    last: HashMap<PeerId, Instant>,
    cursor: usize,
}

impl ProbeBudget {
    fn available(&mut self, now: Instant, in_flight: usize) -> usize {
        self.last.retain(|_, at| now.duration_since(*at) < INTERVAL);
        MEASURE_SLOTS
            .saturating_sub(in_flight)
            .min(MEASURE_STARTS - self.last.len())
    }

    fn select<T: Copy>(
        &mut self,
        peers: &[(PeerId, T)],
        now: Instant,
        slots: usize,
        unusable: impl Fn(&PeerId) -> bool,
    ) -> Vec<(PeerId, T)> {
        let mut selected = Vec::new();
        for _ in 0..peers.len() {
            if selected.len() >= slots {
                break;
            }
            let (peer, connection) = peers[self.cursor % peers.len()];
            self.cursor = (self.cursor + 1) % peers.len();
            if self.last.contains_key(&peer) || unusable(&peer) {
                continue;
            }
            self.last.insert(peer, now);
            selected.push((peer, connection));
        }
        selected
    }
}

#[derive(Default)]
struct ServeBudget(HashMap<PeerId, Instant>);

impl ServeBudget {
    fn admit(
        &mut self,
        peer: PeerId,
        now: Instant,
        slots: &Arc<Semaphore>,
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let permit = slots.clone().try_acquire_owned().ok()?;
        self.0
            .retain(|_, at| now.duration_since(*at) < SERVE_ALLOWANCE);
        if self.0.len() >= SERVE_STARTS || self.0.contains_key(&peer) {
            return None;
        }
        self.0.insert(peer, now);
        Some(permit)
    }
}

impl SwarmHandle {
    /// Serve calibration requests from LAN peers and calibrate every LAN-connected peer
    /// (once soon after it connects, then every [`INTERVAL`]). Refused without LAN
    /// confinement.
    pub fn run_lan_calibration(&self) -> Result<LanCalibrationTask, String> {
        let protocol = self.lan_calibration_protocol()?;
        let mut incoming = self
            .metadata_control()
            .accept(protocol.clone())
            .map_err(|e| e.to_string())?;
        let handle = self.clone();
        let slots = Arc::new(Semaphore::new(SERVE_SLOTS));
        Ok(LanCalibrationTask::new(tokio::spawn(async move {
            let mut budget = ProbeBudget::default();
            // Per peer: when the last calibration was SERVED (the egress allowance).
            let mut served = ServeBudget::default();
            let mut serving = tokio::task::JoinSet::new();
            let mut measuring: tokio::task::JoinSet<(PeerId, Result<Sample, String>)> =
                tokio::task::JoinSet::new();
            let mut tick = tokio::time::interval(TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    Some(_) = serving.join_next(), if !serving.is_empty() => {}
                    Some(done) = measuring.join_next(), if !measuring.is_empty() => {
                        let Ok((peer, result)) = done else { continue };
                        match result {
                            Ok(sample) => {
                                let Some(node) = crate::keys::node_id_of_peer_id(&peer) else { continue };
                                tracing::info!(
                                    %peer,
                                    ttfb_ms = sample.ttfb_ms,
                                    bytes_per_s = sample.bytes_per_s(),
                                    bytes = sample.bytes,
                                    "LAN-CALIBRATION"
                                );
                                peer_fabric::transfer_stats::global()
                                    .record_calibration(&node.to_hex(), sample);
                            }
                            Err(why) => tracing::debug!(%peer, %why, "LAN calibration failed"),
                        }
                    }
                    item = incoming.next() => {
                        let Some((peer, connection, stream)) = item else { break };
                        if !handle.metadata_connection_permitted(peer, connection) { continue; }
                        let Some(permit) = served.admit(peer, Instant::now(), &slots) else { continue; };
                        serving.spawn(async move {
                            let _permit = permit;
                            match tokio::time::timeout(TIMEOUT, serve(stream)).await {
                                Ok(Ok(())) => {}
                                Ok(Err(why)) => tracing::debug!(%peer, %why, "LAN calibration serve failed"),
                                Err(_) => tracing::debug!(%peer, "LAN calibration serve timed out"),
                            }
                        });
                    }
                    _ = tick.tick() => {
                        let now = Instant::now();
                        let available = budget.available(now, measuring.len());
                        if available == 0 { continue; }
                        let connected = handle.lan_connected_peers();
                        for (peer, connection) in budget.select(&connected, now, available, |p| handle.peer_unusable(p)) {
                            let control = handle.metadata_control();
                            let protocol = protocol.clone();
                            measuring.spawn(async move {
                                let result = tokio::time::timeout(TIMEOUT, measure(control, peer, connection, protocol))
                                    .await
                                    .unwrap_or_else(|_| Err("calibration timed out".into()));
                                (peer, result)
                            });
                        }
                    }
                }
            }
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filler_is_deterministic_and_not_trivially_compressible() {
        let (mut a, mut b) = (vec![0u8; 4096], vec![0u8; 4096]);
        let (mut sa, mut sb) = (7u64, 7u64);
        fill(&mut a, &mut sa);
        fill(&mut b, &mut sb);
        assert_eq!(a, b);
        let distinct: std::collections::HashSet<u8> = a.iter().copied().collect();
        assert!(
            distinct.len() > 200,
            "{} distinct byte values",
            distinct.len()
        );
    }

    #[test]
    fn a_sample_splits_latency_from_body_time() {
        let t0 = Instant::now();
        let s = sample(
            t0,
            t0 + Duration::from_millis(100),
            t0 + Duration::from_millis(1100),
            1_000_000,
        );
        assert_eq!((s.ttfb_ms, s.total_ms), (100, 1100));
        assert_eq!(s.bytes_per_s(), 1_000_000);
    }

    fn node(seed: u8) -> crate::swarm::Node {
        crate::swarm::Node::start(
            crate::swarm::NodeConfig::new([seed; 32])
                .with_network_scope("lan-calibration-test")
                .with_lan_confinement(true)
                .with_relay_server(false),
        )
        .expect("test node")
    }

    #[test]
    fn security_sec25_reconnects_and_identity_churn_share_a_rolling_budget() {
        let mut budget = ProbeBudget::default();
        let now = Instant::now();
        let peers: Vec<_> = (0..=MEASURE_STARTS)
            .map(|id| (PeerId::random(), id))
            .collect();
        let slots = budget.available(now, MEASURE_SLOTS - 1);
        assert_eq!(budget.select(&peers, now, slots, |_| false), peers[..1]);
        let reconnected = [(peers[0].0, 999)];
        assert!(
            budget
                .select(&reconnected, now, slots, |_| false)
                .is_empty()
        );
        for _ in 1..MEASURE_STARTS {
            let slots = budget.available(now, MEASURE_SLOTS - 1);
            assert_eq!(budget.select(&peers, now, slots, |_| false).len(), 1);
        }
        assert_eq!(budget.available(now + INTERVAL / 2, 0), 0);
        let later = now + INTERVAL;
        let slots = budget.available(later, MEASURE_SLOTS - 1);
        assert_eq!(
            budget.select(&peers, later, slots, |_| false),
            peers[MEASURE_STARTS..]
        );
    }

    #[tokio::test]
    async fn security_sec25_stalled_calibrations_bound_outbound_fanout() {
        let client = node(210);
        let mut peers = Vec::new();
        let mut stalled = tokio::task::JoinSet::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(SERVE_SLOTS + 1);
        for seed in 211..=211 + SERVE_SLOTS as u8 {
            let peer = node(seed);
            let mut incoming = peer
                .handle
                .metadata_control()
                .accept(peer.handle.lan_calibration_protocol().unwrap())
                .unwrap();
            let started = tx.clone();
            stalled.spawn(async move {
                let (_, _, mut stream) = incoming.next().await.unwrap();
                let mut len = [0; 4];
                stream.read_exact(&mut len).await.unwrap();
                // Retain the open stream without answering the request.
                started
                    .send((u32::from_be_bytes(len), stream))
                    .await
                    .unwrap();
            });
            peer.handle
                .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
                .await
                .unwrap();
            client
                .handle
                .dial(peer.handle.listen_addrs().await.remove(0))
                .await
                .unwrap();
            peers.push(peer);
        }
        tokio::time::timeout(TIMEOUT, async {
            while client.handle.lan_connected_peers().len() != peers.len() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("all calibration candidates connected");
        let _task = client.handle.run_lan_calibration().unwrap();
        let mut held = Vec::new();
        for _ in 0..SERVE_SLOTS {
            let (len, stream) = tokio::time::timeout(TIMEOUT / 2, rx.recv())
                .await
                .expect("outbound probes started")
                .unwrap();
            assert_eq!(len, PROBE_BYTES);
            held.push(stream);
        }
        assert!(
            tokio::time::timeout(4 * TICK, rx.recv()).await.is_err(),
            "outbound measurements exceeded the concurrent probe budget"
        );
        drop(held);
        tokio::time::timeout(TIMEOUT / 2, rx.recv())
            .await
            .expect("deferred peer should make progress after a slot frees")
            .unwrap();
    }

    /// Two LAN-confined nodes calibrate each other soon after connecting.
    #[tokio::test]
    async fn lan_peers_calibrate_each_other_after_connecting() {
        let (a, b) = (node(61), node(62));
        let _ta = a.handle.run_lan_calibration().unwrap();
        let _tb = b.handle.run_lan_calibration().unwrap();
        b.handle
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .unwrap();
        let address = b.handle.listen_addrs().await.remove(0);
        a.handle.dial(address).await.unwrap();
        let b_key = crate::keys::node_id_of_peer_id(&b.peer_id)
            .unwrap()
            .to_hex();
        tokio::time::timeout(Duration::from_secs(20), async {
            while peer_fabric::transfer_stats::global()
                .calibration(&b_key)
                .is_none()
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("a calibrated b");
        let s = peer_fabric::transfer_stats::global()
            .calibration(&b_key)
            .unwrap();
        assert!(s.bytes_per_s.median > 0);
    }

    /// A peer that loops calibration requests gets at most the serve allowance: one
    /// serve per peer per INTERVAL (the measure side's cadence), so a ~5-byte request
    /// cannot farm PROBE_BYTES of filler egress. Old code served every request - only
    /// SERVE_SLOTS bounded concurrency, nothing bounded a serial loop.
    #[tokio::test]
    async fn a_looping_peer_gets_one_serve_per_interval() {
        let (a, b) = (node(64), node(65));
        let _tb = b.handle.run_lan_calibration().unwrap();
        b.handle
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .unwrap();
        let address = b.handle.listen_addrs().await.remove(0);
        a.handle.dial(address).await.unwrap();
        let protocol = a.handle.lan_calibration_protocol().unwrap();
        let connection = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some((_, c)) = a
                    .handle
                    .lan_connected_peers()
                    .into_iter()
                    .find(|(p, _)| p == &b.peer_id)
                {
                    return c;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("a connected to b");
        let mut control = a.handle.metadata_control();
        let mut buf = vec![0u8; CHUNK];
        let mut served_ok = 0;
        for _ in 0..4 {
            let mut stream = match control
                .open_stream_on_connection(b.peer_id, connection, protocol.clone())
                .await
            {
                Ok(stream) => stream,
                Err(_) => continue,
            };
            let mut got = 0u64;
            let complete = stream.write_all(&PROBE_BYTES.to_be_bytes()).await.is_ok()
                && loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break false,
                        Ok(n) if got + n as u64 >= u64::from(PROBE_BYTES) => break true,
                        Ok(n) => got += n as u64,
                    }
                };
            if complete {
                served_ok += 1;
            }
        }
        assert_eq!(
            served_ok, 1,
            "the allowance is one serve per peer per interval"
        );
    }

    #[test]
    fn security_sec28_saturation_and_expiry_do_not_leak_allowances() {
        let slots = Arc::new(Semaphore::new(1));
        let mut budget = ServeBudget::default();
        let now = Instant::now();
        let peer = PeerId::random();
        let held = budget.admit(peer, now, &slots).unwrap();
        for _ in 0..SERVE_STARTS {
            assert!(budget.admit(PeerId::random(), now, &slots).is_none());
        }
        assert_eq!(budget.0.len(), 1);
        drop(held);
        assert!(budget.admit(peer, now, &slots).is_none());
        for _ in 1..SERVE_STARTS {
            assert!(budget.admit(PeerId::random(), now, &slots).is_some());
        }
        assert!(budget.admit(PeerId::random(), now, &slots).is_none());
        assert_eq!(budget.0.len(), SERVE_STARTS);
        assert!(budget.admit(peer, now + SERVE_ALLOWANCE, &slots).is_some());
        assert_eq!(budget.0.len(), 1);
    }

    #[tokio::test]
    async fn security_sec28_rotating_inbound_identities_share_a_serve_budget() {
        let server = node(246);
        let _task = server.handle.run_lan_calibration().unwrap();
        server
            .handle
            .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
            .await
            .unwrap();
        let address = server.handle.listen_addrs().await.remove(0);
        // Sequential one-byte requests spend one start each without requiring
        // dozens of concurrent sockets or transferring 65 MB of filler.
        tokio::time::timeout(SERVE_ALLOWANCE, async {
            for i in 0..=MEASURE_STARTS {
                let client = node(i as u8 + 1);
                client.handle.dial(address.clone()).await.unwrap();
                let connection = loop {
                    if let Some((_, connection)) = client
                        .handle
                        .lan_connected_peers()
                        .into_iter()
                        .find(|(peer, _)| peer == &server.peer_id)
                    {
                        break connection;
                    }
                    tokio::task::yield_now().await;
                };
                let mut stream = client
                    .handle
                    .metadata_control()
                    .open_stream_on_connection(
                        server.peer_id,
                        connection,
                        client.handle.lan_calibration_protocol().unwrap(),
                    )
                    .await
                    .unwrap();
                let served = stream.write_all(&1u32.to_be_bytes()).await.is_ok()
                    && stream.flush().await.is_ok()
                    && stream.read_exact(&mut [0u8; 1]).await.is_ok();
                assert_eq!(served, i < MEASURE_STARTS, "rotating identity #{}", i + 1);
            }
        })
        .await
        .expect("exercise all identities inside one serve interval");
    }

    #[test]
    fn calibration_is_refused_without_lan_confinement() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let n = crate::swarm::Node::start(
                crate::swarm::NodeConfig::new([63; 32])
                    .with_network_scope("lan-calibration-test")
                    .with_lan_confinement(false)
                    .with_relay_server(false),
            )
            .unwrap();
            assert!(n.handle.run_lan_calibration().is_err());
        });
    }
}
