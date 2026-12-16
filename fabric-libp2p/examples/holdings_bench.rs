//! TASK-335: exact sorted fingerprints vs Bloom filter for the LAN holdings exchange.
//!
//! For each holdings size: full message bytes on the wire, receiver memory, time to build
//! and encode the full message, time to compute and apply a 1% delta, probe latency
//! (hits and misses), and the observed false-positive rate over 1M absent items. Also times
//! listing `--store-dir` (default /nix/store) the way the daemon's store index does.
//!
//! `cargo run --release -p fabric-libp2p --example holdings_bench -- [--sizes 182,10000]`
//! Integer output only (ns, bytes, parts per million).

use std::time::Instant;

use fabric_libp2p::PeerId;
use fabric_libp2p::holdings::{
    HoldingsEncoding, HoldingsPublisher, LocalHoldings, MAX_HOLDINGS_MESSAGE, MAX_HOLDINGS_PEERS,
    PeerHoldings, nar_fingerprint, store_fingerprint,
};

fn store_hash(i: u64) -> String {
    // A deterministic 32-char nixbase32 string per index.
    const ALPHABET: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";
    let digest = blake3::hash(&i.to_be_bytes());
    digest.as_bytes()[..32]
        .iter()
        .map(|b| ALPHABET[(*b & 31) as usize] as char)
        .collect()
}

fn holdings(range: std::ops::Range<u64>) -> LocalHoldings {
    let mut out = LocalHoldings::default();
    for i in range {
        out.store.insert(store_fingerprint(&store_hash(i)));
        out.nar
            .insert(nar_fingerprint(blake3::hash(&i.to_le_bytes()).as_bytes()));
    }
    // A quiet store: the bench measures the full-store shape, not a mid-build churn.
    out.store_quiet = true;
    out
}

fn median(mut v: Vec<u128>) -> u128 {
    v.sort_unstable();
    v[(v.len() - 1) / 2]
}

fn bench(encoding: HoldingsEncoding, n: u64) {
    let peer = PeerId::random();
    let snapshot = holdings(0..n);
    // Build + encode the full message (median of 5).
    let mut build_ns = Vec::new();
    let mut bytes = Vec::new();
    for _ in 0..5 {
        let mut publisher = HoldingsPublisher::new(encoding);
        let started = Instant::now();
        publisher.update(snapshot.clone());
        bytes = publisher.full().encode();
        build_ns.push(started.elapsed().as_nanos());
    }
    let mut publisher = HoldingsPublisher::new(encoding);
    publisher.update(snapshot.clone());
    let _ = publisher.full();
    let receiver = PeerHoldings::with_ceilings(
        // The bench measures sizes up to the message bound; a shipped receiver refuses
        // sets past its retained-set ceiling by design.
        MAX_HOLDINGS_MESSAGE,
        MAX_HOLDINGS_MESSAGE * MAX_HOLDINGS_PEERS,
    );
    let started = Instant::now();
    let message = fabric_libp2p::holdings::HoldingsMessage::decode(&bytes).expect("decode");
    let acked = receiver.apply(peer, message);
    let apply_full_ns = started.elapsed().as_nanos();
    let (_, memory) = receiver.footprint();

    // A 1% churn delta: drop the first 0.5%, add 0.5% new.
    let churn = (n / 200).max(1);
    let next = holdings(churn..n + churn);
    let started = Instant::now();
    publisher.update(next);
    let delta = publisher.message_for(acked).expect("changed");
    let delta_bytes = delta.encode();
    let delta_build_ns = started.elapsed().as_nanos();
    let delta_kind = match delta {
        fabric_libp2p::holdings::HoldingsMessage::Full { .. } => "full",
        fabric_libp2p::holdings::HoldingsMessage::Delta { .. } => "delta",
    };
    let started = Instant::now();
    let message = fabric_libp2p::holdings::HoldingsMessage::decode(&delta_bytes).expect("decode");
    receiver.apply(peer, message);
    let delta_apply_ns = started.elapsed().as_nanos();

    // Probes: hits over held items, misses over 1M absent ones (the FP rate).
    let held: Vec<String> = (churn..n + churn).map(store_hash).collect();
    let started = Instant::now();
    let mut hits = 0u64;
    for hash in &held {
        hits += u64::from(receiver.may_hold_store(&peer, hash) == Some(true));
    }
    let hit_probe_ns = started.elapsed().as_nanos() / held.len() as u128;
    assert_eq!(hits, held.len() as u64, "no false negatives");
    let absent = 1_000_000u64;
    let started = Instant::now();
    let mut false_positives = 0u64;
    for i in 0..absent {
        false_positives +=
            u64::from(receiver.may_hold_store(&peer, &store_hash(10_000_000 + i)) == Some(true));
    }
    let miss_probe_ns = started.elapsed().as_nanos() / absent as u128;
    println!(
        "{encoding:<6?} n={n:>7} full_bytes={:>8} memory_bytes={memory:>8} build_encode_ns={:>10} \
         apply_full_ns={apply_full_ns:>10} delta({delta_kind})_bytes={:>7} delta_build_ns={delta_build_ns:>9} \
         delta_apply_ns={delta_apply_ns:>9} probe_hit_ns={hit_probe_ns:>5} probe_miss_ns={miss_probe_ns:>5} \
         false_positive_ppm={:>6}",
        bytes.len(),
        median(build_ns),
        delta_bytes.len(),
        false_positives * 1_000_000 / absent,
    );
}

fn time_store_listing(dir: &str) {
    let started = Instant::now();
    let Ok(entries) = std::fs::read_dir(dir) else {
        println!("store listing: cannot read {dir}");
        return;
    };
    let mut names = std::collections::HashMap::new();
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str()
            && let Some((hash, _)) = name.split_once('-')
            && fabric_libp2p::metadata::valid_store_hash(hash)
        {
            names.insert(hash.to_owned(), name.to_owned());
        }
    }
    println!(
        "store listing: {dir} entries_indexed={} elapsed_ns={}",
        names.len(),
        started.elapsed().as_nanos()
    );
}

fn main() {
    let mut sizes = vec![28u64, 182, 496, 10_000, 50_000, 150_000];
    let mut store_dir = "/nix/store".to_owned();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sizes" => {
                sizes = args
                    .next()
                    .expect("--sizes a,b,c")
                    .split(',')
                    .map(|s| s.parse().expect("integer size"))
                    .collect();
            }
            "--store-dir" => store_dir = args.next().expect("--store-dir DIR"),
            other => panic!("unknown argument {other}"),
        }
    }
    for n in sizes {
        for encoding in [HoldingsEncoding::Exact, HoldingsEncoding::Bloom] {
            bench(encoding, n);
        }
    }
    time_store_listing(&store_dir);
}
