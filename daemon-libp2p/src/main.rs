//! `daemon-libp2p` - the PRIMARY per-backend thin binary (docs/peer-fabric-seam.md).
//!
//! `daemon-libp2p = daemon-core + fabric-libp2p`: a pure single-stack libp2p node (libp2p-kad
//! discovery + libp2p NAR transfer) with an HTTP-upstream fallback. The binary IS the backend
//! choice - no features, no `cfg`: `fn main` constructs a `Libp2pFabric` (started + DHT-joined
//! by the shared construction in this crate's lib), then calls [`daemon_core::run`]. Its
//! dependency closure contains NO iroh; `tests/no_iroh_closure_guard.rs` proves it from
//! `cargo metadata`, which is the DEFINITIVE de-weld guarantee (a real crate graph, not a
//! content ratchet).

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use daemon_core::TrustedNarKeys;
use daemon_core::cacheinfo::DEFAULT_PRIORITY;
use daemon_core::{
    AvailabilityIndex, CommandNarDumper, NarDumper, NodeId, NullAnnounce, NullStore,
    RegularFileNarDumper, StorePath,
};
use daemon_core::{
    CacheInfo, ContractRequest, CorrelationStore, DhtRole, METRICS_PATH, Mechanism,
    NARINFO_CACHE_FLAG_CONFLICT, NarSource, NarinfoLayer, NarinfoSource, NullStatusFacts,
    Observability, OperatorContract, PassThroughReason, PeerDeriveLedger, PrivacyPolicy,
    PublicNarAllowlist, RawUpstream, ResourceCaps, RunConfig, RuntimeMetrics, STATUS_PATH,
    SharingProfile, StatusFacts, SystemClock, UploadRateLedger, UpstreamHttp, build_narinfo_layer,
    resolve_narinfo_cache_dir, run,
};
use daemon_libp2p::mainline_bootstrap::{MainlineRendezvousConfig, spawn_mainline_rendezvous};
use daemon_libp2p::{
    AnnounceAfterFetchDoor, InitialAnnounceConfig, LAN_DEFERRED_ANNOUNCE_RETRY_INTERVAL,
    LAN_INITIAL_ANNOUNCE_GRACE_WINDOW, LAN_SHARE_SCOPE_HINT, LanAnnounceRetryTask, LanAnnounced,
    LanInitialAnnounceConfig, LanReachability, LanShare, Libp2pAnnounceAfterFetch,
    Libp2pCatalogProbe, Libp2pSourceConfig, PublicationPlan, SeedResignAuthority, SeedResignTask,
    StoreProvision, SwarmStatusFacts, announce_lan_initial_supply, announce_shared_public_supply,
    build_libp2p_nar_source, build_libp2p_provider_source_with_lan_budget, effective_network_scope,
    lan_isolation_or_refuse, lan_serving_disclosures, libp2p_leg_consume_capable,
    open_public_allowlist, resolve_durable_identity_seed, should_hint_lan_share_scope,
    spawn_shared_supply_resign, verify_store_provisions, wire_disclose_serve_provider,
};
use ed25519_dalek::SigningKey;
use fabric_libp2p::{
    CatalogNarSupplier, Libp2pFabric, Libp2pNarSupplier, MAX_RECORD_TTL_SECS, MemoryNarSupplier,
    Multiaddr, PeerId, Protocol, SwarmHandle, UnionNarSupplier, raw_nar_helper_authorized,
};
use peer_fabric::{
    Axis, LeechFabric, PeerFabric, SafetyEnvelope, ServeBudget, ServeHandle, TransportTag,
};
use tokio::net::TcpListener;

// The serve/announce bounds are NO LONGER local constants: they are DERIVED from the ONE
// authoritative `daemon_core::ResourceCaps` (TASK-120 AC#3/#9), so this binary cannot silently
// disagree with the documented operator contract. `provider_serve_budget()` and
// `DEFAULT_LIBP2P_ANNOUNCE_BUDGET` read `ResourceCaps::default()`; a parity test asserts it.

struct Config {
    listen: SocketAddr,
    upstream: String,
    header_timeout_ms: u64,
    narinfo_cache_dir: Option<String>,
    /// Explicit opt-out of the (default-on, TASK-29) narinfo disk cache.
    no_narinfo_cache: bool,
    /// Proxy NARs sent upstream instead of redirecting Nix to them (`--no-nar-redirect`).
    no_nar_redirect: bool,
    lan_share_custom_builds: bool,
    lan_relay_signed: bool,
    /// The LAN holdings encoding (`--lan-holdings-encoding exact|bloom`, TASK-335).
    lan_holdings_encoding: fabric_libp2p::holdings::HoldingsEncoding,
    /// A custom path is not fetched from LAN peers measured below this many bytes/s
    /// (`--lan-min-peer-bandwidth`, TASK-341); 0: no minimum.
    lan_min_peer_bandwidth: u64,
    lan_signing_key_file: Option<String>,
    lan_trusted_public_keys: Vec<String>,
    lan_upstream_public_keys: Vec<String>,
    store_dir: String,
    priority: u32,
    want_mass_query: bool,
    libp2p_bootstrap: Vec<(PeerId, Multiaddr)>,
    libp2p_provider_addrs: Vec<(PeerId, Multiaddr)>,
    /// `--libp2p-listen` bind multiaddrs, REPEATABLE (TASK-207). Every address is handed to the
    /// shared construction and registered before one bounded readiness wait. A NAT'd provider
    /// needs two: a real transport bind (so the relay-client can
    /// open its reservation connection) AND a relay `/…/p2p-circuit` address (the reservation
    /// request) - the two `listen()` calls `fabric-libp2p/tests/nat_traversal.rs` makes.
    libp2p_listen: Vec<Multiaddr>,
    /// `--libp2p-external-address` self-advertised reachable multiaddrs, REPEATABLE (TASK-207).
    /// Wired to the existing `SwarmHandle::add_external_address` so identify propagates them and,
    /// on a relay node, the circuit-v2 SERVER can cite them in reservation vouchers (without a
    /// known external address a relay answers reservations with `NoAddressesInReservation`). This
    /// advertises the node's OWN address (like autonat/identify), never a third-party dial hint.
    libp2p_external_addresses: Vec<Multiaddr>,
    libp2p_scope: Option<String>,
    /// TASK-257: `--libp2p-mdns` opts into LAN mDNS peer-ADDRESS discovery. DEFAULT OFF. When set,
    /// the swarm installs the mDNS behaviour (link-local multicast) so a same-scope LAN neighbour is
    /// discovered with NO `--libp2p-bootstrap`; discovered addresses feed the SAME kad bootstrap
    /// path an explicit bootstrap uses and NEVER content discovery. It is TASK-120 axis-1 (local
    /// discovery) only - it implies NOTHING about serving/announcing/public participation - and is
    /// REFUSED under upstream-only (which runs no swarm at all). Scope isolation is orthogonal and
    /// already enforced by the scoped kad/identify protocol names.
    ///
    /// TASK-273: TRI-STATE. `None` = operator made NO choice, follow the profile default
    /// ([`SharingProfile::default_lan_mdns`]: ON for lan-share, OFF otherwise); `Some(true)` =
    /// explicit `--libp2p-mdns`; `Some(false)` = explicit `--libp2p-no-mdns` opt-out. This RAW
    /// opt-in is what the profile-DERIVATION `has_bootstrap` inference consumes (only `Some(true)`
    /// counts, never the resolved default — that would be circular); the RESOLVED value lives in
    /// [`Config::mdns_active`].
    libp2p_mdns: Option<bool>,
    /// TASK-273: the RESOLVED mDNS decision, `libp2p_mdns.unwrap_or(profile.default_lan_mdns())`,
    /// computed ONCE in `parse_config` AFTER the profile is derived. Every RUNTIME site (the
    /// contract's `lan_mdns_enabled`, the selected-mechanism registry, the swarm's `mdns_enabled`,
    /// and the undiscoverable-provider guard) reads THIS, never the raw opt-in, so the reported and
    /// wired mDNS state cannot drift from the profile default.
    mdns_active: bool,
    /// TASK-284 (promoting the TASK-258 spike): `--libp2p-mainline-rendezvous` opts into using the
    /// BitTorrent Mainline DHT as a peer-ADDRESS RENDEZVOUS (announce membership under one
    /// well-known infohash; `get_peers` it to learn member addresses that feed the libp2p DIAL
    /// path). DEFAULT OFF; fresh-install behaviour unchanged. It is PUBLIC-network participation
    /// (unlike LAN mDNS), so it is REFUSED fail-closed under `upstream-only` AND `lan-share` (the
    /// two zero-egress profiles — the Wave-2c privacy contract says lan-share emits ZERO packets to
    /// public DHT/Mainline infrastructure, and joining Mainline would bridge LAN content to the
    /// public swarm, violating TASK-280). Permitted for `consume-only` / `public-share` / `router`.
    /// There is NO default bootstrap (we never contact router.bittorrent.com), so it REQUIRES at
    /// least one `--libp2p-mainline-bootstrap`. It supplies ADDRESSES only, NEVER content discovery
    /// (scripts/check-discovery-no-shortcut.py `scan_rendezvous_wiring` enforces that structurally),
    /// and the node joins Mainline strictly as a CLIENT. The live loop is
    /// [`daemon_libp2p::mainline_bootstrap`].
    libp2p_mainline_rendezvous: bool,
    /// TASK-258: the LOCAL Mainline DHT entry point(s) `host:port` the rendezvous bootstraps
    /// against. REPEATABLE. There is deliberately NO default (no public router), so an enabled
    /// rendezvous with an empty list fails closed.
    libp2p_mainline_bootstrap: Vec<String>,
    libp2p_identity_seed: Option<[u8; 32]>,
    libp2p_provider: bool,
    libp2p_seed_nar: Vec<(daemon_core::NarHashKey, String)>,
    /// TASK-191: real `/nix/store` paths served on demand via `nix-store --dump`, holding no
    /// .nar at rest (`<narhash>=<storepath>`). Verification-gated by the availability index
    /// (TASK-56) before announce.
    libp2p_provide_store: Vec<(daemon_core::NarHashKey, String)>,
    libp2p_print_peer_address: bool,
    /// Per-node durable state directory (TASK-185): when set, the fabric persists its
    /// anti-rollback floor + per-key announce sequence here and re-seeds them on restart.
    libp2p_state_dir: Option<std::path::PathBuf>,
    // ---- libp2p PUBLIC-announce allowlist config (TASK-103/204) --------------
    // Setting `--libp2p-public-allowlist-path` puts a PROVIDER into PUBLIC-announce mode: its
    // seeds/store paths are announced over a (bootstrapped) public substrate ONLY after each is
    // proven public through a trusted narinfo signature. The allowlist IS the enforcement,
    // replacing the isolated-LAN `lan_share_or_refuse` stopgap for the bootstrapped case.
    /// Trusted narinfo-signing keys in the Nix `trusted-public-keys` format
    /// (`name:<base64 ed25519 pubkey>`, repeatable). A NAR is proven public ONLY by a signature
    /// from one of THESE keys; the operator naming a path does not make it public.
    libp2p_trusted_public_keys: Vec<String>,
    /// The on-disk, MAC-integrity-protected public-NAR allowlist file. Its presence switches a
    /// provider to PUBLIC-announce mode. The MAC key is derived from the durable identity seed.
    libp2p_public_allowlist_path: Option<std::path::PathBuf>,
    /// Narinfos to PROVE public at startup (`<requested-store-hash>=<path/to/narinfo>`,
    /// repeatable): each is verified against the trusted keys and correlated to its store hash,
    /// then its `(NarHash, NarSize)` is appended to the allowlist so the announce gate can approve
    /// the matching seed/store path.
    libp2p_prove_public_narinfo: Vec<(String, String)>,
    /// Whether this node runs the circuit-v2 relay SERVER (TASK-207). Default `true` (a public
    /// node helps NAT'd peers with no dedicated relay). `--libp2p-no-relay-server` sets it
    /// `false` for a kad-only node (a dedicated bootstrap that offers NO reservation service),
    /// leaving relay-client/autonat/dcutr intact. Threads to `NodeConfig::with_relay_server`.
    libp2p_relay_server_enabled: bool,
    /// ANNOUNCE-AFTER-FETCH (TASK-77): a successful peer/upstream fetch makes this node a
    /// discoverable HOLDER (register the realised store path, then announce it through the
    /// verification-gated + eligibility-gated door). Puts the node into provider mode (serve axis
    /// and announcer) even with an EMPTY initial supply set. DEFAULT OFF = consume-only / leech
    /// (TASK-78).
    libp2p_announce_after_fetch: bool,
    /// The INTEGER announce-after-fetch BUDGET (TASK-77 AC#2): max DISTINCT fetched paths this
    /// process announces. Past it, announcing STOPS. Never a float.
    libp2p_announce_budget: u64,
    /// The SIGNED provider-record TTL in seconds (TASK-285): every announced record is stamped with
    /// `expiry = now + this`, and the durable seed leg is periodically RE-SIGNED at `ttl/2` before it
    /// lapses. DEFAULT 3600 (1h); the `--libp2p-record-ttl-secs` flag drives a SHORT TTL so an e2e can
    /// prove the re-sign keeps a seed discoverable past a full TTL window without waiting hours.
    /// Bounded `2 ..= MAX_RECORD_TTL_SECS` (a `<2` TTL cannot be kept lapse-free by a `ttl/2` refresh;
    /// an over-cap TTL the announcer would reject anyway). Never a float.
    libp2p_record_ttl_secs: u64,
    /// TASK-120 AC#7: `--preflight` renders the one-command operator preflight (the selected
    /// [`SharingProfile`], the enabled/pending mechanism registry, external dependencies, and the
    /// effective integer resource + privacy controls) to stdout and EXITS before any socket is
    /// bound or any P2P traffic is emitted. A pure static read of the authoritative contract.
    preflight: bool,
    /// TASK-120 AC#5: `--diagnostics` opts into verbose diagnostics that MAY include otherwise
    /// redacted identifiers (StorePath / NarHash / peer IP / full NodeId). DEFAULT OFF; when set
    /// the node prints the mandatory [`daemon_core::DIAGNOSTICS_WARNING`] banner.
    diagnostics: bool,
    /// TASK-120 (authority inversion): the operator's EXPLICIT `--profile <token>` declaration, if
    /// given. The legacy give/consume flags are a validated COMPAT SHIM: the profile DERIVED from
    /// them must EQUAL this declaration, else `parse_config` fails closed (so
    /// `--profile upstream-only --libp2p-provider` can never pass silently).
    explicit_profile: Option<String>,
    /// The AUTHORITATIVE participation MODE, derived from the flags (and cross-checked against
    /// `explicit_profile`). This - NOT the raw `libp2p_provider`/`libp2p_leech` booleans - is what
    /// the RUNTIME branches on: the serve gate is installed IFF `profile.serves()`, and the
    /// consume-only [`LeechFabric`] mask is applied IFF `!profile.serves()`.
    profile: SharingProfile,
    /// LEECH / consume-only mode (TASK-78): an affirmative opt-out of contributing uplink. A leech
    /// still FETCHES from peers, but its fabric is wrapped in a [`peer_fabric::LeechFabric`] so the
    /// SERVE and ANNOUNCE axes are masked to `None` at the transport-agnostic capability seam - it
    /// serves nothing and announces nothing. Mutually exclusive with every provider/serve flag (a
    /// leech gives nothing back), enforced fail-fast in `parse_config`. HONEST LIMIT: a leech still
    /// SENDS its discovery lookups (get_record / peer-routing), so it hides what it serves and
    /// announces, NOT what it looks up.
    libp2p_leech: bool,
    /// ROUTER / bootstrap-relay mode (TASK-241): an EXPLICIT request to run as a kad SERVER (a
    /// bootstrap/entry root that answers FIND_NODE/GET_PROVIDERS) plus, by default, a
    /// circuit-v2 relay server — carrying NO content (serves + announces NOTHING). It is the
    /// DHT-infrastructure role the give/consume modes cannot express: `consume-only` is a kad
    /// CLIENT (cannot be a bootstrap root) and the provider modes require content to serve.
    /// Derives [`SharingProfile::Router`]; mutually exclusive with every give-side flag (a router
    /// that serves would be a backdoor), enforced fail-fast in `parse_config` and again by
    /// `SharingProfile::derive`. Threads to `NodeConfig::with_kad_server(true)` + the relay server.
    libp2p_router: bool,
    /// Opt-in admin listener address for `/nix-p2p/status` and `/nix-p2p/metrics`.
    status_listen: Option<std::net::SocketAddr>,
    /// Print CLI usage and accepted flags to stdout and exit 0 (`--help` / `-h`).
    help: bool,
}

struct FlagHelp {
    flag: &'static str,
    alias: Option<&'static str>,
    value: Option<&'static str>,
    default: &'static str,
    summary: &'static str,
}

const DAEMON_FLAGS: &[FlagHelp] = &[
    FlagHelp {
        flag: "--help",
        alias: Some("-h"),
        value: None,
        default: "off",
        summary: "Print usage and accepted flags to stdout and exit 0",
    },
    FlagHelp {
        flag: "--listen",
        alias: None,
        value: Some("<addr>"),
        default: "127.0.0.1:0",
        summary: "HTTP substituter listen address",
    },
    FlagHelp {
        flag: "--upstream",
        alias: None,
        value: Some("<url>"),
        default: "https://cache.nixos.org",
        summary: "Upstream binary cache URL",
    },
    FlagHelp {
        flag: "--header-timeout-ms",
        alias: None,
        value: Some("<ms>"),
        default: "30000",
        summary: "Upstream HTTP response header timeout in milliseconds",
    },
    FlagHelp {
        flag: "--narinfo-cache-dir",
        alias: None,
        value: Some("<dir>"),
        default: "platform cache dir",
        summary: "Directory for the on-disk narinfo cache",
    },
    FlagHelp {
        flag: "--no-narinfo-cache",
        alias: None,
        value: None,
        default: "off",
        summary: "Disable the on-disk narinfo cache",
    },
    FlagHelp {
        flag: "--no-nar-redirect",
        alias: None,
        value: None,
        default: "off",
        summary: "Proxy upstream NARs instead of redirecting Nix",
    },
    FlagHelp {
        flag: "--store-dir",
        alias: None,
        value: Some("<dir>"),
        default: "/nix/store",
        summary: "Local Nix store directory",
    },
    FlagHelp {
        flag: "--priority",
        alias: None,
        value: Some("<n>"),
        default: "{DEFAULT_PRIORITY}",
        summary: "Substituter priority advertised in /nix-cache-info",
    },
    FlagHelp {
        flag: "--profile",
        alias: None,
        value: Some("<name>"),
        default: "derived (upstream-only)",
        summary: "Sharing profile (upstream-only|consume-only|lan-share|public-share|router)",
    },
    FlagHelp {
        flag: "--preflight",
        alias: None,
        value: None,
        default: "off",
        summary: "Print the operator preflight contract and exit",
    },
    FlagHelp {
        flag: "--diagnostics",
        alias: None,
        value: None,
        default: "off",
        summary: "Enable verbose diagnostics with unredacted identifiers",
    },
    FlagHelp {
        flag: "--status-listen",
        alias: None,
        value: Some("<addr>"),
        default: "none",
        summary: "Dedicated admin listener for /nix-p2p/status and /nix-p2p/metrics",
    },
    FlagHelp {
        flag: "--lan-relay-signed",
        alias: None,
        value: None,
        default: "off",
        summary: "Relay original signatures from trusted LAN builders without a signing key",
    },
    FlagHelp {
        flag: "--lan-share-custom-builds",
        alias: None,
        value: None,
        default: "off",
        summary: "Share locally signed custom store paths over LAN",
    },
    FlagHelp {
        flag: "--lan-holdings-encoding",
        alias: None,
        value: Some("exact|bloom"),
        default: "exact",
        summary: "Encoding used for LAN holdings exchange",
    },
    FlagHelp {
        flag: "--lan-min-peer-bandwidth",
        alias: None,
        value: Some("<bytes/s>"),
        default: "0",
        summary: "Minimum measured LAN peer bandwidth in bytes/s (0 disables)",
    },
    FlagHelp {
        flag: "--lan-signing-key-file",
        alias: None,
        value: Some("<path>"),
        default: "none",
        summary: "Secret signing key file for custom LAN builds",
    },
    FlagHelp {
        flag: "--lan-upstream-public-key",
        alias: None,
        value: Some("<name:base64>"),
        default: "cache.nixos.org-1",
        summary: "Metadata authority for an alternate upstream in LAN mode (repeatable)",
    },
    FlagHelp {
        flag: "--lan-trusted-public-key",
        alias: None,
        value: Some("<name:base64>"),
        default: "none",
        summary: "Trusted public key for custom LAN narinfos (repeatable)",
    },
    FlagHelp {
        flag: "--libp2p-bootstrap",
        alias: None,
        value: Some("<PeerId>@<multiaddr>"),
        default: "none",
        summary: "Bootstrap peer for libp2p Kademlia discovery (repeatable)",
    },
    FlagHelp {
        flag: "--libp2p-provider-addr",
        alias: None,
        value: Some("<PeerId>@<multiaddr>"),
        default: "none",
        summary: "Direct dial hint for a known libp2p provider (repeatable)",
    },
    FlagHelp {
        flag: "--libp2p-listen",
        alias: None,
        value: Some("<multiaddr>"),
        default: "none",
        summary: "libp2p swarm listen multiaddr (repeatable)",
    },
    FlagHelp {
        flag: "--libp2p-external-address",
        alias: None,
        value: Some("<multiaddr>"),
        default: "none",
        summary: "Self-advertised reachable multiaddr (repeatable)",
    },
    FlagHelp {
        flag: "--libp2p-scope",
        alias: None,
        value: Some("<scope>"),
        default: "profile default",
        summary: "Override the libp2p protocol/network scope token",
    },
    FlagHelp {
        flag: "--libp2p-mdns",
        alias: None,
        value: None,
        default: "profile default",
        summary: "Enable LAN mDNS peer-address discovery",
    },
    FlagHelp {
        flag: "--libp2p-no-mdns",
        alias: None,
        value: None,
        default: "off",
        summary: "Disable LAN mDNS peer-address discovery",
    },
    FlagHelp {
        flag: "--libp2p-mainline-rendezvous",
        alias: None,
        value: None,
        default: "off",
        summary: "Enable BitTorrent Mainline DHT peer-address rendezvous",
    },
    FlagHelp {
        flag: "--libp2p-mainline-bootstrap",
        alias: None,
        value: Some("<host:port>"),
        default: "none",
        summary: "Mainline DHT bootstrap IPv4 socket address (repeatable)",
    },
    FlagHelp {
        flag: "--libp2p-identity-seed",
        alias: None,
        value: Some("<64-hex>"),
        default: "ephemeral",
        summary: "32-byte hex seed pinning the ed25519 node identity",
    },
    FlagHelp {
        flag: "--libp2p-identity-seed-file",
        alias: None,
        value: Some("<path>"),
        default: "none",
        summary: "File containing the 64-hex ed25519 identity seed",
    },
    FlagHelp {
        flag: "--libp2p-provider",
        alias: None,
        value: None,
        default: "off",
        summary: "Run as a libp2p NAR provider",
    },
    FlagHelp {
        flag: "--libp2p-state-dir",
        alias: None,
        value: Some("<dir>"),
        default: "none",
        summary: "Durable state directory for announce sequence and supply",
    },
    FlagHelp {
        flag: "--libp2p-seed-nar",
        alias: None,
        value: Some("<narhash>=<file>"),
        default: "none",
        summary: "Pre-built NAR file to verify and serve (repeatable)",
    },
    FlagHelp {
        flag: "--libp2p-provide-store",
        alias: None,
        value: Some("<narhash>=<storepath>"),
        default: "none",
        summary: "Local store path to dump and serve on demand (repeatable)",
    },
    FlagHelp {
        flag: "--libp2p-print-peer-address",
        alias: None,
        value: None,
        default: "off",
        summary: "Print this node's PeerId@multiaddr lines on startup",
    },
    FlagHelp {
        flag: "--libp2p-no-relay-server",
        alias: None,
        value: None,
        default: "relay server on",
        summary: "Disable the circuit-v2 relay server",
    },
    FlagHelp {
        flag: "--libp2p-trusted-public-key",
        alias: None,
        value: Some("<name:base64>"),
        default: "none",
        summary: "Trusted narinfo key for public-announce proofs (repeatable)",
    },
    FlagHelp {
        flag: "--libp2p-public-allowlist-path",
        alias: None,
        value: Some("<path>"),
        default: "none",
        summary: "MAC-protected public-NAR allowlist file for public-share",
    },
    FlagHelp {
        flag: "--libp2p-prove-public-narinfo",
        alias: None,
        value: Some("<hash>=<path>"),
        default: "none",
        summary: "Verify a signed narinfo at startup into the allowlist (repeatable)",
    },
    FlagHelp {
        flag: "--libp2p-announce-after-fetch",
        alias: None,
        value: None,
        default: "off",
        summary: "Announce fetched store paths after local verification",
    },
    FlagHelp {
        flag: "--libp2p-announce-budget",
        alias: None,
        value: Some("<n>"),
        default: "{DEFAULT_ANNOUNCE_BUDGET}",
        summary: "Maximum distinct fetched paths announced per process",
    },
    FlagHelp {
        flag: "--libp2p-record-ttl-secs",
        alias: None,
        value: Some("<secs>"),
        default: "{DEFAULT_RECORD_TTL_SECS}",
        summary: "Signed provider-record TTL in seconds (2..={MAX_RECORD_TTL_SECS})",
    },
    FlagHelp {
        flag: "--libp2p-leech",
        alias: None,
        value: None,
        default: "off",
        summary: "Run consume-only with serve and announce axes masked",
    },
    FlagHelp {
        flag: "--libp2p-router",
        alias: None,
        value: None,
        default: "off",
        summary: "Run as a Kademlia server and relay carrying no content",
    },
];

const ADMIN_QUERY_FLAGS: &[FlagHelp] = &[
    FlagHelp {
        flag: "--status",
        alias: None,
        value: Some("<addr>"),
        default: "n/a",
        summary: "Query /nix-p2p/status on a running --status-listen address and exit",
    },
    FlagHelp {
        flag: "--metrics",
        alias: None,
        value: Some("<addr>"),
        default: "n/a",
        summary: "Query /nix-p2p/metrics on a running --status-listen address and exit",
    },
];

fn expand_help_tokens(template: &str) -> String {
    template
        .replace("{DEFAULT_PRIORITY}", &DEFAULT_PRIORITY.to_string())
        .replace(
            "{DEFAULT_ANNOUNCE_BUDGET}",
            &default_libp2p_announce_budget().to_string(),
        )
        .replace(
            "{DEFAULT_RECORD_TTL_SECS}",
            &DEFAULT_LIBP2P_RECORD_TTL_SECS.to_string(),
        )
        .replace("{MAX_RECORD_TTL_SECS}", &MAX_RECORD_TTL_SECS.to_string())
}

fn format_flag_line(entry: &FlagHelp) -> String {
    let mut spec = match entry.alias {
        Some(short) => format!("{short}, {}", entry.flag),
        None => entry.flag.to_string(),
    };
    if let Some(value) = entry.value {
        spec.push(' ');
        spec.push_str(value);
    }
    let default = expand_help_tokens(entry.default);
    let summary = expand_help_tokens(entry.summary);
    format!("  {spec:<50} {summary} [default: {default}]\n")
}

fn render_help() -> String {
    let mut out = String::new();
    out.push_str("Usage: daemon-libp2p [OPTIONS]\n");
    out.push_str("       daemon-libp2p --version\n");
    out.push_str("       daemon-libp2p --status <addr> | --metrics <addr>\n\n");
    out.push_str("Options:\n");
    for entry in DAEMON_FLAGS {
        out.push_str(&format_flag_line(entry));
    }
    out.push_str("\nAdmin client queries:\n");
    for entry in ADMIN_QUERY_FLAGS {
        out.push_str(&format_flag_line(entry));
    }
    out
}

/// TASK-273 (#8): `--libp2p-mdns` and `--libp2p-no-mdns` are contradictory; passing both is
/// ambiguous, so `parse_config` fails closed with this message rather than silently last-wins.
const LIBP2P_MDNS_FLAG_CONTRADICTION: &str =
    "pass exactly one of --libp2p-mdns / --libp2p-no-mdns, not both (contradictory mDNS intent)";

/// Same fail-closed rule for the identity seed's two sources: `--libp2p-identity-seed` (argv)
/// and `--libp2p-identity-seed-file` (a systemd LoadCredential target) pin the SAME node
/// identity, so passing both is ambiguous and fails closed rather than silently last-wins.
const LIBP2P_SEED_FLAG_CONTRADICTION: &str = "pass exactly one of --libp2p-identity-seed \
     / --libp2p-identity-seed-file, not both (contradictory identity-seed intent)";

/// The default announce-after-fetch budget (distinct paths announced before growth stops). An
/// integer; the operator raises it with `--libp2p-announce-budget`. Sourced from the ONE
/// authoritative [`ResourceCaps`] so it cannot drift from the documented contract (TASK-120).
fn default_libp2p_announce_budget() -> u64 {
    ResourceCaps::default().announce_distinct_paths_budget
}

/// The default SIGNED provider-record TTL, in seconds (TASK-285): 1h, a generous refresh cadence
/// well below the `MAX_RECORD_TTL_SECS` (24h) announcer cap. The durable seed leg is re-signed at
/// half this before it lapses. `--libp2p-record-ttl-secs` overrides it (bounded) so an e2e can use a
const DEFAULT_LIBP2P_RECORD_TTL_SECS: u64 = 3600;

/// TASK-240: if invoked as `daemon-libp2p --status <addr>` / `--metrics <addr>`, QUERY a running
/// instance's admin surface over HTTP and print the (already-redacted) response, then exit. Returns
/// `None` for the normal daemon path (so `fn main` proceeds to build a node). Handled BEFORE
/// `parse_config` so the client flags never collide with the daemon flag grammar.
async fn maybe_run_admin_query() -> Option<ExitCode> {
    let mut args = std::env::args().skip(1);
    let first = args.next()?;
    let path = match first.as_str() {
        "--status" => STATUS_PATH,
        "--metrics" => METRICS_PATH,
        _ => return None,
    };
    let Some(addr) = args.next() else {
        eprintln!(
            "daemon-libp2p: {first} requires an <addr> (the host:port of a running --status-listen)"
        );
        return Some(ExitCode::from(2));
    };
    match admin_get(&addr, path).await {
        Ok(body) => {
            print!("{body}");
            Some(ExitCode::SUCCESS)
        }
        Err(err) => {
            eprintln!("daemon-libp2p: {first} query to {addr} failed: {err}");
            Some(ExitCode::FAILURE)
        }
    }
}

/// A stopped daemon's address may now belong to another listener. Give the
/// entire exchange one deadline, including resolution and slow-drip replies.
async fn admin_get(addr: &str, path: &str) -> Result<String, String> {
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        admin_exchange(addr, path),
    )
    .await
    .map_err(|_| "admin query timed out after 5 seconds".to_string())?
}

