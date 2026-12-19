//! Coverage-guided fuzz target for LAN wire codecs:
//!   * `fabric_libp2p::holdings::HoldingsMessage::decode` (v2/v3 Exact & Bloom)
//!   * `peer_fabric::decode_provider_assertion` (signed ProviderRecord/withdrawal)
//!   * `daemon_core::claim` decode family
//!   * `/nar/4` response header + Bao framing decode + wire accounting
//!   * `fabric_libp2p::metadata::valid_store_hash`
//!
//! Invariants: never panics, bounded memory, malformed inputs return `Err`, and
//! accepted wire messages roundtrip cleanly.
#![no_main]

use daemon_core::claim::{
    decode_batch_hold_query, decode_batch_hold_response, decode_claim, decode_hold_query,
    decode_hold_response, encode_batch_hold_query, encode_batch_hold_response, encode_claim,
    encode_hold_query, encode_hold_response,
};
use fabric_libp2p::NarV4WireAccounting;
use fabric_libp2p::fuzz_support::{decode_nar_v4_bao, parse_nar_v4_header};
use fabric_libp2p::holdings::{
    HoldingsDelta, HoldingsMessage, HoldingsSet, MAX_HOLDINGS_MESSAGE, PeerHoldings,
    StoreGainObserver,
};
use fabric_libp2p::metadata::valid_store_hash;
use libfuzzer_sys::fuzz_target;
use peer_fabric::{
    ACCEPT_RAW, ACCEPT_RAW_AND_ZSTD, ACCEPT_ZSTD, ContentKey, NAR_HASH_LEN, SignedNarSize,
    WireCodec, decode_provider_assertion, encode_provider_assertion,
};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

fn check_holdings_set(set: &HoldingsSet, input_len: usize) {
    assert!(
        set.memory_bytes() <= input_len,
        "decoded holdings set exceeded input byte length"
    );
    match set {
        HoldingsSet::Exact(items) => {
            assert!(
                items.windows(2).all(|w| w[0] < w[1]),
                "accepted exact holdings set is not strictly sorted"
            );
        }
        HoldingsSet::Bloom { hashes, words } => {
            assert!(
                (1..=32).contains(hashes),
                "accepted Bloom filter has out-of-range hash count {hashes}"
            );
            assert!(!words.is_empty(), "accepted empty Bloom word vector");
        }
    }
    let _ = set.contains(0);
    let _ = set.contains(u64::MAX);
}

// Use small overlapping domains to exercise cancellations, repeated adds and
// genuine gains without waiting for a random input to encode two legal frames.
fn check_exact_store_gain(bytes: &[u8]) {
    #[derive(Default)]
    struct Gains(Mutex<Vec<u64>>);
    impl StoreGainObserver for Gains {
        fn store_gained(&self, added: &[u64]) {
            self.0.lock().unwrap().extend_from_slice(added);
        }
        fn store_gained_unknown(&self) {
            panic!("an exact delta must not invalidate unrelated entries");
        }
    }

    let mut before = BTreeSet::new();
    let mut delta = HoldingsDelta::default();
    for &byte in bytes.iter().take(128) {
        let item = u64::from(byte & 31);
        if byte & 32 != 0 {
            before.insert(item);
        }
        if byte & 64 != 0 {
            delta.store_added.push(item);
        }
        if byte & 128 != 0 {
            delta.store_removed.push(item);
        }
    }
    let mut after = before.clone();
    after.extend(delta.store_added.iter().copied());
    for removed in &delta.store_removed {
        after.remove(removed);
    }
    let receiver = PeerHoldings::default();
    let peer =
        fabric_libp2p::PeerId::from_bytes(&[&[0x12, 0x20][..], &[0x42; 32]].concat()).unwrap();
    let initial = HoldingsMessage::Full {
        generation: 1,
        store_quiet: false,
        store: HoldingsSet::Exact(before.iter().copied().collect()),
        nar: HoldingsSet::Exact(vec![]),
        custom: HoldingsSet::Exact(vec![]),
    };
    assert_eq!(receiver.apply(peer, initial), 1);
    let gains = Arc::new(Gains::default());
    receiver.set_store_gain_observer(gains.clone());
    let wire = HoldingsMessage::Delta {
        generation: 2,
        base: 1,
        store_quiet: false,
        delta,
    }
    .encode();
    assert_eq!(
        receiver.apply(peer, HoldingsMessage::decode(&wire).unwrap()),
        2
    );
    let mut actual = gains.0.lock().unwrap();
    actual.sort_unstable();
    assert_eq!(
        *actual,
        after.difference(&before).copied().collect::<Vec<_>>()
    );
}

