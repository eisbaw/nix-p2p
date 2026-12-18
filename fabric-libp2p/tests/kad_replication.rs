use libp2p::PeerId;
use libp2p_kad::store::{MemoryStore, MemoryStoreConfig, RecordStore};
use libp2p_kad::{Behaviour, Record, RecordKey};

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
    assert!(
        keys <= 4096 && bytes <= 4096 * 64,
        "retained {keys} keys, {bytes} bytes"
    );
}