async fn admin_exchange(addr: &str, path: &str) -> Result<String, String> {
    use std::net::{SocketAddr, ToSocketAddrs};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const MAX_REPLY: u64 = 1024 * 1024;
    let addresses = if let Ok(ip) = addr.parse::<SocketAddr>() {
        vec![ip]
    } else {
        // The CLI issues exactly one query. Tokio's blocking resolver can
        // delay runtime shutdown after timeout, so keep DNS off that pool.
        let host = addr.to_owned();
        let (send, receive) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .spawn(move || {
                let _ = send.send(
                    host.to_socket_addrs()
                        .map(|addrs| addrs.collect::<Vec<_>>()),
                );
            })
            .map_err(|e| format!("start resolver: {e}"))?;
        receive
            .await
            .map_err(|_| "admin resolver stopped")?
            .map_err(|e| format!("resolve: {e}"))?
    };
    let mut stream = tokio::net::TcpStream::connect(addresses.as_slice())
        .await
        .map_err(|e| format!("connect: {e}"))?;
    let req = format!("GET {path} HTTP/1.0\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("write: {e}"))?;
    let mut raw = Vec::new();
    // HTTP/1.0 uses EOF as the delimiter here. Include the headers in the
    // budget and read one extra byte to distinguish overflow from exact fit.
    stream
        .take(MAX_REPLY + 1)
        .read_to_end(&mut raw)
        .await
        .map_err(|e| format!("read: {e}"))?;
    if raw.len() as u64 > MAX_REPLY {
        return Err("admin response too large (1 MiB including headers)".into());
    }
    let text = String::from_utf8_lossy(&raw);
    match text.split_once("\r\n\r\n") {
        Some((head, body)) => {
            let status_line = head.lines().next().unwrap_or("");
            if !status_line.contains(" 200 ") {
                return Err(format!("admin endpoint returned: {status_line}"));
            }
            Ok(body.to_string())
        }
        None => Err("malformed HTTP response (no header/body separator)".to_string()),
    }
}

/// Build the ONE authoritative [`OperatorContract`] from the parsed [`Config`] (TASK-120 AC#9).
/// The [`SharingProfile`] was ALREADY derived + cross-checked against `--profile` in
/// `parse_config` (and stored in `cfg.profile`); this attaches the authoritative caps + privacy
/// stance and validates. daemon-libp2p is the libp2p-primary binary, so it selects no deferred
/// reference mechanism (no iroh give-side here); `active_reference_mechanisms` is empty.
fn build_contract(cfg: &Config) -> Result<OperatorContract, String> {
    // FIX A: the reported DHT role is what the swarm ACTUALLY runs, derived from the SAME profile
    // that drives the kad mode in `source_config` (upstream-only builds no swarm, consume-only is a
    // kad CLIENT, a provider is a kad SERVER) - so the report cannot drift from the wire.
    // SSOT: the same profile→role mapping `OperatorContract::for_profile` uses (upstream-only builds
    // no swarm; consume-only is a kad CLIENT; a provider/router is a kad SERVER).
    let dht_role = DhtRole::for_libp2p_profile(cfg.profile);
    // TASK-240 (SSOT): the contract's announce-budget cap is the EFFECTIVE one the operator chose
    // (`--libp2p-announce-budget`, default = the authoritative `ResourceCaps` value), so the LIVE
    // status/preflight denominator (`announce_budget=used/CAP`) equals the cap the announce gate
    // actually enforces — the flag drives BOTH, never a stale default alongside an overridden gate.
    let caps = ResourceCaps {
        announce_distinct_paths_budget: cfg.libp2p_announce_budget,
        ..ResourceCaps::default()
    };
    // TASK-257: when --libp2p-mdns is set, the operator has SELECTED the shipped LAN mDNS
    // peer-address mechanism. Naming it in `selected_mechanisms` puts it through the fail-closed
    // `validate` gate (it is Enabled, so it passes) and surfaces it as an operator override; the
    // per-node `lan_mdns_enabled` flag is what drives the status/preflight active+exposure report.
    let selected_mechanisms = if cfg.mdns_active {
        vec![Mechanism::LanMdns]
    } else {
        Vec::new()
    };
    let contract = OperatorContract {
        profile: cfg.profile,
        caps,
        privacy: PrivacyPolicy {
            diagnostics_opt_in: cfg.diagnostics,
        },
        selected_mechanisms,
        active_reference_mechanisms: Vec::new(),
        dht_role,
        lan_mdns_enabled: cfg.mdns_active,
        // TASK-241: does this node advertise a PUBLIC/reachable self-address? `--libp2p-external-address`
        // is the operator's explicit "I am reachable here" declaration (a relay/bootstrap sets it so
        // peers can dial it). This makes a PUBLIC router's `public_dht_participation` report the honest
        // `true` (a publicly-reachable kad-server + relay) while a LAN-isolated router reports `false` -
        // the report matches the wire. Inert for the give/consume modes (their public participation is
        // intrinsic).
        advertises_public_reachability: !cfg.libp2p_external_addresses.is_empty(),
        // TASK-303 HIGH#2: libp2p is the ONLY substrate of the thin binary, so the SERVE/ANNOUNCE axes
        // track the profile — a serving profile installs the libp2p serve gate, an announcing profile the
        // announce limiter.
        libp2p_serve_installed: cfg.profile.serves(),
        libp2p_announce_installed: cfg.profile.announces(),
    };
    contract.validate().map_err(|e| e.to_string())?;
    Ok(contract)
}

fn parse_libp2p_peer(flag: &str, raw: &str) -> Result<(PeerId, Multiaddr), String> {
    let (peer_str, addr_str) = raw
        .split_once('@')
        .ok_or_else(|| format!("bad {flag} {raw:?}: expected <PeerId>@<multiaddr>"))?;
    let peer: PeerId = peer_str
        .parse()
        .map_err(|e| format!("bad {flag} PeerId {peer_str:?}: {e}"))?;
    let addr: Multiaddr = addr_str
        .parse()
        .map_err(|e| format!("bad {flag} multiaddr {addr_str:?}: {e}"))?;
    Ok((peer, addr))
}

/// Validate the node identity seed: exactly 64 hex chars (32 bytes). ONE validation surface
/// shared by the literal `--libp2p-identity-seed` and the credential-file
/// `--libp2p-identity-seed-file`, so the file form can never drift weaker than argv (the seed
/// is the ed25519 identity AND the public-allowlist MAC key derivation input).
fn parse_libp2p_seed(raw: &[u8], flag: &str) -> Result<[u8; 32], String> {
    if raw.len() != 64 {
        return Err(format!(
            "bad {flag}: expected 64 hex chars (32 bytes), got {}",
            raw.len()
        ));
    }
    let mut seed = [0u8; 32];
    for (i, byte) in seed.iter_mut().enumerate() {
        let pair = std::str::from_utf8(&raw[2 * i..2 * i + 2])
            .map_err(|e| format!("bad {flag} hex at byte {i}: {e}"))?;
        *byte =
            u8::from_str_radix(pair, 16).map_err(|e| format!("bad {flag} hex at byte {i}: {e}"))?;
    }
    Ok(seed)
}

/// Trim TRAILING ASCII whitespace off a byte slice (the newline an `echo`/editor appends to a
/// seed file). Leading/interior whitespace is deliberately NOT trimmed: it stays a validation
/// error, so a mangled seed file fails loud instead of silently accepting a different identity.
fn trim_trailing_ascii_whitespace(mut raw: &[u8]) -> &[u8] {
    while matches!(raw.last(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        raw = &raw[..raw.len() - 1];
    }
    raw
}

/// `--libp2p-identity-seed-file <path>`: read the identity seed from a runtime file (a systemd
/// LoadCredential target), keeping it OFF argv (`/proc/<pid>/cmdline` is world-readable) and
/// out of the world-readable Nix store. Byte-for-byte the same validation as the literal form.
fn read_libp2p_seed_file(path: &str, flag: &str) -> Result<[u8; 32], String> {
    let raw = std::fs::read(path).map_err(|e| format!("bad {flag} {path:?}: {e}"))?;
    parse_libp2p_seed(trim_trailing_ascii_whitespace(&raw), flag)
}

fn parse_libp2p_seed_nar(raw: &str) -> Result<(daemon_core::NarHashKey, String), String> {
    let (nar_hash, path) = raw.split_once('=').ok_or_else(|| {
        format!("bad --libp2p-seed-nar {raw:?}: expected <narhash>=<path/to/raw.nar>")
    })?;
    let key: daemon_core::NarHashKey = nar_hash
        .parse()
        .map_err(|e| format!("bad --libp2p-seed-nar NarHash {nar_hash:?}: {e}"))?;
    if path.is_empty() {
        return Err(format!("bad --libp2p-seed-nar {raw:?}: empty file path"));
    }
    Ok((key, path.to_string()))
}

/// Parse `--libp2p-prove-public-narinfo <requested-store-hash>=<path/to/narinfo>`: the store hash
/// the narinfo must correlate to (its signed StorePath's `<hash>`) and the narinfo file to prove
/// public. The store hash is an opaque correlation token the allowlist compares against the signed
/// StorePath; only its non-emptiness is checked here.
fn parse_prove_public_narinfo(raw: &str) -> Result<(String, String), String> {
    let (store_hash, path) = raw.split_once('=').ok_or_else(|| {
        format!(
            "bad --libp2p-prove-public-narinfo {raw:?}: expected <store-hash>=<path/to/narinfo>"
        )
    })?;
    if store_hash.is_empty() {
        return Err(format!(
            "bad --libp2p-prove-public-narinfo {raw:?}: empty store hash"
        ));
    }
    if path.is_empty() {
        return Err(format!(
            "bad --libp2p-prove-public-narinfo {raw:?}: empty narinfo path"
        ));
    }
    Ok((store_hash.to_string(), path.to_string()))
}

/// Whether a NAR the daemon sends upstream without asking a peer may be answered with a 302
/// to the upstream file (TASK-352), so Nix fetches it itself and the daemon does no TLS or
/// copy work for it; `Err` names why it is proxied instead. Only under lan-share, where Nix
/// demonstrably reaches the upstream (the module lists it as Nix's direct fallback), while
/// other profiles may sit in a chain or relay whose upstream only the daemon can reach. Only
/// on a loopback listener: then the HTTP client is on this host and reaches what the daemon
/// reaches; a remote client may not.
fn nar_redirect_allowed(
    profile: SharingProfile,
    listen: SocketAddr,
    no_nar_redirect: bool,
) -> Result<(), &'static str> {
    if no_nar_redirect {
        Err("--no-nar-redirect")
    } else if profile != SharingProfile::LanShare {
        Err("only lan-share redirects")
    } else if !listen.ip().is_loopback() {
        Err("--listen is not loopback: a remote client may not reach the upstream")
    } else {
        Ok(())
    }
}

fn parse_config<I: IntoIterator<Item = String>>(args: I) -> Result<Config, String> {
    let mut cfg = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        upstream: "https://cache.nixos.org".to_string(),
        header_timeout_ms: 30_000,
        narinfo_cache_dir: None,
        no_narinfo_cache: false,
        no_nar_redirect: false,
        lan_share_custom_builds: false,
        lan_relay_signed: false,
        lan_holdings_encoding: fabric_libp2p::holdings::HoldingsEncoding::Exact,
        lan_min_peer_bandwidth: 0,
        lan_signing_key_file: None,
        lan_trusted_public_keys: Vec::new(),
        lan_upstream_public_keys: Vec::new(),
        store_dir: "/nix/store".to_string(),
        priority: DEFAULT_PRIORITY,
        want_mass_query: true,
        libp2p_bootstrap: Vec::new(),
        libp2p_provider_addrs: Vec::new(),
        libp2p_listen: Vec::new(),
        libp2p_external_addresses: Vec::new(),
        libp2p_scope: None,
        libp2p_mdns: None,
        // Provisional; parse_config recomputes it from the RAW opt-in + derived profile below.
        mdns_active: false,
        libp2p_mainline_rendezvous: false,
        libp2p_mainline_bootstrap: Vec::new(),
        libp2p_identity_seed: None,
        libp2p_provider: false,
        libp2p_seed_nar: Vec::new(),
        libp2p_provide_store: Vec::new(),
        libp2p_print_peer_address: false,
        libp2p_state_dir: None,
        libp2p_trusted_public_keys: Vec::new(),
        libp2p_public_allowlist_path: None,
        libp2p_prove_public_narinfo: Vec::new(),
        libp2p_relay_server_enabled: true,
        libp2p_announce_after_fetch: false,
        libp2p_announce_budget: default_libp2p_announce_budget(),
        libp2p_record_ttl_secs: DEFAULT_LIBP2P_RECORD_TTL_SECS,
        libp2p_leech: false,
        libp2p_router: false,
        status_listen: None,
        help: false,
        preflight: false,
        diagnostics: false,
        explicit_profile: None,
        // Provisional; parse_config recomputes it from the flags (+ cross-checks explicit_profile)
        // before returning. UpstreamOnly is the fail-safe placeholder.
        profile: SharingProfile::UpstreamOnly,
    };
    let mut it = args.into_iter();
    // Seed-source tracking for the fail-closed contradiction check above: neither source is
    // "primary", so only the pair is rejected - a repeat of the SAME source keeps its
    // last-wins behaviour, unchanged from before the file form existed.
    let mut seed_from_flag = false;
    let mut seed_from_file = false;
    while let Some(flag) = it.next() {
        let mut value = || {
            it.next()
                .ok_or_else(|| format!("flag {flag} requires a value"))
        };
        match flag.as_str() {
            "-h" | "--help" => {
                cfg.help = true;
                return Ok(cfg);
            }
            "--listen" => {
                cfg.listen = value()?.parse().map_err(|e| format!("bad --listen: {e}"))?
            }
            "--upstream" => cfg.upstream = value()?,
            "--header-timeout-ms" => {
                cfg.header_timeout_ms = value()?
                    .parse()
                    .map_err(|e| format!("bad --header-timeout-ms: {e}"))?;
                if cfg.header_timeout_ms == 0 {
                    return Err("--header-timeout-ms must be positive".into());
                }
            }
            "--narinfo-cache-dir" => cfg.narinfo_cache_dir = Some(value()?),
            "--no-narinfo-cache" => cfg.no_narinfo_cache = true,
            "--no-nar-redirect" => cfg.no_nar_redirect = true,
            "--lan-relay-signed" => cfg.lan_relay_signed = true,
            "--lan-share-custom-builds" => cfg.lan_share_custom_builds = true,
            "--lan-holdings-encoding" => cfg.lan_holdings_encoding = value()?.parse()?,
            "--lan-min-peer-bandwidth" => {
                cfg.lan_min_peer_bandwidth = value()?
                    .parse()
                    .map_err(|_| "--lan-min-peer-bandwidth needs bytes per second")?
            }
            "--lan-signing-key-file" => cfg.lan_signing_key_file = Some(value()?),
            "--lan-upstream-public-key" => cfg.lan_upstream_public_keys.push(value()?),
            "--lan-trusted-public-key" => cfg.lan_trusted_public_keys.push(value()?),
            "--store-dir" => cfg.store_dir = value()?,
            "--priority" => {
                cfg.priority = value()?
                    .parse()
                    .map_err(|e| format!("bad --priority: {e}"))?
            }
            "--libp2p-bootstrap" => cfg
                .libp2p_bootstrap
                .push(parse_libp2p_peer("--libp2p-bootstrap", &value()?)?),
            "--libp2p-provider-addr" => cfg
                .libp2p_provider_addrs
                .push(parse_libp2p_peer("--libp2p-provider-addr", &value()?)?),
            "--libp2p-listen" => cfg.libp2p_listen.push(
                value()?
                    .parse()
                    .map_err(|e| format!("bad --libp2p-listen multiaddr: {e}"))?,
            ),
            "--libp2p-external-address" => cfg.libp2p_external_addresses.push(
                value()?
                    .parse()
                    .map_err(|e| format!("bad --libp2p-external-address multiaddr: {e}"))?,
            ),
            "--libp2p-scope" => cfg.libp2p_scope = Some(value()?),
            // TASK-273: tri-state opt-in. Explicit ON, and an explicit opt-out that must REACH the
            // daemon (so a lan-share operator can decline LAN discovery and get the fail-loud guard
            // instead of a silent default-on). `None` (neither flag) follows the profile default.
            // FAIL-CLOSED (#8): the two are CONTRADICTORY — passing both (either order) is ambiguous
            // intent, so reject it rather than silently last-wins.
            "--libp2p-mdns" => {
                if cfg.libp2p_mdns == Some(false) {
                    return Err(LIBP2P_MDNS_FLAG_CONTRADICTION.into());
                }
                cfg.libp2p_mdns = Some(true);
            }
            "--libp2p-no-mdns" => {
                if cfg.libp2p_mdns == Some(true) {
                    return Err(LIBP2P_MDNS_FLAG_CONTRADICTION.into());
                }
                cfg.libp2p_mdns = Some(false);
            }
            "--libp2p-mainline-rendezvous" => cfg.libp2p_mainline_rendezvous = true,
            "--libp2p-mainline-bootstrap" => {
                let raw = value()?;
                // Validate as SocketAddrV4 at parse time (fail fast, no silent bad address).
                raw.parse::<std::net::SocketAddrV4>().map_err(|e| {
                    format!("bad --libp2p-mainline-bootstrap host:port {raw:?}: {e}")
                })?;
                cfg.libp2p_mainline_bootstrap.push(raw);
            }
            "--libp2p-identity-seed" => {
                if seed_from_file {
                    return Err(LIBP2P_SEED_FLAG_CONTRADICTION.into());
                }
                seed_from_flag = true;
                let raw = value()?;
                cfg.libp2p_identity_seed =
                    Some(parse_libp2p_seed(raw.as_bytes(), "--libp2p-identity-seed")?)
            }
            "--libp2p-identity-seed-file" => {
                if seed_from_flag {
                    return Err(LIBP2P_SEED_FLAG_CONTRADICTION.into());
                }
                seed_from_file = true;
                let path = value()?;
                cfg.libp2p_identity_seed =
                    Some(read_libp2p_seed_file(&path, "--libp2p-identity-seed-file")?)
            }
            "--libp2p-provider" => cfg.libp2p_provider = true,
            "--libp2p-state-dir" => cfg.libp2p_state_dir = Some(value()?.into()),
            "--libp2p-seed-nar" => cfg.libp2p_seed_nar.push(parse_libp2p_seed_nar(&value()?)?),
            "--libp2p-provide-store" => cfg
                .libp2p_provide_store
                .push(parse_libp2p_seed_nar(&value()?)?),
            "--libp2p-print-peer-address" => cfg.libp2p_print_peer_address = true,
            "--libp2p-no-relay-server" => cfg.libp2p_relay_server_enabled = false,
            "--libp2p-trusted-public-key" => cfg.libp2p_trusted_public_keys.push(value()?),
            "--libp2p-public-allowlist-path" => {
                cfg.libp2p_public_allowlist_path = Some(value()?.into())
            }
            "--libp2p-prove-public-narinfo" => cfg
                .libp2p_prove_public_narinfo
                .push(parse_prove_public_narinfo(&value()?)?),
            "--libp2p-announce-after-fetch" => cfg.libp2p_announce_after_fetch = true,
            "--libp2p-leech" => cfg.libp2p_leech = true,
            "--libp2p-router" => cfg.libp2p_router = true,
            "--status-listen" => {
                cfg.status_listen = Some(
                    value()?
                        .parse()
                        .map_err(|e| format!("bad --status-listen: {e}"))?,
                )
            }
            "--preflight" => cfg.preflight = true,
            "--diagnostics" => cfg.diagnostics = true,
            "--profile" => cfg.explicit_profile = Some(value()?),
            "--libp2p-announce-budget" => {
                let raw = value()?;
                cfg.libp2p_announce_budget = raw.parse::<u64>().map_err(|e| {
                    format!("--libp2p-announce-budget {raw:?} is not a non-negative integer: {e}")
                })?;
            }
            "--libp2p-record-ttl-secs" => {
                let raw = value()?;
                let ttl = raw.parse::<u64>().map_err(|e| {
                    format!("--libp2p-record-ttl-secs {raw:?} is not a non-negative integer: {e}")
                })?;
                // A `<2` TTL cannot be kept lapse-free by a `ttl/2` refresh, and an over-cap TTL the
                // announcer would reject at publish — so bound it fail-fast here (TASK-285).
                if !(2..=MAX_RECORD_TTL_SECS).contains(&ttl) {
                    return Err(format!(
                        "--libp2p-record-ttl-secs must be in 2..={MAX_RECORD_TTL_SECS} seconds, got {ttl}"
                    ));
                }
                cfg.libp2p_record_ttl_secs = ttl;
            }
            other => return Err(format!("unknown flag {other}")),
        }
    }
    // TASK-29: naming a narinfo cache dir AND opting out is contradictory; reject
    // it at parse time (the error string is daemon-core's NARINFO_CACHE_FLAG_CONFLICT).
    if cfg.narinfo_cache_dir.is_some() && cfg.no_narinfo_cache {
        return Err(NARINFO_CACHE_FLAG_CONFLICT.into());
    }
    // TASK-78 LEECH mode is consume-only: it masks the SERVE + ANNOUNCE axes at the seam, so it is
    // contradictory with every flag that makes this node GIVE content back. Reject the combination
    // fail-fast rather than silently mask a provider the operator asked for (a leech that serves
    // would be a lie). This is the one authoritative check; the give-side flags below
    // (`--libp2p-provider` and its allowlist companions) additionally guard themselves.
    if cfg.libp2p_leech {
        let give_side = [
            ("--libp2p-provider", cfg.libp2p_provider),
            (
                "--libp2p-announce-after-fetch",
                cfg.libp2p_announce_after_fetch,
            ),
            ("--libp2p-seed-nar", !cfg.libp2p_seed_nar.is_empty()),
            (
                "--libp2p-provide-store",
                !cfg.libp2p_provide_store.is_empty(),
            ),
            (
                "--libp2p-public-allowlist-path",
                cfg.libp2p_public_allowlist_path.is_some(),
            ),
            (
                "--libp2p-trusted-public-key",
                !cfg.libp2p_trusted_public_keys.is_empty(),
            ),
            (
                "--libp2p-prove-public-narinfo",
                !cfg.libp2p_prove_public_narinfo.is_empty(),
            ),
        ];
        if let Some((flag, _)) = give_side.iter().find(|(_, present)| *present) {
            return Err(format!(
                "--libp2p-leech is consume-only (it serves nothing and announces nothing); it \
                 cannot be combined with {flag}. Drop the give-side flag or drop --libp2p-leech."
            ));
        }
    }
    // TASK-241 ROUTER mode is a kad-server + relay that carries NO content: like a leech it must
    // GIVE nothing back, so it is contradictory with every give-side flag (and with --libp2p-leech,
    // which is the OTHER non-serving mode - a node is one or the other, not both). Reject fail-fast
    // rather than silently drop the flag; `SharingProfile::derive` re-checks this transport-agnostically.
    if cfg.libp2p_router {
        let incompatible = [
            ("--libp2p-provider", cfg.libp2p_provider),
            (
                "--libp2p-announce-after-fetch",
                cfg.libp2p_announce_after_fetch,
            ),
            ("--libp2p-seed-nar", !cfg.libp2p_seed_nar.is_empty()),
            (
                "--libp2p-provide-store",
                !cfg.libp2p_provide_store.is_empty(),
            ),
            (
                "--libp2p-public-allowlist-path",
                cfg.libp2p_public_allowlist_path.is_some(),
            ),
            (
                "--libp2p-trusted-public-key",
                !cfg.libp2p_trusted_public_keys.is_empty(),
            ),
            (
                "--libp2p-prove-public-narinfo",
                !cfg.libp2p_prove_public_narinfo.is_empty(),
            ),
            ("--libp2p-leech", cfg.libp2p_leech),
        ];
        if let Some((flag, _)) = incompatible.iter().find(|(_, present)| *present) {
            return Err(format!(
                "--libp2p-router is a pure kad-server + relay that carries NO content (serves \
                 nothing, announces nothing); it cannot be combined with {flag}. Drop it, or drop \
                 --libp2p-router."
            ));
        }
    }
    // TASK-273: an explicit provider `--profile lan-share` IS the give-side intent, so it back-fills
    // the provider axis. Without this a bare `--profile lan-share` (no `--libp2p-provider`) would
    // derive UPSTREAM-ONLY and then fail the compat-shim cross-check below — the exact "lan-share is
    // not zero-config" gap. lan-share is a PROVIDER (is_provider, no public allowlist), so setting
    // the flag makes the derivation AGREE with the declaration while keeping the cross-check honest
    // (e.g. `--profile lan-share --libp2p-leech` still fails closed as LeechServes). public-share is
    // intentionally NOT back-filled: it additionally requires its allowlist flags, so `--profile
    // public-share` alone must still fail loud (declared public-share != derived lan-share).
    //
    // TASK-279 AC#3 (parse ordering): this back-fill MUST run BEFORE the `--libp2p-announce-after-
    // fetch` PROVIDER-companion check below. `--profile lan-share --libp2p-seed-nar S
    // --libp2p-announce-after-fetch` (NO explicit `--libp2p-provider`) is the NORTH-STAR zero-config
    // combo: the back-fill makes `libp2p_provider` true so the companion check sees a provider and
    // the config parses, instead of rejecting the operator's own declared give-side intent. It is
    // placed AFTER the leech/router give-side checks so `--profile lan-share --libp2p-leech` still
    // fails closed at derivation (LeechServes), not with a confusing "leech + --libp2p-provider"
    // message for a flag the operator never passed.
    if cfg.explicit_profile.as_deref() == Some(SharingProfile::LanShare.as_str()) {
        cfg.libp2p_provider = true;
    }

    // --libp2p-announce-after-fetch is a PROVIDER companion (it needs the serve axis + announcer):
    // reject it on a consumer rather than silently ignore it.
    if cfg.libp2p_announce_after_fetch && !cfg.libp2p_provider {
        return Err(
            "--libp2p-announce-after-fetch requires --libp2p-provider (announcing what you fetched \
             needs the serve axis + announcer)"
                .into(),
        );
    }
    // TASK-278: `--libp2p-seed-nar` + `--libp2p-announce-after-fetch` is now VALID - `install_provider`
    // builds an ADDITIVE union (seed leg + store leg), so the seed is served AND the node grows via
    // announce-after-fetch. The old interim fail-closed that refused this combo is removed.
    // TASK-278 #3 (fail-loud, NOT silent dedup): a NarHash may appear at most ONCE across the whole
    // static supply set. A provider serves + announces each NarHash EXACTLY once (it keys the
    // supplier), so a repeat within --libp2p-seed-nar, within --libp2p-provide-store, or ACROSS the
    // two would make the startup count (raw .len()) over-state the distinct served set. Reject rather
    // than silently dedup, matching the `--iroh-*` duplicate rejects above, so `.len() == distinct ==
    // served` holds by construction.
    {
        let mut seen = std::collections::HashSet::new();
        for (nar_hash, _) in cfg
            .libp2p_seed_nar
            .iter()
            .chain(cfg.libp2p_provide_store.iter())
        {
            if !seen.insert(*nar_hash) {
                return Err(format!(
                    "--libp2p-seed-nar / --libp2p-provide-store lists NarHash {nar_hash} more than \
                     once (or in both): a provider serves and announces each NarHash exactly once; \
                     pass it a single time"
                ));
            }
        }
    }
    // TASK-278 #4: announce-after-fetch with a ZERO growth budget grows nothing - the hook would
    // reject every fetch while the startup report claims "grows on demand". `--libp2p-announce-budget`
    // is the DISTINCT-PATHS growth budget the announce-after-fetch hook consumes (static seed/provision
    // announces use a separate rate limiter), so this guard cannot catch a static-only provider.
    if cfg.libp2p_announce_after_fetch && cfg.libp2p_announce_budget == 0 {
        return Err(
            "--libp2p-announce-after-fetch with --libp2p-announce-budget 0 grows nothing: the hook \
             would reject every fetch while the startup report claims \"grows on demand\". Raise the \
             budget or drop --libp2p-announce-after-fetch"
                .into(),
        );
    }
    // TASK-207 fail-closed CONTRADICTION (safety): on a PROVIDER, an external address advertises
    // PUBLIC reachability, and without the public-NAR allowlist door that is an isolated-LAN
    // announce over a self-declared public address - refuse rather than leak local content. A
    // NON-serving node (a consumer, or a relay/bootstrap that carries no content) advertising its
    // OWN reachable address is legitimate (a relay's whole job), so the check is provider-scoped;
    // `SharingProfile::derive` enforces the same rule transport-agnostically (gated on the give side).
    if cfg.libp2p_provider
        && !cfg.libp2p_external_addresses.is_empty()
        && cfg.libp2p_public_allowlist_path.is_none()
    {
        return Err(
            "--libp2p-external-address on a provider requires --libp2p-public-allowlist-path: \
             advertising a public self-address is incompatible with an isolated-LAN announce"
                .into(),
        );
    }
    // TASK-103/204 PUBLIC-announce allowlist companion validation. Setting the allowlist path switches a provider into
    // PUBLIC-announce mode (the allowlist gates each announce), so its companions are inert without
    // it, and it is inert without a provider - fail fast rather than silently ignore. A public
    // allowlist with no trusted key can prove NOTHING public (every announce would refuse), so
    // reject that dead-on-arrival config up front.
    let public_allowlist_companion =
        !cfg.libp2p_trusted_public_keys.is_empty() || !cfg.libp2p_prove_public_narinfo.is_empty();
    if cfg.libp2p_public_allowlist_path.is_some() && !cfg.libp2p_provider {
        return Err(
            "--libp2p-public-allowlist-path requires --libp2p-provider; the allowlist gates a PROVIDER's public announce".into(),
        );
    }
    if public_allowlist_companion && cfg.libp2p_public_allowlist_path.is_none() {
        return Err(
            "--libp2p-trusted-public-key / --libp2p-prove-public-narinfo require --libp2p-public-allowlist-path (they populate the on-disk public-NAR allowlist)".into(),
        );
    }
    if cfg.libp2p_public_allowlist_path.is_some() && cfg.libp2p_trusted_public_keys.is_empty() {
        return Err(
            "--libp2p-public-allowlist-path requires at least one --libp2p-trusted-public-key; without a trusted narinfo-signing key nothing can be proven public and every announce would be refused".into(),
        );
    }

    // AUTHORITY INVERSION (TASK-120): derive the AUTHORITATIVE profile from the flags, then
    // cross-check it against any explicit `--profile`. The legacy flags are a validated COMPAT
    // SHIM - the derived profile MUST equal the declared one, else fail closed. This is what makes
    // `--profile upstream-only --libp2p-provider ...` impossible to pass silently.
    let derived = SharingProfile::derive(contract_request(&cfg)).map_err(|e| e.to_string())?;
    if let Some(token) = &cfg.explicit_profile {
        let declared = SharingProfile::parse(token).map_err(|e| e.to_string())?;
        if declared != derived {
            return Err(format!(
                "--profile {} disagrees with the profile the flags imply ({}): the flags are the \
                 compat shim and must MATCH the declared profile. Fix the flags or the --profile.",
                declared, derived
            ));
        }
    }
    cfg.profile = derived;

    // TASK-273: resolve the tri-state mDNS opt-in AGAINST the derived profile. Explicit
    // `--libp2p-mdns` / `--libp2p-no-mdns` wins; otherwise lan-share defaults mDNS ON (zero-config
    // LAN discovery) and every other profile OFF. Computed AFTER derivation so it can never feed
    // back into WHICH profile was derived (the `has_bootstrap` inference above consumed only the raw
    // `Some(true)` opt-in). Every runtime site reads `cfg.mdns_active` from here on.
    cfg.mdns_active = cfg.libp2p_mdns.unwrap_or(cfg.profile.default_lan_mdns());

    // TASK-273 (DISCOVERY-ONLY, Option B): under lan-share we default mDNS ON (above) so a bare
    // `--profile lan-share` gets zero-config LAN DISCOVERY, and we back-fill the provider axis (below,
    // before derivation) so it DERIVES lan-share. We deliberately do NOT force a listen or
    // announce-after-fetch: SUPPLY + REACHABILITY stay the operator's explicit choice, so a bare
    // `--profile lan-share` fails LOUD (the honest "saw your intent, here's what's missing" path) at
    // the provider preconditions rather than silently pretending to serve. Auto-defaulting the supply
    // set + listen is deferred to TASK-278.

    // TASK-258 SPIKE — Mainline rendezvous fail-closed refusals (AC#5/#6). These are
    // CONTRADICTION checks (enforced even under `--preflight`, not just the live path) so the
    // operator cannot even DESCRIBE a zero-egress profile as also doing public Mainline traffic.
    if cfg.libp2p_mainline_rendezvous {
        // (1) NO default public router: the rendezvous has no entry point without an explicit
        // LOCAL Mainline bootstrap, so an enabled rendezvous with none fails closed.
        if cfg.libp2p_mainline_bootstrap.is_empty() {
            return Err(
                "--libp2p-mainline-rendezvous requires at least one --libp2p-mainline-bootstrap \
                 <host:port>: there is NO default (we never contact router.bittorrent.com), so a \
                 rendezvous with no local Mainline entry point can reach nobody"
                    .into(),
            );
        }
        // (2) Wave-2c HARD CONSTRAINT: lan-share (and upstream-only) emit ZERO packets to public
        // DHT/Mainline infrastructure. The Mainline rendezvous IS public-network participation, so
        // it is REFUSED fail-closed under both — never a silent no-op. (upstream-only is normally
        // unreachable here because the flag implies consume-only via has_bootstrap, but an explicit
        // `--profile upstream-only --libp2p-mainline-rendezvous` reaches this after the cross-check
        // only if the derivation ever changes; the guard is kept explicit and belt-and-braces.)
        if matches!(
            cfg.profile,
            SharingProfile::LanShare | SharingProfile::UpstreamOnly
        ) {
            return Err(format!(
                "--libp2p-mainline-rendezvous is PUBLIC-network participation and is refused under \
                 {} (the Wave-2c privacy contract requires {} to emit ZERO packets to public \
                 DHT/Mainline infrastructure). Use --profile consume-only to fetch from peers over \
                 the public network, or drop the flag.",
                cfg.profile, cfg.profile
            ));
        }
    }

    if cfg.lan_relay_signed
        && (cfg.lan_trusted_public_keys.is_empty()
            || cfg.lan_share_custom_builds
            || !cfg.libp2p_announce_after_fetch)
    {
        return Err("--lan-relay-signed requires a trusted builder and announce-after-fetch without local signing".into());
    }
    if !cfg.lan_upstream_public_keys.is_empty()
        && cfg.lan_trusted_public_keys.is_empty()
        && !cfg.libp2p_announce_after_fetch
    {
        return Err("--lan-upstream-public-key requires LAN metadata".into());
    }
    if cfg.lan_share_custom_builds != cfg.lan_signing_key_file.is_some() {
        return Err("custom build sharing requires BOTH --lan-share-custom-builds and --lan-signing-key-file".into());
    }
    if cfg.lan_signing_key_file.is_some()
        || !cfg.lan_trusted_public_keys.is_empty()
        || !cfg.lan_upstream_public_keys.is_empty()
    {
        if cfg.profile != SharingProfile::LanShare
            || cfg.libp2p_public_allowlist_path.is_some()
            || cfg.libp2p_scope.is_some()
            || cfg.store_dir != "/nix/store"
        {
            return Err("LAN metadata requires lan-share, the default LAN scope, /nix/store, and no public allowlist".into());
        }
        if cfg.lan_share_custom_builds && cfg.libp2p_announce_budget == 0 {
            return Err("custom sharing needs a non-zero --libp2p-announce-budget".into());
        }
        if cfg.lan_share_custom_builds && cfg.libp2p_state_dir.is_none() {
            return Err(
                "--lan-share-custom-builds requires --libp2p-state-dir for durable supply".into(),
            );
        }
        validate_metadata_keys(&cfg)?;
        if cfg.lan_signing_key_file.is_some() && cfg.lan_trusted_public_keys.is_empty() {
            return Err("--lan-signing-key-file requires explicit --lan-trusted-public-key".into());
        }
    }
    Ok(cfg)
}

impl Config {
    fn manages_lan_store(&self) -> bool {
        self.lan_share_custom_builds
            || (self.profile == SharingProfile::LanShare && self.libp2p_announce_after_fetch)
    }

    fn lan_supply_file(&self) -> Option<std::path::PathBuf> {
        let dir = self.libp2p_state_dir.as_ref()?;
        if self.lan_share_custom_builds {
            return Some(dir.join("lan-custom-supply.json"));
        }
        // Never open a previous builder or relay catalog under narrower authority.
        let mut keys = self.lan_upstream_public_keys.clone();
        keys.sort();
        let mut relay = if self.lan_relay_signed {
            self.lan_trusted_public_keys.clone()
        } else {
            Vec::new()
        };
        relay.sort();
        let policy = serde_json::to_vec(&(keys, relay)).expect("serializing public key lists");
        let id = peer_fabric::Blake3Digest::from_raw_nar(&policy).to_hex();
        Some(dir.join(format!("lan-verified-{id}.json")))
    }
}

/// Distil the parsed [`Config`]'s give/consume flags into the transport-agnostic
/// [`ContractRequest`] the ONE authority ([`SharingProfile::derive`]) consumes. The SINGLE place
/// the flags map to intent, so the derived MODE cannot diverge between parse-time and runtime.
fn contract_request(cfg: &Config) -> ContractRequest {
    ContractRequest {
        is_leech: cfg.libp2p_leech,
        is_provider: cfg.libp2p_provider,
        announces: cfg.libp2p_announce_after_fetch
            || !cfg.libp2p_seed_nar.is_empty()
            || !cfg.libp2p_provide_store.is_empty(),
        is_router: cfg.libp2p_router,
        has_public_allowlist: cfg.libp2p_public_allowlist_path.is_some(),
        advertises_public_address: !cfg.libp2p_external_addresses.is_empty(),
        // TASK-257 (DEEP minor a): "reaches a peer substrate" - an explicit `--libp2p-bootstrap` OR
        // `--libp2p-mdns`. mDNS IS a consumer's DHT ENTRY PATH (a same-scope LAN neighbour is
        // discovered with zero config), exactly like a bootstrap peer, so a bare `--libp2p-mdns`
        // node derives CONSUME-ONLY (not upstream-only) - consistent
        // with the LIVE path (the swarm opens the mDNS socket). This also makes `--preflight
        // --libp2p-mdns` report consume-only instead of the old upstream-only/mDNS-active
        // inconsistency. An explicit `--profile upstream-only --libp2p-mdns` still fails CLOSED at
        // the compat-shim cross-check above (declared upstream-only != implied consume-only).
        // TASK-258: the Mainline rendezvous is ALSO a DHT ENTRY PATH (it learns member addresses
        // and feeds them to bootstrap), so a bare `--libp2p-mainline-rendezvous` derives
        // CONSUME-ONLY exactly like `--libp2p-mdns` — and `--profile upstream-only
        // --libp2p-mainline-rendezvous` therefore fails CLOSED at the compat-shim cross-check
        // (declared upstream-only != implied consume-only), the same mechanism mDNS relies on.
        // TASK-273 ORDERING TRAP: consume the RAW opt-in ONLY (`Some(true)`), NEVER the resolved
        // `mdns_active`. `mdns_active` depends on the derived profile, so feeding it back here would
        // be circular. A bare `--libp2p-mdns` still derives consume-only; a profile-defaulted mDNS
        // (lan-share) never reaches this branch because lan-share is a provider (is_provider short-
        // circuits `derive` before `has_bootstrap`).
        has_bootstrap: !cfg.libp2p_bootstrap.is_empty()
            || cfg.libp2p_mdns == Some(true)
            || cfg.libp2p_mainline_rendezvous,
    }
}

