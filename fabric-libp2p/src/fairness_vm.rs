//! TASK-548. One isolated VM, three independent Noise-authenticated TCP swarms.
//! Only the supplier is synthetic. Requests, admission and transfer use production code.
use super::*;
use futures::AsyncWriteExt;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::time::{sleep, timeout};

fn node(seed: u8) -> Node {
    Node::start(
        NodeConfig::new([seed; 32])
            .with_network_scope("fairness-vm")
            .with_relay_server(false),
    )
    .unwrap()
}

async fn connect(client: &Node, provider: PeerId, address: &Multiaddr) {
    client
        .handle
        .connect_direct(
            provider,
            vec![address.clone()],
            Duration::from_secs(5),
            false,
        )
        .await
        .expect("fresh authenticated connection");
}

async fn wait_for(condition: impl Fn() -> bool) {
    timeout(Duration::from_secs(3), async {
        while !condition() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("capacity state did not converge");
}

async fn fetch(client: &Node, provider: PeerId, body: &[u8], limit: Duration) -> Duration {
    let now = Instant::now();
    let result = timeout(
        limit,
        client.handle.fetch_nar_streaming(
            provider,
            Blake3Digest::from_raw_nar(body),
            None,
            limit,
            limit,
        ),
    )
    .await;
    assert!(
        matches!(&result, Ok(Ok(actual)) if actual == body),
        "healthy NAR excluded"
    );
    now.elapsed()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated NixOS test via just security-fairness"]
async fn healthy_nar_during_abuse() {
    const LIMIT: u64 = 32;
    let provider = node(1);
    let good = node(2);
    let live = Arc::new(AtomicU64::new(0));
    let body = vec![0x51; 128 * 1024];
    let gate = Arc::new(
        ServeGate::new(
            peer_fabric::ServeBudget {
                max_nar_bytes_uncompressed_nar: 1 << 20,
                max_inflight_bytes_uncompressed_nar: 1 << 24,
                max_serve_duration: Duration::from_secs(20),
            },
            Arc::new(nar::MemoryNarSupplier::new([body.clone()])),
            proc_supervisor::TaskSupervisorHandle::disconnected(),
        )
        .with_serve_concurrency(LIMIT, live.clone()),
    );
    provider.handle.install_serve(gate.clone()).await;
    provider
        .handle
        .listen("/ip4/127.0.0.1/tcp/0".parse().unwrap())
        .await
        .unwrap();
    let address = provider
        .handle
        .listen_addrs()
        .await
        .into_iter()
        .next()
        .unwrap();
    connect(&good, provider.peer_id, &address).await;
    let baseline = fetch(&good, provider.peer_id, &body, Duration::from_secs(3)).await;
    let bound = (baseline * 8 + Duration::from_millis(500)).min(Duration::from_secs(2));
    wait_for(|| live.load(Ordering::Acquire) == 0).await;
    for round in 0..3 {
        // Redial with the same identity after every disconnect.
        let abusive = node(3);
        connect(&abusive, provider.peer_id, &address).await;
        let mut control = abusive.handle.control.clone();
        let before = gate.counters().declined_concurrency;
        let mut streams = Vec::new();
        for _ in 0..LIMIT {
            let mut stream = control
                .open_stream(provider.peer_id, abusive.handle.nar_protocol.clone())
                .await
                .expect("negotiate attacker stream");
            // Negotiation succeeded. Refused streams can close during this write.
            let _ = stream.write_all(&[0x01]).await;
            let _ = stream.flush().await;
            streams.push(stream);
        }
        wait_for(|| {
            // A rejected stream briefly holds a global permit during admission.
            let declined = gate.counters().declined_concurrency - before;
            matches!(
                (live.load(Ordering::Acquire), declined),
                (25, 7) | (LIMIT, 0)
            )
        })
        .await;
        let occupied = live.load(Ordering::Acquire);
        println!("round={round} attack occupied={occupied}");
        let elapsed = fetch(&good, provider.peer_id, &body, bound).await;
        assert_eq!(occupied, 25, "attacker must exercise full per-peer limit");
        assert!(
            live.load(Ordering::Acquire) >= occupied,
            "attack ended during control"
        );
        assert!(gate.counters().declined_concurrency >= before + 7);
        println!(
            "round={round} baseline={baseline:?} loaded={elapsed:?} bound={bound:?} occupied={occupied}"
        );
        drop(streams);
        drop(control);
        let id = abusive.peer_id;
        drop(abusive);
        wait_for(|| live.load(Ordering::Acquire) == 0).await;
        timeout(Duration::from_secs(5), async {
            while provider.handle.is_connected(id).await {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("attacker connection survived teardown");
    }
    fetch(&good, provider.peer_id, &body, Duration::from_secs(3)).await;
    wait_for(|| live.load(Ordering::Acquire) == 0).await;
    assert_eq!(gate.counters().admitted, 5);
}
