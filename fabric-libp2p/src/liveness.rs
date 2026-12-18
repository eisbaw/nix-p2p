//! LAN peer liveness from libp2p ping (TASK-337, owner 2026-12-04).
//!
//! A frozen or asleep LAN peer keeps its TCP connection, so without this every lookup that
//! touched it waited out the 5 s discovery deadline. On a LAN-confined node every connected
//! peer is pinged every [`PING_INTERVAL`] with a [`PING_TIMEOUT`]; after
//! [`DOWN_AFTER_MISSED_PINGS`] misses in a row the peer is DOWN: the swarm worker removes it
//! from the kad routing table and the fabric reports it unusable as a provider. One answered
//! ping makes it UP again and its last known address goes back into kad.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use libp2p::{Multiaddr, PeerId};

/// How often each LAN peer is pinged.
pub const PING_INTERVAL: Duration = Duration::from_millis(1000);
/// How long a ping may take on a LAN before it counts as missed.
pub const PING_TIMEOUT: Duration = Duration::from_millis(500);
/// Missed pings in a row before a peer is considered down (one miss can be a load spike).
pub const DOWN_AFTER_MISSED_PINGS: u32 = 2;
/// How long dials to a DOWN peer are refused. A frozen peer's kernel still accepts TCP, so a
/// kad query told about it by another peer would otherwise dial it and wait; refusing makes
/// that dial fail at once. After this window one dial is let through to re-probe.
pub const REDIAL_DOWN_PEER_AFTER: Duration = Duration::from_secs(30);
/// Most peers tracked; past this the table is cleared.
const MAX_PEERS: usize = 4096;

#[derive(Debug, Default)]
struct State {
    missed: u32,
    down: bool,
    down_since: Option<std::time::Instant>,
    addr: Option<Multiaddr>,
    rtt: Option<Duration>,
    /// Smoothed RTT, srtt = 7/8 srtt + 1/8 sample (RFC 6298).
    srtt: Option<Duration>,
    /// Smallest RTT answered since the peer became known: the path's propagation delay,
    /// unlike srtt not inflated by pings queueing behind bulk data on the connection.
    min_rtt: Option<Duration>,
    /// When the last ping was answered.
    last_ok: Option<std::time::Instant>,
    /// A LAN metadata request to it went unanswered past its RTT timeout; cleared by the
    /// next answer of any kind (metadata or ping).
    suspect: bool,
    /// Outstanding requests share this token until a metadata reply arrives.
    /// A forgotten peer also gets a fresh token when it rejoins.
    metadata_epoch: Arc<()>,
}

impl State {
    /// RTTs describe one network path; a new path must be measured afresh (raw NARs are
    /// chosen by `min_rtt`, timeouts by `srtt`).
    fn forget_path(&mut self) {
        self.rtt = None;
        self.srtt = None;
        self.min_rtt = None;
    }
}

/// The host part of a connection address (its first component, e.g. `/ip4/10.0.0.2`); the
/// port of an inbound connection is ephemeral and does not name a path.
fn remote_host(addr: &Multiaddr) -> Option<libp2p::multiaddr::Protocol<'_>> {
    addr.iter().next()
}

/// Slack on top of [`PING_INTERVAL`] + RTT timeout for timer jitter on a loaded host.
pub const PING_STALE_SLACK: Duration = Duration::from_millis(100);

/// Floor of a RTT-derived LAN timeout: a 1 ms LAN must still tolerate a scheduling hiccup.
pub const RTT_TIMEOUT_FLOOR: Duration = Duration::from_millis(20);

/// max([`RTT_TIMEOUT_FLOOR`], 4 x smoothed RTT): a 100 ms WireGuard peer gets 400 ms.
pub fn rtt_timeout(srtt: Duration) -> Duration {
    (srtt * 4).max(RTT_TIMEOUT_FLOOR)
}

fn smooth(previous: Option<Duration>, sample: Duration) -> Duration {
    match previous {
        None => sample,
        Some(srtt) => (srtt * 7 + sample) / 8,
    }
}

/// Shared between the swarm worker (which feeds it ping results) and the fabric (which reads
/// it when choosing providers).
#[derive(Debug, Default)]
pub struct PeerLiveness {
    peers: Mutex<HashMap<PeerId, State>>,
}

/// One outstanding metadata exchange, from dispatch through its final outcome.
pub(crate) struct MetadataWatch<'a> {
    live: &'a PeerLiveness,
    peer: PeerId,
    epoch: Arc<()>,
}

