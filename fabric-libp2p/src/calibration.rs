//! LAN peer bandwidth calibration (TASK-341, owner 2026-12-04).
//!
//! The peer-or-upstream rule ([`peer_fabric::transfer_stats`]) may only call a peer slower
//! than the upstream from a measured bandwidth, and a closure's narinfos are all decided
//! before its first NAR arrives. So each lan-share node measures every LAN-connected peer
//! soon after connecting and then every [`INTERVAL`]: it asks for [`PROBE_BYTES`] of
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
//! (1 MiB / 60 s, about 17 KiB/s per peer pair and direction).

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
            // Per peer: when the last calibration started (and on which connection).
            let mut last: HashMap<PeerId, (libp2p::swarm::ConnectionId, Instant)> = HashMap::new();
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
                        let Ok(permit) = slots.clone().try_acquire_owned() else { continue };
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
                        let connected = handle.lan_connected_peers();
                        last.retain(|peer, _| connected.iter().any(|(p, _)| p == peer));
                        let now = Instant::now();
                        for (peer, connection) in connected {
                            let due = match last.get(&peer) {
                                None => true,
                                Some((conn, at)) => *conn != connection || now.duration_since(*at) >= INTERVAL,
                            };
                            if !due || handle.peer_unusable(&peer) { continue; }
                            last.insert(peer, (connection, now));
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
