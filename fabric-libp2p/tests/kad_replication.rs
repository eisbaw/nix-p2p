use libp2p::PeerId;
use libp2p_kad::store::{MemoryStore, MemoryStoreConfig, RecordStore};
use libp2p_kad::{Behaviour, Record, RecordKey};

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