/// NETWORK-PRECONDITION checks, keyed off the AUTHORITATIVE [`SharingProfile`] (TASK-120 fix #1 +
/// #3). Distinct from the CONTRADICTION checks in `parse_config` (which fail even a `--preflight`):
/// these say a node is not yet WIRED to do what its profile asks, so `main` runs them ONLY on the
/// live path, AFTER the `--preflight` early-return. Crucially, a CONSUME-ONLY node requires a
/// bootstrap (it intends to fetch from peers), but an UPSTREAM-ONLY node does NOT - a fresh
/// `daemon-libp2p` with no flags is upstream-only and must run.
fn check_runtime_preconditions(cfg: &Config) -> Result<(), String> {
    if cfg.profile.serves() {
        // A provider must have SOMETHING to serve: a static supply set OR announce-after-fetch
        // (TASK-77), which grows the supply set from what it fetches.
        if cfg.libp2p_seed_nar.is_empty()
            && cfg.libp2p_provide_store.is_empty()
            && !cfg.libp2p_announce_after_fetch
            && cfg.lan_signing_key_file.is_none()
            && cfg.lan_trusted_public_keys.is_empty()
        {
            return Err(
                "a provider profile (lan-share/public-share) requires at least one --libp2p-seed-nar, --libp2p-provide-store, or --libp2p-announce-after-fetch"
                    .into(),
            );
        }
        // TASK-278: `--libp2p-seed-nar` and `--libp2p-provide-store` CAN now be combined - the
        // provider builds an ADDITIVE union supplier serving both. The old TASK-191-MVP refusal is
        // removed.
        // TASK-276 FIX #B: a bare cross-host `lan-share` NO LONGER auto-resolves a private-LAN listen
        // (the interface heuristic was defeated twice in review). The operator must name their LAN
        // address explicitly; we NEVER silently guess a bind. An explicit provably-private listen is
        // admitted by the isolation guard and serves cross-host.
        if cfg.libp2p_listen.is_empty() {
            let msg = if cfg.profile == SharingProfile::LanShare {
                "a cross-host --profile lan-share needs its LAN address; pass --libp2p-listen \
                 /ip4/<your-LAN-ip>/tcp/0"
            } else {
                "a provider profile (lan-share/public-share) requires --libp2p-listen"
            };
            return Err(msg.into());
        }
        // TASK-273 AC#1: a provider that HAS something to serve and a listen but NO way to be
        // DISCOVERED runs silently dark — it joins no DHT, is found by no one, and announces into
        // the void with no error. This mirrors the consume-only entry-path guard below. The REAL Kad
        // entry paths (each seeds the routing table / joins a DHT where our provider records become
        // findable): LAN mDNS (multicasts presence AND feeds discovered addresses into bootstrap), an
        // explicit `--libp2p-bootstrap` peer, OR a `--libp2p-provider-addr` dial hint (also
        // `add_address`'d into Kad, lib.rs). A self-advertised `--libp2p-external-address` is NOT an
        // entry path: it only propagates identify SELF-metadata AFTER a connection already exists
        // (fabric-libp2p/src/swarm.rs), never dialing or seeding Kad — so it is EXCLUDED here.
        let discoverable = cfg.mdns_active
            || !cfg.libp2p_bootstrap.is_empty()
            || !cfg.libp2p_provider_addrs.is_empty();
        if !discoverable {
            return Err(if cfg.profile == SharingProfile::LanShare {
                "lan-share has no way to be discovered: enable mDNS on the local link or configure \
                 --libp2p-bootstrap <PeerId>@<direct-private-IP-multiaddr> for a routed private \
                 network. Public, DNS and relay bootstrap addresses are refused."
                    .into()
            } else {
                // public-share defaults mDNS OFF, so the operator must ADD --libp2p-mdns (not "drop
                // --libp2p-no-mdns"), OR give a real Kad entry hint.
                "public-share has no way to be discovered: add --libp2p-mdns for LAN discovery, OR \
                 give a --libp2p-bootstrap <PeerId>@<multiaddr>, OR a --libp2p-provider-addr \
                 <PeerId>@<multiaddr> dial hint. A self-advertised --libp2p-external-address is NOT \
                 an entry path (it only propagates identify metadata after a connection, never dials \
                 or seeds Kad)".into()
            });
        }
    } else if cfg.profile == SharingProfile::ConsumeOnly
        && cfg.libp2p_bootstrap.is_empty()
        && !cfg.mdns_active
        && !cfg.libp2p_mainline_rendezvous
    {
        // CONSUME-ONLY intends to fetch from peers, so it needs an ENTRY PATH to the DHT.
        // TASK-257: `--libp2p-mdns` IS such an entry path (a same-scope LAN neighbour is
        // discovered with zero configuration), so it satisfies this requirement exactly as an
        // explicit `--libp2p-bootstrap` does - the whole point of mDNS is to remove the mandatory
        // bootstrap for the LAN case. Without EITHER, a consumer can never find anyone; UPSTREAM-ONLY
        // needs neither (it is pure HTTP fallback) - the guard keys off the profile, not "non-provider".
        return Err(
            "consume-only requires an entry path to the DHT: at least one --libp2p-bootstrap <PeerId>@<multiaddr>, OR --libp2p-mdns for zero-config LAN discovery, OR --libp2p-mainline-rendezvous (with --libp2p-mainline-bootstrap) for public Mainline rendezvous. For pure HTTP fallback use --profile upstream-only with none".into(),
        );
    } else if cfg.profile == SharingProfile::Router && cfg.libp2p_listen.is_empty() {
        // TASK-241: a router is a kad-server + relay OTHERS reach - it must BIND a transport, so a
        // listen is mandatory. (A bootstrap is optional: a genesis router seeds the DHT itself.)
        return Err(
            "a router (--libp2p-router) requires at least one --libp2p-listen: it binds a kad-server + relay that others dial as a bootstrap/relay root".into(),
        );
    } else if cfg.profile == SharingProfile::UpstreamOnly {
        // TASK-120 fix A: upstream-only runs NO participating libp2p swarm - it is a pure HTTP
        // node. Refuse any flag that would start/participate a swarm (listen, bootstrap, provider
        // address, external address), so an upstream-only node can NEVER bind a kad server / relay
        // and then report `public_dht_participation=false`. The report matches the wire because
        // there is no swarm at all.
        let swarm_flag = [
            ("--libp2p-listen", !cfg.libp2p_listen.is_empty()),
            ("--libp2p-bootstrap", !cfg.libp2p_bootstrap.is_empty()),
            (
                "--libp2p-provider-addr",
                !cfg.libp2p_provider_addrs.is_empty(),
            ),
            (
                "--libp2p-external-address",
                !cfg.libp2p_external_addresses.is_empty(),
            ),
            // TASK-257 (DEEP minor a): `--libp2p-mdns` is NOT listed here. mDNS is a DHT ENTRY PATH,
            // so it derives CONSUME-ONLY (never upstream-only) - this branch is unreachable with
            // mDNS. An explicit `--profile upstream-only --libp2p-mdns` is refused earlier by the
            // compat-shim cross-check (declared upstream-only != implied consume-only), so the
            // zero-P2P guarantee still holds without a dead entry here.
        ];
        if let Some((flag, _)) = swarm_flag.iter().find(|(_, present)| *present) {
            return Err(format!(
                "upstream-only runs NO libp2p swarm (pure HTTP fallback); it cannot be combined \
                 with {flag}. Drop it, or select --profile consume-only (to fetch from peers) or a \
                 provider profile."
            ));
        }
    }
    Ok(())
}

/// Build the fabric construction config for a SWARM-PARTICIPATING profile (consume-only or a
/// provider). TASK-120 fix A: the swarm's PARTICIPATION MODE derives from the profile. A PROVIDER
/// (lan-share/public-share) runs kad SERVER + the relay server as configured (it participates in
/// the DHT infrastructure); a CONSUMER (consume-only) runs kad CLIENT + relay server OFF (it issues
/// queries and fetches, but answers no DHT queries and relays for nobody - no infrastructure).
/// upstream-only never calls this: it runs no participating swarm at all (a pure HTTP node).
fn source_config(
    cfg: &Config,
    profile: SharingProfile,
    identity_seed: [u8; 32],
    publication: Option<&PublicationPlan>,
) -> Libp2pSourceConfig {
    // TASK-241: the DHT-infrastructure axis (kad SERVER + the relay server) is run by a PROVIDER
    // AND by a ROUTER; a CONSUMER is a kad CLIENT that relays for nobody. `runs_dht_server()` is
    // that axis, distinct from `serves()` (which is content-serving, false for a router).
    let dht_server = profile.runs_dht_server();
    // TASK-280 #3 + TASK-282 (f): a no-allowlist lan-share node is LAN-CONFINED (dial veto + serve
    // provenance) AND scoped away from the public v1 DHT. Confinement is DERIVED from the typed
    // `PublicationPlan` — the SAME `provider_publication_decision` mint — not a free `lan_share: bool`
    // a caller could set inconsistently with the plan. The provider path passes `Some(&plan)`; the
    // non-provider path (consume-only / router — no publication, confinement is a PROVIDER egress
    // control) passes `None`. Because `lan_share` is a pure function of the plan here, the drift edge
    // (a bool that disagrees with the plan) is UNREPRESENTABLE at every call site. Threading BOTH the
    // scope and the confinement from this single authority is what stops them drifting.
    let lan_share = matches!(publication, Some(PublicationPlan::Lan(_)));
    Libp2pSourceConfig {
        identity_seed,
        network_scope: effective_network_scope(cfg.libp2p_scope.as_deref(), lan_share),
        listen: cfg.libp2p_listen.first().cloned(),
        additional_listens: cfg.libp2p_listen.iter().skip(1).cloned().collect(),
        external_addresses: cfg.libp2p_external_addresses.clone(),
        bootstrap: cfg.libp2p_bootstrap.clone(),
        provider_addrs: cfg.libp2p_provider_addrs.clone(),
        // TASK-120 AC#3 (discovery SSOT): the discovery deadline/peer-cap production INSTALLS is
        // derived from `ResourceCaps` — the same source `parity_with_caps` checks against the frozen
        // artifact's `discovery_deadline_ns` and `preflight_lines` advertises. So the deadline in
        // force can no longer diverge from the one preflight shows by independent literals (the old
        // `DiscoveryBudget::default()` matched it only by duplication).
        discovery_budget: ResourceCaps::default().discovery_budget(),
        envelope: SafetyEnvelope::default(),
        state_dir: cfg.libp2p_state_dir.clone(),
        // A PROVIDER or ROUTER runs the relay server (unless --libp2p-no-relay-server); a CONSUMER
        // relays for nobody (relay server OFF).
        relay_server_enabled: dht_server && cfg.libp2p_relay_server_enabled,
        // A PROVIDER or ROUTER is a kad SERVER (DHT infrastructure); a CONSUMER is a kad CLIENT.
        kad_server: dht_server,
        // TASK-257: LAN mDNS peer-ADDRESS discovery, straight from the default-OFF flag. Any
        // swarm-participating profile (consume-only / provider / router) may opt in; upstream-only
        // never reaches here (it builds no swarm and refuses --libp2p-mdns in parse_config).
        // TASK-273: the RESOLVED decision (profile default folded in), not the raw opt-in.
        mdns_enabled: cfg.mdns_active,
        // TASK-280: LAN confinement for a no-allowlist lan-share node only.
        lan_confinement: lan_share,
    }
}

/// The PROVIDER-install source config (TASK-282 (f), codex re-gate). The provider path ALWAYS has a
/// typed [`PublicationPlan`], so it takes `&PublicationPlan` (never an `Option`): the install callsite
/// therefore CANNOT express the `Some(&plan) -> None` drift that would silently drop confinement/scope
/// (that mutation is now a compile error there). Confinement is derived from the plan inside
/// [`source_config`]. `provider_source_config_confines_a_lan_plan` bites this: mutating the `Some(plan)`
/// here to `None` reddens it.
fn provider_source_config(
    cfg: &Config,
    profile: SharingProfile,
    identity_seed: [u8; 32],
    plan: &PublicationPlan,
) -> Libp2pSourceConfig {
    source_config(cfg, profile, identity_seed, Some(plan))
}

/// What keeps a libp2p PROVIDER serving for the process. Dropping the [`ServeHandle`] stops
/// admission; the optional [`AvailabilityIndex`] is present in the STORE-supply mode (TASK-191)
/// because the [`CatalogNarSupplier`] serves through the index's supply catalog and the index's
/// `Drop` retires every registration - so the served reverse-map must outlive the process.
struct ProviderGuard {
    lan_metadata: Option<Arc<daemon_libp2p::lan_metadata::LocalLanMetadata>>,
    _metadata_serve: Option<fabric_libp2p::metadata::LanMetadataServer>,
    _metadata_refresh: Option<fabric_libp2p::metadata::LanMetadataServer>,
    /// The incremental store index + background admission of new paths (TASK-335).
    _store_index: Option<fabric_libp2p::metadata::LanMetadataServer>,
    /// The LAN holdings exchange (TASK-335); only on a LAN-confined node.
    _holdings: Option<(
        fabric_libp2p::holdings::LanHoldingsTask,
        fabric_libp2p::calibration::LanCalibrationTask,
    )>,
    _serve: ServeHandle,
    _index: Option<Arc<AvailabilityIndex>>,
    /// The ANNOUNCE-AFTER-FETCH hook (TASK-77), present with `--libp2p-announce-after-fetch`. It
    /// shares `_index` above, so a fetched path it registers is servable through the same supply
    /// catalog. `RunConfig` clones this `Arc` so the serving frontend grows the swarm.
    post_fetch_announce: Option<Arc<dyn daemon_core::PostFetchAnnounce>>,
    /// The periodic seed RE-SIGN task (TASK-285), present when a durable seed leg was announced. Held
    /// so the loop lives for the process; dropping the guard aborts it.
    _seed_resign: Option<SeedResignTask>,
    /// Background retry for deferred initial LAN DHT records when no kad server peer was
    /// reachable at startup (for example, a lone LAN provider whose only peers are consume-only).
    _lan_announce_retry: Option<LanAnnounceRetryTask>,
    /// The per-authenticated-PeerId regenerate AMPLIFICATION ledger (TASK-297/229) this provider
    /// wired onto its serve gate. `Some` for every serving provider; carried here so `fn main`
    /// threads the SAME `Arc` into the observability bundle for the live `--status` derive-budget
    /// figure (one source of truth for the enforced policy AND its usage).
    derive_ledger: Option<Arc<PeerDeriveLedger>>,
    /// The node-wide serve-side EGRESS (upload-rate) shaper (TASK-299) this provider wired onto its
    /// serve gate. `Some` for every serving provider; carried here so `fn main` threads the SAME
    /// `Arc` into the observability bundle for the live `--status` upload-window figure.
    upload_ledger: Option<Arc<UploadRateLedger>>,
}

/// The provider serve budget, DERIVED from the ONE authoritative [`ResourceCaps`] (TASK-120
/// AC#3/#9) so the shipped bounds cannot drift from the documented operator contract; shared by
/// both supply modes.
fn provider_serve_budget() -> ServeBudget {
    ResourceCaps::default().serve_budget()
}

/// UNIX seconds now (0 on a pre-epoch clock, matching the seed path).
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Warn loudly (not fail-closed) that a PROVIDER without a durable state dir re-enables the F3
/// self-rollback. Shared by both supply modes; fail-closed is deferred to TASK-188.
fn warn_if_non_durable_provider(source_cfg: &Libp2pSourceConfig) {
    if source_cfg.state_dir.is_none() {
        eprintln!(
            "daemon-libp2p: WARNING: --libp2p-state-dir is not set; this PROVIDER runs \
             NON-DURABLE. Its identity is regenerated each start and its announce sequences \
             and withdrawals will NOT survive a restart (a restarted provider announces under a \
             NEW identity at sequence 1 and cannot supersede or withdraw its old records). Set \
             --libp2p-state-dir <dir> for restart-durable operation."
        );
    }
}

/// The TASK-102 LAN-isolation guard for the shipped provider modes (fix cycle #2). These announce
/// over a PRIVATE / LAN (operator-assembled) substrate: the seed/store bytes are content-verified
/// (TASK-56) but NOT publication-authorized by the public-NAR allowlist (config not wired until
/// TASK-103). This thin wrapper maps the binary's parsed [`Config`] to the FULL reachability the
/// shared [`lan_isolation_or_refuse`] policy inspects - bootstrap, provider-addr, AND listen - so a
/// provider that can reach ANY public substrate (not just one with a non-empty bootstrap) is
/// refused. Keeping the Config->reachability mapping in ONE tested place is what closes the residual
/// hole where `--libp2p-provider-addr` + empty bootstrap slipped through a bootstrap-only check.
fn lan_share_or_refuse(cfg: &Config) -> Result<LanShare, String> {
    // --libp2p-listen is repeatable (TASK-207), so EVERY listen must pass the isolation witness:
    // one non-LAN listen invalidates the witness regardless of the others. Bootstrap addresses
    // are checked as a whole; provider-address injection stays refused. A node with no listen
    // still runs the witness once.
    fn witness(cfg: &Config, listen: Option<&Multiaddr>) -> Result<LanShare, String> {
        lan_isolation_or_refuse(LanReachability {
            bootstrap: &cfg.libp2p_bootstrap,
            provider_addrs: &cfg.libp2p_provider_addrs,
            listen,
        })
    }
    if cfg.libp2p_listen.is_empty() {
        return witness(cfg, None);
    }
    let mut share = None;
    for listen in &cfg.libp2p_listen {
        share = Some(witness(cfg, Some(listen))?);
    }
    Ok(share.expect("non-empty listen set yields a LanShare"))
}

/// The SINGLE publication decision for this PROVIDER node (TASK-276 FIX #2), taken ONCE before any
/// fabric/listener is built: a configured public allowlist -> [`PublicationPlan::Allowlist`]; no
/// allowlist -> the isolation guard runs HERE ([`lan_share_or_refuse`]) and either binds the
/// [`LanShare`] witness into [`PublicationPlan::Lan`] or ABORTS. A public-reachable no-allowlist
/// provider therefore fails before a listener registers, rather than degrading to a serve-but-refuse
/// state that momentarily bound every interface (codex CRITICAL #2).
fn provider_publication_decision(cfg: &Config) -> Result<PublicationPlan, String> {
    if cfg.libp2p_public_allowlist_path.is_some() {
        Ok(PublicationPlan::Allowlist)
    } else {
        Ok(PublicationPlan::Lan(lan_share_or_refuse(cfg)?))
    }
}

/// The ADDITIVE provider supply (TASK-278), built SYNCHRONOUSLY so it is unit-testable without a
/// fabric: the union [`Libp2pNarSupplier`] the fabric will serve, plus the per-leg announce inputs
/// and the human-readable served-set report. The two supply legs are NOT mutually exclusive - a
/// provider can seed in-memory NARs AND serve `/nix/store` paths on demand AND grow via
/// announce-after-fetch, all from ONE fabric/identity.
struct ProviderSupply {
    /// The union of every built leg; drives the ONE serving fabric.
    supplier: Arc<dyn Libp2pNarSupplier>,
    /// The in-memory `--libp2p-seed-nar` set (empty iff the seed leg was not built), announced by
    /// the seed door and reported as `S`.
    seeds: Vec<(daemon_core::NarHashKey, Arc<Vec<u8>>)>,
    /// The store-supply availability index; `Some` iff the store leg was built
    /// (`--libp2p-provide-store` non-empty OR `--libp2p-announce-after-fetch`). The
    /// announce-after-fetch hook grows THIS index, so it must exist for the hook.
    index: Option<Arc<AvailabilityIndex>>,
    /// The TASK-56-verified `--libp2p-provide-store` provisions (empty iff none provided),
    /// announced by the store door and reported as `P`.
    provisions: Vec<StoreProvision>,
    /// The ACTUAL served set, reported at startup with NO false count.
    report: String,
}

/// Build the additive [`ProviderSupply`] from the CLI (TASK-278 AC#1) WITHOUT touching the network:
/// read, size-check and verify each seed, register and verify the store leg, and UNION them.
/// `dumper` is the store-path NAR producer (production: `CommandNarDumper`; tests inject a
/// `RegularFileNarDumper` so `verify_store_provisions` runs a real dump without a `/nix/store`).
///
/// Leg selection is ADDITIVE, not a mode-select: the seed leg is built iff there are seeds, the
/// store leg iff there is a provide-store set OR announce-after-fetch (which needs the index even
/// with an empty initial set). Both legs empty is a "provider with nothing to serve" fail-closed.
fn build_provider_supply(
    cfg: &Config,
    serve_budget: &ServeBudget,
    dumper: Arc<dyn NarDumper>,
    node_id: NodeId,
) -> Result<ProviderSupply, String> {
    let mut legs: Vec<Arc<dyn Libp2pNarSupplier>> = Vec::new();

    // SEED leg: read every `--libp2p-seed-nar`, size-guard it, and hold it in memory.
    let mut seeds: Vec<(daemon_core::NarHashKey, Arc<Vec<u8>>)> =
        Vec::with_capacity(cfg.libp2p_seed_nar.len());
    for (nar_hash, path) in &cfg.libp2p_seed_nar {
        use std::io::Read;
        let bound = serve_budget.max_nar_bytes_uncompressed_nar;
        let read_error = |e| format!("reading --libp2p-seed-nar {path:?}: {e}");
        let file = std::fs::File::open(path).map_err(read_error)?;
        let size = file.metadata().map_err(read_error)?.len();
        let too_large = || {
            format!(
                "seeded NAR {nar_hash} exceeds the per-NAR serve bound of {bound} B: announcing it \
             would publish a claim this node would then decline to serve"
            )
        };
        if size > bound {
            return Err(too_large());
        }
        // Metadata is only a hint. Cap the read too, including a sentinel byte for
        // growing files and streams. A stable file needs just one allocation.
        let mut bytes = Vec::with_capacity(usize::try_from(size).map_err(|_| too_large())?);
        file.take(bound.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(read_error)?;
        if bytes.len() as u64 > bound {
            return Err(too_large());
        }
        seeds.push((*nar_hash, Arc::new(bytes)));
    }
    if !seeds.is_empty() {
        // Direct requests use the actual BLAKE3 digest as soon as serving
        // starts. Verify the declared NarHashes before indexing any bytes.
        daemon_libp2p::verify_seed_batch(&seeds).map_err(|e| e.to_string())?;
        legs.push(Arc::new(MemoryNarSupplier::from_shared(
            seeds.iter().map(|(_, bytes)| Arc::clone(bytes)),
        )));
    }

    // STORE leg: built iff there is a provide-store set OR announce-after-fetch (the hook grows
    // this index, so it must exist even for an empty initial provide set).
    let mut index = None;
    let mut provisions = Vec::new();
    if !cfg.libp2p_provide_store.is_empty()
        || cfg.libp2p_announce_after_fetch
        || cfg.lan_signing_key_file.is_some()
        || !cfg.lan_trusted_public_keys.is_empty()
    {
        // NullStore/NullAnnounce: the provided set is the CLI SSOT (re-registered + re-verified each
        // boot); claims announce through the libp2p announcer, not the index's iroh sink.
        let index_store: Arc<dyn daemon_core::IndexStore> = if cfg.manages_lan_store()
            && let Some(file) = cfg.lan_supply_file()
        {
            Arc::new(
                daemon_libp2p::lan_metadata::BoundedLanStore::open_writer_with_provisions(
                    file,
                    usize::try_from(cfg.libp2p_announce_budget).unwrap_or(usize::MAX),
                    cfg.libp2p_provide_store
                        .iter()
                        .map(|(key, _)| *key)
                        .collect(),
                )?,
            )
        } else {
            Arc::new(NullStore)
        };
        let store_index =
            AvailabilityIndex::open(node_id, dumper, index_store, Arc::new(NullAnnounce))
                .map_err(|e| format!("opening the availability index for store supply: {e}"))?
                .with_dump_limit(serve_budget.max_nar_bytes_uncompressed_nar);
        let mut nar_hashes = Vec::with_capacity(cfg.libp2p_provide_store.len());
        for (nar_hash, path) in &cfg.libp2p_provide_store {
            store_index
                .register(*nar_hash, StorePath::new(path))
                .map_err(|e| format!("registering store path {path:?} under {nar_hash}: {e}"))?;
            nar_hashes.push(*nar_hash);
        }
        let store_index = Arc::new(store_index);

        // The supplier reads the index's inert reverse-map. The helper program is THIS binary's
        // `__dump-raw-nar` mode, spawned ONLY for a ProbedSource::RegularFile; a real store path
        // is a ProbedSource::Process (nix-store --dump) or, when small, an inert
        // ProbedSource::StorePath plan (dumped in process on the serve path), and never
        // invokes the helper.
        let helper_program = std::env::current_exe().map_err(|e| {
            format!("resolving daemon-libp2p executable for the raw-NAR helper: {e}")
        })?;
        legs.push(Arc::new(CatalogNarSupplier::new(
            Libp2pCatalogProbe::new(store_index.supply_catalog()),
            helper_program,
        )));

        // AC#2 gate: verify EVERY provided store path (dump + sha256==NarHash + quarantine) before
        // any announce; a quarantined/absent path fails the whole batch here.
        provisions = verify_store_provisions(&store_index, &nar_hashes)?;
        // Cold verifications enforce the limit during production. A warm binding
        // may have been verified under a different serve limit and skips the dump.
        for provision in &provisions {
            if provision.declared_size() > serve_budget.max_nar_bytes_uncompressed_nar {
                return Err(format!(
                    "store path for {} dumps to {} B (uncompressed NAR) but the per-NAR serve bound \
                     is {}: announcing it would publish a claim this node would then decline to serve",
                    provision.nar_hash(),
                    provision.declared_size(),
                    serve_budget.max_nar_bytes_uncompressed_nar
                ));
            }
        }
        index = Some(store_index);
    }

    if legs.is_empty() {
        return Err(
            "provider has nothing to serve: pass --libp2p-seed-nar, --libp2p-provide-store, or \
             --libp2p-announce-after-fetch"
                .into(),
        );
    }

    // The report reflects the ACTUAL served set (no false count): S seeds + P store paths, plus the
    // announce-after-fetch clause when the growing hook is on. Each count is computed independently.
    let report = provider_supply_report(
        seeds.len(),
        provisions.len(),
        cfg.libp2p_announce_after_fetch,
    );

    Ok(ProviderSupply {
        supplier: Arc::new(UnionNarSupplier::new(legs)),
        seeds,
        index,
        provisions,
        report,
    })
}

/// The startup served-set line (TASK-278 AC#1): S seeded NARs + P `/nix/store` paths served on
/// demand, plus an announce-after-fetch clause iff the growing hook is installed. Counts are
/// INDEPENDENT (never one-or-the-other), so the line never over- or under-states what is served.
fn provider_supply_report(seeds: usize, provisions: usize, announce_after_fetch: bool) -> String {
    let hook = if announce_after_fetch {
        " + announce-after-fetch (grows on demand)"
    } else {
        ""
    };
    format!("{seeds} seeded NAR(s) + {provisions} /nix/store path(s) on demand{hook}")
}

/// Node B (PROVIDER): build the ADDITIVE supply (TASK-278), start ONE fabric over the union
/// supplier, install ONE serve gate, and announce EVERY built leg (seeds AND store provisions) plus
/// install the announce-after-fetch hook. Every announced NarHash is distinct (the parse-time #3
/// dedup rejects a repeat within or across the two lists), so the per-ContentKey durable-sequence
/// allocator the two announce loops share cannot collide. Returns the fabric + the [`ProviderGuard`]
/// the caller must keep alive for the process.
async fn install_provider(
    cfg: &Config,
    contract: &OperatorContract,
    source_cfg: Libp2pSourceConfig,
    plan: PublicationPlan,
    allowlist: &Arc<PublicNarAllowlist>,
) -> Result<(Arc<Libp2pFabric>, ProviderGuard), String> {
    warn_if_non_durable_provider(&source_cfg);
    // TASK-276 FIX #2 / TASK-280 #3 single-source: publication eligibility is decided ONCE by the
    // caller (`provider_publication_decision`, BEFORE any fabric or listener is built) and the taken
    // `plan` is threaded in here — the SAME decision that produced this `plan` also drove
    // `source_cfg`'s scope + confinement (`matches!(plan, PublicationPlan::Lan(_))`), so they cannot
    // drift. A no-allowlist non-LAN-isolated provider already aborted at the mint, so no listener
    // ever binds in a bind-before-guard window. The bound witness is threaded into every announce
    // branch below (no per-leg re-derivation of the guard).
    let privacy = &contract.privacy;
    let serve_budget = provider_serve_budget();
    let identity_seed = source_cfg.identity_seed;

    // The index's `node_id` is this node's ed25519 identity for completeness; the libp2p
    // ProviderRecord carries its OWN provider identity, so the index's iroh offer is never consulted.
    let node_id = NodeId::from_bytes(
        SigningKey::from_bytes(&identity_seed)
            .verifying_key()
            .to_bytes(),
    );
    let supply = build_provider_supply(
        cfg,
        &serve_budget,
        Arc::new(CommandNarDumper::from_path()) as Arc<dyn NarDumper>,
        node_id,
    )?;
    let ProviderSupply {
        supplier,
        seeds,
        index,
        provisions,
        report,
    } = supply;

    let relay_keys = if cfg.lan_relay_signed {
        TrustedNarKeys::from_lines(&cfg.lan_trusted_public_keys).map_err(|e| e.to_string())?
    } else {
        TrustedNarKeys::empty()
    };
    let excluded: std::collections::HashSet<_> = cfg
        .libp2p_seed_nar
        .iter()
        .chain(cfg.libp2p_provide_store.iter())
        .map(|(hash, _)| *hash)
        .collect();
    let restart = if cfg.manages_lan_store()
        && !cfg.lan_share_custom_builds
        && let (Some(file), Some(store)) = (cfg.lan_supply_file(), index.as_ref())
    {
        daemon_libp2p::lan_metadata::BoundedLanStore::revalidate_keyless(
            file,
            store,
            &lan_upstream_keys(&cfg.lan_upstream_public_keys),
            &relay_keys,
            &excluded,
        )
        .await?
    } else {
        Default::default()
    };

    // The supplier can answer direct requests as soon as the serve gate opens.
    // Check both static legs before handing either one to a networked node.
    if matches!(plan, PublicationPlan::Allowlist) {
        daemon_libp2p::authorize_public_supply(&seeds, &provisions, allowlist)
            .map_err(|e| format!("public supply refused by the allowlist gate: {e}"))?;
    }

    // ONE fabric over the union supplier, ONE serve gate under the one serve budget. The publication
    // authority is derived from the ALREADY-TAKEN plan (guard consulted once, above).
    let authority = plan.announce_authority(allowlist);
    let lan_paths = if cfg.profile == SharingProfile::LanShare {
        usize::try_from(cfg.libp2p_announce_budget).unwrap_or(usize::MAX)
    } else {
        0
    };
    let (fabric, _source, _raw, readiness) =
        build_libp2p_provider_source_with_lan_budget(source_cfg, supplier, authority, lan_paths)
            .await?;

    // TASK-297: wire the per-authenticated-PeerId regenerate AMPLIFICATION cap onto the serve path
    // BEFORE the serve gate activates. Without this a hostile peer that enables lan-share/public-share
    // can drive UNBOUNDED cold `nix-store --dump` regenerates (a Process serve re-runs the dump on
    // every request; nothing is held at rest). The ENFORCED ceiling is TASK-229's `PeerDeriveLedger`,
    // built from the ONE authoritative `ResourceCaps::derive_budget()` (the same SSOT
    // `provider_serve_budget()` reads), so the shipped bound cannot drift from the documented operator
    // contract. DoS/availability bound within the "hostile peer costs a bounded retry" TCB - NOT an
    // integrity guarantee. The returned `Arc` feeds the operator `--status` derive-budget figure below.
    //
    // TASK-276 FIX #3: SEQUENCE guard(done) -> bind(done above) -> DISCLOSE -> activate serve gate.
    // Read the bound listeners first (the OS assigned any `/tcp/0` port) and build the lan-share
    // disclosure; the SHARED `wire_disclose_serve_provider` (TASK-297 HIGH-4) then runs the
    // wire -> disclose -> serve sequence as ONE ordered transaction both binaries use, so the
    // cap-before-serve ordering (Libp2pServer::serve snapshots the admission OnceLock) cannot be
    // reordered at this callsite and an oracle reddens if the sequence is broken.
    let listen_addrs = fabric.handle().listen_addrs().await;
    let disclosures = if cfg.profile == SharingProfile::LanShare {
        // The EFFECTIVE scope this lan-share node runs (the canonical decision function, so the
        // disclosed scope matches the scope the fabric was built with; TASK-280 #6).
        let effective_scope = effective_network_scope(cfg.libp2p_scope.as_deref(), true);
        lan_serving_disclosures(
            cfg.libp2p_announce_after_fetch,
            &effective_scope,
            &listen_addrs,
        )
    } else {
        Vec::new()
    };
    // TASK-299: the node-wide upload-rate egress cap for THIS run's active profile, sourced from the
    // VERIFIED frozen artifact (profile-varying: 128 MiB/1 s for the serving profiles). Wired onto
    // the serve gate in the SAME ordered transaction as the derive cap, before the gate activates.
    let upload_budget =
        daemon_core::profile_budget::upload_budget(cfg.profile, &ResourceCaps::default())
            .map_err(|e| format!("upload-rate budget for profile {}: {e}", cfg.profile))?;
    // TASK-120 AC#3: the per-profile CONCURRENT-SERVE COUNT ceiling for THIS run's active profile,
    // sourced from the SAME VERIFIED frozen artifact (64 for the serving profiles). Wired onto the
    // serve gate in the same ordered transaction, before the gate activates.
    let serve_concurrency =
        daemon_core::profile_budget::serve_concurrency(cfg.profile, &ResourceCaps::default())
            .map_err(|e| format!("concurrent-serve count for profile {}: {e}", cfg.profile))?;
    let (derive_ledger, upload_ledger, serve) = wire_disclose_serve_provider(
        &fabric,
        ResourceCaps::default().derive_budget(),
        upload_budget,
        serve_concurrency,
        serve_budget,
        || {
            for line in &disclosures {
                println!("{line}");
            }
        },
    )
    .await?;
    println!("daemon-libp2p: /nar serve gate active");

    // TASK-120 AC#3 (SSOT): the ENFORCED publish deadline is installed FROM ResourceCaps (the same
    // value the operator surface renders), not a hardcoded literal, so the announcer's deadline cannot
    // diverge from the one preflight/status shows. The replica arg is the inert
    // ANNOUNCE_REPLICAS_UNENFORCED sentinel (no announcer reads it).
    let announce_budget = ResourceCaps::default().announce_budget();
    let ttl_secs = cfg.libp2p_record_ttl_secs;
    let announce_config =
        InitialAnnounceConfig::new(identity_seed, ttl_secs, now_secs(), &announce_budget);

    // Announce the SEED leg (if built). The announce door mirrors the store leg's: PUBLIC-announce
    // mode (a configured allowlist) gates each record on a trusted narinfo signature; ISOLATED-LAN
    // mode keeps the TASK-102 `lan_share_or_refuse` stopgap.
    //
    // TASK-279 AC#2 (TRANSACTION — atomic public publish): for a PUBLIC (allowlist) plan, authorize
    // EVERY leg (seeds AND provisions) BEFORE announcing ANY record via `announce_shared_public_supply`
    // (authorize-all-then-announce-all). An un-allowlisted provision therefore publishes ZERO seed
    // records, instead of the old ordering that announced the seed leg to the DHT and only then
    // authorized the provision leg (leaving seed records to linger to TTL on a provision refusal).
    // The LAN plan has no allowlist refusal (AdmitAll) and each leg's only announce-time failure is a
    // network error, so it stays per-leg (nothing to be non-atomic about).
    let emit_announced = |privacy: PrivacyPolicy, announced: &LanAnnounced| {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        match announced {
            LanAnnounced::Seed {
                nar_hash,
                bytes,
                record,
            } => {
                let _ = writeln!(
                    out,
                    "LIBP2P-SEED narhash={} content={} content_key={} bytes={}",
                    privacy.content_id(&nar_hash.to_string()),
                    privacy.content_id(&record.content.to_hex()),
                    privacy.content_id(&record.key.to_string()),
                    bytes
                );
            }
            LanAnnounced::Provision { provision, record } => {
                let _ = writeln!(
                    out,
                    "LIBP2P-PROVIDE-STORE narhash={} content={} content_key={} nar_size={}",
                    privacy.content_id(&provision.nar_hash().to_string()),
                    privacy.content_id(&record.content.to_hex()),
                    privacy.content_id(&record.key.to_string()),
                    provision.declared_size(),
                );
            }
        }
    };

    let lan_announce_retry = match &plan {
        PublicationPlan::Allowlist => {
            let (seed_records, provision_records) = announce_shared_public_supply(
                &fabric,
                &readiness,
                announce_config,
                &seeds,
                &provisions,
                allowlist,
            )
            .await?;
            for (record, (nar_hash, bytes)) in seed_records.iter().zip(&seeds) {
                emit_announced(
                    *privacy,
                    &LanAnnounced::Seed {
                        nar_hash: *nar_hash,
                        bytes: bytes.len(),
                        record: record.clone(),
                    },
                );
            }
            for (record, provision) in provision_records.iter().zip(&provisions) {
                emit_announced(
                    *privacy,
                    &LanAnnounced::Provision {
                        provision: provision.clone(),
                        record: record.clone(),
                    },
                );
            }
            None
        }
        PublicationPlan::Lan(lan) => {
            let privacy_copy = *privacy;
            let initial = announce_lan_initial_supply(
                Arc::clone(&fabric),
                readiness.clone(),
                LanInitialAnnounceConfig {
                    identity_seed,
                    ttl_secs,
                    budget: announce_budget,
                    initial_grace_window: LAN_INITIAL_ANNOUNCE_GRACE_WINDOW,
                    retry_interval: LAN_DEFERRED_ANNOUNCE_RETRY_INTERVAL,
                },
                &seeds,
                &provisions,
                *lan,
                move |announced| emit_announced(privacy_copy, &announced),
            )
            .await?;
            if initial.deferred_retry.is_some() {
                eprintln!(
                    "daemon-libp2p: LAN DHT announce deferred (no kad server peer reachable yet; \
                     consume-only peers run kad in client mode); continuing to serve HTTP, /nar, \
                     and LAN holdings while retrying in the background"
                );
            }
            initial.deferred_retry
        }
    };

    // ANNOUNCE-AFTER-FETCH (TASK-77): build the hook over the SAME store index + fabric + identity so
    // a fetched path it registers is servable and every announce it makes goes through this node's
    // eligibility authority (no second announce path). The store leg guarantees `index` is `Some`
    // whenever the flag is set.
    let mut post_fetch_announce: Option<Arc<dyn daemon_core::PostFetchAnnounce>> =
        if cfg.libp2p_announce_after_fetch && !cfg.manages_lan_store() {
            let index = index.clone().ok_or_else(|| {
                "internal: --libp2p-announce-after-fetch set but the store leg built no index"
                    .to_string()
            })?;
            let door = match &plan {
                PublicationPlan::Allowlist => AnnounceAfterFetchDoor::Public(allowlist.clone()),
                PublicationPlan::Lan(lan) => AnnounceAfterFetchDoor::Lan(*lan),
            };
            // TASK-279 AC#1: hand the hook the NarHashes the durable memory-resident seed leg owns, so
            // it never grows/tracks/withdraws a seed-owned key (a store-path GC would otherwise
            // tombstone the seed leg's own never-GC'd announce). Empty when there is no seed leg.
            let seed_owned: std::collections::HashSet<daemon_core::NarHashKey> =
                seeds.iter().map(|(nar_hash, _)| *nar_hash).collect();
            let hook = Libp2pAnnounceAfterFetch::new(
                Arc::clone(&fabric),
                identity_seed,
                index,
                door,
                serve_budget,
                announce_budget,
                ttl_secs,
                cfg.store_dir.clone(),
                cfg.libp2p_announce_budget,
                seed_owned,
                cfg.diagnostics,
            );
            println!(
                "LIBP2P-ANNOUNCE-AFTER-FETCH enabled budget={}",
                cfg.libp2p_announce_budget
            );
            Some(Arc::new(hook) as Arc<dyn daemon_core::PostFetchAnnounce>)
        } else {
            None
        };

    // Both durable static supply legs (`--libp2p-seed-nar` and `--libp2p-provide-store`) carry an
    // absolute signed expiry that kad's native republish cannot extend, so without periodic re-sign
    // their records go undiscoverable after one TTL. Spawn one supervised background task that
    // re-signs every seed and verified store provision before expiry under the same eligibility
    // authority and monotonic save-before-publish path. Empty supply => no task.
    let seed_resign = if seeds.is_empty() && provisions.is_empty() {
        None
    } else {
        let authority = match &plan {
            PublicationPlan::Allowlist => SeedResignAuthority::Public(allowlist.clone()),
            PublicationPlan::Lan(_) => SeedResignAuthority::Lan,
        };
        spawn_shared_supply_resign(
            Arc::clone(&fabric),
            readiness.clone(),
            identity_seed,
            seeds,
            provisions,
            ttl_secs,
            announce_budget,
            authority,
        )
    };

    let lan_metadata = if cfg.manages_lan_store() {
        let signer = cfg
            .lan_signing_key_file
            .as_ref()
            .map(|path| daemon_libp2p::lan_metadata::LanSigningKey::load(path))
            .transpose()?;
        if signer
            .as_ref()
            .is_some_and(|s| !cfg.lan_trusted_public_keys.contains(&s.public_key()))
        {
            return Err("LAN signing key must match an explicitly trusted LAN public key".into());
        }
        let PublicationPlan::Lan(lan) = &plan else {
            return Err("LAN signing requires confined publication".into());
        };
        Some(Arc::new(
            daemon_libp2p::lan_metadata::LocalLanMetadata::new(
                daemon_libp2p::lan_metadata::LocalLanMetadataConfig {
                    signer,
                    relay_keys,
                    diagnostics: cfg.diagnostics,
                    fabric: fabric.clone(),
                    readiness: readiness.clone(),
                    index: index.clone().ok_or("missing LAN store index")?,
                    lan: *lan,
                    identity_seed,
                    ledger: derive_ledger.clone(),
                    serve_budget,
                    announce_budget,
                    path_limit: daemon_libp2p::lan_metadata::BoundedLanStore::dynamic_limit(
                        usize::try_from(cfg.libp2p_announce_budget).unwrap_or(usize::MAX),
                        cfg.libp2p_provide_store.len(),
                    )?,
                    store_dir: cfg.store_dir.clone().into(),
                    state_file: cfg.lan_supply_file(),
                    ttl_secs,
                    excluded,
                    upstream_keys: lan_upstream_keys(&cfg.lan_upstream_public_keys),
                },
            )?,
        ))
    } else {
        None
    };
    if cfg.lan_share_custom_builds {
        println!(
            "LAN custom-build sharing enabled: LAN peers may request locally held paths by store hash; metadata uses the configured LAN signing key."
        );
    }
    let metadata_refresh = lan_metadata.as_ref().map(|source| source.start_refresh());
    // Static-only providers still advertise their explicit store provisions.
    let store_holdings = if lan_metadata.is_none() {
        index.clone().map(|index| {
            daemon_libp2p::lan_metadata::StoreBackedHoldings::new(
                index,
                cfg.store_dir.clone().into(),
            )
        })
    } else {
        None
    };
    let store_index = match (&lan_metadata, &store_holdings) {
        (Some(source), _) => Some(source.start_store_index_with(restart)),
        (None, Some(publisher)) => Some(publisher.start()),
        (None, None) => None,
    };
    // TASK-335: the holdings list exists ONLY inside the LAN-confined lan-share pool; a
    // public (allowlist) plan never runs it, and the swarm refuses it without confinement.
    let holdings = if matches!(plan, PublicationPlan::Lan(_)) {
        let encoding = cfg.lan_holdings_encoding;
        let source = if let Some(source) = &lan_metadata {
            Some((
                encoding,
                source.clone() as Arc<dyn fabric_libp2p::holdings::HoldingsSource>,
            ))
        } else {
            store_holdings.as_ref().map(|publisher| {
                (
                    encoding,
                    publisher.clone() as Arc<dyn fabric_libp2p::holdings::HoldingsSource>,
                )
            })
        };
        println!(
            "LAN holdings exchange enabled (encoding {encoding:?}, publishing: {})",
            source.is_some()
        );
        if let Some(state_dir) = &cfg.libp2p_state_dir {
            remember_links(state_dir);
        }
        Some((
            fabric.handle().run_certified_lan_holdings(
                source,
                lan_metadata
                    .as_ref()
                    .and_then(|local| local.signer.as_ref())
                    .map(|signer| signer.holdings_certificate(fabric.peer_id())),
                TrustedNarKeys::from_lines(&cfg.lan_trusted_public_keys)
                    .map_err(|e| e.to_string())?
                    .public_keys(),
            )?,
            fabric.handle().run_lan_calibration()?,
        ))
    } else {
        None
    };
    if cfg.libp2p_announce_after_fetch
        && let Some(source) = &lan_metadata
    {
        post_fetch_announce = Some(Arc::new(daemon_libp2p::lan_metadata::LanAfterFetch(
            source.clone(),
        )));
    }
    let metadata_serve = lan_metadata
        .as_ref()
        .filter(|_| cfg.lan_share_custom_builds || cfg.lan_relay_signed)
        .map(|source| {
            fabric.handle().serve_lan_metadata(
                source.clone() as Arc<dyn fabric_libp2p::metadata::LanMetadataSource>
            )
        })
        .transpose()?;
    println!("daemon-libp2p: PROVIDER serving + announcing {report} (kad SERVER mode)");

    // NOTE: the lan-share SERVING disclosure was already emitted ABOVE, BEFORE the serve gate
    // activated (TASK-276 FIX #3 sequencing) — not here.

    if cfg.libp2p_print_peer_address {
        let listen_addrs = fabric.handle().listen_addrs().await;
        if listen_addrs.is_empty() {
            return Err(
                "--libp2p-print-peer-address requested but the provider bound no address".into(),
            );
        }
        let addrs = listen_addrs
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>()
            .join(",");
        println!(
            "LIBP2P-PROVIDER-ADDR peer_id={} addrs={addrs}",
            fabric.peer_id()
        );
    }

    Ok((
        fabric,
        ProviderGuard {
            lan_metadata,
            _metadata_serve: metadata_serve,
            _metadata_refresh: metadata_refresh,
            _store_index: store_index,
            _holdings: holdings,
            _serve: serve,
            _index: index,
            post_fetch_announce,
            _seed_resign: seed_resign,
            _lan_announce_retry: lan_announce_retry,
            derive_ledger: Some(derive_ledger),
            upload_ledger: Some(upload_ledger),
        },
    ))
}

/// A never-cancelling [`daemon_core::availability::CancellationCheck`] for the one-shot
/// `__dump-raw-nar` helper: the parent process owns the timeout/kill via the supervised process
/// group, so the in-process read itself does not self-cancel.
struct NeverCancel;

impl daemon_core::availability::CancellationCheck for NeverCancel {
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// The internal raw-NAR helper subprocess mode (`daemon-libp2p __dump-raw-nar <path>`): dump a
/// raw-NAR REGULAR FILE to stdout for a [`fabric_libp2p::ProbedSource::RegularFile`] serve, run in
/// an owned, killable, stdout-capped process group by the [`CatalogNarSupplier`]'s supervisor. It
/// is authorized ONLY by the env guard that supply path sets (`raw_nar_helper_authorized`), so it
/// is not a user-invokable mode. Store paths are served by `nix-store --dump` (a Process source)
/// and never reach this. Handled before any flag parsing.
fn run_raw_nar_helper() -> Option<ExitCode> {
    use std::io::Write;
    let mut raw = std::env::args_os().skip(1);
    if raw.next().as_deref() != Some(std::ffi::OsStr::new(fabric_libp2p::RAW_NAR_HELPER_ARG)) {
        return None;
    }
    if !raw_nar_helper_authorized() {
        eprintln!("daemon-libp2p: __dump-raw-nar is an internal supervised subprocess mode");
        return Some(ExitCode::from(2));
    }
    let Some(path) = raw.next() else {
        eprintln!("daemon-libp2p: __dump-raw-nar requires exactly one path");
        return Some(ExitCode::from(2));
    };
    if raw.next().is_some() {
        eprintln!("daemon-libp2p: __dump-raw-nar accepts exactly one path");
        return Some(ExitCode::from(2));
    }
    let bytes = match RegularFileNarDumper.dump(&StorePath::new(path), &NeverCancel) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("daemon-libp2p: __dump-raw-nar failed: {error}");
            return Some(ExitCode::FAILURE);
        }
    };
    let stdout = std::io::stdout();
    let mut locked = stdout.lock();
    match locked.write_all(&bytes).and_then(|()| locked.flush()) {
        Ok(()) => Some(ExitCode::SUCCESS),
        Err(error) => {
            eprintln!("daemon-libp2p: __dump-raw-nar failed writing stdout: {error}");
            Some(ExitCode::FAILURE)
        }
    }
}

