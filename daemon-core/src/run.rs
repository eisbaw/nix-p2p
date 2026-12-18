//! [`run`] - the stack-neutral composition root the per-backend thin binaries call.
//!
//! `fn main() { … daemon_core::run(fabric, cfg) }` (docs/peer-fabric-seam.md): a binary
//! constructs its ONE backend fabric (a `Libp2pFabric`, an `IrohFabric`) plus its
//! connectivity, then hands the running `Arc<dyn PeerFabric>` here. This function is the
//! SHARED serving frontend - it knows nothing about which stack it was handed:
//!
//!   1. asserts the profile's REQUIRED axes are present ([`require_axes`]) and FAILS FAST
//!      otherwise (the composition-root gate; a missing-but-required axis is a loud startup
//!      error, never a silent runtime degrade);
//!   2. wraps the fabric in the generic [`PeerFabricNarSource`] (discover-then-fetch) with an
//!      HTTP-upstream FALLBACK, and pairs it with the dynamic [`PeerFabricRawServe`] decision;
//!   3. builds the [`App`] and serves the tiny Nix binary-cache API on the bound listener,
//!      owning a [`TaskSupervisor`] whose drop tears every HTTP connection task down.
//!
//! Backend-specific PROVIDER setup (installing a serve gate, announcing signed records) is
//! the binary's job, done BEFORE calling `run` and kept alive alongside it - `run` is the
//! consumer-facing HTTP frontend, generic over the fabric.

use std::sync::Arc;

use peer_fabric::{Axis, DiscoveryBudget, PeerFabric, SafetyEnvelope, require_axes};
use tokio::net::TcpListener;

use crate::catalog::{CorrelationStore, NarCatalog};
use crate::discovery::FallbackNarSource;
use crate::peer_source::{PeerFabricNarSource, PeerFabricRawServe};
use crate::rewrite::{AnyRawServe, RawServeDecision};
use crate::server::{App, serve_with_diagnostics};
use crate::source::{NarSource, NarinfoSource, RawUpstream};
use crate::{CacheInfo, TaskSupervisor};

/// Everything the stack-neutral serving frontend needs, assembled by the binary. The p2p
/// NAR source + raw-serve decision are NOT here - [`run`] derives them from the fabric, so a
/// binary cannot wire a discover/fetch path that disagrees with the fabric it passed.
/// How often the per-source transfer stats are logged (TASK-337).
pub const TRANSFER_STATS_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

