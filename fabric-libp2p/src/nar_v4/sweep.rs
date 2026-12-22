//! TASK-554. Check the actual emitted bytes before trusting compression timings.
use super::*;
use lz4::block::{CompressionMode, compress};

fn sweep_body(
    raw: &[u8],
    outboard: &PreOrderOutboard<Vec<u8>>,
    codec: WireCodec,
    level: i32,
) -> Vec<u8> {
    let mut body = Vec::new();
    let (_, size, wire) = encode_validated(raw, outboard, &mut body, codec, level).unwrap();
    assert_eq!(size, raw.len() as u64);
    assert_eq!(wire, body.len() as u64);
    body.extend_from_slice(COMPLETE_MARKER);
    body
}

#[test]
fn sweep_honors_requested_lz4_acceleration() {
    // One leaf has no parent proof, so compare directly with the block API.
    let raw: Vec<u8> = (0..65536u32)
        .map(|i| ((i * 13 + i / 197) % 251) as u8)
        .collect();
    let outboard = create_outboard(&mut io::Cursor::new(&raw), raw.len() as u64).unwrap();
    for level in [4, 1, 16] {
        let body = sweep_body(&raw, &outboard, WireCodec::Lz4, level);
        let expected = compress(&raw, Some(CompressionMode::FAST(level)), false).unwrap();
        assert_eq!(
            u32::from_le_bytes(body[..4].try_into().unwrap()) as usize,
            expected.len(),
            "LZ4 acceleration {level}"
        );
        assert_eq!(body.len(), 4 + expected.len() + COMPLETE_MARKER.len());
        assert!(
            body[4..4 + expected.len()] == expected,
            "LZ4 acceleration {level}"
        );
    }
}

#[test]
fn sweep_preserves_short_final_leaf() {
    let raw = vec![0x6a; BAO_BLOCK_SIZE.bytes() + 13];
    let outboard = create_outboard(&mut io::Cursor::new(&raw), raw.len() as u64).unwrap();
    for (codec, level) in [
        (WireCodec::Raw, 0),
        (WireCodec::Lz4, 4),
        (WireCodec::Zstd, -3),
    ] {
        let body = sweep_body(&raw, &outboard, codec, level);
        let mut decoded = Vec::new();
        decode_verified(
            &mut io::Cursor::new(body),
            outboard.root,
            raw.len() as u64,
            codec,
            |leaf| {
                decoded.extend_from_slice(&leaf);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(raw, decoded);
    }
}
