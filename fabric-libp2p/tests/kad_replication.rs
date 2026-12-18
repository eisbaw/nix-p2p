use libp2p::PeerId;
use libp2p_kad::store::{MemoryStore, MemoryStoreConfig, RecordStore};
use libp2p_kad::{Behaviour, Record, RecordKey};

#[test]
fn security_sec48_normalization_bounds_empty_repeated_and_long_addresses() {
    use libp2p::Multiaddr;
    let peer = PeerId::random();
    let real: Multiaddr = "/ip4/192.0.2.1/tcp/9000".parse().unwrap();
    let mut raw = vec![vec![]; 5000];
    raw.extend(vec![real.to_vec(); 200]);
    let decoded = libp2p_kad::KadPeer::from_wire_addresses(peer, raw).unwrap();
    assert_eq!(decoded.multiaddrs.len(), 1);
    assert!(decoded.multiaddrs.capacity() <= 8);
    assert_eq!(decoded.multiaddrs[0], real.with_p2p(peer).unwrap());

    let raw = (0..64)
        .map(|id| {
            format!("/dns4/{id}.{}.test/tcp/9000", "a".repeat(55))
                .parse::<Multiaddr>()
                .unwrap()
                .to_vec()
        })
        .collect();
    let decoded = libp2p_kad::KadPeer::from_wire_addresses(peer, raw).unwrap();
    assert!(!decoded.multiaddrs.is_empty());
    assert!(decoded.multiaddrs.capacity() <= 8);
    assert!(decoded.multiaddrs.iter().map(Multiaddr::len).sum::<usize>() <= 512);
}

#[test]
fn security_sec68_dial_referrals_share_one_budget_across_live_queries() {
    use libp2p::swarm::{ConnectionId, NetworkBehaviour};
    use libp2p::{Multiaddr, core::Endpoint};

    let peer = PeerId::random();
    let address = |port: u16| {
        format!("/ip4/192.0.2.2/tcp/{port}")
            .parse::<Multiaddr>()
            .unwrap()
    };
    let batch = |base: u16| (base..base + 8).map(address).collect::<Vec<_>>();
    let candidates = |batches, routed| {
        let local = PeerId::random();
        let mut kad = Behaviour::new(local, MemoryStore::new(local));
        kad.concurrent_referrals_for_test(peer, batches);
        if routed {
            kad.add_address(&peer, address(8000));
        }
        kad.handle_pending_outbound_connection(
            ConnectionId::new_unchecked(2),
            Some(peer),
            &[],
            Endpoint::Dialer,
        )
        .unwrap()
    };
    assert_eq!(candidates(vec![batch(9000)], false).len(), 8);
    let routed = candidates(vec![batch(9000), batch(9100)], true);
    assert_eq!(routed[0], address(8000).with_p2p(peer).unwrap());
    let combined = candidates(vec![batch(9000), batch(9100)], false);
    assert_eq!(combined.len(), 8, "one peer dial expanded across queries");
    assert!(combined.iter().map(Multiaddr::len).sum::<usize>() <= 512);
    assert!(routed.len() <= 9);

    // Both replies repeat the routing address and the same seven referrals.
    // A final distinct address must still fit, regardless of query order.
    let duplicates = candidates(vec![batch(8000), batch(8000), vec![address(8008)]], true);
    assert_eq!(duplicates.len(), 9);
    assert_eq!(duplicates[0], address(8000).with_p2p(peer).unwrap());
    for port in 8001..=8008 {
        assert!(duplicates.contains(&address(port).with_p2p(peer).unwrap()));
    }
}

#[test]
fn security_sec45_queued_provider_is_not_sent_after_withdrawal() {
    let local = PeerId::random();
    let mut kad = Behaviour::new(local, MemoryStore::new(local));
    let keys = [RecordKey::new(&[1]), RecordKey::new(&[2])];
    for key in &keys {
        kad.start_providing(key.clone()).unwrap();
    }
    let first = kad.run_providers_for_test().unwrap();
    let second = keys.iter().find(|k| **k != first.key).unwrap();
    kad.stop_providing(second);
    assert!(kad.run_providers_for_test().is_none());
}