pub struct RunConfig<L = TcpListener> {
    /// The already-bound listener (the binary binds so a test can grab `127.0.0.1:0`).
    pub listener: L,
    /// The HTTP upstream: the narinfo source, the base NAR source (fallback behind the p2p
    /// source), and the `log/*`/`*.ls` passthrough. One value behind three seams.
    pub upstream: Arc<dyn NarSource>,
    /// The narinfo source (the upstream, or a disk cache layered over it).
    pub narinfo: Arc<dyn NarinfoSource>,
    /// Whether `narinfo` is a disk cache. Closure prefetch runs only then (see [`served_narinfo`]).
    pub narinfo_cached: bool,
    /// The `log/*`/`debuginfo/*` passthrough (the upstream).
    pub passthrough: Arc<dyn RawUpstream>,
    /// Persisted correlation (the narinfo disk cache), consulted on an in-memory catalog miss.
    pub correlation: Arc<dyn CorrelationStore>,
    /// The generated `nix-cache-info`.
    pub cache_info: CacheInfo,
    /// The configured upstream string, echoed as `source=` in the per-substitution log.
    pub upstream_label: String,
    /// The upstream as NIX can reach it, when NAR URLs in upstream-served narinfos may be
    /// made absolute so Nix fetches those files itself (the same condition as the NAR
    /// redirect). `None`: keep relative URLs and serve the NARs through the daemon.
    pub nar_url_base: Option<String>,
    /// The bound on each `find_providers` consultation (deadline + peer cap).
    pub discovery_budget: DiscoveryBudget,
    /// The fetch time envelope handed to each transfer.
    pub envelope: SafetyEnvelope,
    /// The REQUIRED axes for this profile - `run` asserts them present and fails fast.
    pub required_axes: Vec<Axis>,
    /// Extra raw-serve decisions OR-ed with the dynamic p2p probe (e.g. a static allowlist).
    /// Empty is the normal single-backend case.
    pub extra_raw_serve: Vec<Arc<dyn RawServeDecision>>,
    /// The public-NAR allowlist (TASK-102): the single writer of which NAR identities may
    /// be publicly announced. The serving layer's narinfo path calls `learn` on it. Wire
    /// [`crate::PublicNarAllowlist::disabled`] for a node with no publication authority.
    pub public_allowlist: Arc<crate::public_allowlist::PublicNarAllowlist>,
    /// The ANNOUNCE-AFTER-FETCH hook (TASK-77), or `None` for a CONSUME-ONLY (leech) node.
    /// The backend binary supplies it (the `daemon-libp2p` announce-after-fetch impl) so a
    /// successful fetch makes this node a discoverable holder; `None` is the privacy-preserving
    /// default (fetch without announcing what you fetched, TASK-78).
    pub post_fetch_announce: Option<Arc<dyn crate::post_fetch::PostFetchAnnounce>>,
    /// TASK-240: runtime observability. `Some` wires the metrics recording into the discover/fetch
    /// sources AND (with `admin_listener`) serves the operator `--status`/`--metrics` surfaces. The
    /// bundle carries the metrics SSOT, the contract, the live-facts provider and the announce hook.
    pub observability: Option<Arc<crate::observ::Observability>>,
    /// TASK-240: the DEDICATED loopback admin listener for the observability surfaces, bound by the
    /// binary (OFF by default — `None` means no admin surface at all, the fail-safe posture). Served
    /// only when `observability` is also set, and torn down with `run` via the owned supervisor.
    pub admin_listener: Option<TcpListener>,
    /// The upstream's narinfo and file endpoints that back a raw NAR URL when no peer can
    /// serve it (TASK-310/353, [`crate::raw_fallback`]). `None`: a peer miss on a raw URL
    /// goes to `upstream` as is.
    pub upstream_files: Option<crate::raw_fallback::UpstreamFiles>,
}

/// How many USABLE holders the pushed holdings name for this NAR. `Some(0)` covers BOTH
/// "every pushed set says nobody holds it" and "a holder is listed but is down or suspect":
/// either way no peer can serve soon, and the raw hedge goes upstream at once. `None` (no
/// pushed knowledge) keeps the peer grace period. The fabric reports listed-but-unusable
/// holders instead of dropping them, so a frozen holder stays distinguishable from no
/// information.
fn usable_holder_count(fabric: &dyn peer_fabric::PeerFabric, nar: &[u8; 32]) -> Option<usize> {
    fabric
        .known_holders(nar)
        .map(|holders| holders.iter().filter(|h| fabric.peer_usable(h)).count())
}

/// The slowest MEASURED RTT among a NAR's usable holders, for the RTT-derived raw-NAR
/// header bound: the same slowest-candidate rule the narinfo race's head start uses. A
/// holder without a measurement is skipped; `None` when none is measured (or no
/// holdings knowledge) keeps the default bound.
fn holder_rtt(fabric: &dyn peer_fabric::PeerFabric, nar: &[u8; 32]) -> Option<std::time::Duration> {
    fabric
        .known_holders(nar)?
        .iter()
        .filter(|h| fabric.peer_usable(h))
        .filter_map(|h| fabric.peer_rtt(h))
        .max()
}

/// The narinfo source the frontend serves. Over a cache, each served narinfo's references
/// are prefetched through the same chain, so Nix's next closure level is already cached.
/// Without a cache a prefetched narinfo is dropped when its task ends, so prefetch would
/// only add upstream requests: Nix asks for every path itself anyway.
fn served_narinfo(
    narinfo: Arc<dyn NarinfoSource>,
    narinfo_cached: bool,
    raw_serve: Arc<dyn RawServeDecision>,
) -> Arc<dyn NarinfoSource> {
    if !narinfo_cached {
        return narinfo;
    }
    Arc::new(
        crate::prefetch::PrefetchingNarinfoSource::new(narinfo, "/nix/store")
            .with_raw_serve(raw_serve),
    )
}

