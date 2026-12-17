//! Integration proof for periodic re-sign of `--libp2p-provide-store` provisions past signed-TTL
//! expiry.
//!
//! Both arms stand up a real loopback-TCP libp2p provider serving a verified store provision
//! (`AvailabilityIndex` + `RegularFileNarDumper` + `verify_store_provisions` + `CatalogNarSupplier`
//! over `Libp2pCatalogProbe` + `announce_store_provisions`) with a short signed TTL:
//!   * With `spawn_supply_resign`: a fresh consumer built after the original TTL has expired
//!     discovers strictly-increasing re-signed sequences across multiple refresh cycles and fetches
//!     the NAR byte-identically over libp2p with zero upstream fallback.
//!   * Without re-sign (negative control): the identical setup settles to authoritative
//!     `Lookup::Miss` past TTL, proving the failure is the signed-expiry boundary.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use bytes::Bytes;
use daemon_core::availability::{
    AvailabilityIndex, NarDumper, NullAnnounce, NullStore, RegularFileNarDumper, StorePath,
};
use daemon_core::{
    CacheInfo, NarHashKey, NarKey, NarSource, NarinfoSource, NullCorrelation, RawUpstream,
    RunConfig, SourceError, StoreHash, UpstreamResponse, run,
};
use daemon_libp2p::{
    InitialAnnounceConfig, LanShare, Libp2pCatalogProbe, Libp2pSourceConfig,
    ProviderRelayReadiness, SeedResignAuthority, StoreProvision, announce_store_provisions,
    build_libp2p_nar_source, build_libp2p_provider_source, provider_content_key,
    resolve_durable_identity_seed, spawn_supply_resign, verify_store_provisions,
};
use fabric_libp2p::holdings::{HoldingsEncoding, HoldingsSource, LocalHoldings, nar_fingerprint};
use fabric_libp2p::{CatalogNarSupplier, Libp2pFabric, Multiaddr, NodeConfig, PeerId};
use http::HeaderMap;
use http_body_util::{BodyExt, Full};
use peer_fabric::{
    AnnounceBudget, Axis, ContentKey, DiscoveryBudget, Lookup, NodeId, PeerFabric, SafetyEnvelope,
    ServeBudget, ServeHandle, TransportTag,
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SHORT_TTL_SECS: u64 = 8;
const WAIT_PAST_TTL_S: u64 = 10;

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_secs()
}

fn unique_temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nix-p2p-store-resign-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