/// The `rewrite-narinfo` filter subcommand: read a narinfo on stdin, apply the task-49
/// transport rewrite ([`daemon_core::to_raw`]), write the rewritten narinfo on stdout. Exits 0
/// on success, 3 on a `RewriteError` (an un-rewritable narinfo), 1 on an I/O error. It is the
/// exact serving-layer rewrite as a pure filter, so an operator (and
/// `scripts/check-rewrite-realnix.py`) can verify what the daemon hands a client for a
/// peer-served path.
fn run_rewrite_narinfo_filter() -> ExitCode {
    use std::io::{Read, Write};
    let mut input = Vec::new();
    if let Err(err) = std::io::stdin().read_to_end(&mut input) {
        eprintln!("daemon-libp2p rewrite-narinfo: reading stdin: {err}");
        return ExitCode::FAILURE;
    }
    match daemon_core::to_raw(&input) {
        Ok(rewrite) => {
            if let Err(err) = std::io::stdout().write_all(&rewrite.body) {
                eprintln!("daemon-libp2p rewrite-narinfo: writing stdout: {err}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("daemon-libp2p rewrite-narinfo: {err}");
            ExitCode::from(3)
        }
    }
}

/// TASK-284: the first TCP port among this node's bound libp2p listen multiaddrs, if any. Used as
/// the membership address the Mainline rendezvous announces (BEP5 records source-IP + this port).
/// `None` for a listenless node (a pure consumer), which then only DISCOVERS.
fn first_libp2p_tcp_port(listen_addrs: &[Multiaddr]) -> Option<u16> {
    listen_addrs.iter().find_map(|addr| {
        addr.iter().find_map(|proto| match proto {
            Protocol::Tcp(port) => Some(port),
            _ => None,
        })
    })
}

/// How often the link memory is written to `<state>/link-memory` (when changed).
const LINK_MEMORY_SAVE_EVERY: Duration = Duration::from_secs(2);

/// Restore the upstream link estimate and compression ratio from `<state>/link-memory` and
/// keep that file current (TASK-341), so a restarted daemon knows its upstream before its
/// first NAR. Best effort: a missing or bad file only means an unmeasured upstream.
fn remember_links(state_dir: &std::path::Path) {
    let stats = peer_fabric::transfer_stats::global();
    let path = state_dir.join("link-memory");
    match std::fs::read_to_string(&path) {
        Ok(text) => match stats.restore(&text) {
            Ok(()) => println!(
                "daemon-libp2p: link memory restored: {}",
                text.trim().replace('\n', ", ")
            ),
            Err(err) => eprintln!("daemon-libp2p: ignoring {}: {err}", path.display()),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => eprintln!("daemon-libp2p: reading {}: {err}", path.display()),
    }
    tokio::spawn(async move {
        let mut saved = String::new();
        loop {
            tokio::time::sleep(LINK_MEMORY_SAVE_EVERY).await;
            let Some(text) = stats.memory() else {
                continue;
            };
            if text == saved {
                continue;
            }
            let tmp = path.with_extension("tmp");
            if let Err(err) =
                std::fs::write(&tmp, &text).and_then(|()| std::fs::rename(&tmp, &path))
            {
                eprintln!("daemon-libp2p: writing {}: {err}", path.display());
            }
            saved = text;
        }
    });
}

/// cache.nixos.org's narinfo signing key: a path it signed is public.
const CACHE_NIXOS_ORG_KEY: &str = "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=";

fn validate_metadata_keys(cfg: &Config) -> Result<(), String> {
    let base = UpstreamHttp::new(&cfg.upstream)?.base_url();
    let uri = base.parse::<http::Uri>().map_err(|e| e.to_string())?;
    if uri.host().is_some_and(|host| {
        host.trim_end_matches('.')
            .eq_ignore_ascii_case("cache.nixos.org")
    }) && (uri.scheme_str() != Some("https") || !cfg.lan_upstream_public_keys.is_empty())
    {
        return Err("cache.nixos.org requires HTTPS and the built-in metadata authority".into());
    }
    let custom =
        TrustedNarKeys::from_lines(&cfg.lan_trusted_public_keys).map_err(|e| e.to_string())?;
    let alternate =
        TrustedNarKeys::from_lines(&cfg.lan_upstream_public_keys).map_err(|e| e.to_string())?;
    if custom.len() != cfg.lan_trusted_public_keys.len()
        || alternate.len() != cfg.lan_upstream_public_keys.len()
    {
        return Err("duplicate LAN metadata key name".into());
    }
    let authorities = cfg
        .lan_upstream_public_keys
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(CACHE_NIXOS_ORG_KEY));
    let authority_bytes = TrustedNarKeys::from_lines(authorities.clone())
        .map_err(|e| e.to_string())?
        .public_keys();
    let mut names = std::collections::BTreeSet::new();
    if authorities
        .chain(cfg.lan_trusted_public_keys.iter().map(String::as_str))
        .any(|line| !names.insert(line.split_once(':').expect("validated key").0))
        || custom
            .public_keys()
            .iter()
            .any(|key| authority_bytes.contains(key))
    {
        return Err(
            "LAN signer keys and names must be distinct from the upstream authority".into(),
        );
    }
    Ok(())
}

/// The official cache is pinned by default. An alternate origin can
/// specify its own authority independently of the custom signing keys.
fn lan_upstream_keys(configured: &[String]) -> TrustedNarKeys {
    if configured.is_empty() {
        TrustedNarKeys::from_lines([CACHE_NIXOS_ORG_KEY]).expect("built-in cache public key")
    } else {
        TrustedNarKeys::from_lines(configured).expect("validated --lan-upstream-public-key")
    }
}

/// The bridge from a LAN holdings gain to the narinfo negative cache (the fix for the
/// "404 for an hour hides a path a peer admits seconds later"): when an accepted push
/// GAINS store fingerprints, the matching negative entries (an upstream-derived 404
/// cached for the negative TTL) are dropped, so the next fetch re-consults the combined
/// LAN+upstream source and is served from the LAN. The fingerprint recipe stays in ONE
/// place - `fabric_libp2p::holdings::store_fingerprint`, which minted the fingerprints
/// the gain arrives in - and the cache only decides "is this store hash negative-cached"
/// and forgets it, so daemon-core never learns a p2p concept.
struct NarinfoNegativeInvalidator {
    cache: Arc<daemon_core::narinfo_cache::NarinfoDiskCache>,
    state: Arc<std::sync::Mutex<InvalidationState>>,
}

#[derive(Default)]
struct InvalidationState {
    running: bool,
    pending: PendingGains,
}

#[derive(Default)]
struct PendingGains {
    all: bool,
    items: std::collections::BTreeSet<u64>,
}

impl PendingGains {
    fn merge(&mut self, added: Option<&[u64]>) {
        if self.all {
            return;
        }
        if let Some(items) = added {
            for item in items {
                self.items.insert(*item);
                if self.items.len() > 65536 {
                    self.all = true;
                    self.items.clear();
                    break;
                }
            }
        } else {
            self.all = true;
            self.items.clear();
        }
    }
    fn sweep(self, cache: &daemon_core::narinfo_cache::NarinfoDiskCache) {
        if self.all {
            cache.invalidate_all_negatives();
        } else {
            cache.invalidate_negatives(|hash| {
                self.items
                    .contains(&fabric_libp2p::holdings::store_fingerprint(hash))
            });
        }
    }
}

impl NarinfoNegativeInvalidator {
    fn new(cache: Arc<daemon_core::narinfo_cache::NarinfoDiskCache>) -> Self {
        Self {
            cache,
            state: Default::default(),
        }
    }

    /// The receive loop invokes this on a blocking worker. Apply the first
    /// gain immediately. During a burst merge a bounded set across all peers
    /// and sweep at most once per second, including a final trailing sweep.
    fn gained(&self, added: Option<&[u64]>) {
        {
            let mut state = self.state.lock().expect("invalidation state poisoned");
            if state.running {
                state.pending.merge(added);
                return;
            }
            state.running = true;
        }
        let mut batch = PendingGains::default();
        batch.merge(added);
        batch.sweep(&self.cache);
        let state = self.state.clone();
        let cache = Arc::downgrade(&self.cache);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let batch = {
                    let mut state = state.lock().expect("invalidation state poisoned");
                    if !state.pending.all && state.pending.items.is_empty() {
                        state.running = false;
                        break;
                    }
                    std::mem::take(&mut state.pending)
                };
                let Some(cache) = cache.upgrade() else {
                    break;
                };
                if let Err(error) = tokio::task::spawn_blocking(move || batch.sweep(&cache)).await {
                    tracing::warn!(%error,"negative cache sweep failed");
                }
            }
        });
    }
}

impl fabric_libp2p::holdings::StoreGainObserver for NarinfoNegativeInvalidator {
    fn store_gained(&self, added: &[u64]) {
        self.gained(Some(added));
    }
    fn store_gained_unknown(&self) {
        self.gained(None);
    }
}

