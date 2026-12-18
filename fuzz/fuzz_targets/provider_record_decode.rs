//! Coverage-guided twin of peer-fabric `fuzz::fuzz_decode_provider_assertion`:
//! the signed provider-record decode+VERIFY boundary. Arbitrary bytes must not
//! verify (that would be an ed25519 forgery); and if anything ever does verify,
//! its canonical re-encoding must be exactly the input (no malleable encoding of
//! a signed record).
#![no_main]

use libfuzzer_sys::fuzz_target;
use peer_fabric::{ContentKey, NAR_HASH_LEN, decode_provider_assertion, encode_provider_assertion};

// Exercise restart admission even when the input is not a signed record.
// Compare the production hash table against eight independent counters.
fn check_restart_guards(bytes: &[u8]) {
    let Some((&now, tail)) = bytes.split_first() else {
        return;
    };
    let Some((&cap, records)) = tail.split_first() else {
        return;
    };
    let cap = usize::from(cap % 9);
    let mut guards = [(0_u8, 0_u8); 8];
    let mut entries = Vec::new();
    for row in records.chunks_exact(3).take(64) {
        let id = row[0] % 8;
        let guard = &mut guards[usize::from(id)];
        guard.0 = guard.0.max(row[1]);
        guard.1 = guard.1.max(row[2]);
        entries.push((
            ContentKey::from_bytes([id; 32]),
            u64::from(row[1]),
            u64::from(row[2]),
        ));
    }
    let live = fabric_libp2p::fuzz_support::sweep_and_cap_seqs(entries, u64::from(now), cap);
    let expected = guards.iter().filter(|g| g.1 > now).count();
    if expected > cap {
        assert!(live.is_err());
        return;
    }
    let live = live.unwrap();
    assert_eq!(live.len(), expected);
    for (id, (seq, expiry)) in (0u8..).zip(guards) {
        if expiry > now {
            assert!(live.contains(&(
                ContentKey::from_bytes([id; 32]),
                u64::from(seq),
                u64::from(expiry)
            )));
        }
    }
}

fuzz_target!(|bytes: &[u8]| {
    check_restart_guards(bytes);
    let key = ContentKey::derive_from_signed_nar_hash(&[0x11u8; NAR_HASH_LEN]);
    if let Ok(assertion) = decode_provider_assertion(bytes, &key, 500) {
        let wire = encode_provider_assertion(&assertion).expect("a verified record re-encodes");
        assert_eq!(
            wire, bytes,
            "a verified record has a non-canonical encoding"
        );
    }
});
