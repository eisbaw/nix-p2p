//! Integration tests pinning the behaviour of a lone `lan-share` provider whose only
//! peers on the LAN are `consume-only` Kademlia clients (`kad_server: false`).
//!
//! A `consume-only` peer never stores DHT records, so initial DHT `put_record` fails
//! quorum (`AnnounceError::Unreachable`). Instead of exiting, the `lan-share` provider
//! stays up (continuing to serve `/nar` and `/lan-holdings/3`) and retries DHT publication
//! in the background until a Kademlia server peer joins. Content-verification errors
//! remain fail-closed and refuse startup immediately.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use daemon_core::{
    AvailabilityIndex, NarDumper, NarHashKey, NodeId, NullAnnounce, NullStore,
    RegularFileNarDumper, StorePath,
};
use daemon_libp2p::{
    LanAnnounced, LanInitialAnnounceConfig, LanShare, Libp2pSourceConfig,
    announce_lan_initial_supply, build_libp2p_provider_source, provider_content_key,
    verify_store_provisions,
};
use fabric_libp2p::{Libp2pFabric, MemoryNarSupplier, Multiaddr, NodeConfig};
use peer_fabric::{
    AnnounceBudget, DiscoveryBudget, Lookup, PeerFabric, SafetyEnvelope, ServeBudget,
};

fn unique_temp(stem: &str) -> PathBuf {
    let suffix = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    );
    std::env::temp_dir().join(format!("nix-p2p-lone-lan-{stem}-{suffix}"))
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

#[tokio::test(flavor = "multi_thread")]
async fn lone_lan_provider_with_consume_only_peer_stays_up_and_announces_when_kad_server_joins() {
    let scope = "lone-lan-consume-only-test";

    // A consume-only LAN peer runs kad in CLIENT mode (`kad_server: false`) and cannot store
    // DHT records for put quorum.
    let (consume_only, consume_only_addr) = start_fabric(
        Libp2pFabric::start(
            NodeConfig::new([21u8; 32])
                .with_network_scope(scope)
                .with_kad_server(false)
                .with_relay_server(false),
        )
        .expect("consume-only peer starts"),
    )
    .await;
    let consume_only_peer = consume_only.peer_id();

    let seed_body = b"nix-archive-1 lone-lan seed NAR body".to_vec();
    let seed_key = NarHashKey::from_raw_nar(&seed_body);

    let store_body = b"nix-archive-1 lone-lan verified store provision NAR body".to_vec();
    let store_key = NarHashKey::from_raw_nar(&store_body);
    let store_file = unique_temp("provision.nar");
    std::fs::write(&store_file, &store_body).expect("write temp nar");

    let index = AvailabilityIndex::open(
        NodeId::from_bytes([22u8; 32]),
        Arc::new(RegularFileNarDumper) as Arc<dyn NarDumper>,
        Arc::new(NullStore),
        Arc::new(NullAnnounce),
    )
    .expect("index opens");
    index
        .register(store_key, StorePath::new(&store_file))
        .expect("register store path");
    let provisions = verify_store_provisions(&index, &[store_key]).expect("verify store path");

    // Provider joins ONLY the consume-only peer (mirroring a lone lan-share node that
    // discovered only consume-only peers on the LAN).
    let provider_cfg = Libp2pSourceConfig {
        identity_seed: [22u8; 32],
        network_scope: scope.to_string(),
        listen: Some("/ip4/127.0.0.1/tcp/0".parse().unwrap()),
        additional_listens: Vec::new(),
        external_addresses: Vec::new(),
        bootstrap: vec![(consume_only_peer, consume_only_addr)],
        provider_addrs: Vec::new(),
        discovery_budget: DiscoveryBudget::new(Duration::from_secs(10), 32),
        envelope: SafetyEnvelope::default(),
        state_dir: None,
        relay_server_enabled: false,
        kad_server: true,
        mdns_enabled: false,
        lan_confinement: true,
    };
    let (provider, _source, _raw, readiness) = build_libp2p_provider_source(
        provider_cfg,
        Arc::new(MemoryNarSupplier::new([
            seed_body.clone(),
            store_body.clone(),
        ])),
        Arc::new(peer_fabric::AdmitAllPublication),
    )
    .await
    .expect("lone lan-share provider builds even when only a consume-only peer exists");

    let _serve = provider
        .server()
        .expect("provider exposes serve axis")
        .serve(ServeBudget::default())
        .await
        .expect("serve gate activates");
    let _holdings = provider
        .handle()
        .run_lan_holdings(None)
        .expect("LAN holdings starts on confined lan-share provider");

    let announced: Arc<Mutex<Vec<NarHashKey>>> = Arc::new(Mutex::new(Vec::new()));
    let announced_cb = Arc::clone(&announced);

    let initial = announce_lan_initial_supply(
        Arc::clone(&provider),
        readiness,
        LanInitialAnnounceConfig {
            identity_seed: [22u8; 32],
            ttl_secs: 3600,
            budget: AnnounceBudget::new(Duration::from_secs(5), 20),
            initial_grace_window: Duration::from_millis(200),
            retry_interval: Duration::from_millis(100),
        },
        &[(seed_key, seed_body)],
        &provisions,
        LanShare::operator_assembled(),
        move |event| {
            let key = match event {
                LanAnnounced::Seed { nar_hash, .. } => nar_hash,
                LanAnnounced::Provision { provision, .. } => *provision.nar_hash(),
            };
            announced_cb.lock().unwrap().push(key);
        },
    )
    .await
    .expect("lone LAN provider must not exit when its only peer is consume-only");

    assert!(
        initial.seed_records.is_empty() && initial.provision_records.is_empty(),
        "no record can reach put quorum while only a consume-only kad client is present"
    );
    assert!(
        initial.deferred_retry.is_some(),
        "deferred background retry task must stay active until a kad server joins"
    );

    // Now a second kad server peer (another lan-share host or LAN router) joins the LAN.
    let (kad_server, kad_server_addr) = start_fabric(
        Libp2pFabric::start(
            NodeConfig::new([23u8; 32])
                .with_network_scope(scope)
                .with_kad_server(true)
                .with_relay_server(false),
        )
        .expect("second kad server starts"),
    )
    .await;
    let kad_server_peer = kad_server.peer_id();
    provider
        .handle()
        .add_address(kad_server_peer, kad_server_addr.clone())
        .await;
    provider
        .handle()
        .dial(kad_server_addr)
        .await
        .expect("provider dials newly joined kad server");

    // Both deferred records (seed + store provision) must publish automatically with no restart.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let seen = announced.lock().unwrap().clone();
        if seen.contains(&seed_key) && seen.contains(&store_key) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "deferred LAN records did not publish after a kad server joined; announced={seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Confirm the published records are discoverable on the DHT from the kad server.
    let budget = DiscoveryBudget::new(Duration::from_secs(5), 16);
    for (label, key) in [("seed", seed_key), ("store provision", store_key)] {
        let content_key = provider_content_key(&key);
        let lookup = kad_server
            .provider_directory()
            .expect("kad server exposes provider directory")
            .find_providers(&content_key, &budget)
            .await;
        match lookup {
            Lookup::Found(records) => assert!(
                !records.is_empty(),
                "expected at least one provider record for {label}"
            ),
            other => panic!("expected Found for {label} after deferred announce, got {other:?}"),
        }
    }

    drop(initial);
    drop(_holdings);
    drop(_serve);
    drop(provider);
    drop(kad_server);
    drop(consume_only);
    let _ = std::fs::remove_file(&store_file);
}