/// The NixOS module reserves the advertised loopback address in PID 1.
/// Only the backend binds here. Never fall back to TCP on a backend error.
async fn bind_http(
    addr: SocketAddr,
) -> std::io::Result<(daemon_core::server::HttpListener, String)> {
    #[cfg(unix)]
    if let Some(path) = std::env::var_os("NIX_CACHE_HTTP_SOCKET") {
        use std::os::unix::fs::PermissionsExt;
        let path = std::path::PathBuf::from(path);
        if !addr.ip().is_loopback() || !path.is_absolute() {
            return Err(std::io::Error::other(
                "expected a loopback address and absolute socket path",
            ));
        }
        // systemd creates and removes the runtime directory. Do not unlink an
        // existing entry. The proxy uses its own uid and needs connect access.
        let listener = tokio::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660))?;
        return Ok((
            daemon_core::server::HttpListener::Unix(listener),
            path.display().to_string(),
        ));
    }
    let listener = TcpListener::bind(addr).await?;
    let local = listener.local_addr()?.to_string();
    Ok((listener.into(), local))
}

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from("--version")])
    {
        println!("daemon-libp2p {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    // Internal process-isolation boundary for raw-file supply, handled before configuration:
    // the parent owns this process group, caps stdout, and kills/reaps it on cancel/shutdown.
    if let Some(code) = run_raw_nar_helper() {
        return code;
    }
    // A synchronous stdin->stdout filter, handled before tracing so its output stays clean.
    if std::env::args().nth(1).as_deref() == Some("rewrite-narinfo") {
        return run_rewrite_narinfo_filter();
    }

    daemon_libp2p::init_tracing();

    // TASK-240: the `--status <addr>` / `--metrics <addr>` CLIENT subcommands query a RUNNING
    // instance's admin surface and exit; handled before parse_config so they never collide with the
    // daemon flag grammar.
    if let Some(code) = maybe_run_admin_query().await {
        return code;
    }

    let cfg = match parse_config(std::env::args().skip(1)) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("daemon-libp2p: {err}");
            return ExitCode::from(2);
        }
    };
    if cfg.help {
        print!("{}", render_help());
        return ExitCode::SUCCESS;
    }

    // TASK-120: build the ONE authoritative operator contract and validate it FAIL-CLOSED. The
    // profile was already derived + cross-checked against `--profile` in parse_config.
    let contract = match build_contract(&cfg) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("daemon-libp2p: operator contract rejected: {err}");
            return ExitCode::from(2);
        }
    };

    // TASK-280 #3: hint a LAN-oriented consumer that is on the public v1 scope (it would silently
    // miss a lan-share.v1 pool). TASK-282 (e): key on the LIBP2P LEG (`libp2p_leg_consume_capable`),
    // the single-source predicate in daemon-libp2p's lib. For this thin libp2p-only binary the leg IS
    // the aggregate (no iroh transport to inflate the profile), so this is behaviour-identical to the
    // old `profile == ConsumeOnly` check — but it removes the divergent per-binary derivation.
    let consume_capable = libp2p_leg_consume_capable(
        cfg.libp2p_provider,
        cfg.libp2p_leech,
        cfg.mdns_active,
        !cfg.libp2p_bootstrap.is_empty(),
    );
    let effective_scope = effective_network_scope(
        cfg.libp2p_scope.as_deref(),
        cfg.profile == SharingProfile::LanShare,
    );
    if should_hint_lan_share_scope(
        &effective_scope,
        consume_capable,
        cfg.mdns_active,
        !cfg.libp2p_bootstrap.is_empty(),
    ) {
        eprintln!("daemon-libp2p: NOTE — this consume-only node is {LAN_SHARE_SCOPE_HINT}");
    }

    // TASK-120 AC#10 (+ codex #1/#5b): the full fail-closed budget contract — the frozen artifact
    // verify (hash/identity + normative envelope + parity) AND the EFFECTIVE serve-budget ceiling
    // (an override may only tighten the envelope). This binary's serve budget is the fixed
    // `provider_serve_budget()` (= `ResourceCaps::default().serve_budget()`, no serve-size CLI
    // override), so the ceiling check is a guard-rail today, not a live gate — but it makes the
    // invariant "whatever reaches ServeBudget is within the envelope" hold structurally here too,
    // and it bites if a future flag ever loosens it.
    let budget_check = || -> Result<(), String> {
        daemon_core::profile_budget::verify(contract.profile, &contract.caps)
            .map_err(|e| e.to_string())?;
        let sb = provider_serve_budget();
        daemon_core::profile_budget::check_serve_ms_within_envelope(
            sb.max_nar_bytes_uncompressed_nar,
            sb.max_inflight_bytes_uncompressed_nar,
            sb.max_serve_duration.as_millis() as u64,
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    };

    // TASK-120 AC#7 + fix #3: `--preflight` renders the contract and EXITS BEFORE any
    // network-precondition guard (a pure static read of the INTENDED profile), so e.g.
    // `daemon-libp2p --preflight` shows the upstream-only preflight without demanding a bootstrap.
    // codex #5b: preflight must EXIT NONZERO when the budget contract fails, so automation that
    // checks only preflight's status cannot accept a drifted/over-envelope budget (fail-OPEN).
    if cfg.preflight {
        println!("{}", contract.preflight());
        if let Err(err) = budget_check() {
            eprintln!("daemon-libp2p: profile-budget contract rejected: {err}");
            return ExitCode::from(2);
        }
        return ExitCode::SUCCESS;
    }

    // TASK-276 FIX #B: a bare `--profile lan-share` does NOT auto-resolve a private-LAN listen (the
    // interface heuristic was defeated twice in review). A cross-host lan-share must name its LAN
    // address via --libp2p-listen; `check_runtime_preconditions` (below) fails LOUD when it is empty.

    // TASK-120 fix #1/#3: the network-precondition guards run ONLY on the live path, AFTER the
    // preflight early-return, keyed off the AUTHORITATIVE profile - so a fresh upstream-only node
    // with no bootstrap runs, while a consume-only node still requires one.
    if let Err(err) = check_runtime_preconditions(&cfg) {
        eprintln!("daemon-libp2p: {err}");
        return ExitCode::from(2);
    }

    // TASK-120 AC#10: fail-closed on the frozen per-profile budget contract BEFORE serving (the same
    // `budget_check` preflight ran): content hash (freeze/identity), normative envelope, parity vs
    // the running caps, and the effective serve-budget ceiling. A drifted/exceeded/diverged budget
    // BLOCKS startup with a precise reason — never a silent zero/unbounded default. (A genuinely
    // MISSING artifact is caught earlier, at BUILD time: the artifact is `include_str!`'d, so its
    // absence is a compile error; PROFILE_BUDGET_ARTIFACT_MISSING has no production caller today — it
    // is the fail-closed contract a future filesystem/Stage-B loader would use.)
    if let Err(err) = budget_check() {
        eprintln!("daemon-libp2p: profile-budget contract rejected: {err}");
        return ExitCode::from(2);
    }

    // TASK-120 AC#4 (startup surface): always announce the derived operator MODE so the running
    // node's participation is legible from its first log line; AC#5: print the mandatory privacy
    // banner when opt-in diagnostics are enabled.
    println!(
        "daemon-libp2p: operator profile={} ({})",
        contract.profile,
        contract.profile.describe()
    );
    if contract.privacy.diagnostics_opt_in {
        eprintln!("daemon-libp2p: {}", daemon_core::DIAGNOSTICS_WARNING);
    }
    // TASK-273 AC#4: when LAN mDNS is ACTIVE, disclose the presence EXPOSURE on the first log line
    // so the operator can tell it is working — and what it discloses — without RUST_LOG surgery.
    // This is the sensitive privacy default made legible.
    if cfg.mdns_active {
        // #6: label mDNS honestly by HOW it was enabled — the lan-share PROFILE DEFAULT (raw opt-in
        // unset + profile is lan-share) vs an EXPLICIT `--libp2p-mdns` (e.g. under consume-only /
        // public-share / router). Only the former is a "default".
        let how = if cfg.libp2p_mdns.is_none() && cfg.profile == SharingProfile::LanShare {
            "lan-share default"
        } else {
            "explicitly enabled via --libp2p-mdns"
        };
        // A SEPARATE exposure, disclosed in the SAME line only when it is actually ON:
        // `--libp2p-announce-after-fetch` makes the node advertise the content-keys of what it
        // fetches to same-pin DHT peers (disclosing WHAT it fetched), on top of the mDNS presence
        // exposure. It is an explicit opt-in (NOT a lan-share default), so name the accurate way to
        // avoid it: don't pass the flag — or `--profile consume-only` to fetch without serving.
        let announce_clause = if cfg.libp2p_announce_after_fetch {
            " It ALSO announces the content-keys of the store paths it fetches to same-pin DHT \
             peers (--libp2p-announce-after-fetch) — disclosing WHAT you have fetched; drop that \
             flag, or use --profile consume-only to fetch without serving/announcing."
        } else {
            ""
        };
        println!(
            "daemon-libp2p: LAN discovery ACTIVE via mDNS ({how}). This host multicasts its \
             presence, NodeId, and libp2p listen multiaddrs to the local link and answers any LAN \
             querier — this is how same-pin peers find you with zero config. Opt out: \
             --libp2p-no-mdns (NixOS: services.nix-p2p.libp2p.mdns = false).{announce_clause}"
        );
    }
    // TASK-284 AC#4: when the PUBLIC Mainline rendezvous is active, disclose the node-MEMBERSHIP
    // enumeration cost in EXACTLY those terms (membership, NOT holdings) on the first log line, the
    // sensitive public-network default made legible — mirroring the mDNS presence disclosure above.
    if cfg.libp2p_mainline_rendezvous {
        println!(
            "daemon-libp2p: PUBLIC Mainline rendezvous ACTIVE (--libp2p-mainline-rendezvous). This \
             node joins the BitTorrent Mainline DHT strictly as a CLIENT (never a serving node) and \
             announces its MEMBERSHIP under one well-known infohash so peers can find it with no \
             configured bootstrap — the internet zero-config entry point. PRIVACY COST: anyone who \
             knows the (public) infohash can enumerate node MEMBERSHIP (which IPs speak nix-p2p), \
             NOT your content HOLDINGS — content discovery stays on our own kad. Opt out: drop \
             --libp2p-mainline-rendezvous."
        );
    }

    // Resolve the durable identity seed ONCE (TASK-185 GB1: anchor to the state dir so a plain
    // `--libp2p-state-dir` restart is the SAME node). Shared by the public-NAR allowlist MAC key,
    // the (participating) fabric construction, and the upstream-only FakeFabric's NodeId.
    let identity_seed = match resolve_durable_identity_seed(
        cfg.libp2p_state_dir.as_deref(),
        cfg.libp2p_identity_seed,
    ) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("daemon-libp2p: {err}");
            return ExitCode::FAILURE;
        }
    };

    // Build the node's ONE public-NAR allowlist (TASK-103/204) through the shared lib wiring.
    // Without `--libp2p-public-allowlist-path` this is a DISABLED allowlist (learns nothing,
    // `contains` always false) - the pre-TASK-103 behaviour. WITH a path it opens the
    // MAC-integrity-protected file (key from the durable identity seed) and proves each
    // `--libp2p-prove-public-narinfo` public via the trusted-key signature gate. It is BOTH the
    // provider announce gate (below) and the serving daemon's learn sink (RunConfig), one instance.
    let public_allowlist = match open_public_allowlist(
        cfg.libp2p_public_allowlist_path.as_deref(),
        &cfg.libp2p_trusted_public_keys,
        &identity_seed,
        &cfg.libp2p_prove_public_narinfo,
    ) {
        Ok(a) => a,
        Err(err) => {
            eprintln!("daemon-libp2p: {err}");
            return ExitCode::FAILURE;
        }
    };

    // A LAN consumer can trust custom signatures without opting into serving
    // those outputs. Only upstream-signed paths may enter its post-fetch supply.
    let upstream_only_sharing = !cfg.lan_trusted_public_keys.is_empty()
        && !cfg.lan_share_custom_builds
        && !cfg.lan_relay_signed;
    let public_allowlist = if upstream_only_sharing {
        Arc::new(PublicNarAllowlist::in_memory(
            TrustedNarKeys::from_lines([CACHE_NIXOS_ORG_KEY]).expect("built-in cache public key"),
        ))
    } else {
        public_allowlist
    };

    let upstream = match UpstreamHttp::new(&cfg.upstream) {
        Ok(u) => Arc::new(u.with_header_timeout(Duration::from_millis(cfg.header_timeout_ms))),
        Err(err) => {
            eprintln!("daemon-libp2p: bad --upstream: {err}");
            return ExitCode::from(2);
        }
    };
    // Consumer axes; a provider additionally needs the serve + announce axes. `run` re-asserts
    // these, and the construction already asserted them at start (belt and braces).
    // AUTHORITY INVERSION (TASK-120 fix #3 + fix A): BOTH the serve/announce axes AND the SWARM
    // PARTICIPATION derive from the AUTHORITATIVE profile, so a node's reported participation
    // matches what it does on the wire:
    //   * UPSTREAM-ONLY: NO participating swarm at all - a pure HTTP node backed by a FakeFabric
    //     (every P2P axis None). No kad (server OR client), no relay, no listen. required_axes is
    //     EMPTY. This is why `public_dht_participation=false` is honest: there is no swarm.
    //   * CONSUME-ONLY: a Libp2pFabric in kad CLIENT mode + relay-server OFF (source_config), masked
    //     with LeechFabric (serve+announce None). It fetches but provides no DHT infrastructure.
    //   * PROVIDER (lan-share/public-share): a Libp2pFabric in kad SERVER mode + relay as configured,
    //     with the serve gate + announcer installed.
    let mut required_axes = vec![
        Axis::ProviderDirectory,
        Axis::NodeLocator,
        Axis::Transfer(TransportTag::Libp2p),
    ];
    let _serve_guard: Option<ProviderGuard>;
    let fabric_dyn: Arc<dyn PeerFabric>;
    // TASK-240: the LIVE status-facts provider and this node's identity, captured per branch so the
    // status surface reports the ACTUAL running node (its swarm's bootstrap health, its NodeId).
    let status_facts: Arc<dyn StatusFacts>;
    let observ_node_id: String;
    // TASK-284: a CLONE of the swarm handle for the opt-in Mainline rendezvous bootstrap, captured
    // in each swarm-participating branch BEFORE the fabric is moved into `fabric_dyn` (the consumer
    // path wraps it in `LeechFabric`, moving it). `None` for upstream-only (no swarm; the rendezvous
    // flag is refused there in `parse_config`).
    let mut swarm_handle: Option<SwarmHandle> = None;

    if contract.profile == SharingProfile::UpstreamOnly {
        // FIX A: a pure HTTP node. No libp2p swarm is constructed, so it stores nothing, answers no
        // DHT query, and relays for nobody. required_axes is emptied (the FakeFabric exposes no P2P
        // axis and `run` asserts only what is required).
        required_axes.clear();
        _serve_guard = None;
        let node_id = NodeId::from_bytes(
            SigningKey::from_bytes(&identity_seed)
                .verifying_key()
                .to_bytes(),
        );
        // No swarm: the status surface has no bootstrap health / peer path to report (NullFacts),
        // but the node still has a stable identity to show.
        observ_node_id = node_id.to_string();
        status_facts = Arc::new(NullStatusFacts);
        fabric_dyn = Arc::new(peer_fabric::FakeFabric::upstream_only(node_id));
        println!(
            "daemon-libp2p: UPSTREAM-ONLY started - pure HTTP fallback, NO libp2p swarm (no DHT \
             participation: no kad server/client, no relay, no serving, no announce)"
        );
    } else if contract.profile.serves() {
        required_axes.push(Axis::Server);
        required_axes.push(Axis::Announcer);
        // TASK-280 #3 single-source: mint the publication plan ONCE here. The SAME decision that
        // produces PublicationPlan::Lan (no allowlist + LAN-isolation witness) drives the fabric's
        // scope + confinement, so the two cannot drift. A public-reachable no-allowlist provider
        // aborts HERE, before any fabric/listener is built.
        let plan = match provider_publication_decision(&cfg) {
            Ok(plan) => plan,
            Err(err) => {
                eprintln!("daemon-libp2p: provider setup failed: {err}");
                return ExitCode::FAILURE;
            }
        };
        // TASK-282 (f): the provider install uses `provider_source_config`, which takes `&plan` (not
        // an Option) and derives confinement from it — so this callsite CANNOT drop the plan to `None`
        // and silently lose confinement/scope (that mutation is a compile error). `plan` is borrowed
        // here, then moved into `install_provider` below.
        let source_cfg = provider_source_config(&cfg, contract.profile, identity_seed, &plan);
        let fabric =
            match install_provider(&cfg, &contract, source_cfg, plan, &public_allowlist).await {
                Ok((fabric, guard)) => {
                    // The accurate served-set report line (S seeds + P store paths + hook) is printed
                    // INSIDE `install_provider`, from the ACTUAL built legs (TASK-278) - never a
                    // one-or-the-other count derived from the CLI flags here.
                    _serve_guard = Some(guard);
                    fabric
                }
                Err(err) => {
                    eprintln!("daemon-libp2p: provider setup failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
        // TASK-240: capture the live-facts provider (bootstrap health via the swarm handle) + the
        // node identity BEFORE the fabric is moved into `fabric_dyn`.
        observ_node_id = fabric.peer_id().to_string();
        status_facts = Arc::new(SwarmStatusFacts::new(
            fabric.handle().clone(),
            cfg.libp2p_bootstrap.iter().map(|(p, _)| *p).collect(),
        ));
        // TASK-284: capture the handle for the Mainline rendezvous bootstrap (a public-share/router
        // provider announces its listen port so peers find it) BEFORE the fabric is moved.
        swarm_handle = Some(fabric.handle().clone());
        // A serving profile uses the concrete fabric (its serve gate is installed).
        fabric_dyn = fabric;
    } else {
        // Non-serving participating swarm: either CONSUME-ONLY (kad CLIENT + relay OFF) or a ROUTER
        // (kad SERVER + relay as configured, TASK-241). Both are masked with LeechFabric below so
        // the serve + announce axes are structurally None - a router carries NO content just like a
        // leech. `source_config` already set kad_server + the relay server from the profile.
        _serve_guard = None;
        // A non-serving participant (CONSUME-ONLY or ROUTER) is never LAN-confined: confinement is a
        // PROVIDER egress control, and there is NO PublicationPlan on this path — so `None` (TASK-282
        // (f): `source_config` derives `lan_share = false` from the absent plan; there is no free bool
        // to get wrong). A consumer that wants to join a lan-share pool passes `--libp2p-scope
        // lan-share.v1`.
        let source_cfg = source_config(&cfg, contract.profile, identity_seed, None);
        let fabric = match build_libp2p_nar_source(source_cfg).await {
            Ok((fabric, _source, _raw)) => {
                if contract.profile == SharingProfile::Router {
                    let relay = if cfg.libp2p_relay_server_enabled {
                        "relay server ON"
                    } else {
                        "relay server OFF (--libp2p-no-relay-server)"
                    };
                    println!(
                        "daemon-libp2p: ROUTER started (kad SERVER mode, {relay}) - a bootstrap/relay \
                         root for others; carries NO content (serves NOTHING, announces NOTHING), \
                         {} bootstrap peer(s)",
                        cfg.libp2p_bootstrap.len()
                    );
                } else {
                    println!(
                        "daemon-libp2p: CONSUMER started (kad CLIENT mode, relay OFF), discovery \
                         converging ({} bootstrap peer(s))",
                        cfg.libp2p_bootstrap.len()
                    );
                }
                if cfg.libp2p_leech {
                    // TASK-78 exposure honesty (AC#5): state EXACTLY what a leech hides vs reveals.
                    println!(
                        "daemon-libp2p: LIBP2P-LEECH consume-only: serves NOTHING + announces \
                         NOTHING (serve/announce axes masked at the capability seam). HONEST \
                         LIMIT: it STILL SENDS discovery lookups (kad get_record + peer-routing), \
                         disclosing what it looks up to the DHT nodes it queries - a leech hides \
                         what it SERVES/ANNOUNCES, not what it LOOKS UP."
                    );
                }
                fabric
            }
            Err(err) => {
                eprintln!("daemon-libp2p: consumer setup failed: {err}");
                return ExitCode::FAILURE;
            }
        };
        // TASK-240: capture the live-facts provider + node identity BEFORE the fabric is wrapped in
        // the LeechFabric mask (a router/consumer still has a real swarm with bootstrap health).
        observ_node_id = fabric.peer_id().to_string();
        status_facts = Arc::new(SwarmStatusFacts::new(
            fabric.handle().clone(),
            cfg.libp2p_bootstrap.iter().map(|(p, _)| *p).collect(),
        ));
        // TASK-284: capture the handle for the Mainline rendezvous bootstrap BEFORE the fabric is
        // moved into the LeechFabric mask. A consume-only node with only --libp2p-mainline-rendezvous
        // uses it as its SOLE DHT entry path (AC#6): it discovers peer addresses over Mainline and
        // dials them into kad. A router additionally announces its own listen port.
        swarm_handle = Some(fabric.handle().clone());
        // AUTHORITY INVERSION (fix #3): a non-serving profile is wrapped in the LeechFabric mask so
        // serve + announce are structurally None at the seam.
        fabric_dyn = Arc::new(LeechFabric::new(fabric));
    }

    // TASK-284: spawn the opt-in Mainline (BEP5) rendezvous bootstrap. Held for the process lifetime
    // (dropping the guard aborts the loop). Refused under lan-share/upstream-only in `parse_config`
    // (AC#3), so this only runs on consume-only / public-share / router — all of which have a swarm
    // handle captured above. It learns peer ADDRESSES over Mainline and feeds them to the libp2p
    // DIAL path only; content discovery stays kad-exclusive (AC#2).
    let _mainline_rendezvous_guard = if cfg.libp2p_mainline_rendezvous {
        let Some(handle) = swarm_handle.clone() else {
            // Unreachable: only upstream-only leaves the handle None, and it refuses the flag.
            eprintln!(
                "daemon-libp2p: internal: --libp2p-mainline-rendezvous set but no swarm was built"
            );
            return ExitCode::FAILURE;
        };
        // The bootstrap host:port entries were validated as SocketAddrV4 at parse time.
        let bootstrap: Vec<std::net::SocketAddrV4> = cfg
            .libp2p_mainline_bootstrap
            .iter()
            .map(|s| {
                s.parse().expect(
                    "--libp2p-mainline-bootstrap was validated as SocketAddrV4 at parse time",
                )
            })
            .collect();
        // Announce THIS node's libp2p listen port so a later joiner can dial it — only when we have a
        // reachable listen (a provider/router). A pure consumer has none and only discovers.
        let announce_libp2p_port = first_libp2p_tcp_port(&handle.listen_addrs().await);
        match spawn_mainline_rendezvous(
            handle,
            MainlineRendezvousConfig {
                loopback_only: false,
                bootstrap,
                announce_libp2p_port,
            },
        ) {
            Ok(guard) => {
                println!(
                    "daemon-libp2p: MAINLINE-RENDEZVOUS bootstrap started ({} local Mainline \
                     entry point(s), announce_port={})",
                    cfg.libp2p_mainline_bootstrap.len(),
                    announce_libp2p_port
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "none (discover-only)".to_string())
                );
                Some(guard)
            }
            Err(err) => {
                eprintln!("daemon-libp2p: mainline rendezvous bootstrap failed to start: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    let (listener, local) = match bind_http(cfg.listen).await {
        Ok(bound) => bound,
        Err(err) => {
            eprintln!(
                "daemon-libp2p: cannot bind HTTP endpoint for {}: {err}",
                cfg.listen
            );
            return ExitCode::FAILURE;
        }
    };
    println!(
        "daemon-libp2p: listening on {local} -> upstream {}",
        cfg.upstream
    );

    // TASK-240: the announce hook (its budget feeds the LIVE status figure), computed ONCE and
    // shared by the observability bundle and the RunConfig (one source of truth).
    let post_fetch = _serve_guard
        .as_ref()
        .and_then(|g| g.post_fetch_announce.clone());

    let post_fetch = post_fetch.map(|inner| {
        if upstream_only_sharing {
            Arc::new(daemon_libp2p::lan_metadata::UpstreamOnlyAfterFetch {
                inner,
                allowed: public_allowlist.clone(),
            }) as Arc<dyn daemon_core::PostFetchAnnounce>
        } else {
            inner
        }
    });

    // TASK-240: the runtime observability bundle (metrics SSOT + live facts + announce hook). The
    // metrics are ALWAYS recorded (cheap); the operator `--status`/`--metrics` surface is served
    // only when the operator opts in with `--status-listen`, on its OWN loopback socket — never on
    // the peer-facing cache listener. No `--status-listen` = no introspection surface (fail-safe).
    let observability = Arc::new(Observability {
        contract: contract.clone(),
        node_id_full: observ_node_id,
        metrics: Arc::new(RuntimeMetrics::new()),
        facts: status_facts,
        announce: post_fetch.clone(),
        // TASK-297: the LIVE derive-budget figure is now the SAME `PeerDeriveLedger` the shipped
        // `/nar` serve path charges each authenticated peer's cold regenerates against (wired in
        // `install_provider`). `Some` for a serving provider, `None` for a pure consumer/upstream
        // node (which regenerates nothing for peers). `render_status` reports its global used/CAP
        // as integers, redacted to an aggregate (no per-peer identifier leaks).
        derive_ledger: _serve_guard.as_ref().and_then(|g| g.derive_ledger.clone()),
        // TASK-299: the LIVE upload-window figure is the SAME `UploadRateLedger` the shipped `/nar`
        // serve path charges egress against. `Some` for a serving provider, `None` for a pure
        // consumer/upstream node. `render_status` reports its window used/CAP as an aggregate integer.
        upload_ledger: _serve_guard.as_ref().and_then(|g| g.upload_ledger.clone()),
    });
    let admin_listener = match cfg.status_listen {
        Some(addr) => match TcpListener::bind(addr).await {
            Ok(l) => {
                let admin_local = l
                    .local_addr()
                    .map(|a| a.to_string())
                    .unwrap_or_else(|_| addr.to_string());
                println!(
                    "daemon-libp2p: operator admin surface on {admin_local} \
                     (GET {STATUS_PATH}, {METRICS_PATH}; redacted unless --diagnostics)"
                );
                Some(l)
            }
            Err(err) => {
                eprintln!("daemon-libp2p: cannot bind --status-listen {addr}: {err}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };

    let metadata_source: Arc<dyn NarinfoSource> = if cfg.lan_trusted_public_keys.is_empty() {
        upstream.clone()
    } else {
        Arc::new(daemon_libp2p::lan_metadata::LanNarinfoSource {
            upstream: upstream.clone(),
            handle: swarm_handle.clone().expect("validated LAN swarm"),
            local: _serve_guard
                .as_ref()
                .filter(|_| cfg.lan_share_custom_builds || cfg.lan_relay_signed)
                .and_then(|guard| guard.lan_metadata.clone()),
            keys: TrustedNarKeys::from_lines(&cfg.lan_trusted_public_keys)
                .expect("validated LAN keys"),
            upstream_keys: lan_upstream_keys(&cfg.lan_upstream_public_keys),
            min_peer_bytes_per_s: cfg.lan_min_peer_bandwidth,
        })
    };
    // TASK-29: narinfo disk cache ON BY DEFAULT (a default XDG state dir is resolved
    // when no `--narinfo-cache-dir` is given; `--no-narinfo-cache` opts out). The
    // choice→source policy (soft-fail default vs fatal explicit) lives ONCE in
    // `daemon_core::build_narinfo_layer`;
    // here we only log the outcome and decide whether to abort.
    let mut choice = resolve_narinfo_cache_dir(
        cfg.narinfo_cache_dir.as_deref(),
        cfg.no_narinfo_cache,
        |k| std::env::var(k).ok(),
    );
    if !cfg.lan_trusted_public_keys.is_empty() {
        let mut keys = cfg.lan_trusted_public_keys.clone();
        keys.sort();
        let mut authorities = cfg.lan_upstream_public_keys.clone();
        authorities.sort();
        let identity = serde_json::to_vec(&(upstream.base_url(), authorities, keys))
            .expect("string vectors serialize");
        let namespace = format!(
            "lan-v2-{}",
            peer_fabric::Blake3Digest::from_raw_nar(&identity)
        );
        use daemon_core::narinfo_cache::NarinfoCacheChoice;
        choice = match choice {
            NarinfoCacheChoice::Explicit(path) => {
                NarinfoCacheChoice::Explicit(path.join(&namespace))
            }
            NarinfoCacheChoice::Default(path) => NarinfoCacheChoice::Default(path.join(&namespace)),
            other => other,
        };
    }
    let (narinfo, correlation, narinfo_cached): (
        Arc<dyn NarinfoSource>,
        Arc<dyn CorrelationStore>,
        bool,
    ) = match build_narinfo_layer(choice, metadata_source, Arc::new(SystemClock)) {
        NarinfoLayer::Cached {
            narinfo,
            correlation,
            dir,
            cache,
        } => {
            println!("daemon-libp2p: narinfo disk cache at {}", dir.display());
            // A holdings gain must not stay hidden behind a cached upstream-404: wire
            // the fabric's store-gain observer to the cache's negative invalidation.
            // Only the LAN-combined narinfo source can hide a LAN path (a pure
            // upstream source has no holdings to gain), and it exists exactly when
            // the LAN metadata keys do.
            if !cfg.lan_trusted_public_keys.is_empty() {
                let handle = swarm_handle.clone().expect("validated LAN swarm");
                handle
                    .lan_holdings()
                    .set_store_gain_observer(Arc::new(NarinfoNegativeInvalidator::new(cache)));
            }
            (narinfo, correlation, true)
        }
        NarinfoLayer::PassThrough {
            narinfo,
            correlation,
            reason,
        } => {
            match reason {
                PassThroughReason::Disabled => {
                    println!("daemon-libp2p: narinfo disk cache disabled (--no-narinfo-cache)")
                }
                PassThroughReason::NoDefault => eprintln!(
                    "daemon-libp2p: WARNING: no --narinfo-cache-dir and neither HOME nor \
                         XDG_STATE_HOME is set; running WITHOUT a persistent narinfo cache"
                ),
                PassThroughReason::DefaultOpenFailed { dir, err } => eprintln!(
                    "daemon-libp2p: WARNING: default narinfo cache dir {dir:?} is unusable \
                         ({err}); running WITHOUT a persistent narinfo cache"
                ),
            }
            (narinfo, correlation, false)
        }
        NarinfoLayer::ExplicitOpenFailed { dir, err } => {
            eprintln!("daemon-libp2p: cannot open narinfo cache dir {dir:?}: {err}");
            return ExitCode::FAILURE;
        }
    };

    // The same gate as the NAR redirect (Nix can reach the upstream directly); when it
    // holds, upstream-served narinfos also point Nix straight at the upstream's files.
    let nar_url_base = nar_redirect_allowed(cfg.profile, cfg.listen, cfg.no_nar_redirect)
        .ok()
        .map(|_| upstream.base_url());
    if let Some(base) = &nar_url_base {
        println!("daemon-libp2p: narinfo NAR URLs point Nix at {base}");
    }
    let nar_upstream: Arc<dyn NarSource> =
        if let Err(why) = nar_redirect_allowed(cfg.profile, cfg.listen, cfg.no_nar_redirect) {
            println!("daemon-libp2p: NARs sent upstream are proxied ({why})");
            upstream.clone() as Arc<dyn NarSource>
        } else {
            println!(
                "daemon-libp2p: NARs sent upstream are redirected to {}",
                upstream.base_url()
            );
            // A NAR no usable LAN peer is known to hold may be proxied once to sample the
            // upstream's bandwidth; unknown holdings count as "a peer may hold it".
            let fabric = fabric_dyn.clone();
            let usable_holders: daemon_core::nar_redirect::UsableHolders =
                Arc::new(move |nar_hash: &[u8; 32]| {
                    let holders = fabric.known_holders(nar_hash)?;
                    Some(holders.iter().filter(|h| fabric.peer_usable(h)).count())
                });
            Arc::new(
                daemon_core::nar_redirect::UpstreamNarRedirect::new(
                    upstream.base_url(),
                    upstream.clone() as Arc<dyn NarSource>,
                )
                .with_upstream_sampling(peer_fabric::transfer_stats::global(), usable_holders),
            )
        };
    // TASK-353: a raw NAR URL whose peer fails is served from the upstream's own file.
    // A peer cannot veto fallback for a verified public path. Private
    // URLs and catalog records are still blocked by UpstreamRawNar::open.
    let known_custom = None;
    // Raw requests also need the upstream file descriptor. Reuse the same
    // cached upstream narinfo as the frontend, including for Compression: none.
    // A LAN-combined cache can instead contain a peer's raw URL, which cannot
    // describe the upstream file. Keep that lookup strictly upstream-only.
    let file_narinfo: Arc<dyn NarinfoSource> = if cfg.lan_trusted_public_keys.is_empty() {
        narinfo.clone()
    } else {
        upstream.clone()
    };
    let run_cfg = RunConfig {
        listener,
        upstream: nar_upstream,
        narinfo,
        narinfo_cached,
        passthrough: upstream.clone() as Arc<dyn RawUpstream>,
        correlation,
        cache_info: CacheInfo {
            store_dir: cfg.store_dir.clone(),
            priority: cfg.priority,
            want_mass_query: cfg.want_mass_query,
        },
        upstream_label: cfg.upstream.clone(),
        nar_url_base,
        // TASK-120 AC#3 (discovery SSOT): derived from `ResourceCaps` (parity-checked against the
        // frozen artifact + advertised by preflight), not an independent `DiscoveryBudget::default()`.
        discovery_budget: ResourceCaps::default().discovery_budget(),
        envelope: SafetyEnvelope::default(),
        required_axes,
        extra_raw_serve: Vec::new(),
        // TASK-103/204: the SAME allowlist instance the provider announce gate consulted above -
        // one source of truth (a disabled allowlist without `--libp2p-public-allowlist-path`, a
        // populated file-backed one with it).
        public_allowlist,
        // TASK-77: the announce-after-fetch hook the provider install built (present only with
        // `--libp2p-announce-after-fetch`); `None` = consume-only (leech). Shared with the
        // observability bundle above so the reported budget is the enforced one.
        post_fetch_announce: post_fetch,
        // TASK-240: the observability bundle + the OPT-IN admin listener.
        observability: Some(observability),
        admin_listener,
        upstream_files: Some(daemon_core::raw_fallback::UpstreamFiles {
            narinfo: file_narinfo,
            nar: upstream.clone() as Arc<dyn NarSource>,
            known_custom,
        }),
    };

    // `fabric_dyn` was built above per the AUTHORITATIVE profile: a FakeFabric (no swarm) for
    // upstream-only, a LeechFabric-masked consumer for consume-only, or the concrete serving fabric
    // for a provider profile.
    let mut success = true;
    tokio::select! {
        result = run(fabric_dyn, run_cfg) => {
            if let Err(err) = result {
                eprintln!("daemon-libp2p: serve error: {err}");
                success = false;
            }
        }
        signal = wait_for_shutdown() => {
            match signal {
                Ok(name) => println!("daemon-libp2p: received {name}; shutting down"),
                Err(err) => {
                    eprintln!("daemon-libp2p: shutdown signal error: {err}");
                    success = false;
                }
            }
        }
    }
    // `fabric` (its swarm worker) and `_serve_guard` drop here, stopping the node.
    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Resolve when a SIGINT or SIGTERM arrives, so the serve loop is cancelled and the fabric /
/// serve gate are dropped (their teardown).
async fn wait_for_shutdown() -> Result<&'static str, String> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut sigint = signal(SignalKind::interrupt()).map_err(|e| e.to_string())?;
    let mut sigterm = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
    tokio::select! {
        _ = sigint.recv() => Ok("SIGINT"),
        _ = sigterm.recv() => Ok("SIGTERM"),
    }
}

#[cfg(test)]
mod admin_query_tests {
    use super::{METRICS_PATH, STATUS_PATH, admin_get};
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::{sleep, timeout};

    async fn exchange(path: &str, reply: impl AsyncFnOnce(TcpStream)) -> Result<String, String> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let serve = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(line, format!("GET {path} HTTP/1.0\r\n"));
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            let mut socket = reader.into_inner();
            socket.write_all(b"HTTP/1.0 200 OK\r\n\r\n").await.unwrap();
            reply(socket).await;
            std::future::pending::<()>().await;
        };
        // Drop the fixture together with the query, even on the failing path.
        tokio::select! {
            response = admin_get(&addr, path) => response,
            () = serve => unreachable!(),
        }
    }

    #[tokio::test]
    async fn security_sec59_status_and_metrics_accept_complete_responses() {
        for path in [STATUS_PATH, METRICS_PATH] {
            let answer = exchange(path, async |mut socket| {
                socket.write_all(b"ready 1\n").await.unwrap();
                socket.shutdown().await.unwrap();
            });
            assert_eq!(
                timeout(Duration::from_secs(8), answer)
                    .await
                    .unwrap()
                    .unwrap(),
                "ready 1\n"
            );
        }
    }

    #[tokio::test]
    async fn security_sec59_oversized_response_is_rejected_before_eof() {
        let answer = exchange(METRICS_PATH, async |mut socket| {
            let _ = socket.write_all(&vec![b'x'; 1024 * 1024 + 1]).await;
            std::future::pending::<()>().await;
        });
        let error = timeout(Duration::from_secs(8), answer)
            .await
            .expect("oversized admin reply waited for EOF")
            .unwrap_err();
        assert!(error.contains("too large"), "{error}");
    }

    #[tokio::test]
    async fn security_sec59_dripping_response_cannot_extend_query_deadline() {
        let answer = exchange(STATUS_PATH, async |mut socket| {
            while socket.write_all(b".").await.is_ok() {
                sleep(Duration::from_millis(100)).await;
            }
        });
        let error = timeout(Duration::from_secs(8), answer)
            .await
            .expect("ongoing input extended the query deadline")
            .unwrap_err();
        assert!(error.contains("timed out"), "{error}");
    }
}

#[cfg(test)]
mod bootstrap_guard_tests {
    //! TASK-102 LAN-isolation guard bite (fix cycle #2): the shipped provider modes must REFUSE
    //! announcing whenever the node can reach ANY public substrate without a configured allowlist -
    //! a non-empty `--libp2p-bootstrap`, a non-empty `--libp2p-provider-addr` (the residual), or a
    //! non-loopback/non-link-local `--libp2p-listen` - and still permit a no-public-reach-signal
    //! (loopback-listen, no bootstrap, no provider-addr) LAN announce. This drives the binary's
    //! Config->reachability wrapper, so a call site that FORGOT to pass provider-addr/listen (the
    //! original hole) is caught here, not only in the lib-level policy test.
    use super::{
        Config, PublicationPlan, SharingProfile, lan_share_or_refuse,
        provider_publication_decision, provider_source_config, source_config,
    };
    use fabric_libp2p::{Libp2pFabric, Multiaddr, NodeConfig, PeerId};

    /// TASK-282 (f): mint the typed `PublicationPlan::Lan` a no-allowlist private-listen provider cfg
    /// yields, so these tests hand `source_config` `Some(&plan)` EXACTLY as production does — there is
    /// no free `lan_share` bool a test could set inconsistently with the plan either.
    fn lan_plan(cfg: &Config) -> PublicationPlan {
        let plan = provider_publication_decision(cfg).expect(
            "a no-allowlist provably-private-listen provider cfg is a Lan publication plan",
        );
        assert!(
            matches!(plan, PublicationPlan::Lan(_)),
            "the guard admitted this cfg as a LAN plan"
        );
        plan
    }
    use std::time::Duration;

    fn peer() -> PeerId {
        "12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN"
            .parse()
            .unwrap()
    }

    #[test]
    fn source_config_wires_lan_confinement_and_scope_by_profile() {
        // TASK-280 #3 single-source: `source_config` faithfully applies the caller's ONE `lan_share`
        // decision (derived at the production callsite from `matches!(plan, PublicationPlan::Lan(_))`)
        // to BOTH the frozen lan-share.v1 scope AND `lan_confinement`; `lan_share == false` stays on
        // public v1 and unconfined. Threading the SAME bool into both fields is what stops the scope
        // and the confinement drifting from the publication decision. MUTATION: drop
        // `lan_confinement: lan_share` or the `effective_network_scope` call and the corresponding
        // assertion flips. (The plan -> lan_share derivation itself is covered by the
        // `provider_publication_decision` tests.)
        let base = provider_cfg(
            Vec::new(),
            Vec::new(),
            Some(addr("/ip4/192.168.1.7/tcp/4001")),
        );

        let lan_pub = lan_plan(&base);
        let lan = source_config(&base, SharingProfile::LanShare, [9u8; 32], Some(&lan_pub));
        assert_eq!(
            lan.network_scope,
            daemon_libp2p::LAN_SHARE_NETWORK_SCOPE,
            "a lan-share node scopes to the frozen lan-share.v1"
        );
        assert!(lan.lan_confinement, "a lan-share node is LAN-confined");

        // No publication plan (the consumer/upstream path) -> unconfined public v1, for any profile.
        for other in [SharingProfile::PublicShare, SharingProfile::ConsumeOnly] {
            let sc = source_config(&base, other, [9u8; 32], None);
            assert_eq!(sc.network_scope, "v1", "{other:?} stays on public v1");
            assert!(!sc.lan_confinement, "{other:?} is NOT LAN-confined");
        }

        // An explicit --libp2p-scope overrides even for lan-share (advanced shared-scope escape).
        let mut explicit = provider_cfg(
            Vec::new(),
            Vec::new(),
            Some(addr("/ip4/192.168.1.7/tcp/4001")),
        );
        explicit.libp2p_scope = Some("deliberately-shared".to_string());
        let explicit_pub = lan_plan(&explicit);
        let overridden = source_config(
            &explicit,
            SharingProfile::LanShare,
            [9u8; 32],
            Some(&explicit_pub),
        );
        assert_eq!(overridden.network_scope, "deliberately-shared");
        assert!(
            overridden.lan_confinement,
            "confinement still applies to a lan-share node on an explicit shared scope"
        );
    }

    #[test]
    fn source_config_lan_confinement_is_typed_from_the_publication_plan() {
        // codex TASK-282 (f): LAN confinement is DERIVED inside `source_config` from the typed
        // `Option<&PublicationPlan>`, not a free `lan_share: bool` a caller could set inconsistently
        // with the plan. The drift edge is now UNREPRESENTABLE at the call sites (there is no bool to
        // pass wrong). This pins the derivation: ONLY a `Lan` plan confines; an `Allowlist`
        // (public-share) plan and the no-plan (consumer/router) path do NOT. MUTATION: change the
        // `matches!(publication, Some(PublicationPlan::Lan(_)))` in `source_config` to
        // `publication.is_some()` and the Allowlist assertion reddens; to `true` and the None
        // assertion reddens.
        let base = provider_cfg(
            Vec::new(),
            Vec::new(),
            Some(addr("/ip4/192.168.1.7/tcp/4001")),
        );
        let lan = lan_plan(&base);

        assert!(
            source_config(&base, SharingProfile::LanShare, [1u8; 32], Some(&lan)).lan_confinement,
            "a Lan publication plan CONFINES"
        );
        assert!(
            !source_config(
                &base,
                SharingProfile::PublicShare,
                [1u8; 32],
                Some(&PublicationPlan::Allowlist),
            )
            .lan_confinement,
            "an Allowlist (public-share) plan is NOT LAN-confined"
        );
        assert!(
            !source_config(&base, SharingProfile::ConsumeOnly, [1u8; 32], None).lan_confinement,
            "no publication plan (consumer/router) is NOT LAN-confined"
        );
    }

    #[test]
    fn source_config_scope_confine_pair_is_consistent_across_every_role() {
        // AC#2 (scope-as-audience across EVERY role): enumerate every SharingProfile that REACHES
        // `source_config` in production, with its production publication plan, and assert the (scope,
        // confinement) pair. The load-bearing invariant: with no explicit `--libp2p-scope`, a node is
        // confined IFF its plan is `PublicationPlan::Lan`, and confined IFF it is on the lan-share.v1
        // scope. This closes the ROUTER gap — Router (None plan, kad-server but no content publication)
        // was not enumerated by the earlier per-profile tests.
        //
        // `upstream-only` is EXCLUDED by construction: production NEVER calls `source_config` for it
        // (it builds no participating swarm — see the `source_config` doc), and there is no publication
        // plan to hand it. Enumerating it here would test a non-production input.
        let base = provider_cfg(
            Vec::new(),
            Vec::new(),
            Some(addr("/ip4/192.168.1.7/tcp/4001")),
        );
        let lan = lan_plan(&base);

        // (profile, plan, expect_confine, expect_scope)
        let cases: [(SharingProfile, Option<&PublicationPlan>, bool, &str); 4] = [
            (
                SharingProfile::LanShare,
                Some(&lan),
                true,
                daemon_libp2p::LAN_SHARE_NETWORK_SCOPE,
            ),
            (
                SharingProfile::PublicShare,
                Some(&PublicationPlan::Allowlist),
                false,
                "v1",
            ),
            (SharingProfile::ConsumeOnly, None, false, "v1"),
            (SharingProfile::Router, None, false, "v1"),
        ];
        for (profile, plan, expect_confine, expect_scope) in cases {
            let sc = source_config(&base, profile, [3u8; 32], plan);
            assert_eq!(
                sc.lan_confinement, expect_confine,
                "{profile:?}: confinement must be {expect_confine}"
            );
            assert_eq!(
                sc.network_scope, expect_scope,
                "{profile:?}: scope must be {expect_scope}"
            );
            // No role may produce an inconsistent pair: with no explicit override, confined IFF the
            // effective scope is the frozen lan-share.v1 pool. MUTATION: make `lan_confinement` and the
            // scope derive from DIFFERENT `lan_share` inputs (drift) and some role breaks the biconditional.
            assert_eq!(
                sc.lan_confinement,
                sc.network_scope == daemon_libp2p::LAN_SHARE_NETWORK_SCOPE,
                "{profile:?}: (scope, confine) must be a consistent pair — confined IFF on lan-share.v1"
            );
        }
    }

    #[test]
    fn provider_source_config_confines_a_lan_plan() {
        // codex re-gate TASK-282 (f): the PRODUCTION provider-install callsite (main.rs, the
        // `provider_source_config(&cfg, .., &plan)` call) must derive confinement from the typed plan.
        // This drives the EXACT function that callsite delegates to (the callsite has no other
        // logic, and takes `&plan` not an Option so `Some(&plan)->None` there is a compile error).
        // MUTATION: change the `Some(plan)` inside `provider_source_config` to `None` (the only place
        // the provider path could drop the plan) -> confinement + lan-share scope are lost -> reddens.
        let base = provider_cfg(
            Vec::new(),
            Vec::new(),
            Some(addr("/ip4/192.168.1.7/tcp/4001")),
        );
        let lan = lan_plan(&base);
        let sc = provider_source_config(&base, SharingProfile::LanShare, [1u8; 32], &lan);
        assert!(
            sc.lan_confinement,
            "the provider-install source config for a Lan plan is LAN-confined"
        );
        assert_eq!(
            sc.network_scope,
            daemon_libp2p::LAN_SHARE_NETWORK_SCOPE,
            "and scoped to the frozen lan-share.v1 (both derived from the same plan)"
        );
    }

    #[test]
    fn scope_is_audience_lan_leech_joins_the_pool_by_explicit_scope() {
        // TASK-280 #3 (SCOPE = AUDIENCE, de-vacuumed): scope names the POOL a node joins, independent
        // of its role. A REAL LanShare PROVIDER and a REAL ConsumeOnly LEECH that passes
        // `--libp2p-scope lan-share.v1` BOTH land on lan-share.v1 (so the leech finds the provider);
        // a BARE ConsumeOnly (no override) lands on the PUBLIC v1 — it would NOT find the lan-share
        // pool, which is exactly why the leech must opt in. This asserts REAL source_config outputs
        // across DIFFERENT profiles, not `effective_network_scope(None, true)` twice (the prior
        // vacuous parity check). MUTATION: make the explicit --libp2p-scope NOT win in
        // effective_network_scope and the leech-joins assertion flips RED.
        let provider_cfg_lan = provider_cfg(
            Vec::new(),
            Vec::new(),
            Some(addr("/ip4/192.168.1.7/tcp/4001")),
        );
        let provider_pub = lan_plan(&provider_cfg_lan);
        let provider = source_config(
            &provider_cfg_lan,
            SharingProfile::LanShare,
            [1u8; 32],
            Some(&provider_pub),
        );
        assert_eq!(
            provider.network_scope,
            daemon_libp2p::LAN_SHARE_NETWORK_SCOPE
        );

        // A bare consume-only leech: no publication plan -> public v1 (does NOT join the lan-share pool).
        let bare_leech = source_config(
            &provider_cfg(Vec::new(), Vec::new(), None),
            SharingProfile::ConsumeOnly,
            [2u8; 32],
            None,
        );
        assert_eq!(
            bare_leech.network_scope, "v1",
            "a bare consume-only leech defaults to the PUBLIC v1 pool"
        );

        // A consume-only leech that OPTS IN with --libp2p-scope lan-share.v1: joins the SAME pool as
        // the provider (scope = audience, role-independent).
        let mut opt_in = provider_cfg(Vec::new(), Vec::new(), None);
        opt_in.libp2p_scope = Some(daemon_libp2p::LAN_SHARE_NETWORK_SCOPE.to_string());
        let joined_leech = source_config(&opt_in, SharingProfile::ConsumeOnly, [3u8; 32], None);
        assert_eq!(
            joined_leech.network_scope, provider.network_scope,
            "a consume-only leech that passes --libp2p-scope lan-share.v1 joins the provider's pool"
        );
        assert!(
            !joined_leech.lan_confinement,
            "a consume-only leech is NOT LAN-confined (it dials the pool it was told to join); \
             confinement is a PROVIDER egress control, not a consumer one"
        );
    }

    fn addr(s: &str) -> Multiaddr {
        s.parse().unwrap()
    }

    /// A minimal PROVIDER config with the reachability fields set from the args and safe defaults
    /// elsewhere. The wrapper only reads `libp2p_bootstrap` / `libp2p_provider_addrs` /
    /// `libp2p_listen`, so the other fields are immaterial to the guard.
    fn provider_cfg(
        bootstrap: Vec<(PeerId, Multiaddr)>,
        provider_addrs: Vec<(PeerId, Multiaddr)>,
        listen: Option<Multiaddr>,
    ) -> Config {
        Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            upstream: "https://cache.nixos.org".to_string(),
            header_timeout_ms: 30_000,
            narinfo_cache_dir: None,
            no_narinfo_cache: false,
            no_nar_redirect: false,
            lan_share_custom_builds: false,
            lan_relay_signed: false,
            lan_holdings_encoding: fabric_libp2p::holdings::HoldingsEncoding::Exact,
            lan_min_peer_bandwidth: 0,
            lan_signing_key_file: None,
            lan_trusted_public_keys: Vec::new(),
            lan_upstream_public_keys: Vec::new(),
            store_dir: "/nix/store".to_string(),
            priority: 0,
            want_mass_query: true,
            libp2p_bootstrap: bootstrap,
            libp2p_provider_addrs: provider_addrs,
            libp2p_listen: listen.into_iter().collect(),
            libp2p_external_addresses: Vec::new(),
            libp2p_scope: None,
            libp2p_mdns: None,
            mdns_active: false,
            libp2p_mainline_rendezvous: false,
            libp2p_mainline_bootstrap: Vec::new(),
            libp2p_identity_seed: None,
            libp2p_provider: true,
            libp2p_seed_nar: Vec::new(),
            libp2p_provide_store: Vec::new(),
            libp2p_print_peer_address: false,
            libp2p_state_dir: None,
            libp2p_trusted_public_keys: Vec::new(),
            libp2p_public_allowlist_path: None,
            libp2p_prove_public_narinfo: Vec::new(),
            libp2p_relay_server_enabled: true,
            libp2p_announce_after_fetch: false,
            libp2p_announce_budget: crate::default_libp2p_announce_budget(),
            libp2p_record_ttl_secs: crate::DEFAULT_LIBP2P_RECORD_TTL_SECS,
            libp2p_leech: false,
            libp2p_router: false,
            preflight: false,
            diagnostics: false,
            explicit_profile: None,
            status_listen: None,
            help: false,
            // This helper constructs a PROVIDER config directly for the lan_share_or_refuse guard
            // tests; those tests never consult `profile`, so lan-share is a faithful placeholder.
            profile: SharingProfile::LanShare,
        }
    }

    #[test]
    fn isolated_loopback_provider_is_permitted_as_a_lan_announce() {
        let cfg = provider_cfg(Vec::new(), Vec::new(), Some(addr("/ip4/127.0.0.1/tcp/0")));
        assert!(
            lan_share_or_refuse(&cfg).is_ok(),
            "a no-public-reach-signal (loopback-listen, no bootstrap/provider-addr) announce is permitted"
        );
    }

    #[test]
    fn a_private_bootstrapped_announce_is_permitted() {
        let cfg = provider_cfg(
            vec![(peer(), addr("/ip4/10.42.0.10/tcp/4001"))],
            Vec::new(),
            Some(addr("/ip4/10.42.0.11/tcp/4001")),
        );
        assert!(lan_share_or_refuse(&cfg).is_ok());
    }

    #[test]
    fn a_public_bootstrapped_announce_without_an_allowlist_is_refused() {
        let cfg = provider_cfg(
            vec![(peer(), addr("/ip4/203.0.113.7/tcp/4001"))],
            Vec::new(),
            Some(addr("/ip4/127.0.0.1/tcp/0")),
        );
        let err = lan_share_or_refuse(&cfg)
            .expect_err("a bootstrapped announce without an allowlist must be refused");
        assert!(
            err.contains("TASK-103"),
            "the refusal must name TASK-103 (the wiring that makes this safe): {err}"
        );
    }

    #[test]
    fn a_provider_addr_with_empty_bootstrap_is_refused() {
        // THE residual bite (fix cycle #2): before the fix the guard checked ONLY the bootstrap
        // vector, so this provider (empty bootstrap, a provider-addr seeded into kad) MINTED a
        // LanShare and announced UNGATED to the public DHT. It must now REFUSE.
        let cfg = provider_cfg(
            Vec::new(),
            vec![(peer(), addr("/ip4/127.0.0.1/tcp/4001"))],
            Some(addr("/ip4/127.0.0.1/tcp/0")),
        );
        let err = lan_share_or_refuse(&cfg)
            .expect_err("a provider-addr with empty bootstrap must be refused");
        assert!(
            err.contains("--libp2p-provider-addr") && err.contains("TASK-103"),
            "the refusal must name the provider-addr signal and TASK-103: {err}"
        );
    }

    #[test]
    fn a_public_listen_provider_is_refused() {
        let cfg = provider_cfg(Vec::new(), Vec::new(), Some(addr("/ip4/0.0.0.0/tcp/4001")));
        let err = lan_share_or_refuse(&cfg).expect_err("a wildcard/public listen must be refused");
        assert!(err.contains("TASK-103"), "must name TASK-103: {err}");
    }

    #[test]
    fn publication_decision_aborts_before_any_fabric_for_a_public_no_allowlist_provider() {
        // FIX #2: the SINGLE publication decision is what install_provider calls BEFORE building the
        // fabric. For a no-allowlist provider it must Err on a wildcard, a global, OR a circuit
        // listen — so `?` aborts before `build_libp2p_provider_source` registers a listener. No fabric
        // is constructed in this test: it drives the pure decision directly.
        use super::provider_publication_decision;
        for bad in [
            "/ip4/0.0.0.0/tcp/4001",
            "/ip4/8.8.8.8/tcp/4001",
            "/ip4/10.0.0.1/tcp/4001/p2p/12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN/p2p-circuit",
        ] {
            let cfg = provider_cfg(Vec::new(), Vec::new(), Some(addr(bad)));
            assert!(
                provider_publication_decision(&cfg).is_err(),
                "a no-allowlist provider with listen {bad} must abort at the decision (before fabric)"
            );
        }
        // A provably-private listen yields a LAN plan (the decision does NOT abort).
        let ok = provider_cfg(
            Vec::new(),
            Vec::new(),
            Some(addr("/ip4/192.168.1.7/tcp/4001")),
        );
        assert!(
            matches!(
                provider_publication_decision(&ok),
                Ok(super::PublicationPlan::Lan(_))
            ),
            "a provably-private no-allowlist provider yields a LAN publication plan"
        );
    }

    #[test]
    fn bare_lan_share_without_listen_fails_loud() {
        // FIX #B: the auto-resolve is GONE — a bare cross-host lan-share with NO --libp2p-listen must
        // fail loud (never silently guess a bind). A lan-share WITH supply (announce-after-fetch) but
        // empty listen reaches the listen precondition, which refuses with a lan-share-specific
        // remedy. MUTATION: re-adding any silent listen default (or weakening this precondition) makes
        // this Err assertion RED.
        use super::check_runtime_preconditions;
        let mut cfg = provider_cfg(Vec::new(), Vec::new(), None);
        cfg.libp2p_announce_after_fetch = true; // give it something to serve -> reach the listen check
        let err = check_runtime_preconditions(&cfg)
            .expect_err("a bare lan-share with empty --libp2p-listen must fail loud");
        assert!(
            err.contains("--libp2p-listen") && err.contains("lan-share"),
            "the refusal must name --libp2p-listen and be lan-share-specific: {err}"
        );
    }

    /// Listener startup is event-correlated and bounded: a direct ephemeral TCP listener must emit
    /// its concrete `NewListenAddr` promptly rather than leaving startup in an unbounded poll loop.
    #[tokio::test]
    async fn direct_listener_readiness_wait_is_bounded() {
        let fabric = Libp2pFabric::start(
            NodeConfig::new([202u8; 32]).with_network_scope("task219-listener-ready"),
        )
        .expect("fabric starts");
        tokio::time::timeout(
            Duration::from_secs(2),
            fabric.handle().listen(addr("/ip4/127.0.0.1/tcp/0")),
        )
        .await
        .expect("direct listener readiness must not wait indefinitely")
        .expect("direct listener emits NewListenAddr");
        assert!(
            !fabric.handle().listen_addrs().await.is_empty(),
            "successful readiness corresponds to a concrete live listener"
        );
    }
}

#[cfg(test)]
mod public_allowlist_parity_tests {
    //! TASK-204: the public-NAR allowlist door config surface + fail-closed companion
    //! validation. These drive the binary's OWN
    //! `parse_config` (not a lib helper), so a missing flag or a dropped validation is caught here.
    use super::parse_config;

    const APP_NAR_HASH: &str = "sha256:0pgsb9mjmfj57w1ddmqn9z9667nwbqbnn699j1s1s99jhy6cppsm";
    const FIXTURE_PUBKEY: &str = "nix-p2p-test-1:empdFBu9wVZG12rPKToHMOTsU1qzWzeCcLdq/KQH0JQ=";

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_string()).collect()
    }

    /// A valid PUBLIC-announce seed provider: `--libp2p-provider` + a seed + a listener + the
    /// allowlist path + a trusted key. Parses cleanly and carries all three door fields.
    #[test]
    fn a_public_provider_parses_with_the_door_flags() {
        let cfg = parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-public-allowlist-path",
            "/tmp/nix-p2p-allowlist",
            "--libp2p-trusted-public-key",
            FIXTURE_PUBKEY,
            "--libp2p-prove-public-narinfo",
            "l30jg5xg904s62jvw5znmr682xpr993c=/tmp/app.narinfo",
        ]))
        .expect("a public seed provider with the allowlist door flags parses");
        assert_eq!(
            cfg.libp2p_public_allowlist_path.as_deref(),
            Some(std::path::Path::new("/tmp/nix-p2p-allowlist"))
        );
        assert_eq!(
            cfg.libp2p_trusted_public_keys,
            vec![FIXTURE_PUBKEY.to_string()]
        );
        assert_eq!(cfg.libp2p_prove_public_narinfo.len(), 1);
    }

    /// TASK-285: `--libp2p-record-ttl-secs` defaults to 1h, accepts an in-bounds value, and is
    /// REJECTED fail-fast below 2s (a `ttl/2` refresh cannot keep it lapse-free) or above the
    /// announcer's 24h cap (the announcer would reject it at publish). Bites a dropped bound check.
    #[test]
    fn record_ttl_secs_defaults_and_is_bounded() {
        let default_cfg = parse_config(args(&["--libp2p-leech"]))
            .expect("a bare leech config parses with the default TTL");
        assert_eq!(
            default_cfg.libp2p_record_ttl_secs,
            super::DEFAULT_LIBP2P_RECORD_TTL_SECS,
            "the record TTL defaults to 1h when the flag is absent"
        );

        let short = parse_config(args(&["--libp2p-record-ttl-secs", "10", "--libp2p-leech"]))
            .expect("an in-bounds short TTL parses (the e2e test hook)");
        assert_eq!(short.libp2p_record_ttl_secs, 10);

        for bad in ["0", "1", &format!("{}", super::MAX_RECORD_TTL_SECS + 1)] {
            let Err(err) = parse_config(args(&["--libp2p-record-ttl-secs", bad])) else {
                panic!("a TTL of {bad} outside the accepted bound must be refused");
            };
            assert!(
                err.contains("--libp2p-record-ttl-secs"),
                "the refusal must name the flag: {err}"
            );
        }
    }

    /// The allowlist path gates a PROVIDER's public announce, so it is inert (and rejected) without
    /// `--libp2p-provider`.
    #[test]
    fn allowlist_path_without_provider_is_refused() {
        let Err(err) = parse_config(args(&[
            "--libp2p-bootstrap",
            "12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN@/ip4/127.0.0.1/tcp/4001",
            "--libp2p-public-allowlist-path",
            "/tmp/nix-p2p-allowlist",
        ])) else {
            panic!("an allowlist path without a provider must be refused");
        };
        assert!(
            err.contains("--libp2p-public-allowlist-path") && err.contains("--libp2p-provider"),
            "the refusal must name the path flag and require --libp2p-provider: {err}"
        );
    }

    /// The trusted-key / prove-narinfo companions POPULATE the on-disk allowlist, so they are inert
    /// (and rejected) without the path.
    #[test]
    fn companions_without_the_allowlist_path_are_refused() {
        let Err(err) = parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-trusted-public-key",
            FIXTURE_PUBKEY,
        ])) else {
            panic!("a trusted key without the allowlist path must be refused");
        };
        assert!(
            err.contains("--libp2p-public-allowlist-path"),
            "the refusal must require the allowlist path: {err}"
        );
    }

    /// A public allowlist with no trusted key can prove NOTHING public (every announce would
    /// refuse), so it is rejected up front - fail-closed.
    #[test]
    fn allowlist_path_without_a_trusted_key_is_refused() {
        let Err(err) = parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-public-allowlist-path",
            "/tmp/nix-p2p-allowlist",
        ])) else {
            panic!("an allowlist path with no trusted key must be refused");
        };
        assert!(
            err.contains("--libp2p-trusted-public-key"),
            "the refusal must require at least one trusted key: {err}"
        );
    }
}