impl MetadataWatch<'_> {
    /// Only a still-current exchange can penalize its peer. The caller
    /// serializes this check with successful replies under the backoff lock.
    pub(crate) fn current_peer(&self) -> Option<PeerId> {
        let peers = self.live.peers.lock().expect("peer liveness poisoned");
        let state = peers.get(&self.peer)?;
        Arc::ptr_eq(&state.metadata_epoch, &self.epoch).then_some(self.peer)
    }

    pub(crate) fn timed_out(&self) -> bool {
        let mut peers = self.live.peers.lock().expect("peer liveness poisoned");
        let Some(state) = peers.get_mut(&self.peer) else {
            return false;
        };
        if !Arc::ptr_eq(&state.metadata_epoch, &self.epoch) {
            return false;
        }
        state.suspect = true;
        true
    }
}

impl PeerLiveness {
    pub(crate) fn watch_metadata(&self, peer: PeerId) -> MetadataWatch<'_> {
        MetadataWatch {
            live: self,
            peer,
            epoch: self.with(peer, |state| Arc::clone(&state.metadata_epoch)),
        }
    }

    fn with<R>(&self, peer: PeerId, f: impl FnOnce(&mut State) -> R) -> R {
        let mut peers = self.peers.lock().expect("peer liveness poisoned");
        if peers.len() >= MAX_PEERS && !peers.contains_key(&peer) {
            peers.clear();
        }
        f(peers.entry(peer).or_default())
    }

    /// A ping was answered. Returns `true` when this brings a DOWN peer back UP.
    pub fn ping_ok(&self, peer: PeerId, rtt: Duration) -> bool {
        self.with(peer, |s| {
            s.missed = 0;
            s.rtt = Some(rtt);
            s.srtt = Some(smooth(s.srtt, rtt));
            s.min_rtt = Some(s.min_rtt.map_or(rtt, |m| m.min(rtt)));
            s.last_ok = Some(std::time::Instant::now());
            s.suspect = false;
            s.down_since = None;
            std::mem::replace(&mut s.down, false)
        })
    }

    /// A ping failed or timed out. Returns `true` when this makes the peer DOWN.
    pub fn ping_failed(&self, peer: PeerId) -> bool {
        self.with(peer, |s| {
            s.missed = s.missed.saturating_add(1);
            let now_down = s.missed >= DOWN_AFTER_MISSED_PINGS;
            let went_down = now_down && !s.down;
            if went_down {
                s.down_since = Some(std::time::Instant::now());
            }
            s.down = now_down;
            went_down
        })
    }

    /// Remember the address a connection to `peer` used, to re-add it to kad on recovery.
    /// A different remote host is a different path: its RTTs start over.
    pub fn remember_addr(&self, peer: PeerId, addr: Multiaddr) {
        self.with(peer, |s| {
            if s.addr.as_ref().map(remote_host) != Some(remote_host(&addr)) {
                s.forget_path();
            }
            s.addr = Some(addr);
        });
    }

    pub fn addr(&self, peer: &PeerId) -> Option<Multiaddr> {
        let peers = self.peers.lock().expect("peer liveness poisoned");
        peers.get(peer).and_then(|s| s.addr.clone())
    }

    /// Is `peer` currently down? Unknown peers are not.
    pub fn is_down(&self, peer: &PeerId) -> bool {
        let peers = self.peers.lock().expect("peer liveness poisoned");
        peers.get(peer).is_some_and(|s| s.down)
    }

    /// Should a dial to `peer` be refused? While it is DOWN, for [`REDIAL_DOWN_PEER_AFTER`].
    pub fn refuse_dial(&self, peer: &PeerId) -> bool {
        let peers = self.peers.lock().expect("peer liveness poisoned");
        peers.get(peer).is_some_and(|s| {
            s.down
                && s.down_since
                    .is_some_and(|t| t.elapsed() < REDIAL_DOWN_PEER_AFTER)
        })
    }

    /// Is `peer` overdue? Its last answer is older than one [`PING_INTERVAL`] plus its RTT
    /// timeout (max(20 ms, 4 x srtt)) plus [`PING_STALE_SLACK`]. A frozen peer keeps its TCP
    /// connection and the ping only FAILS after libp2p's stream negotiation timeout (~15 s
    /// measured in the VM tournament), so a missed answer is the first sign; this makes it
    /// unusable for provider selection after ~1.1 s on a 1 ms LAN. Not DOWN (no kad change):
    /// the next answer clears it. Unknown or never-answered peers are not overdue.
    pub fn overdue(&self, peer: &PeerId) -> bool {
        let peers = self.peers.lock().expect("peer liveness poisoned");
        peers.get(peer).is_some_and(|s| match (s.last_ok, s.srtt) {
            (Some(at), Some(srtt)) => {
                at.elapsed() > PING_INTERVAL + rtt_timeout(srtt) + PING_STALE_SLACK
            }
            _ => false,
        })
    }

    /// A request to `peer` went unanswered past its RTT timeout (see
    /// [`SwarmHandle::fetch_lan_metadata`](crate::SwarmHandle::fetch_lan_metadata)): a peer
    /// frozen a moment ago is caught by the request itself, before ping liveness can be.
    pub fn mark_suspect(&self, peer: PeerId) {
        self.with(peer, |s| s.suspect = true);
    }

    /// `peer` answered a request: no longer suspect.
    pub fn answered(&self, peer: PeerId) {
        let mut peers = self.peers.lock().expect("peer liveness poisoned");
        if let Some(s) = peers.get_mut(&peer) {
            s.suspect = false;
            // Only metadata replies invalidate timers. A ping or unrelated
            // body transfer cannot prove the metadata service is responding.
            if Arc::get_mut(&mut s.metadata_epoch).is_none() {
                s.metadata_epoch = Arc::new(());
            }
        }
    }

    pub fn is_suspect(&self, peer: &PeerId) -> bool {
        let peers = self.peers.lock().expect("peer liveness poisoned");
        peers.get(peer).is_some_and(|s| s.suspect)
    }

    /// NAR bytes arrived from `peer`: its connection is alive. A holder busy sending us NARs
    /// answers pings late (they queue behind its data on the same connection and its CPU),
    /// and must not look overdue or on its way DOWN while its data flows. A frozen peer
    /// sends nothing, so it is still caught.
    ///
    /// Bytes on one stream say nothing about its other services: `suspect` (an unanswered
    /// metadata request) is cleared only by an answer or a ping. A DOWN peer is left
    /// untouched (miss count included), so only an answered ping brings it back, and that
    /// transition re-adds its address to kad.
    pub fn data_received(&self, peer: PeerId) {
        self.with(peer, |s| {
            if s.down {
                return;
            }
            s.missed = 0;
            if s.last_ok.is_some() {
                s.last_ok = Some(std::time::Instant::now());
            }
        });
    }

    /// The last connection to `peer` closed: forget when it last answered a ping, and its
    /// RTTs (the next connection may take a slower path, e.g. Wi-Fi or a VPN).
    pub fn disconnected(&self, peer: PeerId) {
        let mut peers = self.peers.lock().expect("peer liveness poisoned");
        if let Some(s) = peers.get_mut(&peer) {
            s.last_ok = None;
            s.forget_path();
        }
    }

    /// Smoothed ping round trip, if any ping was answered.
    pub fn srtt(&self, peer: &PeerId) -> Option<Duration> {
        let peers = self.peers.lock().expect("peer liveness poisoned");
        peers.get(peer).and_then(|s| s.srtt)
    }

    /// Smallest answered ping round trip, if any.
    pub fn min_rtt(&self, peer: &PeerId) -> Option<Duration> {
        let peers = self.peers.lock().expect("peer liveness poisoned");
        peers.get(peer).and_then(|s| s.min_rtt)
    }

    /// Last answered ping round trip, if any.
    pub fn rtt(&self, peer: &PeerId) -> Option<Duration> {
        let peers = self.peers.lock().expect("peer liveness poisoned");
        peers.get(peer).and_then(|s| s.rtt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn down_after_two_misses_and_up_on_the_next_answer() {
        let live = PeerLiveness::default();
        let p = PeerId::random();
        assert!(!live.is_down(&p));
        assert!(!live.ping_failed(p), "one miss is not down");
        assert!(!live.is_down(&p));
        assert!(live.ping_failed(p), "second miss: down");
        assert!(live.is_down(&p));
        assert!(!live.ping_failed(p), "already down: no new transition");
        assert!(live.refuse_dial(&p), "a down peer is not dialled");
        assert!(live.ping_ok(p, Duration::from_millis(1)), "answer: back up");
        assert!(!live.is_down(&p));
        assert!(!live.refuse_dial(&p));
        assert!(!live.ping_ok(p, Duration::from_millis(1)));
    }

    #[test]
    fn rtt_timeout_is_four_smoothed_rtts_with_a_20_ms_floor() {
        let live = PeerLiveness::default();
        let p = PeerId::random();
        assert_eq!(live.srtt(&p), None);
        live.ping_ok(p, Duration::from_millis(1));
        assert_eq!(rtt_timeout(live.srtt(&p).unwrap()), RTT_TIMEOUT_FLOOR);
        // A WireGuard peer at 100 ms: one 300 ms spike moves srtt by 1/8 of the gap.
        let wg = PeerId::random();
        live.ping_ok(wg, Duration::from_millis(100));
        assert_eq!(
            rtt_timeout(live.srtt(&wg).unwrap()),
            Duration::from_millis(400)
        );
        live.ping_ok(wg, Duration::from_millis(300));
        assert_eq!(live.srtt(&wg), Some(Duration::from_millis(125)));
        assert_eq!(
            rtt_timeout(Duration::from_millis(20)),
            Duration::from_millis(80)
        );
    }

    #[test]
    fn a_peer_is_overdue_one_interval_plus_its_rtt_timeout_after_its_last_answer() {
        let live = PeerLiveness::default();
        let p = PeerId::random();
        assert!(!live.overdue(&p), "unknown peers are not overdue");
        live.ping_ok(p, Duration::from_millis(1));
        assert!(!live.overdue(&p));
        let ago = |d| Some(std::time::Instant::now() - PING_INTERVAL - d);
        live.with(p, |s| s.last_ok = ago(Duration::from_millis(200)));
        assert!(live.overdue(&p), "1.2 s without an answer on a 1 ms LAN");
        // A 100 ms WireGuard peer gets 400 ms more before it is overdue.
        let wg = PeerId::random();
        live.ping_ok(wg, Duration::from_millis(100));
        live.with(wg, |s| s.last_ok = ago(Duration::from_millis(300)));
        assert!(!live.overdue(&wg));
        live.ping_ok(p, Duration::from_millis(1));
        assert!(!live.overdue(&p), "an answer clears it");
        live.with(p, |s| s.last_ok = ago(Duration::from_millis(200)));
        live.disconnected(p);
        assert!(!live.overdue(&p), "a disconnected peer is not overdue");
    }

    #[test]
    fn min_rtt_ignores_queueing_spikes() {
        let live = PeerLiveness::default();
        let p = PeerId::random();
        assert_eq!(live.min_rtt(&p), None);
        for ms in [3, 1, 40, 25] {
            live.ping_ok(p, Duration::from_millis(ms));
        }
        assert_eq!(live.min_rtt(&p), Some(Duration::from_millis(1)));
        assert!(
            live.srtt(&p).unwrap() > Duration::from_millis(5),
            "srtt is inflated"
        );
    }

    #[test]
    fn a_new_path_forgets_the_old_rtts() {
        let live = PeerLiveness::default();
        let p = PeerId::random();
        let lan: Multiaddr = "/ip4/10.0.0.2/tcp/4001".parse().unwrap();
        let lan_other_port: Multiaddr = "/ip4/10.0.0.2/tcp/53122".parse().unwrap();
        let vpn: Multiaddr = "/ip4/100.64.0.2/tcp/4001".parse().unwrap();
        live.remember_addr(p, lan.clone());
        live.ping_ok(p, Duration::from_millis(1));
        live.remember_addr(p, lan_other_port);
        assert_eq!(
            live.min_rtt(&p),
            Some(Duration::from_millis(1)),
            "same host, another (ephemeral) port: same path"
        );
        live.remember_addr(p, vpn);
        assert_eq!(live.min_rtt(&p), None, "another host: measure again");
        assert_eq!(live.srtt(&p), None);
        live.ping_ok(p, Duration::from_millis(20));
        assert_eq!(live.min_rtt(&p), Some(Duration::from_millis(20)));
        live.disconnected(p);
        assert_eq!(live.min_rtt(&p), None, "a reconnect may take another path");
        assert_eq!(live.srtt(&p), None);
        assert_eq!(live.rtt(&p), None);
        assert_eq!(
            live.addr(&p),
            Some("/ip4/100.64.0.2/tcp/4001".parse().unwrap())
        );
    }

    #[test]
    fn received_nar_data_keeps_a_busy_peer_from_going_overdue_or_down() {
        let live = PeerLiveness::default();
        let p = PeerId::random();
        live.ping_ok(p, Duration::from_millis(1));
        let ago = |d| Some(std::time::Instant::now() - PING_INTERVAL - d);
        live.with(p, |s| s.last_ok = ago(Duration::from_millis(200)));
        assert!(!live.ping_failed(p), "one late ping");
        assert!(live.overdue(&p));
        live.data_received(p);
        assert!(!live.overdue(&p), "its data proves the connection alive");
        assert!(
            !live.ping_failed(p),
            "the miss count restarted: still not down"
        );
        assert!(!live.is_down(&p));
        // Unknown peers do not become known-answered by data alone.
        let q = PeerId::random();
        live.data_received(q);
        assert!(!live.overdue(&q));
    }

    #[test]
    fn a_frozen_peer_without_data_still_goes_overdue_and_down() {
        let live = PeerLiveness::default();
        let p = PeerId::random();
        live.ping_ok(p, Duration::from_millis(1));
        live.data_received(p);
        let ago = |d| Some(std::time::Instant::now() - PING_INTERVAL - d);
        live.with(p, |s| s.last_ok = ago(Duration::from_millis(200)));
        assert!(live.overdue(&p), "no bytes, no answer: overdue");
        assert!(!live.ping_failed(p));
        assert!(live.ping_failed(p), "two misses: down");
        assert!(live.is_down(&p));
    }

    #[test]
    fn data_never_brings_a_down_peer_back() {
        let live = PeerLiveness::default();
        let p = PeerId::random();
        live.ping_ok(p, Duration::from_millis(1));
        assert!(!live.ping_failed(p));
        assert!(live.ping_failed(p), "down");
        // Bytes still in flight after it went down must not reset its miss count: a later
        // failed ping would otherwise flip it UP without the kad re-add a ping_ok does.
        live.data_received(p);
        assert!(live.is_down(&p));
        assert!(!live.ping_failed(p), "still down, no new transition");
        assert!(live.is_down(&p), "a failed ping after data keeps it down");
        assert!(
            live.ping_ok(p, Duration::from_millis(1)),
            "only a ping: back up"
        );
    }

    #[test]
    fn perf52_overlapping_timeouts_cannot_undo_a_newer_metadata_answer() {
        let live = PeerLiveness::default();
        let peer = PeerId::random();
        live.ping_ok(peer, Duration::from_millis(1));
        // A parallel closure lookup succeeds after the slow requests start,
        // but before their RTT timers run. No sleeps or scheduler assumptions.
        let slow: Vec<_> = (0..24).map(|_| live.watch_metadata(peer)).collect();
        live.answered(peer);
        for request in slow {
            assert!(
                !request.timed_out(),
                "stale timeout suppressed a responding peer"
            );
            assert!(!live.is_suspect(&peer));
        }
    }

    #[test]
    fn perf52_old_timeout_cannot_mark_a_reinserted_peer_suspect() {
        let live = PeerLiveness::default();
        let peer = PeerId::random();
        let old = live.watch_metadata(peer);
        live.peers.lock().unwrap().clear();
        live.ping_ok(peer, Duration::from_millis(1));
        assert!(!old.timed_out());
        assert!(!live.is_suspect(&peer));
    }

    #[test]
    fn perf52_frozen_metadata_peer_is_still_suspect_on_a_fresh_timeout() {
        let live = PeerLiveness::default();
        let peer = PeerId::random();
        live.ping_ok(peer, Duration::from_millis(1));
        live.answered(peer);
        let request = live.watch_metadata(peer);
        // Neither another peer's reply nor unrelated NAR data is a reply
        // from the frozen metadata service.
        let other = PeerId::random();
        live.ping_ok(other, Duration::from_millis(1));
        live.answered(other);
        live.data_received(peer);
        assert!(request.timed_out());
        assert!(live.is_suspect(&peer));
        live.answered(peer);
        assert!(!live.is_suspect(&peer));
    }

    #[test]
    fn data_does_not_clear_suspect() {
        let live = PeerLiveness::default();
        let p = PeerId::random();
        live.ping_ok(p, Duration::from_millis(1));
        live.mark_suspect(p);
        live.data_received(p);
        assert!(
            live.is_suspect(&p),
            "NAR bytes do not show its metadata service answers"
        );
        live.answered(p);
        assert!(!live.is_suspect(&p));
    }

    #[test]
    fn a_suspect_peer_is_cleared_by_any_answer() {
        let live = PeerLiveness::default();
        let p = PeerId::random();
        live.mark_suspect(p);
        assert!(live.is_suspect(&p));
        live.answered(p);
        assert!(!live.is_suspect(&p), "a metadata answer clears it");
        live.mark_suspect(p);
        live.ping_ok(p, Duration::from_millis(1));
        assert!(!live.is_suspect(&p), "a ping answer clears it");
    }
}