async fn start_fabric(fabric: Libp2pFabric) -> (Arc<Libp2pFabric>, Multiaddr) {
    fabric
        .handle()
        .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
        .await
        .expect("listen bound");
    let deadline = Instant::now() + Duration::from_secs(5);
    let addr = loop {
        if let Some(addr) = fabric.handle().listen_addrs().await.into_iter().next() {
            break addr;
        }
        assert!(Instant::now() < deadline, "no listen address bound in time");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    (Arc::new(fabric), addr)
}

fn durable_provider_cfg(
    scope: &str,
    boot: (PeerId, Multiaddr),
    state_dir: &std::path::Path,
) -> Libp2pSourceConfig {
    let identity_seed = resolve_durable_identity_seed(Some(state_dir), None)
        .expect("resolve durable identity seed from state dir");
    Libp2pSourceConfig {
        identity_seed,
        network_scope: scope.to_string(),
        listen: Some("/ip4/127.0.0.1/tcp/0".parse().unwrap()),
        additional_listens: Vec::new(),
        external_addresses: Vec::new(),
        bootstrap: vec![boot],
        provider_addrs: vec![],
        discovery_budget: DiscoveryBudget::new(Duration::from_secs(10), 32),
        envelope: SafetyEnvelope::default(),
        state_dir: Some(state_dir.to_path_buf()),
        relay_server_enabled: true,
        kad_server: true,
        mdns_enabled: false,
        lan_confinement: true,
    }
}

fn consumer_cfg(scope: &str, boot: (PeerId, Multiaddr)) -> Libp2pSourceConfig {
    Libp2pSourceConfig {
        identity_seed: [9u8; 32],
        network_scope: scope.to_string(),
        listen: Some("/ip4/127.0.0.1/tcp/0".parse().unwrap()),
        additional_listens: Vec::new(),
        external_addresses: Vec::new(),
        bootstrap: vec![boot],
        provider_addrs: vec![],
        discovery_budget: DiscoveryBudget::new(Duration::from_secs(10), 32),
        envelope: SafetyEnvelope::default(),
        state_dir: None,
        relay_server_enabled: true,
        kad_server: true,
        mdns_enabled: false,
        lan_confinement: true,
    }
}

struct StoreProviderRuntime {
    fabric: Arc<Libp2pFabric>,
    readiness: ProviderRelayReadiness,
    provisions: Vec<StoreProvision>,
    _index: Arc<AvailabilityIndex>,
    _serve: ServeHandle,
    _holdings: fabric_libp2p::holdings::LanHoldingsTask,
}

async fn start_store_provider(
    cfg: Libp2pSourceConfig,
    nar: &[u8],
    nar_hash: &NarHashKey,
    nar_file: &std::path::Path,
) -> StoreProviderRuntime {
    std::fs::write(nar_file, nar).expect("write temp raw NAR file");
    let seed = cfg.identity_seed;
    let index = Arc::new(
        AvailabilityIndex::open(
            NodeId::from_bytes([0u8; 32]),
            Arc::new(RegularFileNarDumper) as Arc<dyn NarDumper>,
            Arc::new(NullStore),
            Arc::new(NullAnnounce),
        )
        .expect("open availability index"),
    );
    index
        .register(*nar_hash, StorePath::new(nar_file))
        .expect("register store path in availability index");
    let provisions = verify_store_provisions(&index, &[*nar_hash])
        .expect("verify store provision against availability index");
    let supplier = Arc::new(CatalogNarSupplier::new(
        Libp2pCatalogProbe::new(index.supply_catalog()),
        env!("CARGO_BIN_EXE_daemon-libp2p"),
    ));

    let (fabric, _source, _raw, readiness) =
        build_libp2p_provider_source(cfg, supplier, Arc::new(peer_fabric::AdmitAllPublication))
            .await
            .expect("production provider builder starts store-provision fabric");
    let serve = fabric
        .server()
        .expect("provider fabric exposes serve axis")
        .serve(ServeBudget::default())
        .await
        .expect("serve gate installs");

    let budget = AnnounceBudget::new(Duration::from_secs(10), 20);
    let records = announce_store_provisions(
        &fabric,
        &readiness,
        InitialAnnounceConfig::new(seed, SHORT_TTL_SECS, unix_now(), &budget),
        &provisions,
        LanShare::operator_assembled(),
    )
    .await
    .expect("initial store-provision announce succeeds");
    let first = records.into_iter().next().expect("one announced record");
    assert_eq!(first.sequence, 1, "initial announce is sequence 1");

    struct FixedHoldings(LocalHoldings);
    impl HoldingsSource for FixedHoldings {
        fn holdings(&self) -> Option<LocalHoldings> {
            Some(self.0.clone())
        }
    }
    let set = LocalHoldings {
        nar: std::collections::BTreeSet::from([nar_fingerprint(&Sha256::digest(nar).into())]),
        ..LocalHoldings::default()
    };
    let holdings = fabric
        .handle()
        .run_lan_holdings(Some((
            HoldingsEncoding::Exact,
            Arc::new(FixedHoldings(set)) as Arc<dyn HoldingsSource>,
        )))
        .expect("provider runs holdings exchange");

    StoreProviderRuntime {
        fabric,
        readiness,
        provisions,
        _index: index,
        _serve: serve,
        _holdings: holdings,
    }
}

async fn poll_discovered_sequence_above(
    consumer: &Arc<Libp2pFabric>,
    key: &ContentKey,
    provider_id: NodeId,
    budget: &DiscoveryBudget,
    min_exclusive: u64,
) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(SHORT_TTL_SECS * 3);
    loop {
        if let Lookup::Found(records) = consumer
            .provider_directory()
            .expect("consumer has directory")
            .find_providers(key, budget)
            .await
            && let Some(seq) = records
                .iter()
                .find(|r| r.provider == provider_id)
                .map(|r| r.sequence)
            && seq > min_exclusive
        {
            return seq;
        }
        assert!(
            Instant::now() < deadline,
            "consumer never discovered a re-signed store provision record with sequence > \
             {min_exclusive} past TTL"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn store_provision_stays_discoverable_and_fetchable_past_ttl_with_resign() {
    let scope = "store-provision-resign-past-ttl-green";
    let tmp = unique_temp_dir("green");
    let state_dir = tmp.join("state");
    let nar_file = tmp.join("provided.nar");

    let nar = b"nix-archive-1 store provision kept discoverable past TTL by re-sign".to_vec();
    let nar_hash = NarHashKey::from_raw_nar(&nar);
    let content_key = provider_content_key(&nar_hash);

    let (bootstrap, boot_addr) = start_fabric(
        Libp2pFabric::start(
            NodeConfig::new([11u8; 32])
                .with_network_scope(scope)
                .with_lan_confinement(true),
        )
        .expect("bootstrap starts"),
    )
    .await;
    let boot_peer = bootstrap.peer_id();

    struct EmptyHoldings;
    impl HoldingsSource for EmptyHoldings {
        fn holdings(&self) -> Option<LocalHoldings> {
            Some(LocalHoldings::default())
        }
    }
    let _bootstrap_holdings = bootstrap
        .handle()
        .run_lan_holdings(Some((
            HoldingsEncoding::Exact,
            Arc::new(EmptyHoldings) as Arc<dyn HoldingsSource>,
        )))
        .expect("bootstrap runs holdings exchange");

    let provider = start_store_provider(
        durable_provider_cfg(scope, (boot_peer, boot_addr.clone()), &state_dir),
        &nar,
        &nar_hash,
        &nar_file,
    )
    .await;
    let provider_id = provider.fabric.node_id();

    let identity_seed = resolve_durable_identity_seed(Some(&state_dir), None).unwrap();
    let budget = AnnounceBudget::new(Duration::from_secs(10), 20);
    let _resign = spawn_supply_resign(
        Arc::clone(&provider.fabric),
        provider.readiness.clone(),
        identity_seed,
        Vec::new(),
        provider.provisions.clone(),
        SHORT_TTL_SECS,
        budget,
        SeedResignAuthority::Lan,
    )
    .expect("non-empty store provisions spawn a re-sign task");

    tokio::time::sleep(Duration::from_secs(WAIT_PAST_TTL_S)).await;

    let discovery_budget = DiscoveryBudget::new(Duration::from_secs(10), 32);
    let (consumer, _c_source, _c_raw) =
        build_libp2p_nar_source(consumer_cfg(scope, (boot_peer, boot_addr.clone())))
            .await
            .expect("consumer builder starts");
    let _consumer_holdings = consumer
        .handle()
        .run_lan_holdings(None)
        .expect("consumer runs holdings exchange");
    let provider_addr = provider
        .fabric
        .handle()
        .listen_addrs()
        .await
        .into_iter()
        .next()
        .expect("provider has listen address");
    consumer
        .handle()
        .add_address(provider.fabric.peer_id(), provider_addr.clone())
        .await;
    consumer
        .handle()
        .dial(provider_addr)
        .await
        .expect("consumer dials provider");
    {
        let nar_hash_bytes: [u8; 32] = Sha256::digest(&nar).into();
        let deadline_push = Instant::now() + Duration::from_secs(25);
        loop {
            let h = consumer.handle().lan_holdings();
            if h.may_hold_nar(&provider.fabric.peer_id(), &nar_hash_bytes) == Some(true)
                && h.may_hold_nar(&boot_peer, &nar_hash_bytes) == Some(false)
            {
                break;
            }
            assert!(
                Instant::now() < deadline_push,
                "LAN holdings pushes never arrived at consumer"
            );
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    // Continuous re-signing past TTL: sequence must strictly advance across >=2 further cycles.
    let s1 =
        poll_discovered_sequence_above(&consumer, &content_key, provider_id, &discovery_budget, 1)
            .await;
    let s2 =
        poll_discovered_sequence_above(&consumer, &content_key, provider_id, &discovery_budget, s1)
            .await;
    let s3 =
        poll_discovered_sequence_above(&consumer, &content_key, provider_id, &discovery_budget, s2)
            .await;
    assert!(
        s1 > 1 && s1 < s2 && s2 < s3,
        "store provision must continuously re-sign past TTL (got {s1}, {s2}, {s3})"
    );

    // Fetch byte-identically over libp2p through `run()` with zero upstream fallback.
    let fallback_hits = Arc::new(AtomicUsize::new(0));
    let hit_token = "1storeprovisionaaaaaaaaaaaaaaaaaa.nar.xz";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("run() binds");
    let addr = listener.local_addr().unwrap();
    let run_cfg = RunConfig {
        listener,
        upstream: Arc::new(CountingUpstreamNar {
            body: b"UPSTREAM FALLBACK (must not be used on p2p hit)".to_vec(),
            hits: fallback_hits.clone(),
        }) as Arc<dyn NarSource>,
        narinfo: Arc::new(OneNarinfo(narinfo_body(
            hit_token,
            &nar_hash.to_string(),
            nar.len(),
        ))),
        narinfo_cached: false,
        passthrough: Arc::new(DeadPassthrough),
        correlation: Arc::new(NullCorrelation),
        cache_info: CacheInfo::default(),
        upstream_label: "store-provision-resign-upstream".to_string(),
        nar_url_base: None,
        discovery_budget,
        envelope: SafetyEnvelope::default(),
        required_axes: vec![
            Axis::ProviderDirectory,
            Axis::NodeLocator,
            Axis::Transfer(TransportTag::Libp2p),
        ],
        extra_raw_serve: Vec::new(),
        public_allowlist: Arc::new(daemon_core::PublicNarAllowlist::disabled()),
        post_fetch_announce: None,
        observability: None,
        admin_listener: None,
        upstream_files: None,
    };
    let fabric_dyn: Arc<dyn PeerFabric> = consumer.clone();
    let run_task = tokio::spawn(run(fabric_dyn, run_cfg));

    let narinfo = get(addr, "/hit.narinfo").await;
    assert_eq!(narinfo.status, Some(200), "narinfo served through run()");
    let hit_url = url_token(&narinfo.body);
    assert_ne!(
        hit_url,
        format!("nar/{hit_token}"),
        "production raw-serve must rewrite announced narinfo to a raw URL"
    );
    let served = get(addr, &format!("/{hit_url}")).await;
    assert_eq!(
        served.status,
        Some(200),
        "run() served store provision over libp2p past original TTL"
    );
    assert_eq!(
        served.body, nar,
        "run() served byte-identical store provision bytes past original TTL"
    );
    assert_eq!(
        fallback_hits.load(Ordering::SeqCst),
        0,
        "store provision was served over p2p with zero HTTP fallback"
    );

    run_task.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn store_provision_goes_undiscoverable_past_ttl_without_resign() {
    let scope = "store-provision-resign-past-ttl-red";
    let tmp = unique_temp_dir("red");
    let state_dir = tmp.join("state");
    let nar_file = tmp.join("provided.nar");

    let nar = b"nix-archive-1 store provision that expires without re-sign".to_vec();
    let nar_hash = NarHashKey::from_raw_nar(&nar);
    let content_key = provider_content_key(&nar_hash);

    let (bootstrap, boot_addr) = start_fabric(
        Libp2pFabric::start(
            NodeConfig::new([12u8; 32])
                .with_network_scope(scope)
                .with_lan_confinement(true),
        )
        .expect("bootstrap starts"),
    )
    .await;
    let boot_peer = bootstrap.peer_id();

    struct EmptyHoldings;
    impl HoldingsSource for EmptyHoldings {
        fn holdings(&self) -> Option<LocalHoldings> {
            Some(LocalHoldings::default())
        }
    }
    let _bootstrap_holdings = bootstrap
        .handle()
        .run_lan_holdings(Some((
            HoldingsEncoding::Exact,
            Arc::new(EmptyHoldings) as Arc<dyn HoldingsSource>,
        )))
        .expect("bootstrap runs holdings exchange");

    let provider = start_store_provider(
        durable_provider_cfg(scope, (boot_peer, boot_addr.clone()), &state_dir),
        &nar,
        &nar_hash,
        &nar_file,
    )
    .await;
    let provider_id = provider.fabric.node_id();

    // No `spawn_supply_resign` here: negative control proving expiry makes the provision dark.
    tokio::time::sleep(Duration::from_secs(WAIT_PAST_TTL_S)).await;

    let discovery_budget = DiscoveryBudget::new(Duration::from_secs(3), 32);
    let (consumer, _c_source, _c_raw) =
        build_libp2p_nar_source(consumer_cfg(scope, (boot_peer, boot_addr.clone())))
            .await
            .expect("consumer builder starts");
    let _consumer_holdings = consumer
        .handle()
        .run_lan_holdings(None)
        .expect("consumer runs holdings exchange");
    let provider_addr = provider
        .fabric
        .handle()
        .listen_addrs()
        .await
        .into_iter()
        .next()
        .expect("provider has listen address");
    consumer
        .handle()
        .add_address(provider.fabric.peer_id(), provider_addr.clone())
        .await;
    consumer
        .handle()
        .dial(provider_addr)
        .await
        .expect("consumer dials provider");
    {
        let nar_hash_bytes: [u8; 32] = Sha256::digest(&nar).into();
        let deadline_push = Instant::now() + Duration::from_secs(25);
        loop {
            let h = consumer.handle().lan_holdings();
            if h.may_hold_nar(&provider.fabric.peer_id(), &nar_hash_bytes) == Some(true)
                && h.may_hold_nar(&boot_peer, &nar_hash_bytes) == Some(false)
            {
                break;
            }
            assert!(
                Instant::now() < deadline_push,
                "LAN holdings pushes never arrived at consumer"
            );
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    let confirm_until = Instant::now() + Duration::from_secs(8);
    loop {
        match consumer
            .provider_directory()
            .expect("consumer has directory")
            .find_providers(&content_key, &discovery_budget)
            .await
        {
            Lookup::Found(records) if records.iter().any(|r| r.provider == provider_id) => {
                panic!(
                    "without re-sign, store provision must not remain discoverable past TTL, but \
                     a fresh consumer found a valid record for the provider"
                );
            }
            Lookup::Miss => break,
            _ => {}
        }
        assert!(
            Instant::now() < confirm_until,
            "discovery never settled to authoritative Miss (expired record) past TTL"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

fn narinfo_body(token: &str, nar_hash: &str, nar_size: usize) -> Vec<u8> {
    format!(
        "StorePath: /nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-x\n\
         URL: nar/{token}\n\
         Compression: xz\n\
         FileHash: sha256:0000000000000000000000000000000000000000000000000000\n\
         FileSize: 100\n\
         NarHash: {nar_hash}\n\
         NarSize: {nar_size}\n\
         References: \n\
         Sig: nix-p2p-test-1:AAAA==\n"
    )
    .into_bytes()
}

struct OneNarinfo(Vec<u8>);

#[async_trait]
impl NarinfoSource for OneNarinfo {
    async fn fetch(&self, hash: &StoreHash) -> Result<UpstreamResponse, SourceError> {
        if hash.as_str() != "hit" {
            return Err(SourceError::Unreachable(format!("no narinfo for {hash:?}")));
        }
        let body = self.0.clone();
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            "text/x-nix-narinfo".parse().unwrap(),
        );
        headers.insert(http::header::CONTENT_LENGTH, body.len().into());
        Ok(UpstreamResponse {
            status: 200,
            headers,
            body: Full::new(Bytes::from(body))
                .map_err(|never| match never {})
                .boxed(),
            source: None,
        })
    }
}

struct CountingUpstreamNar {
    body: Vec<u8>,
    hits: Arc<AtomicUsize>,
}

#[async_trait]
impl NarSource for CountingUpstreamNar {
    async fn resolve(
        &self,
        _key: &NarKey,
        _expected_size: Option<daemon_core::SignedNarSize>,
    ) -> Result<UpstreamResponse, SourceError> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut headers = HeaderMap::new();
        headers.insert(http::header::CONTENT_LENGTH, self.body.len().into());
        Ok(UpstreamResponse {
            status: 200,
            headers,
            body: Full::new(Bytes::from(self.body.clone()))
                .map_err(|never| match never {})
                .boxed(),
            source: None,
        })
    }
}

struct DeadPassthrough;

#[async_trait]
impl RawUpstream for DeadPassthrough {
    async fn get(&self, _: &str) -> Result<UpstreamResponse, SourceError> {
        Err(SourceError::Unreachable("passthrough unused".into()))
    }
}

struct Resp {
    status: Option<u16>,
    body: Vec<u8>,
}

fn url_token(narinfo_body: &[u8]) -> String {
    let text = String::from_utf8_lossy(narinfo_body);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("URL:") {
            return rest.trim().to_string();
        }
    }
    panic!("served narinfo carried no URL line:\n{text}");
}

async fn get(addr: SocketAddr, path: &str) -> Resp {
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect to run() server");
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .expect("write request");
    stream.flush().await.ok();
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw).await;
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Resp {
            status: None,
            body: raw,
        };
    };
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head
        .split("\r\n")
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok());
    Resp {
        status,
        body: raw[split + 4..].to_vec(),
    }
}