#[cfg(test)]
mod operator_contract_tests {
    //! TASK-120 authority inversion: the RUNTIME derives its participation from `cfg.profile`, and
    //! `cfg.profile` is derived from the flags (cross-checked against `--profile`) in `parse_config`.
    //! These drive the binary's OWN `parse_config` + `build_contract` + `check_runtime_preconditions`,
    //! so a wiring gap (a flag that fails to move the MODE, a `--profile` that disagrees silently, a
    //! serve budget that drifts from the caps, or a fresh node that cannot start) is caught here.
    use super::{
        PublicationPlan, build_contract, check_runtime_preconditions,
        default_libp2p_announce_budget, parse_config, provider_publication_decision,
        provider_serve_budget, source_config,
    };
    use daemon_core::{ResourceCaps, SharingProfile};

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_string()).collect()
    }

    const APP_NAR_HASH: &str = "sha256:0pgsb9mjmfj57w1ddmqn9z9667nwbqbnn699j1s1s99jhy6cppsm";
    const FIXTURE_PUBKEY: &str = "nix-p2p-test-1:empdFBu9wVZG12rPKToHMOTsU1qzWzeCcLdq/KQH0JQ=";
    const BOOT: &str =
        "12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN@/ip4/127.0.0.1/tcp/4001";

    /// TASK-240 (SSOT): the contract's announce-budget CAP follows the operator's
    /// `--libp2p-announce-budget` flag, so the LIVE status/preflight denominator
    /// (`announce_budget=used/CAP`) equals the cap the announce gate actually enforces — not a stale
    /// `ResourceCaps::default()` alongside an overridden gate. MUTATION: pinning `build_contract`'s
    /// caps back to `ResourceCaps::default()` reddens the `== 10` (it would report 256).
    #[test]
    fn announce_budget_cap_follows_the_flag_for_the_surface() {
        let cfg = parse_config(args(&["--libp2p-announce-budget", "10"])).expect("parses");
        let contract = build_contract(&cfg).expect("valid contract");
        assert_eq!(
            contract.caps.announce_distinct_paths_budget, 10,
            "the contract cap must be the effective flag value, not the default"
        );
        // The preflight surface renders that cap (the status denominator derives from the same).
        assert!(
            contract
                .preflight()
                .contains("announce_distinct_paths_budget=10"),
            "the surface must report the effective announce cap:\n{}",
            contract.preflight()
        );
        // A fresh node (no flag) still reports the authoritative default.
        let fresh = build_contract(&parse_config(args(&[])).unwrap()).unwrap();
        assert_eq!(
            fresh.caps.announce_distinct_paths_budget,
            ResourceCaps::default().announce_distinct_paths_budget
        );
    }

    /// AC#9 parity: the shipped serve/announce bounds are the authoritative `ResourceCaps`, not a
    /// second hardcoded set. If a local constant were reintroduced and drifted, this bites.
    #[test]
    fn shipped_budgets_equal_the_authoritative_caps() {
        let caps = ResourceCaps::default();
        assert_eq!(provider_serve_budget(), caps.serve_budget());
        assert_eq!(
            default_libp2p_announce_budget(),
            caps.announce_distinct_paths_budget
        );
    }

    /// fix #1 (fail-safe default): a fresh `daemon-libp2p` with NO flags is UPSTREAM-ONLY and STARTS
    /// (no bootstrap demanded). It serves + announces nothing. This is the mutation-target of the
    /// authority inversion: the runtime keys the serve gate off `profile.serves()`, which is false.
    #[test]
    fn fresh_no_flag_node_is_upstream_only_and_starts() {
        let cfg = parse_config(args(&[])).expect("a fresh no-flag node parses");
        assert_eq!(cfg.profile, SharingProfile::UpstreamOnly);
        assert!(!cfg.profile.serves(), "upstream-only must not serve");
        assert!(!cfg.profile.announces(), "upstream-only must not announce");
        // fix #1: upstream-only does NOT require a bootstrap - it must start.
        check_runtime_preconditions(&cfg)
            .expect("a fresh upstream-only node must start with no bootstrap");
        build_contract(&cfg).expect("upstream-only contract is valid");
    }

    /// fix #3 (consume-only still requires a bootstrap): the guard keys off CONSUME-ONLY, not
    /// "non-provider" - so upstream-only is exempt but consume-only is not.
    #[test]
    fn consume_only_requires_a_bootstrap_upstream_only_does_not() {
        // A leech with no bootstrap is consume-only and MUST be rejected at runtime preconditions.
        let leech = parse_config(args(&["--libp2p-leech"])).expect("leech parses");
        assert_eq!(leech.profile, SharingProfile::ConsumeOnly);
        let err = check_runtime_preconditions(&leech)
            .expect_err("consume-only with no bootstrap must be rejected");
        assert!(err.contains("consume-only requires"), "{err}");
        // The same node WITH a bootstrap starts.
        let leech_ok =
            parse_config(args(&["--libp2p-leech", "--libp2p-bootstrap", BOOT])).expect("parses");
        check_runtime_preconditions(&leech_ok).expect("consume-only with a bootstrap starts");
    }

    /// A plain consumer (a bootstrap, no give-side flag) is consume-only - serves + announces
    /// nothing. The mode never silently becomes a give-side one.
    #[test]
    fn a_plain_consumer_is_consume_only() {
        let cfg = parse_config(args(&["--libp2p-bootstrap", BOOT])).expect("consumer parses");
        assert_eq!(cfg.profile, SharingProfile::ConsumeOnly);
        assert!(!cfg.profile.serves());
        assert!(!cfg.profile.announces());
    }

    /// TASK-241: `--libp2p-router` derives the ROUTER profile - a kad SERVER + relay that carries
    /// NO content. The load-bearing bite (mirroring the leech serve-side proof): a router serves
    /// NOTHING and announces NOTHING, yet is a kad SERVER (so it is a usable bootstrap root), and
    /// `source_config` puts kad in SERVER mode with the relay server engaged - the exact wire a
    /// content-less bootstrap/relay root needs, without any give-side capability.
    #[test]
    fn router_is_kad_server_relay_serving_nothing() {
        let cfg = parse_config(args(&[
            "--libp2p-router",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-bootstrap",
            BOOT,
        ]))
        .expect("a router parses");
        assert_eq!(cfg.profile, SharingProfile::Router);
        // GIVE-SIDE BACKDOOR BITE: a router must serve + announce NOTHING.
        assert!(!cfg.profile.serves(), "a router must serve NOTHING");
        assert!(!cfg.profile.announces(), "a router must announce NOTHING");
        // ...yet it IS the DHT infrastructure (a kad server + relay), unlike a consume-only client.
        assert!(
            cfg.profile.runs_dht_server(),
            "a router must be a kad SERVER (a bootstrap/entry root)"
        );
        check_runtime_preconditions(&cfg).expect("a router with a listen starts");
        // The wire the swarm actually runs: kad SERVER + relay server ON.
        // TASK-282 (f): a router has NO publication plan (it carries no content) -> None -> unconfined.
        let src = source_config(&cfg, cfg.profile, [7u8; 32], None);
        assert!(src.kad_server, "router swarm must be a kad SERVER");
        assert!(
            src.relay_server_enabled,
            "router runs the relay server by default"
        );
        // The reported DHT role matches the wire.
        let contract = build_contract(&cfg).expect("router contract is valid");
        assert_eq!(contract.dht_role, daemon_core::DhtRole::Server);
        // TASK-241 (codex item 4): this router advertises NO external address, so it is LAN-isolated
        // and must report public_dht_participation=false - NOT the intrinsic-profile hardcode.
        assert!(
            !contract.advertises_public_reachability && !contract.public_dht_participation(),
            "a router with no --libp2p-external-address must report public_dht_participation=false"
        );

        // A PUBLIC router - same flags PLUS a self-advertised external address - runs a
        // publicly-reachable kad-server + relay, so it MUST report public_dht_participation=true
        // (the honesty gap codex caught: a public router mislabelled false). It still serves +
        // announces NOTHING.
        let public_router = parse_config(args(&[
            "--libp2p-router",
            "--libp2p-listen",
            "/ip4/0.0.0.0/tcp/0",
            "--libp2p-external-address",
            "/ip4/203.0.113.7/tcp/4001",
            "--libp2p-bootstrap",
            BOOT,
        ]))
        .expect("a public router parses");
        assert_eq!(public_router.profile, SharingProfile::Router);
        let pub_contract = build_contract(&public_router).expect("public router contract is valid");
        assert!(
            pub_contract.advertises_public_reachability && pub_contract.public_dht_participation(),
            "a router advertising a public external address must report public_dht_participation=true"
        );
        assert!(
            pub_contract
                .preflight()
                .contains("public_dht_participation: true"),
            "the preflight must print public_dht_participation: true for a public router"
        );
        // ...and it STILL serves + announces NOTHING (public reachability is not a give side).
        assert!(!public_router.profile.serves() && !public_router.profile.announces());

        // `--libp2p-no-relay-server` drops ONLY the relay server (a kad-only bootstrap like zboot):
        // still a kad SERVER, but relays for nobody, so it can never be an alternative relay path.
        let kad_only = parse_config(args(&[
            "--libp2p-router",
            "--libp2p-no-relay-server",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
        ]))
        .expect("a kad-only router parses");
        assert_eq!(kad_only.profile, SharingProfile::Router);
        let kad_only_src = source_config(&kad_only, kad_only.profile, [7u8; 32], None);
        assert!(kad_only_src.kad_server, "still a kad SERVER");
        assert!(
            !kad_only_src.relay_server_enabled,
            "--libp2p-no-relay-server drops the relay server"
        );

        // A router with NO listen fails fast (it must bind a transport to be reachable).
        let no_listen = parse_config(args(&["--libp2p-router"])).expect("parses");
        let err = check_runtime_preconditions(&no_listen)
            .expect_err("a router with no listen must be rejected");
        assert!(err.contains("router"), "{err}");

        // FAIL-CLOSED: a router combined with a give-side flag is rejected at parse time.
        let backdoor = parse_config(args(&[
            "--libp2p-router",
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
        ]))
        .err()
        .expect("router + provider must fail closed");
        assert!(backdoor.contains("router"), "{backdoor}");

        // The explicit `--profile router` agrees with the flag (the compat-shim cross-check).
        parse_config(args(&[
            "--profile",
            "router",
            "--libp2p-router",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
        ]))
        .expect("--profile router agrees with --libp2p-router");
    }

    /// AC#2: a provider WITHOUT a public allowlist is lan-share; WITH one it is public-share.
    #[test]
    fn provider_modes_map_to_lan_and_public_share() {
        let lan = parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
        ]))
        .expect("lan provider parses");
        assert_eq!(lan.profile, SharingProfile::LanShare);
        assert!(lan.profile.serves());

        let public = parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-public-allowlist-path",
            "/tmp/nix-p2p-allowlist",
            "--libp2p-trusted-public-key",
            FIXTURE_PUBKEY,
        ]))
        .expect("public provider parses");
        assert_eq!(public.profile, SharingProfile::PublicShare);
        assert!(public.profile.serves());
        assert!(public.profile.public_participation());
    }

    /// fix #4 / #2 (the compat shim): an explicit `--profile` that AGREES with the flags passes; one
    /// that DISAGREES fails closed - `--profile upstream-only --libp2p-provider ...` can never run.
    #[test]
    fn explicit_profile_must_agree_with_the_flags() {
        // Agreement: --profile lan-share + provider flags.
        parse_config(args(&[
            "--profile",
            "lan-share",
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
        ]))
        .expect("--profile lan-share agrees with provider flags");

        // Disagreement: --profile upstream-only but the flags make it a provider. FAIL CLOSED.
        let err = parse_config(args(&[
            "--profile",
            "upstream-only",
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
        ]))
        .err()
        .expect("--profile upstream-only + provider flags must fail closed");
        assert!(err.contains("disagrees"), "{err}");

        // Disagreement the other way: --profile consume-only but no bootstrap-only intent (a bare
        // node is upstream-only). FAIL CLOSED.
        let err2 = parse_config(args(&["--profile", "consume-only"]))
            .err()
            .expect("--profile consume-only on a bare (upstream-only) node must fail closed");
        assert!(err2.contains("disagrees"), "{err2}");
    }

    /// FIX A: the swarm PARTICIPATION MODE derives from the profile. A CONSUMER is a kad CLIENT +
    /// relay-server OFF (provides no DHT infrastructure); a PROVIDER is a kad SERVER + relay on.
    /// This is what makes `public_dht_participation` honest against the wire. Mutation: flip either
    /// mapping and the mismatch reddens.
    #[test]
    fn swarm_participation_mode_derives_from_the_profile() {
        let consumer = parse_config(args(&["--libp2p-bootstrap", BOOT])).expect("consumer parses");
        assert_eq!(consumer.profile, SharingProfile::ConsumeOnly);
        // TASK-282 (f): a consume-only leech has no publication plan -> None.
        let sc = source_config(&consumer, consumer.profile, [7u8; 32], None);
        assert!(
            !sc.kad_server,
            "consume-only must be a kad CLIENT, not a server"
        );
        assert!(
            !sc.relay_server_enabled,
            "consume-only must relay for nobody (relay-server OFF)"
        );

        let provider = parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
        ]))
        .expect("provider parses");
        // TASK-282 (f): a no-allowlist private-listen provider mints a typed Lan plan; pass it as
        // `Some(&plan)` exactly like production (the confinement is derived from it, not a free bool).
        let provider_plan = provider_publication_decision(&provider)
            .expect("a no-allowlist loopback-listen provider is a Lan publication plan");
        assert!(matches!(provider_plan, PublicationPlan::Lan(_)));
        let sc2 = source_config(&provider, provider.profile, [7u8; 32], Some(&provider_plan));
        assert!(
            sc2.kad_server,
            "a provider must be a kad SERVER (DHT participation)"
        );
        assert!(
            sc2.relay_server_enabled,
            "a provider relays by default (relay-server ON)"
        );
    }

    /// FIX A: an UPSTREAM-ONLY node runs NO participating swarm, so any swarm-starting flag
    /// (--libp2p-listen/bootstrap/provider-addr/external-address) is REFUSED at runtime - it can
    /// never bind a kad server/relay and then report public_dht_participation=false.
    #[test]
    fn upstream_only_refuses_swarm_flags() {
        let cfg = parse_config(args(&["--libp2p-listen", "/ip4/127.0.0.1/tcp/0"]))
            .expect("upstream-only + a stray listen parses (contract is valid)");
        assert_eq!(cfg.profile, SharingProfile::UpstreamOnly);
        let err = check_runtime_preconditions(&cfg)
            .expect_err("upstream-only must refuse --libp2p-listen (no participating swarm)");
        assert!(err.contains("NO libp2p swarm"), "{err}");
    }

    /// TASK-257 (DEEP minor a): `--libp2p-mdns` is a consumer's DHT ENTRY PATH, so a bare
    /// `--libp2p-mdns` node derives CONSUME-ONLY (report matches the LIVE path, which opens the
    /// mDNS socket) - NOT upstream-only. `--preflight --libp2p-mdns` therefore reports consume-only
    /// with active mDNS consistently. MUTATION: dropping `cfg.libp2p_mdns` from `has_bootstrap`
    /// re-derives upstream-only (the old dry-run/live inconsistency) - the profile assertion reddens.
    #[test]
    fn bare_mdns_is_consume_only_and_preflight_matches() {
        let cfg = parse_config(args(&["--libp2p-mdns"])).expect("bare --libp2p-mdns parses");
        assert_eq!(
            cfg.profile,
            SharingProfile::ConsumeOnly,
            "mDNS is a DHT entry path, so bare --libp2p-mdns is consume-only, not upstream-only"
        );
        check_runtime_preconditions(&cfg)
            .expect("consume-only with --libp2p-mdns and no bootstrap must be accepted");
        let p = build_contract(&cfg).unwrap().preflight();
        assert!(
            p.contains("consume-only"),
            "preflight must report consume-only for --libp2p-mdns: {p}"
        );
        assert!(
            p.contains("lan-mdns = ENABLED (active on this node)"),
            "preflight must show mDNS active: {p}"
        );
    }

    /// TASK-257 (DEEP minor a): the explicit contradiction `--profile upstream-only --libp2p-mdns`
    /// still fails CLOSED - upstream-only is zero-P2P and cannot carry an mDNS socket. Caught at the
    /// compat-shim cross-check (declared upstream-only != implied consume-only).
    #[test]
    fn explicit_upstream_only_plus_mdns_is_refused() {
        let Err(err) = parse_config(args(&["--profile", "upstream-only", "--libp2p-mdns"])) else {
            panic!("--profile upstream-only + --libp2p-mdns must fail closed");
        };
        assert!(
            err.contains("disagrees") && err.contains("consume-only"),
            "the refusal must name the upstream-only/consume-only disagreement: {err}"
        );
    }

    /// TASK-258 SPIKE: a bare `--libp2p-mainline-rendezvous` (with a local Mainline bootstrap) is a
    /// DHT ENTRY PATH, so it derives CONSUME-ONLY (public-network participation), not upstream-only.
    /// MUTATION: dropping `cfg.libp2p_mainline_rendezvous` from `has_bootstrap` re-derives
    /// upstream-only and this assertion reddens.
    #[test]
    fn bare_mainline_rendezvous_is_consume_only() {
        let cfg = parse_config(args(&[
            "--libp2p-mainline-rendezvous",
            "--libp2p-mainline-bootstrap",
            "127.0.0.1:16881",
        ]))
        .expect("bare --libp2p-mainline-rendezvous parses");
        assert_eq!(
            cfg.profile,
            SharingProfile::ConsumeOnly,
            "the Mainline rendezvous is a DHT entry path => consume-only, not upstream-only"
        );
        check_runtime_preconditions(&cfg)
            .expect("consume-only with the rendezvous and no --libp2p-bootstrap must be accepted");
    }

    /// TASK-258: there is NO default public router, so an enabled rendezvous with no local Mainline
    /// bootstrap fails CLOSED. MUTATION: removing the requires-bootstrap check lets it parse.
    #[test]
    fn mainline_rendezvous_requires_local_bootstrap() {
        let Err(err) = parse_config(args(&["--libp2p-mainline-rendezvous"])) else {
            panic!(
                "--libp2p-mainline-rendezvous with no --libp2p-mainline-bootstrap must fail closed"
            );
        };
        assert!(
            err.contains("requires at least one --libp2p-mainline-bootstrap"),
            "the refusal must name the missing local Mainline entry point: {err}"
        );
    }

    /// TASK-258 AC#5: the Mainline rendezvous is PUBLIC-network participation and is REFUSED
    /// fail-closed under lan-share (a give-side zero-egress profile). MUTATION: removing the
    /// LanShare arm of the refusal lets a lan-share node also do public Mainline traffic — the
    /// exact zero-egress violation the Wave-2c contract forbids — and this reddens.
    #[test]
    fn mainline_rendezvous_refused_under_lan_share() {
        let Err(err) = parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-mainline-rendezvous",
            "--libp2p-mainline-bootstrap",
            "127.0.0.1:16881",
        ])) else {
            panic!("lan-share + --libp2p-mainline-rendezvous must fail closed");
        };
        assert!(
            err.contains("refused under lan-share") && err.contains("ZERO packets"),
            "the refusal must name the lan-share zero-egress contract: {err}"
        );
    }

    /// TASK-258 AC#5: the explicit contradiction `--profile upstream-only
    /// --libp2p-mainline-rendezvous` fails CLOSED — caught at the compat-shim cross-check (declared
    /// upstream-only != implied consume-only), the same mechanism that guards mDNS.
    #[test]
    fn explicit_upstream_only_plus_mainline_rendezvous_is_refused() {
        let Err(err) = parse_config(args(&[
            "--profile",
            "upstream-only",
            "--libp2p-mainline-rendezvous",
            "--libp2p-mainline-bootstrap",
            "127.0.0.1:16881",
        ])) else {
            panic!("--profile upstream-only + the rendezvous must fail closed");
        };
        assert!(
            err.contains("disagrees") && err.contains("consume-only"),
            "the refusal must name the upstream-only/consume-only disagreement: {err}"
        );
    }

    /// TASK-257: `--libp2p-mdns` is an ENTRY PATH to the DHT, so a consume-only node with mDNS and
    /// NO `--libp2p-bootstrap` is ACCEPTED (the whole point: zero-config LAN discovery). MUTATION:
    /// dropping the `!cfg.libp2p_mdns` relaxation re-imposes the bootstrap requirement and this
    /// reddens. The contract also surfaces mDNS as active with its LAN exposure.
    #[test]
    fn consume_only_with_mdns_needs_no_bootstrap() {
        let cfg = parse_config(args(&["--libp2p-leech", "--libp2p-mdns"]))
            .expect("leech + mdns parses as consume-only");
        assert_eq!(cfg.profile, SharingProfile::ConsumeOnly);
        check_runtime_preconditions(&cfg).expect(
            "a consume-only node with --libp2p-mdns and no --libp2p-bootstrap must be accepted \
             (mDNS is its DHT entry path)",
        );
        let contract = build_contract(&cfg).expect("leech+mdns contract is valid");
        assert!(contract.lan_mdns_enabled, "mDNS must be reported active");
        assert!(
            contract.preflight().contains("EXPOSURE (lan-mdns)"),
            "the LAN mDNS exposure must be surfaced in preflight"
        );
    }

    /// TASK-257 negative control: WITHOUT mDNS (and without a bootstrap), a consume-only node is
    /// still refused - proving the relaxation above is scoped to mDNS, not a blanket drop of the
    /// entry-path requirement.
    #[test]
    fn consume_only_without_mdns_or_bootstrap_still_refused() {
        let cfg =
            parse_config(args(&["--libp2p-leech"])).expect("bare leech parses (consume-only)");
        let err = check_runtime_preconditions(&cfg)
            .expect_err("consume-only with neither bootstrap nor mdns must be refused");
        assert!(
            err.contains("entry path") && err.contains("--libp2p-mdns"),
            "{err}"
        );
    }

    /// TASK-273 (DISCOVERY-ONLY, Option B): a BARE `--profile lan-share` still DERIVES lan-share and
    /// defaults mDNS ON (zero-config DISCOVERY + provider back-fill), but SUPPLY + a listen stay the
    /// operator's EXPLICIT choice — so it FAILS LOUD on the missing supply (the honest "saw your
    /// intent, here's what's missing" path), never silently pretending to serve. Auto-defaulting
    /// supply/listen is deferred to TASK-278. MUTATION: were the reverted AC#5 forcing restored, this
    /// `expect_err` would flip to a start (the silent-serve regression) — the assertions pin both
    /// that NOTHING is forced and that it fails loud.
    #[test]
    fn bare_profile_lan_share_derives_but_fails_loud_on_missing_supply() {
        let cfg = parse_config(args(&["--profile", "lan-share"]))
            .expect("a bare --profile lan-share must still PARSE + derive lan-share");
        assert_eq!(
            cfg.profile,
            SharingProfile::LanShare,
            "an explicit --profile lan-share must derive lan-share, not upstream-only"
        );
        assert!(
            cfg.mdns_active,
            "lan-share still defaults mDNS ON (DISCOVERY is zero-config)"
        );
        assert!(
            cfg.libp2p_listen.is_empty(),
            "no listen is forced (supply/reachability reverted -> TASK-278)"
        );
        assert!(
            !cfg.libp2p_announce_after_fetch,
            "no announce-after-fetch is forced (reverted -> TASK-278)"
        );
        let err = check_runtime_preconditions(&cfg)
            .expect_err("a bare lan-share has nothing to serve -> must fail LOUD, not run dark");
        assert!(
            err.contains("--libp2p-seed-nar") || err.contains("--libp2p-provide-store"),
            "the failure must name the missing supply set: {err}"
        );
    }

    /// TASK-279 AC#3 (parse ordering; NORTH-STAR zero-config combo): the exact argv
    /// `--profile lan-share --libp2p-seed-nar S --libp2p-announce-after-fetch` with NO explicit
    /// `--libp2p-provider` MUST PARSE — the lan-share provider back-fill runs BEFORE the
    /// announce-after-fetch PROVIDER-companion check, so the operator's declared give-side intent is
    /// honoured instead of rejected. It carries the seed leg (S) AND the growing hook.
    ///
    /// MUTATION (restores the ordering bug): move the `explicit_profile == lan-share` back-fill back
    /// to after the `libp2p_announce_after_fetch && !libp2p_provider` check and this `expect` flips to
    /// an Err ("--libp2p-announce-after-fetch requires --libp2p-provider"), because the check would
    /// see `libp2p_provider` still false.
    #[test]
    fn lan_share_seed_plus_announce_after_fetch_parses_without_explicit_provider() {
        let cfg = parse_config(args(&[
            "--profile",
            "lan-share",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-announce-after-fetch",
        ]))
        .expect(
            "the NORTH-STAR combo (lan-share + seed + announce-after-fetch, no explicit provider) \
             must parse: the back-fill precedes the announce-after-fetch companion check",
        );
        assert_eq!(
            cfg.profile,
            SharingProfile::LanShare,
            "the declared lan-share must derive lan-share"
        );
        assert!(
            cfg.libp2p_provider,
            "the lan-share back-fill must set the provider axis (else the companion check rejects it)"
        );
        assert!(
            cfg.libp2p_announce_after_fetch,
            "announce-after-fetch stays on (the growing hook)"
        );
        assert_eq!(
            cfg.libp2p_seed_nar.len(),
            1,
            "the seed leg S is carried through"
        );
    }

    /// TASK-273 ORDERING TRAP: the profile-DERIVATION must consume only the RAW mDNS opt-in, never
    /// the profile-defaulted resolved value. A bare `--libp2p-mdns` still derives CONSUME-ONLY (mDNS
    /// is a consumer's DHT entry path), and a bare `--profile lan-share` (which defaults mdns_active
    /// ON) does NOT let that default feed back to spuriously re-derive the profile — it stays
    /// lan-share via the explicit declaration + provider back-fill, not via has_bootstrap.
    #[test]
    fn mdns_default_does_not_feed_back_into_derivation() {
        // Raw opt-in => consume-only (entry-path inference fires on Some(true)).
        let raw = parse_config(args(&["--libp2p-mdns"])).expect("bare --libp2p-mdns parses");
        assert_eq!(raw.profile, SharingProfile::ConsumeOnly);
        assert_eq!(raw.libp2p_mdns, Some(true), "the raw opt-in is preserved");
        // Profile-defaulted mDNS (lan-share) is NOT a raw opt-in: the raw field stays None even
        // though the resolved mdns_active is true.
        let lan = parse_config(args(&["--profile", "lan-share"])).expect("bare lan-share parses");
        assert_eq!(lan.profile, SharingProfile::LanShare);
        assert_eq!(
            lan.libp2p_mdns, None,
            "lan-share's mDNS default must NOT masquerade as a raw opt-in (would be circular)"
        );
        assert!(lan.mdns_active, "but the RESOLVED value is on");
    }

    /// TASK-273 AC#1 (guard #2/#5): a no-path LAN-SHARE provider (mDNS off, no bootstrap, no
    /// provider-addr) has NO way to be discovered and MUST fail loud. The remedy names mDNS
    /// and explicitly configured direct private bootstrap peers. It carries a supply + a
    /// listen so it reaches the discoverability guard (past the nothing-to-serve/no-listen guards).
    #[test]
    fn lan_share_no_discovery_path_fails_loud_naming_private_discovery() {
        let cfg = parse_config(args(&[
            "--profile",
            "lan-share",
            "--libp2p-no-mdns",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
        ]))
        .expect("--profile lan-share --libp2p-no-mdns + supply + listen parses");
        assert!(
            !cfg.mdns_active,
            "--libp2p-no-mdns must turn the default OFF"
        );
        let err = check_runtime_preconditions(&cfg)
            .expect_err("an undiscoverable lan-share provider must be refused");
        assert!(
            err.contains("no way to be discovered")
                && err.contains("mDNS")
                && err.contains("direct-private-IP"),
            "the lan-share remedy must name its confined discovery choices: {err}"
        );
    }

    /// TASK-273 AC#1 (guard #2): a self-advertised `--libp2p-external-address` is NOT a Kad entry
    /// path (it only propagates identify metadata AFTER a connection, never dialing or seeding Kad),
    /// so a provider whose ONLY reachability signal is an external-address must still be refused. Uses
    /// PUBLIC-SHARE because a lan-share with an external-address is rejected earlier at derive
    /// (PublicAddressWithoutAllowlist). MUTATION: adding `external_addresses` back to `discoverable`
    /// makes this node PERMITTED (the guard stops biting) — proving the exclusion is load-bearing.
    #[test]
    fn external_address_only_provider_is_refused() {
        let cfg = parse_config(args(&[
            "--profile",
            "public-share",
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/0.0.0.0/tcp/0",
            "--libp2p-external-address",
            "/ip4/203.0.113.7/tcp/4001",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-public-allowlist-path",
            "/tmp/nix-p2p-allowlist",
            "--libp2p-trusted-public-key",
            FIXTURE_PUBKEY,
        ]))
        .expect("public-share with an external-address (allowlist door) parses");
        assert_eq!(cfg.profile, SharingProfile::PublicShare);
        assert!(!cfg.mdns_active);
        let err = check_runtime_preconditions(&cfg)
            .expect_err("external-address is NOT an entry path -> provider must be refused");
        assert!(
            err.contains("no way to be discovered")
                && err.contains("--libp2p-external-address is NOT"),
            "the public-share remedy must state external-address is not an entry path: {err}"
        );
    }

    /// TASK-273 AC#1 (guard #5): the undiscoverable-provider guard is SATISFIED by a real Kad entry
    /// hint. A PUBLIC-SHARE provider with a `--libp2p-provider-addr` (a dial hint `add_address`'d into
    /// Kad) and no mDNS is discoverable, so it must PASS — proving the guard is scoped to "no real
    /// entry at all", not a blanket mDNS requirement, and that provider-addr counts while
    /// external-address does not.
    #[test]
    fn provider_addr_only_public_share_is_permitted() {
        let cfg = parse_config(args(&[
            "--profile",
            "public-share",
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/0.0.0.0/tcp/0",
            "--libp2p-provider-addr",
            "12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN@/ip4/127.0.0.1/tcp/4001",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-public-allowlist-path",
            "/tmp/nix-p2p-allowlist",
            "--libp2p-trusted-public-key",
            FIXTURE_PUBKEY,
        ]))
        .expect("public-share + provider-addr parses");
        assert_eq!(cfg.profile, SharingProfile::PublicShare);
        assert!(!cfg.mdns_active);
        check_runtime_preconditions(&cfg)
            .expect("a provider-addr dial hint IS a Kad entry path -> must pass");
    }

    /// TASK-273 (#8): `--libp2p-mdns` and `--libp2p-no-mdns` are contradictory — passing both (either
    /// order) fails closed rather than silently last-wins.
    #[test]
    fn contradictory_mdns_flags_fail_closed() {
        let Err(err) = parse_config(args(&["--libp2p-mdns", "--libp2p-no-mdns"])) else {
            panic!("--libp2p-mdns then --libp2p-no-mdns must fail closed");
        };
        assert!(err.contains("exactly one"), "{err}");
        let Err(err2) = parse_config(args(&["--libp2p-no-mdns", "--libp2p-mdns"])) else {
            panic!("--libp2p-no-mdns then --libp2p-mdns must fail closed");
        };
        assert!(err2.contains("exactly one"), "{err2}");
    }

    /// TASK-278: `--libp2p-seed-nar` + `--libp2p-announce-after-fetch` is now a VALID additive
    /// provider (seed leg + growth store leg from ONE fabric). The old interim fail-closed is gone;
    /// `install_provider` unions the two. MUTATION: reinstating the interim guard makes this parse RED.
    #[test]
    fn seed_nar_with_announce_after_fetch_is_accepted_as_additive() {
        let cfg = parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-mdns",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-announce-after-fetch",
        ]))
        .expect("--libp2p-seed-nar + --libp2p-announce-after-fetch is a valid additive provider");
        assert_eq!(
            cfg.libp2p_seed_nar.len(),
            1,
            "the seed is retained, not dropped"
        );
        assert!(
            cfg.libp2p_announce_after_fetch,
            "announce-after-fetch stays on alongside the seed"
        );
    }

    /// TASK-278 #3: the SAME NarHash as both a --libp2p-seed-nar AND a --libp2p-provide-store is
    /// rejected fail-loud (a provider serves + announces each NarHash exactly once). MUTATION: delete
    /// the dedup guard -> parses Ok and the report counts 2 while the supplier answers one digest.
    #[test]
    fn duplicate_narhash_across_seed_and_store_is_rejected() {
        let Err(err) = parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-mdns",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-provide-store",
            &format!("{APP_NAR_HASH}=/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-app"),
        ])) else {
            panic!("a NarHash appearing as both a seed and a store path must be rejected");
        };
        assert!(
            err.contains(APP_NAR_HASH) && err.contains("more than once"),
            "the refusal must name the duplicated NarHash: {err}"
        );
    }

    /// TASK-278 #4: announce-after-fetch with a ZERO growth budget is rejected (it would grow nothing
    /// while the report claims "grows on demand"). MUTATION: remove the guard -> parses and the
    /// report's "grows on demand" clause is falsified with remaining==0.
    #[test]
    fn announce_after_fetch_with_zero_growth_budget_is_rejected() {
        let Err(err) = parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-mdns",
            "--libp2p-announce-after-fetch",
            "--libp2p-announce-budget",
            "0",
        ])) else {
            panic!("announce-after-fetch with a zero growth budget must be rejected");
        };
        assert!(
            err.contains("grows nothing") && err.contains("--libp2p-announce-budget 0"),
            "the refusal must name the zero growth budget: {err}"
        );
    }

    /// TASK-278 #4 precision: a STATIC-only provider (no announce-after-fetch) with
    /// --libp2p-announce-budget 0 is NOT caught - the growth-budget guard keys off the hook, and a
    /// static seed/provision announce uses a separate rate limiter.
    #[test]
    fn static_provider_with_zero_announce_budget_is_accepted() {
        parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-mdns",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-announce-budget",
            "0",
        ]))
        .expect(
            "a static-only provider with announce-budget 0 is valid (growth guard must not fire)",
        );
    }

    /// AC#7 + fix #3: `--preflight` renders the INTENDED profile with NO network-precondition
    /// demanded (a bare `--preflight` shows the upstream-only preflight - no bootstrap needed).
    #[test]
    fn preflight_needs_no_network_precondition() {
        let cfg = parse_config(args(&["--preflight"])).expect("bare --preflight parses");
        assert!(cfg.preflight);
        assert_eq!(cfg.profile, SharingProfile::UpstreamOnly);
        let p = build_contract(&cfg).unwrap().preflight();
        assert!(p.contains("iroh-transport = PENDING"));
        assert!(p.contains("max_nar_bytes_uncompressed=268435456"));
        // TASK-120 AC#10: the frozen profile-budget artifact is surfaced + verified in preflight.
        assert!(p.contains("frozen profile-budget artifact"));
        assert!(p.contains("serves_bytes: false"));
    }

    /// Drive `build_contract` across every profile (serving, leech/consume-only, router, and
    /// upstream-only) and assert both the per-axis libp2p install flags and the rendered operator
    /// preflight summary reflect each axis. Flipping either `libp2p_serve_installed` or
    /// `libp2p_announce_installed` in `build_contract` fails both the field assertions and the
    /// rendered summary assertions.
    #[test]
    fn build_contract_wires_per_axis_libp2p_install_flags_into_summary() {
        struct AxisCase {
            label: &'static str,
            argv: Vec<String>,
            profile: SharingProfile,
            serve: bool,
            announce: bool,
            discover: bool,
        }

        let seed_nar = format!("{APP_NAR_HASH}=/tmp/app.nar");
        let cases = [
            AxisCase {
                label: "upstream-only",
                argv: args(&[]),
                profile: SharingProfile::UpstreamOnly,
                serve: false,
                announce: false,
                discover: false,
            },
            AxisCase {
                label: "consume-only plain",
                argv: args(&["--libp2p-bootstrap", BOOT]),
                profile: SharingProfile::ConsumeOnly,
                serve: false,
                announce: false,
                discover: true,
            },
            AxisCase {
                label: "consume-only leech",
                argv: args(&["--libp2p-leech", "--libp2p-bootstrap", BOOT]),
                profile: SharingProfile::ConsumeOnly,
                serve: false,
                announce: false,
                discover: true,
            },
            AxisCase {
                label: "router",
                argv: args(&[
                    "--libp2p-router",
                    "--libp2p-listen",
                    "/ip4/127.0.0.1/tcp/0",
                    "--libp2p-bootstrap",
                    BOOT,
                ]),
                profile: SharingProfile::Router,
                serve: false,
                announce: false,
                discover: true,
            },
            AxisCase {
                label: "lan-share",
                argv: args(&[
                    "--libp2p-provider",
                    "--libp2p-listen",
                    "/ip4/127.0.0.1/tcp/0",
                    "--libp2p-seed-nar",
                    &seed_nar,
                ]),
                profile: SharingProfile::LanShare,
                serve: true,
                announce: true,
                discover: true,
            },
            AxisCase {
                label: "public-share",
                argv: args(&[
                    "--libp2p-provider",
                    "--libp2p-listen",
                    "/ip4/127.0.0.1/tcp/0",
                    "--libp2p-bootstrap",
                    BOOT,
                    "--libp2p-public-allowlist-path",
                    "/tmp/allowlist",
                    "--libp2p-trusted-public-key",
                    FIXTURE_PUBKEY,
                    "--libp2p-seed-nar",
                    &seed_nar,
                ]),
                profile: SharingProfile::PublicShare,
                serve: true,
                announce: true,
                discover: true,
            },
        ];

        for case in &cases {
            let label = case.label;
            let cfg = parse_config(case.argv.clone())
                .unwrap_or_else(|e| panic!("{label} failed to parse: {e}"));
            assert_eq!(cfg.profile, case.profile, "{label}: profile mismatch");

            let contract = build_contract(&cfg)
                .unwrap_or_else(|e| panic!("{label} failed to build contract: {e}"));
            assert_eq!(
                contract.libp2p_serve_installed, case.serve,
                "{label}: libp2p_serve_installed mismatch"
            );
            assert_eq!(
                contract.libp2p_announce_installed, case.announce,
                "{label}: libp2p_announce_installed mismatch"
            );
            assert_eq!(
                contract.libp2p_participating(),
                case.discover,
                "{label}: libp2p_participating mismatch"
            );

            let preflight = contract.preflight();
            let line_of = |field: &str| -> String {
                preflight
                    .lines()
                    .find(|l| l.trim_start().starts_with(field))
                    .unwrap_or_else(|| panic!("{label}: missing {field} line:\n{preflight}"))
                    .to_string()
            };

            for field in [
                "upload_rate_bytes_compressed_wire_per_window",
                "upload_rate_window_ns",
            ] {
                let line = line_of(field);
                if case.serve {
                    assert!(
                        line.contains("[enforced on libp2p /nar serve-body egress")
                            && !line.contains("[not applicable"),
                        "{label}: {field} should render enforced on serve axis: {line}"
                    );
                } else {
                    assert!(
                        line.contains("[not applicable for this profile")
                            && !line.contains("[enforced"),
                        "{label}: {field} should render not-installed on serve axis: {line}"
                    );
                }
            }

            let serves = line_of("concurrent_serves_count");
            if case.serve {
                assert!(
                    serves.contains("[enforced at stream ACCEPT")
                        && !serves.contains("[not applicable"),
                    "{label}: concurrent_serves_count should render enforced on serve axis: {serves}"
                );
            } else {
                assert!(
                    serves.contains("[not applicable for this profile")
                        && !serves.contains("[enforced"),
                    "{label}: concurrent_serves_count should render not-installed on serve axis: {serves}"
                );
            }

            let announce = line_of("announce_count");
            if case.announce {
                assert!(
                    announce.contains("[operator-overridable announce-after-fetch budget")
                        && !announce.contains("[not applicable"),
                    "{label}: announce_count should render installed on announce axis: {announce}"
                );
            } else {
                assert!(
                    announce.contains("[not applicable for this profile")
                        && !announce.contains("[operator-overridable"),
                    "{label}: announce_count should render not-installed on announce axis: {announce}"
                );
            }

            let disc = line_of("discovery_deadline_ns");
            if case.discover {
                assert!(
                    disc.contains("[enforced") && !disc.contains("[not applicable"),
                    "{label}: discovery_deadline_ns should render enforced on discover axis: {disc}"
                );
            } else {
                assert!(
                    disc.contains("[not applicable for this profile")
                        && !disc.contains("[enforced"),
                    "{label}: discovery_deadline_ns should render not-installed on discover axis: {disc}"
                );
            }
        }
    }
}

