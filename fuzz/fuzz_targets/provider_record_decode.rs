//! Coverage-guided twin of peer-fabric `fuzz::fuzz_decode_provider_assertion`:
//! the signed provider-record decode+VERIFY boundary. Arbitrary bytes must not
//! verify (that would be an ed25519 forgery); and if anything ever does verify,
//! its canonical re-encoding must be exactly the input (no malleable encoding of
//! a signed record).
#![no_main]

use libfuzzer_sys::fuzz_target;
use peer_fabric::{ContentKey, NAR_HASH_LEN, decode_provider_assertion, encode_provider_assertion};

fuzz_target!(|bytes: &[u8]| {
    let key = ContentKey::derive_from_signed_nar_hash(&[0x11u8; NAR_HASH_LEN]);
    if let Ok(assertion) = decode_provider_assertion(bytes, &key, 500) {
        let wire = encode_provider_assertion(&assertion).expect("a verified record re-encodes");
        assert_eq!(wire, bytes, "a verified record has a non-canonical encoding");
    }
});
