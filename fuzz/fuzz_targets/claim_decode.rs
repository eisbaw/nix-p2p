//! The p2p claim / hold-query / hold-response wire decoders (untrusted peer
//! bytes, daemon-core `claim`). Invariant beyond no-panic: whatever a decoder
//! ACCEPTS re-encodes, and the re-encoding decodes to the SAME value - an
//! accepted message never changes meaning across a relay hop.
#![no_main]

use daemon_core::claim::{
    decode_batch_hold_query, decode_batch_hold_response, decode_claim, decode_hold_query,
    decode_hold_response, encode_batch_hold_query, encode_batch_hold_response, encode_claim,
    encode_hold_query, encode_hold_response,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // The first byte picks the decoder (and the batch key count), so one target's
    // coverage map spans every claim-family decoder.
    let Some((&selector, bytes)) = data.split_first() else {
        return;
    };
    match selector % 5 {
        0 => {
            if let Ok(v) = decode_claim(bytes) {
                let wire = encode_claim(&v).expect("an accepted claim re-encodes");
                assert_eq!(decode_claim(&wire).expect("re-decodes"), v);
            }
        }
        1 => {
            if let Ok(v) = decode_hold_query(bytes) {
                let wire = encode_hold_query(&v).expect("an accepted hold query re-encodes");
                assert_eq!(decode_hold_query(&wire).expect("re-decodes"), v);
            }
        }
        2 => {
            if let Ok(v) = decode_hold_response(bytes) {
                let wire = encode_hold_response(&v).expect("an accepted hold response re-encodes");
                assert_eq!(decode_hold_response(&wire).expect("re-decodes"), v);
            }
        }
        3 => {
            if let Ok(v) = decode_batch_hold_query(bytes) {
                let wire = encode_batch_hold_query(&v).expect("an accepted batch query re-encodes");
                assert_eq!(decode_batch_hold_query(&wire).expect("re-decodes"), v);
            }
        }
        _ => {
            let keys_asked = usize::from(selector / 5);
            if let Ok(v) = decode_batch_hold_response(bytes, keys_asked) {
                let wire =
                    encode_batch_hold_response(&v).expect("an accepted batch response re-encodes");
                assert_eq!(
                    decode_batch_hold_response(&wire, keys_asked).expect("re-decodes"),
                    v
                );
            }
        }
    }
});