#[cfg(test)]
mod nat_flags_tests {
    //! TASK-207: `--libp2p-listen` is REPEATABLE and `--libp2p-external-address` is NEW - the two
    //! additive knobs that let the shipped binary drive the relay circuit-v2 path (a provider binds
    //! a real transport AND a `/…/p2p-circuit` reservation; a relay advertises its public address so
    //! reservation vouchers are not empty). These drive the binary's OWN `parse_config`, so a
    //! regression in the repeatable-listen or external-address wiring is caught here.
    use super::{parse_config, source_config};
    use daemon_core::SharingProfile;

    const APP_NAR_HASH: &str = "sha256:0pgsb9mjmfj57w1ddmqn9z9667nwbqbnn699j1s1s99jhy6cppsm";
    const FIXTURE_PUBKEY: &str = "nix-p2p-test-1:empdFBu9wVZG12rPKToHMOTsU1qzWzeCcLdq/KQH0JQ=";
    const RELAY_ID: &str = "12D3KooWBr7cTGxmMhdiGNcbesEusWMR1VG26jEQQgFr6wwZkNNf";

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_string()).collect()
    }

    /// A NAT'd provider binds TWO listens: a direct transport bind AND a relay `/p2p-circuit`
    /// reservation address. Both must be retained IN ORDER and passed through shared construction.
    #[test]
    fn libp2p_listen_is_repeatable_and_ordered() {
        let circuit = format!("/ip4/10.0.0.1/tcp/4001/p2p/{RELAY_ID}/p2p-circuit");
        let cfg = parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/192.168.2.3/tcp/4001",
            "--libp2p-listen",
            &circuit,
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-public-allowlist-path",
            "/tmp/nix-p2p-allowlist",
            "--libp2p-trusted-public-key",
            FIXTURE_PUBKEY,
        ]))
        .expect("a provider with two --libp2p-listen addresses parses");
        assert_eq!(cfg.libp2p_listen.len(), 2, "both listens retained");
        assert_eq!(
            cfg.libp2p_listen[0].to_string(),
            "/ip4/192.168.2.3/tcp/4001",
            "the direct transport bind is first"
        );
        assert!(
            cfg.libp2p_listen[1].to_string().contains("p2p-circuit"),
            "the circuit reservation address is second: {}",
            cfg.libp2p_listen[1]
        );

        // TASK-282 (f): this test only asserts listen THREADING (order/count), which is independent of
        // confinement; the cfg carries a `/p2p-circuit` listen the LAN guard would refuse, so there is
        // no Lan plan to mint here — `None` (unconfined) is the honest input.
        let shared = source_config(&cfg, SharingProfile::LanShare, [9u8; 32], None);
        assert_eq!(
            shared.listen.as_ref(),
            cfg.libp2p_listen.first(),
            "the first listen reaches shared startup configuration"
        );
        assert_eq!(
            shared.additional_listens,
            cfg.libp2p_listen[1..],
            "every remaining listen reaches shared startup configuration in order"
        );
    }

    /// A relay/bootstrap node (a consumer-shaped node) advertises its public address via
    /// `--libp2p-external-address`; repeatable, and it parses into the external-address vec.
    #[test]
    fn external_address_is_repeatable_on_a_consumer() {
        let cfg = parse_config(args(&[
            "--libp2p-bootstrap",
            &format!("{RELAY_ID}@/ip4/10.0.0.9/tcp/1"),
            "--libp2p-listen",
            "/ip4/192.168.1.5/tcp/4001",
            "--libp2p-external-address",
            "/ip4/192.168.1.5/tcp/4001",
        ]))
        .expect("a consumer/relay with an external address parses");
        assert_eq!(cfg.libp2p_external_addresses.len(), 1);
        assert_eq!(
            cfg.libp2p_external_addresses[0].to_string(),
            "/ip4/192.168.1.5/tcp/4001"
        );

        let shared = source_config(&cfg, SharingProfile::ConsumeOnly, [10u8; 32], None);
        assert_eq!(
            shared.external_addresses, cfg.libp2p_external_addresses,
            "external addresses reach shared startup configuration"
        );
    }

    /// TASK-207 B2: the relay SERVER is ON by default (a public node helps NAT'd peers) and
    /// `--libp2p-no-relay-server` turns it OFF for a kad-only node (a dedicated bootstrap that
    /// offers NO reservation service, so it can never be an ALTERNATIVE relay). The bite: drop the
    /// flag wiring and a kad-only node silently keeps serving reservations.
    #[test]
    fn relay_server_defaults_on_and_no_relay_server_disables_it() {
        let bootstrap = format!("{RELAY_ID}@/ip4/10.0.0.9/tcp/1");
        let base: [&str; 4] = [
            "--libp2p-bootstrap",
            &bootstrap,
            "--libp2p-listen",
            "/ip4/192.168.1.6/tcp/4001",
        ];
        let on =
            parse_config(args(&base)).expect("a kad node with the relay server default parses");
        assert!(
            on.libp2p_relay_server_enabled,
            "the relay server is ON by default"
        );
        let mut off_args: Vec<&str> = base.to_vec();
        off_args.push("--libp2p-no-relay-server");
        let off = parse_config(args(&off_args))
            .expect("a kad-only node with --libp2p-no-relay-server parses");
        assert!(
            !off.libp2p_relay_server_enabled,
            "--libp2p-no-relay-server disables the relay server"
        );
    }

    /// Fail-closed: an external address on a provider WITHOUT the public-allowlist door is refused
    /// (it would advertise a public self-address for an isolated-LAN announce). The bite: drop the
    /// validation and this config is silently accepted.
    #[test]
    fn external_address_on_a_provider_without_allowlist_is_refused() {
        let Err(err) = parse_config(args(&[
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
            "--libp2p-external-address",
            "/ip4/1.2.3.4/tcp/4001",
        ])) else {
            panic!("an external address on an isolated-LAN provider must be refused");
        };
        assert!(
            err.contains("--libp2p-external-address")
                && err.contains("--libp2p-public-allowlist-path"),
            "the refusal must name the external-address flag and require the allowlist door: {err}"
        );
    }

    /// A bad multiaddr on either new flag fails fast (never a silently-ignored knob).
    #[test]
    fn bad_external_address_multiaddr_fails_fast() {
        let Err(err) = parse_config(args(&[
            "--libp2p-bootstrap",
            &format!("{RELAY_ID}@/ip4/10.0.0.9/tcp/1"),
            "--libp2p-external-address",
            "not-a-multiaddr",
        ])) else {
            panic!("a malformed --libp2p-external-address must be refused");
        };
        assert!(
            err.contains("--libp2p-external-address"),
            "the parse error must name the flag: {err}"
        );
    }
}

#[cfg(test)]
mod identity_seed_source_tests {
    //! The identity seed has two config sources: the literal `--libp2p-identity-seed` (argv) and
    //! `--libp2p-identity-seed-file` (a runtime credential file, so the seed never lands in the
    //! world-readable Nix store or `/proc/<pid>/cmdline`). These drive the binary's OWN
    //! `parse_config`, so a dropped flag, a weakened validation, or a silently-last-wins pair is
    //! caught here.
    use super::parse_config;

    const SEED_HEX: &str = "2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c";

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_string()).collect()
    }

    /// A unique temp path so parallel test runs never share a seed file.
    fn temp_seed_path(stem: &str) -> std::path::PathBuf {
        let suffix = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_secs()
        );
        std::env::temp_dir().join(format!("nix-p2p-seedfile-{stem}-{suffix}"))
    }

    #[test]
    fn seed_file_flag_parses_with_trailing_newline() {
        let path = temp_seed_path("trailing");
        std::fs::write(&path, format!("{SEED_HEX}\n")).expect("seed file written");
        let from_file = parse_config(args(&[
            "--libp2p-identity-seed-file",
            path.to_str().expect("utf-8 temp path"),
        ]))
        .expect("a 64-hex seed file with a trailing newline parses");
        let from_flag = parse_config(args(&["--libp2p-identity-seed", SEED_HEX]))
            .expect("the literal seed form still parses (back-compat)");
        assert_eq!(
            from_file.libp2p_identity_seed, from_flag.libp2p_identity_seed,
            "the file form resolves to the SAME identity as the literal form"
        );
    }

    #[test]
    fn seed_file_rejects_mangled_content_fail_fast() {
        for (stem, contents) in [
            ("short", SEED_HEX[..63].to_string()),
            ("leading", format!(" {SEED_HEX}")),
            ("badhex", "zz".repeat(32)),
        ] {
            let path = temp_seed_path(stem);
            std::fs::write(&path, contents).expect("seed file written");
            let Err(err) = parse_config(args(&[
                "--libp2p-identity-seed-file",
                path.to_str().expect("utf-8 temp path"),
            ])) else {
                panic!(
                    "a mangled seed file ({stem}) must be refused, never accepted as another identity"
                );
            };
            assert!(
                err.contains("--libp2p-identity-seed-file"),
                "the refusal must name the file flag: {err}"
            );
        }
    }

    #[test]
    fn seed_file_missing_fails_fast() {
        let path = temp_seed_path("missing");
        let Err(err) = parse_config(args(&[
            "--libp2p-identity-seed-file",
            path.to_str().expect("utf-8 temp path"),
        ])) else {
            panic!("a missing seed file must be refused");
        };
        assert!(
            err.contains("--libp2p-identity-seed-file"),
            "the refusal must name the file flag: {err}"
        );
    }

    /// FAIL-CLOSED: the two sources pin the SAME identity, so passing both (either order) is
    /// ambiguous and must be refused - never a silent last-wins.
    #[test]
    fn seed_flag_and_seed_file_flag_are_contradictory() {
        let path = temp_seed_path("contradiction");
        std::fs::write(&path, SEED_HEX).expect("seed file written");
        let file_arg = path.to_str().expect("utf-8 temp path");
        for both in [
            vec![
                "--libp2p-identity-seed",
                SEED_HEX,
                "--libp2p-identity-seed-file",
                file_arg,
            ],
            vec![
                "--libp2p-identity-seed-file",
                file_arg,
                "--libp2p-identity-seed",
                SEED_HEX,
            ],
        ] {
            let Err(err) = parse_config(args(&both)) else {
                panic!("the literal and file seed forms must not both be accepted: {both:?}");
            };
            assert!(
                err.contains("exactly one of --libp2p-identity-seed"),
                "the refusal must demand exactly one source: {err}"
            );
        }
    }
}

#[cfg(test)]
mod leech_flag_tests {
    //! TASK-78: `--libp2p-leech` is an affirmative consume-only opt-out. A leech is a CONSUMER
    //! (it still needs a bootstrap) whose fabric is wrapped in `peer_fabric::LeechFabric` so the
    //! serve and announce axes are masked at the seam. These drive the binary's OWN `parse_config`,
    //! so the fail-fast mutual-exclusion with every give-side flag is caught here (a dropped check
    //! would silently accept "a leech that also serves", which is exactly the lie the flag forbids).
    use super::{check_runtime_preconditions, parse_config};

    const APP_NAR_HASH: &str = "sha256:0pgsb9mjmfj57w1ddmqn9z9667nwbqbnn699j1s1s99jhy6cppsm";
    const FIXTURE_PUBKEY: &str = "nix-p2p-test-1:empdFBu9wVZG12rPKToHMOTsU1qzWzeCcLdq/KQH0JQ=";
    const BOOT: &str =
        "12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN@/ip4/127.0.0.1/tcp/4001";

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_string()).collect()
    }

    /// A leech consumer parses: it carries a bootstrap (a consumer must) and `libp2p_leech` is set.
    #[test]
    fn a_leech_consumer_parses() {
        let cfg = parse_config(args(&["--libp2p-leech", "--libp2p-bootstrap", BOOT]))
            .expect("a leech consumer with a bootstrap parses");
        assert!(cfg.libp2p_leech, "the leech flag is recorded");
        assert!(!cfg.libp2p_provider, "a leech is not a provider");
    }

    /// A leech (consume-only) still needs a bootstrap - it fetches from peers. TASK-120 moved this
    /// NETWORK-PRECONDITION out of `parse_config` (so `--preflight` can render without it) into
    /// `check_runtime_preconditions`, keyed off the consume-only profile.
    #[test]
    fn a_leech_without_a_bootstrap_is_refused() {
        let cfg = parse_config(args(&["--libp2p-leech"])).expect(
            "a bootstrap-less leech PARSES (upstream-only exempt; consume-only checked at runtime)",
        );
        let err = check_runtime_preconditions(&cfg)
            .expect_err("a consume-only leech with no bootstrap must be refused at runtime");
        assert!(
            err.contains("--libp2p-bootstrap"),
            "the refusal must require a bootstrap: {err}"
        );
    }

    /// `--libp2p-leech` + `--libp2p-provider` is contradictory (a leech gives nothing back).
    #[test]
    fn leech_with_provider_is_refused() {
        let Err(err) = parse_config(args(&[
            "--libp2p-leech",
            "--libp2p-provider",
            "--libp2p-listen",
            "/ip4/127.0.0.1/tcp/0",
            "--libp2p-seed-nar",
            &format!("{APP_NAR_HASH}=/tmp/app.nar"),
        ])) else {
            panic!("a leech that is also a provider must be refused");
        };
        assert!(
            err.contains("--libp2p-leech") && err.contains("--libp2p-provider"),
            "the refusal must name both conflicting flags: {err}"
        );
    }

    /// `--libp2p-leech` + `--libp2p-announce-after-fetch` is contradictory (announcing is giving).
    #[test]
    fn leech_with_announce_after_fetch_is_refused() {
        let Err(err) = parse_config(args(&[
            "--libp2p-leech",
            "--libp2p-bootstrap",
            BOOT,
            "--libp2p-announce-after-fetch",
        ])) else {
            panic!("a leech that announces-after-fetch must be refused");
        };
        assert!(
            err.contains("--libp2p-leech") && err.contains("--libp2p-announce-after-fetch"),
            "the refusal must name both conflicting flags: {err}"
        );
    }

    /// `--libp2p-leech` + a give-side supply/allowlist flag is contradictory. The leech check runs
    /// BEFORE the provider-companion validation, so it names the leech conflict specifically. Each
    /// flag value is PARSE-VALID (a bad narhash would error earlier), so the loop reaches the check.
    #[test]
    fn leech_with_a_give_side_flag_is_refused() {
        let seed = format!("{APP_NAR_HASH}=/tmp/app.nar");
        let store = format!("{APP_NAR_HASH}=/nix/store/p");
        let cases: [(&str, &str); 4] = [
            ("--libp2p-seed-nar", seed.as_str()),
            ("--libp2p-provide-store", store.as_str()),
            ("--libp2p-public-allowlist-path", "/tmp/allow"),
            ("--libp2p-trusted-public-key", FIXTURE_PUBKEY),
        ];
        for (flag, value) in cases {
            let Err(err) = parse_config(args(&[
                "--libp2p-leech",
                "--libp2p-bootstrap",
                BOOT,
                flag,
                value,
            ])) else {
                panic!("a leech with {flag} must be refused");
            };
            assert!(
                err.contains("--libp2p-leech") && err.contains(flag),
                "the refusal must name the leech conflict with {flag}: {err}"
            );
        }
    }
}

#[cfg(test)]
mod additive_supply_tests {
    //! TASK-278 AC#3 (unit, biting): `build_provider_supply` UNIONS the in-memory seed leg with the
    //! store-supply leg, so a provider passing `--libp2p-seed-nar S` + `--libp2p-provide-store P` +
    //! `--libp2p-announce-after-fetch` serves BOTH S's and P's content digest and reports both
    //! counts honestly.
    //!
    //! MUTATION (proves the fix is load-bearing): restore the pre-278 mode-select in
    //! `build_provider_supply` (build the store leg XOR the seed leg on `announce_after_fetch`)
    //! and the `plan(S)` assertion goes RED - the seed is silently dropped, exactly finding #1.
    use super::{Config, build_provider_supply, provider_serve_budget};
    use daemon_core::content_id::Blake3Digest;
    use daemon_core::{NarDumper, NarHashKey, NodeId, RegularFileNarDumper, SharingProfile};
    use std::path::PathBuf;
    use std::sync::Arc;

    fn unique_temp(stem: &str) -> PathBuf {
        let suffix = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        std::env::temp_dir().join(format!("nix-p2p-task278-{stem}-{suffix}"))
    }

