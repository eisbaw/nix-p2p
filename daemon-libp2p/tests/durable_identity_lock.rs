//! A competing first boot must leave the durable identity and floors untouched.

use daemon_libp2p::resolve_durable_identity_seed;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn sec69_first_boot_respects_the_fabric_state_lock() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("nix-p2p-sec69-{}-{nonce}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // Pause the winning process immediately after acquiring the fabric lock,
    // before it creates any identity, sequence, floor or marker file.
    let lock_path = dir.join(".state.lock");
    let owner = fs::File::create_new(&lock_path).unwrap();
    owner.try_lock().unwrap();
    let seed = [42; 32];
    let contender = resolve_durable_identity_seed(Some(&dir), Some(seed));
    let untouched = fs::read_dir(&dir)
        .unwrap()
        .all(|entry| entry.unwrap().path() == lock_path);
    drop(owner);

    // The same directory must initialize normally once the lock is free.
    let first = resolve_durable_identity_seed(Some(&dir), Some(seed));
    let restart = resolve_durable_identity_seed(Some(&dir), None);
    fs::remove_dir_all(&dir).unwrap();
    assert!(
        contender.is_err(),
        "identity resolver ignored the active state lock"
    );
    assert!(untouched, "contender changed the locked directory");
    assert_eq!(first.unwrap(), seed);
    assert_eq!(restart.unwrap(), seed);
}