fuzz_target!(|data: &[u8]| {
    let Some((&selector, bytes)) = data.split_first() else {
        return;
    };

    match selector % 8 {
        // 0: LAN holdings v2/v3 Exact & Bloom wire codec.
        0 => {
            check_exact_store_gain(bytes);
            if let Ok(msg) = HoldingsMessage::decode(bytes) {
                assert!(
                    bytes.len() <= MAX_HOLDINGS_MESSAGE,
                    "accepted holdings message over size ceiling"
                );
                assert_ne!(msg.generation(), 0, "accepted reserved generation 0");
                if let HoldingsMessage::Full {
                    store, nar, custom, ..
                } = &msg
                {
                    check_holdings_set(store, bytes.len());
                    check_holdings_set(nar, bytes.len());
                    check_holdings_set(custom, bytes.len());
                }
                let wire = msg.encode();
                let roundtrip = HoldingsMessage::decode(&wire)
                    .expect("an accepted holdings message must re-decode");
                assert_eq!(roundtrip, msg, "holdings roundtrip changed message");

                // Trailing bytes must always be rejected.
                let mut trailing = wire;
                trailing.push(0);
                assert!(
                    HoldingsMessage::decode(&trailing).is_err(),
                    "holdings decode accepted trailing bytes"
                );
            }
        }
        // 1: Signed ProviderRecord / ProviderWithdrawal wire decode + ed25519 verify.
        1 => {
            let key = ContentKey::derive_from_signed_nar_hash(&[0x11u8; NAR_HASH_LEN]);
            if let Ok(assertion) = decode_provider_assertion(bytes, &key, 500) {
                let wire =
                    encode_provider_assertion(&assertion).expect("verified record re-encodes");
                assert_eq!(wire, bytes, "verified record has non-canonical encoding");
            }
        }
        // 2..=6: Claim / hold-query / hold-response / batch wire decoders.
        2 => {
            if let Ok(v) = decode_claim(bytes) {
                let wire = encode_claim(&v).expect("accepted claim re-encodes");
                assert_eq!(decode_claim(&wire).expect("re-decodes"), v);
            }
        }
        3 => {
            if let Ok(v) = decode_hold_query(bytes) {
                let wire = encode_hold_query(&v).expect("accepted hold query re-encodes");
                assert_eq!(decode_hold_query(&wire).expect("re-decodes"), v);
            }
        }
        4 => {
            if let Ok(v) = decode_hold_response(bytes) {
                let wire = encode_hold_response(&v).expect("accepted hold response re-encodes");
                assert_eq!(decode_hold_response(&wire).expect("re-decodes"), v);
            }
        }
        5 => {
            if let Ok(v) = decode_batch_hold_query(bytes) {
                let wire = encode_batch_hold_query(&v).expect("accepted batch query re-encodes");
                assert_eq!(decode_batch_hold_query(&wire).expect("re-decodes"), v);
            }
        }
        6 => {
            let keys_asked = usize::from(selector / 8);
            if let Ok(v) = decode_batch_hold_response(bytes, keys_asked) {
                let wire =
                    encode_batch_hold_response(&v).expect("accepted batch response re-encodes");
                assert_eq!(
                    decode_batch_hold_response(&wire, keys_asked).expect("re-decodes"),
                    v
                );
            }
        }
        // 7: /nar/4 header + Bao body framing + wire accounting + metadata store hash.
        _ => {
            if let Ok(s) = std::str::from_utf8(bytes) {
                if valid_store_hash(s) {
                    assert_eq!(s.len(), 32);
                    assert!(s.is_ascii());
                }
            }
            let accept = match (selector >> 3) % 5 {
                3 => peer_fabric::ACCEPT_RAW_AND_LZ4,
                0 => ACCEPT_RAW,
                1 => ACCEPT_ZSTD,
                2 => ACCEPT_RAW_AND_ZSTD,
                _ => 0,
            };
            let expected_size = if selector & 0x20 != 0 && bytes.len() >= 8 {
                Some(SignedNarSize::from_verified_narinfo(u64::from_le_bytes(
                    bytes[..8].try_into().expect("8 bytes"),
                )))
            } else {
                None
            };
            let root = [0x22u8; 32];
            if let Ok((codec, raw_size, consumed)) =
                parse_nar_v4_header(bytes, expected_size, accept)
            {
                assert_eq!(consumed, 10, "STATUS_NAR header must consume 10 bytes");
                let codec_bit = match codec {
                    WireCodec::Raw => ACCEPT_RAW,
                    WireCodec::Zstd => ACCEPT_ZSTD,
                    WireCodec::Lz4 => peer_fabric::ACCEPT_LZ4,
                };
                assert_ne!(
                    accept & codec_bit,
                    0,
                    "accepted codec was not offered by accept mask"
                );
                if let Some(expected) = expected_size {
                    assert_eq!(
                        raw_size,
                        expected.get(),
                        "accepted raw_size disagreed with expected"
                    );
                }
                let _ = decode_nar_v4_bao(&bytes[consumed..], root, raw_size, codec);
                if let Ok(acct) = NarV4WireAccounting::from_response_protocol_bytes(
                    raw_size,
                    codec,
                    bytes.len() as u64,
                ) {
                    acct.validate()
                        .expect("constructed NarV4WireAccounting must validate");
                }
            }
            // Direct Bao decode over bounded raw sizes so fuzzer reaches leaf/proof
            // branches without first guessing a 10-byte STATUS_NAR header.
            if bytes.len() >= 3 {
                let raw_size = u64::from(u16::from_le_bytes([bytes[0], bytes[1]])) * 4;
                let codec = match bytes[2] % 3 {
                    0 => WireCodec::Raw,
                    1 => WireCodec::Zstd,
                    _ => WireCodec::Lz4,
                };
                let _ = decode_nar_v4_bao(&bytes[3..], root, raw_size, codec);
            }
        }
    }
});