    #[cfg(unix)]
    #[test]
    fn sec74_provide_store_startup_stops_oversized_dump_during_production() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        let dir = unique_temp("sec74-startup");
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let program = dir.join("dump");
        // A fitting size query cannot substitute for bounding actual output.
        // The marker changes only after the entire finite dump clears the pipe.
        std::fs::write(
            &program,
            r#"#!/bin/sh
set -eu
if [ "$1" = --query ]; then echo 4096; exit 0; fi
[ "$1" = --dump ]
count=$(cat "$2")
echo started > "$2"
head -c "$count" /dev/zero
echo complete > "$2"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut budget = provider_serve_budget();
        budget.max_nar_bytes_uncompressed_nar = 4096;
        let build = |size: usize| {
            let path = dir.join(format!("store-{size}"));
            std::fs::write(&path, size.to_string()).unwrap();
            let key = NarHashKey::from_raw_nar(&vec![0; size]);
            let cfg = supply_cfg(
                vec![],
                vec![(key, path.to_string_lossy().into_owned())],
                false,
            );
            let result = build_provider_supply(
                &cfg,
                &budget,
                Arc::new(daemon_core::CommandNarDumper::with_program(program.clone())),
                NodeId::from_bytes([0; 32]),
            );
            (result, std::fs::read_to_string(path).unwrap())
        };
        let (exact, exact_progress) = build(4096);
        let (oversized, oversized_progress) = build(4 * 1024 * 1024);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(exact.unwrap().provisions[0].declared_size(), 4096);
        assert_eq!(exact_progress, "complete\n");
        assert!(oversized.is_err());
        assert_eq!(
            oversized_progress, "started\n",
            "startup buffered an entire oversized store provision before rejecting it"
        );
    }

    /// A PROVIDER config carrying the seed + provide-store + announce-after-fetch fields under test;
    /// every other field is an immaterial safe default (`build_provider_supply` reads only the three
    /// supply fields).
    fn supply_cfg(
        seed_nar: Vec<(NarHashKey, String)>,
        provide_store: Vec<(NarHashKey, String)>,
        announce_after_fetch: bool,
    ) -> Config {
        Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            upstream: "https://cache.nixos.org".to_string(),
            header_timeout_ms: 30_000,
            narinfo_cache_dir: None,
            no_narinfo_cache: false,
            no_nar_redirect: false,
            lan_share_custom_builds: false,
            lan_relay_signed: false,
            lan_holdings_encoding: fabric_libp2p::holdings::HoldingsEncoding::Exact,
            lan_min_peer_bandwidth: 0,
            lan_signing_key_file: None,
            lan_trusted_public_keys: Vec::new(),
            lan_upstream_public_keys: Vec::new(),
            store_dir: "/nix/store".to_string(),
            priority: 0,
            want_mass_query: true,
            libp2p_bootstrap: Vec::new(),
            libp2p_provider_addrs: Vec::new(),
            libp2p_listen: vec!["/ip4/127.0.0.1/tcp/0".parse().unwrap()],
            libp2p_external_addresses: Vec::new(),
            libp2p_scope: None,
            libp2p_mdns: None,
            mdns_active: false,
            libp2p_mainline_rendezvous: false,
            libp2p_mainline_bootstrap: Vec::new(),
            libp2p_identity_seed: None,
            libp2p_provider: true,
            libp2p_seed_nar: seed_nar,
            libp2p_provide_store: provide_store,
            libp2p_print_peer_address: false,
            libp2p_state_dir: None,
            libp2p_trusted_public_keys: Vec::new(),
            libp2p_public_allowlist_path: None,
            libp2p_prove_public_narinfo: Vec::new(),
            libp2p_relay_server_enabled: true,
            libp2p_announce_after_fetch: announce_after_fetch,
            libp2p_announce_budget: crate::default_libp2p_announce_budget(),
            libp2p_record_ttl_secs: crate::DEFAULT_LIBP2P_RECORD_TTL_SECS,
            libp2p_leech: false,
            libp2p_router: false,
            preflight: false,
            diagnostics: false,
            explicit_profile: None,
            status_listen: None,
            help: false,
            profile: SharingProfile::LanShare,
        }
    }

    #[test]
    fn perf27_static_provision_leaves_room_for_dynamic_growth_on_restart() {
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = unique_temp("perf27");
        std::fs::create_dir(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone());
        let static_path = dir.join("00000000000000000000000000000000-static");
        std::fs::write(&static_path, b"static").unwrap();
        let fixed = NarHashKey::from_raw_nar(b"static");
        let mut cfg = supply_cfg(
            Vec::new(),
            vec![(fixed, static_path.to_string_lossy().into_owned())],
            true,
        );
        cfg.lan_share_custom_builds = true;
        cfg.libp2p_state_dir = Some(dir.clone());
        cfg.libp2p_announce_budget = 2;
        let open = || {
            build_provider_supply(
                &cfg,
                &provider_serve_budget(),
                Arc::new(RegularFileNarDumper),
                NodeId::from_bytes([1; 32]),
            )
            .unwrap()
            .index
            .unwrap()
        };
        let index = open();
        for n in 1..=2 {
            let bytes = [n];
            let path = dir.join(format!("{n:032}-dynamic"));
            std::fs::write(&path, bytes).unwrap();
            index
                .verify_and_register(
                    NarHashKey::from_raw_nar(&bytes),
                    daemon_core::StorePath::new(path),
                    1,
                    &super::NeverCancel,
                )
                .expect("static provision used dynamic growth capacity");
        }
        drop(index);
        let reopened = open();
        let keys = reopened.registered_nar_hashes();
        assert_eq!(keys.len(), 3);
        assert!(keys.contains(&fixed));
        drop(reopened);
        cfg.libp2p_provide_store.clear();
        let dynamic_only = build_provider_supply(
            &cfg,
            &provider_serve_budget(),
            Arc::new(RegularFileNarDumper),
            NodeId::from_bytes([1; 32]),
        )
        .unwrap()
        .index
        .unwrap();
        let keys = dynamic_only.registered_nar_hashes();
        assert_eq!(keys.len(), 2);
        assert!(!keys.contains(&fixed));
    }

    #[test]
    fn security_sec50_overlapping_provider_cannot_mutate_live_lan_supply() {
        let dir = unique_temp("sec50");
        std::fs::create_dir(&dir).unwrap();
        let journal = dir.join("lan-custom-supply.json");
        let start = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, name.as_bytes()).unwrap();
            let key = NarHashKey::from_raw_nar(name.as_bytes());
            let mut cfg = supply_cfg(
                Vec::new(),
                vec![(key, path.to_string_lossy().into_owned())],
                false,
            );
            cfg.lan_share_custom_builds = true;
            cfg.libp2p_state_dir = Some(dir.clone());
            build_provider_supply(
                &cfg,
                &provider_serve_budget(),
                Arc::new(RegularFileNarDumper),
                NodeId::from_bytes([1; 32]),
            )
        };
        // Keep only a worker's index handle alive across a restart attempt.
        // Static CLI bindings are rebuilt at boot, so use a genuine dynamic
        // row to test continued journal ownership.
        let live = start("first").unwrap().index.unwrap();
        let path = dir.join("dynamic");
        std::fs::write(&path, b"dynamic").unwrap();
        let key = NarHashKey::from_raw_nar(b"dynamic");
        live.verify_and_register(
            key,
            daemon_core::StorePath::new(path),
            7,
            &super::NeverCancel,
        )
        .unwrap();
        let before = std::fs::read(&journal).unwrap();
        let refused = start("second").is_err();
        let unchanged = std::fs::read(&journal).unwrap() == before;
        let continued = live.unregister(&key);
        drop(live);
        let restarted = start("second").is_ok();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            refused && unchanged && continued.is_ok() && restarted,
            "refused={refused}, unchanged={unchanged}, live removal={continued:?}, restarted={restarted}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn perf35_oversized_seed_is_rejected_without_reading_the_whole_file() {
        // Per-thread read accounting excludes other tests and includes page cache hits.
        fn read_bytes() -> u64 {
            std::fs::read_to_string("/proc/thread-self/io")
                .unwrap()
                .lines()
                .find_map(|line| line.strip_prefix("rchar: "))
                .unwrap()
                .parse()
                .unwrap()
        }
        let path = unique_temp("oversized-seed.nar");
        let bytes = vec![42; 1024 * 1024];
        std::fs::write(&path, &bytes).unwrap();
        let cfg = supply_cfg(
            vec![(
                NarHashKey::from_raw_nar(&bytes),
                path.to_string_lossy().into_owned(),
            )],
            vec![],
            false,
        );
        let mut budget = provider_serve_budget();
        budget.max_nar_bytes_uncompressed_nar = 1024;
        let before = read_bytes();
        let result = build_provider_supply(
            &cfg,
            &budget,
            Arc::new(RegularFileNarDumper),
            NodeId::from_bytes([0; 32]),
        );
        let read = read_bytes() - before;
        std::fs::remove_file(path).unwrap();
        assert!(result.is_err());
        // Allow buffering and procfs accounting overhead beyond the 1 KiB bound.
        assert!(
            read < 64 * 1024,
            "read {read} bytes before rejecting oversized seed"
        );
    }

    #[test]
    fn sec67_mixed_seed_batch_rejects_same_length_substitution_before_serving() {
        let first = unique_temp("honest.nar");
        let second = unique_temp("substituted.nar");
        let honest = b"nix-archive-1 first";
        let declared = b"nix-archive-1 expected";
        let substituted = b"nix-archive-1 replaced";
        assert_eq!(declared.len(), substituted.len());
        std::fs::write(&first, honest).unwrap();
        std::fs::write(&second, substituted).unwrap();
        let cfg = supply_cfg(
            vec![
                (
                    NarHashKey::from_raw_nar(honest),
                    first.to_string_lossy().into_owned(),
                ),
                (
                    NarHashKey::from_raw_nar(declared),
                    second.to_string_lossy().into_owned(),
                ),
            ],
            vec![],
            false,
        );
        let result = build_provider_supply(
            &cfg,
            &provider_serve_budget(),
            Arc::new(RegularFileNarDumper),
            NodeId::from_bytes([0; 32]),
        );
        std::fs::remove_file(first).unwrap();
        std::fs::remove_file(second).unwrap();
        match result {
            Err(error) => assert!(error.contains("NarHash mismatch"), "{error}"),
            Ok(supply) => panic!(
                "accepted invalid seed batch before announcement, substituted bytes retrievable by actual BLAKE3 = {}",
                supply
                    .supplier
                    .plan(&Blake3Digest::from_raw_nar(substituted))
                    .is_some()
            ),
        }
    }

    #[test]
    fn perf35_serving_and_resigning_share_seed_storage() {
        let path = unique_temp("shared-seed.nar");
        let bytes = b"nix-archive-1 shared seed";
        std::fs::write(&path, bytes).unwrap();
        let cfg = supply_cfg(
            vec![(
                NarHashKey::from_raw_nar(bytes),
                path.to_string_lossy().into_owned(),
            )],
            vec![],
            false,
        );
        let result = build_provider_supply(
            &cfg,
            &provider_serve_budget(),
            Arc::new(RegularFileNarDumper),
            NodeId::from_bytes([0; 32]),
        );
        std::fs::remove_file(path).unwrap();
        let supply = result.unwrap();
        let plan = supply
            .supplier
            .plan(&Blake3Digest::from_raw_nar(bytes))
            .unwrap();
        assert!(plan.shares_seed_storage(&supply.seeds[0].1));
    }

    /// AC#1/AC#3: seed S + provide-store P + announce-after-fetch builds a UNION whose `plan` answers
    /// for BOTH content digests, the store index exists (so the growth hook can register), and the
    /// report counts both legs.
    #[test]
    fn union_serves_seed_and_store_and_reports_both() {
        // Distinct bytes -> distinct content digests, so plan(P) can only be answered by the STORE
        // leg (never smuggled by the seed leg).
        let seed_bytes = b"nix-archive-1 SEED nar bytes for TASK-278 union".to_vec();
        let store_bytes = b"nix-archive-1 STORE nar bytes for TASK-278 union".to_vec();
        let seed_content = Blake3Digest::from_raw_nar(&seed_bytes);
        let store_content = Blake3Digest::from_raw_nar(&store_bytes);
        let seed_key = NarHashKey::from_raw_nar(&seed_bytes);
        let store_key = NarHashKey::from_raw_nar(&store_bytes);

        let seed_path = unique_temp("seed.nar");
        let store_path = unique_temp("store.nar");
        std::fs::write(&seed_path, &seed_bytes).unwrap();
        std::fs::write(&store_path, &store_bytes).unwrap();

        let cfg = supply_cfg(
            vec![(seed_key, seed_path.to_string_lossy().into_owned())],
            vec![(store_key, store_path.to_string_lossy().into_owned())],
            true,
        );
        let serve_budget = provider_serve_budget();
        // RegularFileNarDumper lets verify_store_provisions run a real dump+verify WITHOUT a
        // /nix/store (the store-dump analogue used across the daemon-side unit tests).
        let supply = build_provider_supply(
            &cfg,
            &serve_budget,
            Arc::new(RegularFileNarDumper) as Arc<dyn NarDumper>,
            NodeId::from_bytes([0u8; 32]),
        )
        .expect("additive supply builds from seed + provide-store + announce-after-fetch");

        // The union answers for the SEED content (would be None under the pre-278 mode-select).
        assert!(
            supply.supplier.plan(&seed_content).is_some(),
            "the union must serve the seeded NAR S (mode-select would DROP it)"
        );
        // ...and for the STORE content, from the verified provide-store leg.
        assert!(
            supply.supplier.plan(&store_content).is_some(),
            "the union must serve the provide-store path P from the store leg"
        );
        // A digest neither seeded nor provided is not servable (no enumeration/over-answer).
        let unknown = Blake3Digest::from_raw_nar(b"never seeded, never provided");
        assert!(supply.supplier.plan(&unknown).is_none());

        assert_eq!(supply.seeds.len(), 1, "the seed leg was built");
        assert_eq!(supply.provisions.len(), 1, "the store leg verified P");
        assert!(
            supply.index.is_some(),
            "announce-after-fetch requires the store index to exist for growth"
        );
        assert!(
            supply.report.contains("1 seeded NAR(s)")
                && supply.report.contains("1 /nix/store path(s)")
                && supply.report.contains("announce-after-fetch"),
            "the startup report must count BOTH legs and the growth hook, no false count: {}",
            supply.report
        );

        let _ = std::fs::remove_file(&seed_path);
        let _ = std::fs::remove_file(&store_path);
    }

    /// Seed S + announce-after-fetch WITHOUT a provide-store set is the zero-config growth case: the
    /// seed leg serves S, and the store leg exists (empty) so the hook can register fetched paths.
    /// This is the exact combo the old interim fail-closed refused.
    #[test]
    fn seed_plus_announce_after_fetch_serves_the_seed_and_opens_the_growth_index() {
        let seed_bytes = b"nix-archive-1 seed for the announce-after-fetch growth case".to_vec();
        let seed_content = Blake3Digest::from_raw_nar(&seed_bytes);
        let seed_key = NarHashKey::from_raw_nar(&seed_bytes);
        let seed_path = unique_temp("seed-grow.nar");
        std::fs::write(&seed_path, &seed_bytes).unwrap();

        let cfg = supply_cfg(
            vec![(seed_key, seed_path.to_string_lossy().into_owned())],
            Vec::new(),
            true,
        );
        let serve_budget = provider_serve_budget();
        let supply = build_provider_supply(
            &cfg,
            &serve_budget,
            Arc::new(RegularFileNarDumper) as Arc<dyn NarDumper>,
            NodeId::from_bytes([0u8; 32]),
        )
        .expect("seed + announce-after-fetch is a valid additive provider");

        assert!(
            supply.supplier.plan(&seed_content).is_some(),
            "the seed must be served even with announce-after-fetch (finding #1 regression)"
        );
        assert!(
            supply.index.is_some(),
            "announce-after-fetch opens the growth index even with an empty initial provide set"
        );
        assert_eq!(supply.provisions.len(), 0, "no static provide-store paths");
        assert!(
            supply.report.contains("1 seeded NAR(s)")
                && supply.report.contains("0 /nix/store path(s)")
                && supply.report.contains("announce-after-fetch"),
            "report: {}",
            supply.report
        );

        let _ = std::fs::remove_file(&seed_path);
    }
}

#[cfg(test)]
mod lan_custom_config_tests {
    use super::*;
    fn config(flags: &[&str]) -> Result<Config, String> {
        parse_config(flags.iter().map(|flag| (*flag).to_owned()))
    }
    #[test]
    fn lan_holdings_encoding_defaults_to_exact_and_rejects_unknown_values() {
        use fabric_libp2p::holdings::HoldingsEncoding;
        assert_eq!(
            config(&[]).unwrap().lan_holdings_encoding,
            HoldingsEncoding::Exact
        );
        let bloom = config(&["--lan-holdings-encoding", "bloom"]).unwrap();
        assert_eq!(bloom.lan_holdings_encoding, HoldingsEncoding::Bloom);
        assert!(config(&["--lan-holdings-encoding", "cuckoo"]).is_err());
    }

    #[test]
    fn nar_redirect_only_under_lan_share_on_a_loopback_listener_unless_disabled() {
        let lo: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        let lo6: SocketAddr = "[::1]:8080".parse().unwrap();
        let any: SocketAddr = "0.0.0.0:8080".parse().unwrap();
        let lan: SocketAddr = "192.168.1.5:8080".parse().unwrap();
        let share = SharingProfile::LanShare;
        assert!(nar_redirect_allowed(share, lo, false).is_ok());
        assert!(nar_redirect_allowed(share, lo6, false).is_ok());
        assert!(
            nar_redirect_allowed(share, any, false).is_err(),
            "0.0.0.0 is not loopback"
        );
        assert!(nar_redirect_allowed(share, lan, false).is_err());
        assert!(nar_redirect_allowed(share, lo, true).is_err());
        assert!(nar_redirect_allowed(SharingProfile::UpstreamOnly, lo, false).is_err());
        assert!(!config(&[]).unwrap().no_nar_redirect);
        assert!(config(&["--no-nar-redirect"]).unwrap().no_nar_redirect);
    }

    #[test]
    fn lan_min_peer_bandwidth_defaults_off_and_parses_bytes_per_second() {
        assert_eq!(config(&[]).unwrap().lan_min_peer_bandwidth, 0);
        let set = config(&["--lan-min-peer-bandwidth", "2000000"]).unwrap();
        assert_eq!(set.lan_min_peer_bandwidth, 2_000_000);
        assert!(config(&["--lan-min-peer-bandwidth", "fast"]).is_err());
    }

    #[test]
    fn signed_relay_requires_explicit_opt_in_and_builder_trust() {
        let flags = [
            "--profile",
            "lan-share",
            "--libp2p-announce-after-fetch",
            "--lan-relay-signed",
            "--lan-trusted-public-key",
            "lan-test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        ];
        assert!(config(&flags[..4]).is_err());
        let relay = config(&flags).expect("keyless relay can carry trusted original signatures");
        assert!(relay.lan_signing_key_file.is_none());
        assert!(!relay.lan_share_custom_builds);
    }

    #[test]
    fn relay_state_cannot_warm_a_public_only_provider() {
        let mut cfg = config(&[
            "--profile",
            "lan-share",
            "--libp2p-announce-after-fetch",
            "--libp2p-state-dir",
            "/tmp/test-state",
            "--lan-trusted-public-key",
            "lan-test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        ])
        .unwrap();
        let public = cfg.lan_supply_file().unwrap();
        cfg.lan_relay_signed = true;
        let relay = cfg.lan_supply_file().unwrap();
        assert_ne!(relay, public);
        cfg.lan_trusted_public_keys.clear();
        assert_ne!(cfg.lan_supply_file().unwrap(), relay);
        cfg.lan_share_custom_builds = true;
        assert_ne!(cfg.lan_supply_file().unwrap(), public);
    }

    #[test]
    fn custom_sharing_defaults_off_and_requires_explicit_enable_and_key() {
        let cfg = config(&[]).unwrap();
        assert!(!cfg.lan_share_custom_builds);
        assert!(cfg.lan_signing_key_file.is_none());
        assert!(cfg.lan_trusted_public_keys.is_empty());
        assert!(config(&["--profile", "lan-share", "--lan-share-custom-builds"]).is_err());
        assert!(
            config(&[
                "--profile",
                "lan-share",
                "--lan-signing-key-file",
                "/unused/key"
            ])
            .is_err()
        );
    }
    #[test]
    fn lan_metadata_separates_custom_keys_from_upstream_authority() {
        let custom = "lan-test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let alternate = CACHE_NIXOS_ORG_KEY.replace("cache.nixos.org-1", "fixture");
        let parse = |url: &str, key: &str| {
            config(&[
                "--profile",
                "lan-share",
                "--upstream",
                url,
                "--lan-trusted-public-key",
                custom,
                "--lan-upstream-public-key",
                key,
            ])
        };
        assert!(parse("https://cache.nixos.org", &alternate).is_err());
        assert!(parse("http://127.0.0.1:5000", custom).is_err());
        assert!(parse("http://127.0.0.1:5000", &alternate).is_ok());
        assert!(
            config(&[
                "--profile",
                "lan-share",
                "--lan-trusted-public-key",
                &alternate
            ])
            .is_err()
        );
        assert!(
            config(&[
                "--profile",
                "lan-share",
                "--upstream",
                "http://cache.nixos.org",
                "--lan-trusted-public-key",
                custom
            ])
            .is_err()
        );
    }

    #[test]
    fn lan_metadata_cannot_be_enabled_in_a_public_scope() {
        let key = "lan-test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        assert!(config(&["--lan-trusted-public-key", key]).is_err());
        assert!(
            config(&[
                "--profile",
                "lan-share",
                "--libp2p-scope",
                "public",
                "--lan-trusted-public-key",
                key
            ])
            .is_err()
        );
        assert!(config(&["--profile", "lan-share", "--lan-trusted-public-key", key]).is_ok());
    }
}

#[cfg(test)]
mod holdings_negative_invalidation_tests {
    //! The wiring bite for the "404 for an hour hides a path a peer admits seconds
    //! later": the daemon's NarinfoNegativeInvalidator (the StoreGainObserver the
    //! binary registers on the fabric's PeerHoldings) must make a holdings gain
    //! drop the negative entry the SAME running consumer cached moments before, so
    //! the next fetch consults the LAN again and is served.

    use super::NarinfoNegativeInvalidator;

    #[test]
    fn security_sec03_exact_bursts_coalesce_without_forgetting_other_negatives() {
        let mut batch = super::PendingGains::default();
        for n in 0..1000 {
            batch.merge(Some(&[n % 3]));
        }
        assert!(!batch.all);
        assert_eq!(batch.items.into_iter().collect::<Vec<_>>(), vec![0, 1, 2]);
    }

    use daemon_core::narinfo_cache::{NarinfoDiskCache, SystemClock};
    use daemon_core::{NarinfoSource, StoreHash, UpstreamResponse};
    use fabric_libp2p::holdings::{HoldingsMessage, HoldingsSet, PeerHoldings, store_fingerprint};
    use http_body_util::BodyExt;
    use std::sync::Arc;

    /// A full body carrying `bytes` (the shape every fake source here builds).
    fn full_body(bytes: &'static [u8]) -> daemon_core::source::NarBody {
        http_body_util::Full::new(bytes::Bytes::from_static(bytes))
            .map_err(|never| match never {})
            .boxed()
    }

    const GOOD: &[u8] = b"StorePath: /nix/store/0123456789abcdfghijklmnpqrsvwxyz-x\n\
URL: nar/1abc.nar.xz\n\
Compression: xz\n\
FileHash: sha256:0000\n\
FileSize: 100\n\
NarHash: sha256:1b2c3d\n\
NarSize: 4096\n\
References: \n\
Sig: k:AAAA==\n";
    const GAINED: &str = "0123456789abcdfghijklmnpqrsvwxyz";
    const ABSENT: &str = "zyxwvsrqpnmlkjihgfdcba9876543210";

    /// Answers 404 until `publish` removes the hash, then serves GOOD - the LAN
    /// peer's answer standing in behind the combined source the cache fronts (the
    /// cache cannot tell a LAN narinfo from an upstream one). Counts asks so the
    /// test can prove a fetch consulted the source, not a cached entry.
    struct LaterGoodSource {
        not_yet: std::sync::Mutex<std::collections::BTreeSet<String>>,
        asked: std::sync::atomic::AtomicU64,
    }
    #[async_trait::async_trait]
    impl NarinfoSource for LaterGoodSource {
        async fn fetch(
            &self,
            hash: &StoreHash,
        ) -> Result<UpstreamResponse, daemon_core::SourceError> {
            let held = self.not_yet.lock().unwrap().contains(hash.as_str());
            self.asked
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(if held {
                UpstreamResponse {
                    status: 404,
                    headers: http::HeaderMap::new(),
                    body: full_body(b""),
                    source: None,
                }
            } else {
                UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: full_body(GOOD),
                    source: None,
                }
            })
        }
    }
    impl LaterGoodSource {
        fn publish(&self, hash: &str) {
            self.not_yet.lock().unwrap().remove(hash);
        }
        fn asked(&self) -> u64 {
            self.asked.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    /// A full exact-set push from one LAN peer listing exactly `hashes`, sorted as
    /// the wire encoding demands (an exact set is only valid sorted).
    fn full_set(hashes: &[&str]) -> HoldingsMessage {
        let mut fingerprints: Vec<u64> = hashes.iter().map(|h| store_fingerprint(h)).collect();
        fingerprints.sort_unstable();
        HoldingsMessage::Full {
            generation: 1,
            store_quiet: false,
            store: HoldingsSet::Exact(fingerprints),
            nar: HoldingsSet::Exact(vec![]),
            custom: HoldingsSet::Exact(vec![]),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn security_sec03_changing_bloom_bursts_coalesce_and_flush_refilled_negatives() {
        use std::time::Duration;
        use tokio::time::{advance, timeout};

        let root = std::env::temp_dir().join(format!(
            "nixp2p-bloom-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = Arc::new(LaterGoodSource {
            not_yet: std::sync::Mutex::new([ABSENT.to_string()].into()),
            asked: std::sync::atomic::AtomicU64::new(0),
        });
        let cache =
            Arc::new(NarinfoDiskCache::new(&root, source.clone(), Arc::new(SystemClock)).unwrap());
        let observer = Arc::new(NarinfoNegativeInvalidator::new(cache.clone()));
        let holdings = PeerHoldings::default();
        holdings.set_store_gain_observer(observer.clone());
        let peer = fabric_libp2p::PeerId::random();
        let push = |generation| {
            let message = HoldingsMessage::Full {
                generation,
                store_quiet: false,
                store: HoldingsSet::Bloom {
                    hashes: fabric_libp2p::holdings::BLOOM_HASHES,
                    words: vec![generation],
                },
                nar: HoldingsSet::Exact(vec![]),
                custom: HoldingsSet::Exact(vec![]),
            };
            assert_eq!(holdings.apply(peer, message), generation);
        };
        let positive = StoreHash::new(GAINED);
        let negative = StoreHash::new(ABSENT);
        let on_disk = root.join(format!("{ABSENT}.nic"));
        assert_eq!(cache.fetch(&positive).await.unwrap().status, 200);
        assert_eq!(cache.fetch(&negative).await.unwrap().status, 404);
        cache.settled().await;
        assert!(on_disk.is_file());
        push(1);
        assert!(!on_disk.exists(), "first gain must sweep immediately");

        // Reinstall a real negative after each sweep. Each subsequent burst
        // must leave it untouched until the timer fires, even when the last
        // burst is followed by silence. Positives always remain cache hits.
        for round in 0..2 {
            assert_eq!(cache.fetch(&negative).await.unwrap().status, 404);
            cache.settled().await;
            assert!(on_disk.is_file());
            for index in 0..256 {
                push(2 + round * 256 + index);
            }
            advance(Duration::from_millis(500)).await;
            assert!(observer.state.lock().unwrap().pending.all);
            assert!(on_disk.is_file(), "burst performed an early sweep");
            assert_eq!(cache.fetch(&negative).await.unwrap().status, 404);
            assert_eq!(cache.fetch(&positive).await.unwrap().status, 200);
            assert_eq!(source.asked(), 3 + round);
            timeout(Duration::from_secs(2), async {
                while on_disk.exists() {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .expect("missing trailing invalidation");
        }
        source.publish(ABSENT);
        assert_eq!(cache.fetch(&negative).await.unwrap().status, 200);
        assert_eq!(cache.fetch(&positive).await.unwrap().status, 200);
        assert_eq!(source.asked(), 5);
        cache.settled().await;
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// AC: a negative entry does not hide a path a LAN peer lists in its holdings -
    /// miss, the provider publishes (a holdings push naming the hash reaches the
    /// running consumer), and the SAME hash on the SAME running consumer is served.
    /// RED before the fix: the holdings gain reached no cache, so the second fetch is
    /// a negative HIT that never asks the source and stays 404 for the negative TTL.
    #[tokio::test]
    async fn a_holdings_gain_serves_a_previously_negative_cached_path() {
        let root = std::env::temp_dir().join(format!(
            "nixp2p-neg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = Arc::new(LaterGoodSource {
            not_yet: std::sync::Mutex::new(
                [GAINED, ABSENT].iter().map(|h| h.to_string()).collect(),
            ),
            asked: std::sync::atomic::AtomicU64::new(0),
        });
        let cache =
            Arc::new(NarinfoDiskCache::new(&root, source.clone(), Arc::new(SystemClock)).unwrap());
        // The wiring under test: the observer the binary registers in production.
        let holdings = PeerHoldings::default();
        holdings.set_store_gain_observer(Arc::new(NarinfoNegativeInvalidator::new(cache.clone())));

        // The miss: no peer holds the path, the upstream has no answer -> a plain
        // (non-delegated) 404, negative-cached for the negative TTL.
        assert_eq!(
            cache.fetch(&StoreHash::new(GAINED)).await.unwrap().status,
            404
        );
        assert_eq!(
            cache.fetch(&StoreHash::new(ABSENT)).await.unwrap().status,
            404
        );
        assert_eq!(source.asked(), 2);
        cache.settled().await;

        // The peer finishes its custom build and pushes holdings naming the path (a
        // set that does NOT name the other hash: only the gained negative goes).
        holdings.apply(fabric_libp2p::PeerId::random(), full_set(&[GAINED]));
        source.publish(GAINED);

        // The same running consumer asks again: served, not hidden by the negative.
        let served = cache.fetch(&StoreHash::new(GAINED)).await.unwrap();
        assert_eq!(served.status, 200, "the holdings gain must not stay hidden");
        assert_eq!(
            source.asked(),
            3,
            "the fetch consulted the source, not the cache"
        );
        assert_eq!(
            cache.fetch(&StoreHash::new(ABSENT)).await.unwrap().status,
            404,
            "a path the peer did not gain keeps its negative"
        );
        assert_eq!(
            source.asked(),
            3,
            "the unrelated negative was never dropped"
        );
        cache.settled().await;
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(test)]
mod help_flag_tests {
    use super::{DAEMON_FLAGS, parse_config, render_help};

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_string()).collect()
    }

    /// Extract every `"-..."` / `"--..."` pattern literal from `parse_config`'s
    /// `match flag.as_str() { ... }` block so adding a flag to `parse_config` without adding a
    /// corresponding help line immediately breaks the parity test.
    fn extract_parse_config_flags(source: &str) -> std::collections::BTreeSet<String> {
        let fn_start = source
            .find("fn parse_config<")
            .expect("parse_config definition present in main.rs");
        let after_fn = &source[fn_start..];
        let match_hdr = "match flag.as_str() {";
        let match_start = after_fn
            .find(match_hdr)
            .expect("match flag.as_str() present in parse_config")
            + match_hdr.len();
        let bytes = &after_fn.as_bytes()[match_start..];

        let mut flags = std::collections::BTreeSet::new();
        let mut i = 0;
        let mut brace_depth: usize = 1;
        let mut paren_depth: usize = 0;
        let mut in_pattern = true;

        while i < bytes.len() && brace_depth > 0 {
            let b = bytes[i];
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if b == b'"' {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                if in_pattern && brace_depth == 1 && paren_depth == 0 {
                    let lit = std::str::from_utf8(&bytes[start..i]).expect("valid utf-8 literal");
                    if lit.starts_with('-') {
                        flags.insert(lit.to_string());
                    }
                }
                i += 1;
                continue;
            }
            if b == b'\'' {
                i += 1;
                if i < bytes.len() && bytes[i] == b'\\' {
                    i += 2;
                } else {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b'\'' {
                    i += 1;
                }
                continue;
            }
            if b == b'=' && i + 1 < bytes.len() && bytes[i + 1] == b'>' && brace_depth == 1 {
                in_pattern = false;
                i += 2;
                continue;
            }
            match b {
                b'{' => brace_depth += 1,
                b'}' => {
                    brace_depth -= 1;
                    if brace_depth == 1 && paren_depth == 0 {
                        in_pattern = true;
                    }
                }
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b',' if brace_depth == 1 && paren_depth == 0 => {
                    in_pattern = true;
                }
                _ => {}
            }
            i += 1;
        }
        assert_eq!(brace_depth, 0, "unterminated match flag.as_str() block");
        flags
    }

    #[test]
    fn help_flag_parses_long_and_short_forms() {
        for flag in ["--help", "-h"] {
            let cfg = parse_config(args(&[flag])).expect("help flag parses");
            assert!(cfg.help, "{flag} sets cfg.help");
        }
        let with_other = parse_config(args(&["--libp2p-leech", "--help"]))
            .expect("--help short-circuits cleanly even after other flags");
        assert!(with_other.help);
    }

    #[test]
    fn help_lists_every_flag_accepted_by_parse_config() {
        let parsed_flags = extract_parse_config_flags(include_str!("main.rs"));
        assert!(
            parsed_flags.len() >= 40,
            "expected all parse_config flags to be extracted, found only {}",
            parsed_flags.len()
        );

        let help = render_help();
        assert!(
            !help.contains('{') && !help.contains('}'),
            "help output must not contain unexpanded placeholder tokens:\n{help}"
        );

        let mut documented = std::collections::BTreeSet::new();
        for entry in DAEMON_FLAGS {
            assert!(
                !entry.summary.trim().is_empty(),
                "flag {} must have a non-empty summary",
                entry.flag
            );
            assert!(
                !entry.default.trim().is_empty(),
                "flag {} must document its default",
                entry.flag
            );
            assert!(
                documented.insert(entry.flag.to_string()),
                "duplicate DAEMON_FLAGS entry: {}",
                entry.flag
            );
            if let Some(alias) = entry.alias {
                assert!(
                    documented.insert(alias.to_string()),
                    "duplicate DAEMON_FLAGS alias: {alias}"
                );
            }
        }

        let missing_from_help: Vec<_> = parsed_flags.difference(&documented).cloned().collect();
        assert!(
            missing_from_help.is_empty(),
            "flag(s) accepted in parse_config without a help line in DAEMON_FLAGS: {missing_from_help:?}"
        );

        let stale_in_help: Vec<_> = documented.difference(&parsed_flags).cloned().collect();
        assert!(
            stale_in_help.is_empty(),
            "flag(s) listed in DAEMON_FLAGS but not matched in parse_config: {stale_in_help:?}"
        );

        // Self-bite: inserting an undocumented flag arm into parse_config must be caught.
        let mutated = include_str!("main.rs").replacen(
            "\"--listen\" => {",
            "\"--undocumented-sentinel-flag\" => {}\n            \"--listen\" => {",
            1,
        );
        let mutated_flags = extract_parse_config_flags(&mutated);
        let missing_after_mutation: Vec<_> =
            mutated_flags.difference(&documented).cloned().collect();
        assert_eq!(
            missing_after_mutation,
            vec!["--undocumented-sentinel-flag".to_string()],
            "adding a flag to parse_config without a help line must be detected"
        );

        for flag in &parsed_flags {
            assert!(
                help.lines().any(|line| {
                    line.split(|c: char| c.is_whitespace() || c == ',')
                        .any(|token| token == flag)
                }),
                "rendered --help output is missing flag {flag}"
            );
            if let Err(err) = parse_config(args(&[flag.as_str()])) {
                assert!(
                    !err.starts_with("unknown flag"),
                    "parse_config rejected documented flag {flag} as unknown: {err}"
                );
            }
        }
    }
}