fn transfer_stats_lines(
    stats: &peer_fabric::transfer_stats::TransferStats,
    diagnostics_opt_in: bool,
) -> impl Iterator<Item = String> {
    use peer_fabric::transfer_stats::{UPSTREAM, summary_line};

    let privacy = crate::operator::PrivacyPolicy { diagnostics_opt_in };
    stats.summaries().into_iter().map(move |(source, summary)| {
        // Keep full peer keys for transfer estimates. Only redact their log labels.
        let label = if source == UPSTREAM {
            source
        } else {
            privacy.node_id(&source)
        };
        summary_line(&label, &summary)
    })
}

/// Serve the Nix binary-cache frontend over `fabric` until the listener errors (or the
/// returned future is dropped, which tears the serve tasks down via the owned supervisor).
/// Returns `Err` on a fail-fast startup problem (a missing required axis) or a serve error.
pub async fn run(
    fabric: Arc<dyn PeerFabric>,
    cfg: RunConfig<impl Into<crate::server::HttpListener>>,
) -> Result<(), String> {
    // Composition-root REQUIRED-axis gate: a profile that needs an axis the constructed
    // fabric does not offer is a loud startup error here, before the first request.
    require_axes(fabric.as_ref(), &cfg.required_axes)
        .map_err(|missing| format!("fabric does not satisfy the required axes: {missing}"))?;

    // TASK-240: the metrics registry (SSOT), threaded into BOTH sources so the discover/fetch path
    // emits real outcomes. `None` when the binary wired no observability (unchanged wave-1 behaviour).
    let metrics = cfg.observability.as_ref().map(|o| o.metrics.clone());

    // The decentralized fetch path: discover a provider via the fabric's directory, fetch the
    // gate-1-verified raw NAR over its transfer, falling back to HTTP upstream on a clean miss.
    let mut p2p = PeerFabricNarSource::new(fabric.clone(), cfg.discovery_budget, cfg.envelope);
    if let Some(m) = &metrics {
        p2p = p2p.with_metrics(m.clone());
    }
    let p2p_source: Arc<dyn NarSource> = Arc::new(p2p);
    let catalog = Arc::new(NarCatalog::new());
    // A raw URL the daemon handed out is backed by the upstream's file when the peer fails or
    // is over its bound (TASK-353); the peer is bounded only when that fallback exists.
    let (primary, secondary): (Arc<dyn NarSource>, Arc<dyn NarSource>) = match cfg.upstream_files {
        Some(files) => {
            let mut raw = crate::raw_fallback::UpstreamRawNar::new(
                files.narinfo,
                files.nar,
                catalog.clone(),
                cfg.upstream.clone(),
            );
            // The holdings rule that keeps a known-custom store hash off the upstream
            // (PRD: a custom path's hash stays in the pool): wired by the libp2p daemon.
            if let Some(known_custom) = files.known_custom {
                raw = raw.with_known_custom(known_custom);
            }
            let raw = Arc::new(raw);
            // Holder liveness at NAR time: a holder that died between its narinfo and the
            // NAR request skips the peer grace (the upstream is hedged at once). The same
            // holdings + liveness probes the p2p source itself consults on resolve.
            let usable_holders: crate::nar_redirect::UsableHolders = {
                let fabric = fabric.clone();
                Arc::new(move |nar: &[u8; 32]| usable_holder_count(fabric.as_ref(), nar))
            };
            // The holders' measured RTT, from which the header bound (the hedge delay) is
            // derived instead of a fixed constant.
            let hedge_rtt: crate::raw_fallback::HedgeRtt = {
                let fabric = fabric.clone();
                Arc::new(move |nar: &[u8; 32]| holder_rtt(fabric.as_ref(), nar))
            };
            (
                Arc::new(
                    crate::raw_fallback::BoundedRawPeer::new(p2p_source, raw.clone())
                        .with_usable_holders(usable_holders)
                        .with_hedge_rtt(hedge_rtt),
                ),
                raw,
            )
        }
        None => (p2p_source, cfg.upstream.clone()),
    };
    let diagnostics = cfg
        .observability
        .as_ref()
        .is_some_and(|o| o.contract.privacy.diagnostics_opt_in);
    let mut fallback = FallbackNarSource::new(primary, secondary).with_diagnostics(diagnostics);
    if let Some(m) = &metrics {
        fallback = fallback.with_metrics(m.clone());
    }
    let nar: Arc<dyn NarSource> = Arc::new(fallback);

    // The dynamic raw-serve decision answers from PUSHED holdings only (never a kad
    // walk - TASK-335's pin; see PeerFabricRawServe). OR in any static extras (e.g. a claim
    // allowlist) the binary supplied.
    let dynamic_raw: Arc<dyn RawServeDecision> = Arc::new(PeerFabricRawServe::new(fabric.clone()));
    let raw_serve: Arc<dyn RawServeDecision> = if cfg.extra_raw_serve.is_empty() {
        dynamic_raw
    } else {
        let mut all = cfg.extra_raw_serve;
        all.push(dynamic_raw);
        Arc::new(AnyRawServe::new(all))
    };
    // Reuse each decision briefly and single-flight concurrent asks (a DHT lookup otherwise
    // runs on every narinfo response, cache hits included).
    let raw_serve: Arc<dyn RawServeDecision> =
        Arc::new(crate::prefetch::MemoRawServe::new(raw_serve));

    let app = Arc::new(App {
        narinfo: served_narinfo(cfg.narinfo, cfg.narinfo_cached, raw_serve.clone()),
        nar,
        passthrough: cfg.passthrough,
        cache_info: cfg.cache_info,
        catalog,
        upstream_label: cfg.upstream_label,
        nar_url_base: cfg.nar_url_base,
        correlation: cfg.correlation,
        raw_serve,
        public_allowlist: cfg.public_allowlist,
        post_fetch_announce: cfg.post_fetch_announce,
    });

    // A standalone supervisor: its drop cancels/aborts every in-flight HTTP connection task,
    // giving the same no-detach shutdown property the iroh path gets from its node runtime.
    let supervisor = TaskSupervisor::new();

    // TASK-337: log the per-source transfer stats (min / median / avg / max of TTFB and
    // bandwidth) that decide whether a LAN peer is worth asking instead of the upstream.
    let registration = supervisor.handle().spawn("transfer-stats-log", async move {
        let mut tick = tokio::time::interval(TRANSFER_STATS_LOG_INTERVAL);
        tick.tick().await;
        loop {
            tick.tick().await;
            for line in transfer_stats_lines(peer_fabric::transfer_stats::global(), diagnostics) {
                eprintln!("daemon: {line}");
            }
        }
    });
    if let Err(error) = registration {
        return Err(format!("could not start the transfer stats log: {error}"));
    }

    // TASK-240: the operator admin surface (`--status`/`--metrics`) on its DEDICATED loopback
    // listener, served under the SAME supervisor so it is torn down with `run` (no detached task).
    // Only when the binary bound an admin listener AND wired observability — off by default.
    if let (Some(listener), Some(observ)) = (cfg.admin_listener, cfg.observability.clone()) {
        let registration = supervisor.handle().spawn("admin-surface", async move {
            if let Err(err) = crate::observ::serve_admin(listener, observ).await {
                eprintln!("daemon: admin surface ended with error: {err}");
            }
        });
        if let Err(error) = registration {
            return Err(format!("could not start the admin surface: {error}"));
        }
    }

    serve_with_diagnostics(cfg.listener.into(), app, supervisor.handle(), diagnostics)
        .await
        .map_err(|error| format!("HTTP serve loop ended with error: {error}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn periodic_transfer_stats_reveal_full_peer_only_with_diagnostics() {
        use peer_fabric::transfer_stats::{Sample, TransferStats, UPSTREAM};
        use proptest::prelude::*;

        crate::prop_support::runner()
            .run(&any::<[u8; 32]>(), |bytes| {
                let peer = peer_fabric::NodeId::from_bytes(bytes).to_hex();
                let stats = TransferStats::new();
                for source in [peer.as_str(), UPSTREAM] {
                    stats.record(
                        source,
                        Sample {
                            ttfb_ms: 2,
                            bytes: 1024,
                            total_ms: 10,
                        },
                    );
                }
                for diagnostics in [true, false] {
                    let lines = super::transfer_stats_lines(&stats, diagnostics)
                        .collect::<Vec<_>>()
                        .join("\n");
                    prop_assert_eq!(lines.contains(&peer), diagnostics);
                    let label = if diagnostics {
                        peer.clone()
                    } else {
                        format!("{}…", &peer[..8])
                    };
                    let expected = format!("TRANSFER-STATS source={label} samples=1 ");
                    prop_assert!(lines.contains(&expected));
                    prop_assert!(lines.contains("TRANSFER-STATS source=upstream samples=1 "));
                }
                prop_assert!(stats.summary(&peer).is_some());
                Ok(())
            })
            .unwrap();
    }

    /// A fake fabric reporting exactly the holders it is given, with a fixed usability
    /// predicate - enough to pin the three-way distinction the hedge depends on.
    struct FixedFabric {
        known: Option<Vec<peer_fabric::NodeId>>,
        usable: std::collections::HashSet<peer_fabric::NodeId>,
    }
    impl peer_fabric::PeerFabric for FixedFabric {
        fn node_id(&self) -> peer_fabric::NodeId {
            peer_fabric::NodeId::from_bytes([0; 32])
        }
        fn known_holders(&self, _: &[u8; 32]) -> Option<Vec<peer_fabric::NodeId>> {
            self.known.clone()
        }
        fn peer_usable(&self, holder: &peer_fabric::NodeId) -> bool {
            self.usable.contains(holder)
        }
        fn provider_directory(&self) -> Option<&Arc<dyn peer_fabric::ProviderDirectory>> {
            None
        }
        fn announcer(&self) -> Option<&Arc<dyn peer_fabric::AvailabilityAnnouncer>> {
            None
        }
        fn node_locator(&self) -> Option<&Arc<dyn peer_fabric::NodeLocator>> {
            None
        }
        fn transfer(
            &self,
            _tag: peer_fabric::TransportTag,
        ) -> Option<&dyn peer_fabric::NarTransfer> {
            None
        }
        fn server(&self) -> Option<&Arc<dyn peer_fabric::NarServer>> {
            None
        }
        fn hold_query(&self) -> Option<&Arc<dyn peer_fabric::PeerHoldQuery>> {
            None
        }
        fn local_peers(&self) -> Option<&Arc<dyn peer_fabric::LocalPeerDiscovery>> {
            None
        }
        fn exposure_ledger(&self) -> &peer_fabric::ExposureLedger {
            unreachable!("the hedge probe never touches the ledger")
        }
    }
    impl FixedFabric {
        fn with(known: Option<Vec<u8>>, usable: &[u8]) -> Self {
            let id = |b: &u8| peer_fabric::NodeId::from_bytes([*b; 32]);
            Self {
                known: known.map(|v| v.iter().map(&id).collect()),
                usable: usable.iter().map(&id).collect(),
            }
        }
    }

    #[test]
    fn the_hedge_counts_a_listed_but_unusable_holder_as_some_zero() {
        // A frozen holder: listed by the pushed set, reported, not usable.
        let fabric = FixedFabric::with(Some(vec![7]), &[]);
        assert_eq!(usable_holder_count(&fabric, &[0; 32]), Some(0));
        // A live holder.
        let fabric = FixedFabric::with(Some(vec![7]), &[7]);
        assert_eq!(usable_holder_count(&fabric, &[0; 32]), Some(1));
        // No pushed knowledge at all keeps the grace period.
        let fabric = FixedFabric::with(None, &[]);
        assert_eq!(usable_holder_count(&fabric, &[0; 32]), None);
    }

    use super::*;
    use crate::source::{SourceError, StoreHash, UpstreamResponse};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    /// Serves A (referencing B) and counts every fetch.
    struct CountingNarinfo(AtomicUsize);

    #[async_trait::async_trait]
    impl NarinfoSource for CountingNarinfo {
        async fn fetch(&self, _: &StoreHash) -> Result<UpstreamResponse, SourceError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            let narinfo = format!(
                "StorePath: /nix/store/{A}-pkg\nURL: nar/x.nar\nCompression: none\n\
                 NarHash: sha256:x\nNarSize: 1\nReferences: {B}-pkg\n"
            );
            Ok(UpstreamResponse {
                status: 200,
                headers: http::HeaderMap::new(),
                body: crate::body::full(narinfo.into()),
                source: None,
            })
        }
    }

    /// Without a narinfo cache nothing is prefetched: a served narinfo costs one fetch.
    #[tokio::test]
    async fn served_narinfo_does_not_prefetch_without_a_cache() {
        let inner = Arc::new(CountingNarinfo(AtomicUsize::new(0)));
        let served = served_narinfo(inner.clone(), false, Arc::new(crate::rewrite::NoRawServe));
        assert_eq!(served.fetch(&StoreHash::new(A)).await.unwrap().status, 200);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(inner.0.load(Ordering::Relaxed), 1);
    }
}