#[test]
fn security_sec47_queued_replica_cannot_supersede_a_replacement() {
    let local = PeerId::random();
    let mut kad = Behaviour::new(local, MemoryStore::new(local));
    let keys = [RecordKey::new(&[1]), RecordKey::new(&[2])];
    for key in &keys {
        kad.store_mut()
            .put(Record::new(key.clone(), vec![1]))
            .unwrap();
    }
    let first = kad.run_replication_for_test().unwrap();
    let second = keys.iter().find(|k| **k != first.key).unwrap();
    let replacement = Record::new(second.clone(), vec![2]);
    kad.store_mut().put(replacement.clone()).unwrap();
    if let Some(record) = kad.run_replication_for_test() {
        assert_eq!(record, replacement);
    }
    assert_eq!(*kad.store_mut().get(second).unwrap(), replacement);
}

#[test]
fn security_sec44_rejected_values_cannot_fill_replication_skip_memory() {
    let local = PeerId::random();
    let peer = PeerId::random();
    let store = MemoryStore::with_config(
        local,
        MemoryStoreConfig {
            max_value_bytes: 2048,
            ..Default::default()
        },
    );
    let mut kad = Behaviour::new(local, store);
    for n in 0u32..5000 {
        let mut key = [0u8; 512];
        key[..4].copy_from_slice(&n.to_le_bytes());
        kad.inject_remote_value(peer, Record::new(RecordKey::new(&key), vec![0; 2048]));
    }
    assert_eq!(kad.store_mut().records().count(), 0);
    let (keys, bytes) = kad.replication_skip_usage();
    assert_eq!((keys, bytes), (0, 0));
}

#[test]
fn security_sec44_admitted_replication_hints_are_bounded_and_reset() {
    let local = PeerId::random();
    let peer = PeerId::random();
    let store = MemoryStore::with_config(
        local,
        MemoryStoreConfig {
            max_records: 5000,
            ..Default::default()
        },
    );
    let mut kad = Behaviour::new(local, store);
    for n in 0u32..4097 {
        kad.inject_remote_value(peer, Record::new(RecordKey::new(&n.to_le_bytes()), vec![1]));
    }
    assert_eq!(kad.replication_skip_usage(), (4096, 4096 * 4));
    let record = kad.run_replication_for_test().expect("unskipped replica");
    assert_eq!(record.key, RecordKey::new(&4096u32.to_le_bytes()));
    assert_eq!(kad.replication_skip_usage(), (0, 0));
}

fn referral_work(method: &str, closer: usize, providers: usize) -> (usize, usize) {
    let local = PeerId::random();
    let mut kad = Behaviour::new(local, MemoryStore::new(local));
    let peers: Vec<_> = (0..closer + providers).map(|_| PeerId::random()).collect();
    kad.referral_work_for_test(method, &peers[..closer], &peers[closer..])
}

#[test]
fn security_sec49_one_reply_cannot_schedule_200_failed_dials() {
    let k = libp2p_kad::K_VALUE.get();
    for method in ["find_node", "get_value", "get_providers"] {
        assert_eq!(referral_work(method, 200, 0), (k, k), "{method}");
    }
}

#[test]
fn security_sec49_referral_work_is_bounded_per_list() {
    let k = libp2p_kad::K_VALUE.get();
    // Exhaust both sides of each limit independently. A full valid provider
    // list must remain usable even when the closer-peer list is oversized.
    for closer in 0..=k + 2 {
        for providers in 0..=k + 2 {
            let expected = closer.min(k) + providers.min(k);
            assert_eq!(
                referral_work("get_providers", closer, providers),
                (expected, expected),
                "{closer} closer peers, {providers} providers"
            );
        }
    }
}

#[test]
fn security_sec49_self_and_duplicate_referrals_do_not_consume_slots() {
    let k = libp2p_kad::K_VALUE.get();
    for limit in [3, k + 1] {
        let local = PeerId::random();
        let mut config = libp2p_kad::Config::new(libp2p::StreamProtocol::new("/test/kad"));
        config.set_replication_factor(limit.try_into().unwrap());
        let mut kad = Behaviour::with_config(local, MemoryStore::new(local), config);
        let referrals = |count| {
            let mut list = vec![local, PeerId::random()];
            list.push(list[1]);
            list.extend((0..count).map(|_| PeerId::random()));
            list
        };
        let work = kad.referral_work_for_test("get_providers", &referrals(k), &referrals(limit));
        assert_eq!(work, (k + limit, k + limit));
    }
}