#[tokio::test(flavor = "multi_thread")]
async fn lone_lan_provider_still_refuses_mismatched_seed_fail_closed() {
    let scope = "lone-lan-bad-seed-test";
    let (consume_only, consume_only_addr) = start_fabric(
        Libp2pFabric::start(
            NodeConfig::new([31u8; 32])
                .with_network_scope(scope)
                .with_kad_server(false)
                .with_relay_server(false),
        )
        .expect("consume-only peer starts"),
    )
    .await;

    let provider_cfg = Libp2pSourceConfig {
        identity_seed: [32u8; 32],
        network_scope: scope.to_string(),
        listen: Some("/ip4/127.0.0.1/tcp/0".parse().unwrap()),
        additional_listens: Vec::new(),
        external_addresses: Vec::new(),
        bootstrap: vec![(consume_only.peer_id(), consume_only_addr)],
        provider_addrs: Vec::new(),
        discovery_budget: DiscoveryBudget::new(Duration::from_secs(10), 32),
        envelope: SafetyEnvelope::default(),
        state_dir: None,
        relay_server_enabled: false,
        kad_server: true,
        mdns_enabled: false,
        lan_confinement: true,
    };
    let (provider, _source, _raw, readiness) = build_libp2p_provider_source(
        provider_cfg,
        Arc::new(MemoryNarSupplier::new(std::iter::empty::<Vec<u8>>())),
        Arc::new(peer_fabric::AdmitAllPublication),
    )
    .await
    .expect("provider starts");

    let wrong_key = NarHashKey::from_raw_nar(b"declared bytes");
    let actual_bytes = b"different bytes that do not match wrong_key".to_vec();
    let refused = announce_lan_initial_supply(
        Arc::clone(&provider),
        readiness,
        LanInitialAnnounceConfig {
            identity_seed: [32u8; 32],
            ttl_secs: 3600,
            budget: AnnounceBudget::new(Duration::from_secs(5), 20),
            initial_grace_window: Duration::from_millis(200),
            retry_interval: Duration::from_millis(100),
        },
        &[(wrong_key, actual_bytes)],
        &[],
        LanShare::operator_assembled(),
        |_| {},
    )
    .await;

    assert!(
        refused.is_err(),
        "a mis-hashed seed must fail closed immediately and never be deferred"
    );

    drop(provider);
    drop(consume_only);
}
