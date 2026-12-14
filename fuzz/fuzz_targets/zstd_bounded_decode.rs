//! The bounded streaming zstd decoder (`/nar/4` zstd bodies, untrusted peer
//! bytes). Invariants: the output never exceeds the cap; and acceptance AND the
//! decoded value are independent of how the wire chunks the stream (the read
//! loop never sees frame boundaries). The first 3 bytes choose cap and chunking.
#![no_main]

use libfuzzer_sys::fuzz_target;
use peer_fabric::BoundedZstdDecoder;

fn decode(stream: &[u8], cap: u64, chunk: usize) -> Option<Vec<u8>> {
    let mut decoder = BoundedZstdDecoder::new(cap).ok()?;
    for piece in stream.chunks(chunk.max(1)) {
        decoder.push(piece).ok()?;
    }
    decoder.finish().ok()
}

fuzz_target!(|data: &[u8]| {
    if data.len() < 3 {
        return;
    }
    let cap = 1 + u64::from(u16::from_le_bytes([data[0], data[1]])) * 4; // 1..=262141
    let chunk = usize::from(data[2]) + 1;
    let stream = &data[3..];
    let whole = decode(stream, cap, stream.len().max(1));
    if let Some(out) = &whole {
        assert!(out.len() as u64 <= cap, "decoded past the output cap");
        assert!(!out.is_empty(), "accepted an empty NAR");
    }
    assert_eq!(whole, decode(stream, cap, chunk), "outcome depends on wire chunking");
});