mod security_sec51 {
    use libp2p::{Multiaddr, identity::Keypair};
    use libp2p_kad::{ConnectionType, K_VALUE, KadPeer, KadResponseMsg, Record, RecordKey};

    // Simulate ordinary routing entries accumulated over successive port changes.
    fn peers(start: u8, ports: u16) -> Vec<KadPeer> {
        (start..start + K_VALUE.get() as u8)
            .map(|id| {
                let node_id = Keypair::ed25519_from_bytes([id; 32])
                    .unwrap()
                    .public()
                    .to_peer_id();
                let multiaddrs = (9000..9000 + ports)
                    .map(|port| {
                        format!("/ip4/192.0.2.{id}/tcp/{port}")
                            .parse::<Multiaddr>()
                            .unwrap()
                            .with_p2p(node_id)
                            .unwrap()
                    })
                    .collect();
                KadPeer {
                    node_id,
                    multiaddrs,
                    connection_ty: ConnectionType::Connected,
                }
            })
            .collect()
    }

    fn assert_usable(expected: &[KadPeer], actual: &[KadPeer]) {
        assert_eq!(expected.len(), actual.len());
        for (original, received) in expected.iter().zip(actual) {
            assert_eq!(original.node_id, received.node_id);
            assert!(!received.multiaddrs.is_empty());
            assert!(
                received
                    .multiaddrs
                    .iter()
                    .all(|a| original.multiaddrs.contains(a))
            );
        }
    }

    #[test]
    fn find_node_reply_fits_after_port_churn() {
        let expected = peers(1, 16);
        let response = KadResponseMsg::FindNode {
            closer_peers: expected.clone(),
        };
        let KadResponseMsg::FindNode { closer_peers } = response.roundtrip_for_test() else {
            panic!("wrong reply");
        };
        assert_usable(&expected, &closer_peers);
    }

    #[test]
    fn provider_reply_fits_without_losing_providers() {
        let expected = peers(40, 8);
        let response = KadResponseMsg::GetProviders {
            closer_peers: peers(1, 16),
            provider_peers: expected.clone(),
        };
        let KadResponseMsg::GetProviders { provider_peers, .. } = response.roundtrip_for_test()
        else {
            panic!("wrong reply");
        };
        assert_usable(&expected, &provider_peers);
        assert!(provider_peers.iter().all(|p| p.multiaddrs.len() == 8));
    }

    #[test]
    fn small_replies_are_unchanged_and_record_survives_tight_limits() {
        let small = KadResponseMsg::FindNode {
            closer_peers: peers(1, 2),
        };
        assert_eq!(small.clone().roundtrip_for_test(), small);
        let closer_peers = peers(1, 3);
        for size in [120, 127, 128, 129, 256] {
            let expected = Record::new(RecordKey::new(&[1; 32]), vec![7; size]);
            for extra in [48, 96, 128, 256, 512, 1024] {
                let response = KadResponseMsg::GetValue {
                    closer_peers: closer_peers.clone(),
                    record: Some(expected.clone()),
                };
                let KadResponseMsg::GetValue { record, .. } =
                    response.roundtrip_with_limit_for_test(size + extra)
                else {
                    panic!("wrong reply");
                };
                assert_eq!(record.as_ref(), Some(&expected));
            }
        }
    }

    #[test]
    fn get_value_reply_fits_without_losing_record() {
        let expected = Record::new(RecordKey::new(&[1; 32]), vec![7; 256]);
        let response = KadResponseMsg::GetValue {
            closer_peers: peers(1, 16),
            record: Some(expected.clone()),
        };
        let KadResponseMsg::GetValue { record, .. } = response.roundtrip_for_test() else {
            panic!("wrong reply");
        };
        assert_eq!(record, Some(expected));
    }
}
