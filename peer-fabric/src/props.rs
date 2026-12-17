//! Fast-loop PROPERTY tests for peer-fabric's pure codecs (lowercase hex and the
//! bounded zstd stream codec). These are NOT `#[ignore]`: they run in `just test`
//! at a FIXED seed (deterministic, flake-safe - see daemon-core `prop_support` for
//! the two-mode rationale) and in `just prop` at a FREE seed + many cases.
//!
//! Every property states an invariant that a plausible regression breaks, not
//! merely "does not panic":
//!
//! * hex: encode/decode round-trips; decode is CANONICAL (any accepted string is
//!   exactly the re-encoding of its value, so uppercase/mixed case never decodes);
//!   fixed- and variable-width decoders agree.
//! * zstd: the decoded value is INDEPENDENT of how the compressed stream is split
//!   into wire chunks (the read loop never sees frame boundaries); every strict
//!   prefix of a frame fails closed; a trailing byte fails closed; the output cap
//!   is exact (`cap = len` accepts, `cap = len - 1` aborts); the block-wise
//!   streaming encoder produces a frame the bounded decoder reproduces exactly.

#![cfg(test)]

use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};

use crate::codec::{BoundedZstdDecoder, DecodeError, StreamingZstdEncoder, compress_zstd};
use crate::hexfmt;

/// Fixed seed + 64 cases by default (fast loop); `PROPTEST_FREE_SEED` +
/// `PROPTEST_CASES` for `just prop` exploration. Same policy as daemon-core's
/// `prop_support::runner` (which documents it in full).
pub(crate) fn runner() -> TestRunner {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|raw| raw.parse::<u32>().ok())
        .unwrap_or(64);
    let config = Config {
        cases,
        failure_persistence: None,
        ..Config::default()
    };
    if std::env::var_os("PROPTEST_FREE_SEED").is_some() {
        TestRunner::new(config)
    } else {
        TestRunner::new_with_rng(config, TestRng::deterministic_rng(RngAlgorithm::ChaCha))
    }
}

// ---------------------------------------------------------------- hex ------

#[test]
fn prop_hex_round_trips_and_is_lowercase() {
    runner()
        .run(&prop::collection::vec(any::<u8>(), 0..96), |bytes| {
            let hex = hexfmt::encode(&bytes);
            prop_assert_eq!(hex.len(), bytes.len() * 2);
            prop_assert!(hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
            prop_assert_eq!(hexfmt::decode_var(&hex).unwrap(), bytes.clone());
            if bytes.len() == 32 {
                let fixed: [u8; 32] = hexfmt::decode_fixed(&hex).unwrap();
                prop_assert_eq!(fixed.to_vec(), bytes);
            }
            Ok(())
        })
        .unwrap();
}

/// Strings drawn from an alphabet that mixes valid lowercase hex with the
/// near-miss characters a sloppy decoder admits (uppercase, `g`, whitespace,
/// a multi-byte char).
fn hexish_string() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop::sample::select(vec![
            "0", "1", "7", "9", "a", "c", "f", "A", "F", "g", " ", "x", "\u{e9}",
        ]),
        0..70,
    )
    .prop_map(|parts| parts.concat())
}

#[test]
fn prop_hex_decode_is_canonical() {
    runner()
        .run(&hexish_string(), |s| {
            // Any ACCEPTED string must be exactly the canonical encoding of its value:
            // exactly one string encodes each value (the frozen wire-comparison rule).
            if let Ok(bytes) = hexfmt::decode_var(&s) {
                prop_assert_eq!(hexfmt::encode(&bytes), s.clone());
            }
            // Fixed-width decode agrees with variable-width decode at its width.
            match (hexfmt::decode_fixed::<4>(&s), hexfmt::decode_var(&s)) {
                (Ok(fixed), Ok(var)) => prop_assert_eq!(fixed.to_vec(), var),
                (Ok(_), Err(e)) => prop_assert!(false, "fixed accepted what var rejected: {e}"),
                (Err(_), Ok(var)) => prop_assert_ne!(var.len(), 4),
                (Err(_), Err(_)) => {}
            }
            Ok(())
        })
        .unwrap();
}

// --------------------------------------------------------------- zstd ------

/// Raw NAR-like content: mostly small arbitrary bytes, sometimes a repeated
/// pattern sized around the 128 KiB decode block (the boundary where a decoded
/// size that is an exact multiple of the scratch block once read as truncated).
fn raw_content() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        4 => prop::collection::vec(any::<u8>(), 1..3000),
        1 => (
            prop::collection::vec(any::<u8>(), 1..64),
            prop::sample::select(vec![
                128 * 1024 - 1,
                128 * 1024,
                128 * 1024 + 1,
                256 * 1024,
            ]),
        )
            .prop_map(|(pattern, len)| pattern.iter().copied().cycle().take(len).collect()),
    ]
}

/// A chunk schedule: the sizes the wire read loop happens to deliver (cycled).
fn schedule() -> impl Strategy<Value = Vec<usize>> {
    prop::collection::vec(0usize..5000, 1..8)
}

/// Decode `compressed` delivered as `schedule` (cycled; `0` = an empty read),
/// returning the value or the error.
fn decode_scheduled(
    compressed: &[u8],
    cap: u64,
    schedule: &[usize],
) -> Result<Vec<u8>, DecodeError> {
    let mut decoder = BoundedZstdDecoder::new(cap)?;
    let mut offset = 0usize;
    let mut step = 0usize;
    // An empty read must make progress eventually: bound the number of steps.
    while offset < compressed.len() {
        let want = schedule[step % schedule.len()];
        step += 1;
        let end = (offset + want).min(compressed.len());
        decoder.push(&compressed[offset..end])?;
        offset = end;
        if step > compressed.len() * 2 + 16 && want == 0 {
            // a schedule of only zeros: fall back to one whole push
            decoder.push(&compressed[offset..])?;
            offset = compressed.len();
        }
    }
    decoder.finish()
}

/// Same as [`decode_scheduled`] but never feeds an empty chunk (a real socket
/// read of 0 bytes is EOF, never handed to the codec).
fn decode_nonempty(
    compressed: &[u8],
    cap: u64,
    schedule: &[usize],
) -> Result<Vec<u8>, DecodeError> {
    let fixed: Vec<usize> = schedule.iter().map(|&n| n.max(1)).collect();
    decode_scheduled(compressed, cap, &fixed)
}

#[test]
fn prop_zstd_round_trip_is_chunking_independent() {
    let strategy = (raw_content(), 1i32..=9, schedule());
    runner()
        .run(&strategy, |(raw, level, sched)| {
            let compressed = compress_zstd(&raw, level).unwrap();
            let got = decode_nonempty(&compressed, raw.len() as u64, &sched)
                .map_err(|e| TestCaseError::fail(format!("valid frame rejected: {e}")))?;
            prop_assert_eq!(got, raw);
            Ok(())
        })
        .unwrap();
}

#[test]
fn prop_zstd_output_cap_is_exact() {
    runner()
        .run(&(raw_content(), schedule()), |(raw, sched)| {
            let compressed = compress_zstd(&raw, 3).unwrap();
            let len = raw.len() as u64;
            prop_assert!(decode_nonempty(&compressed, len, &sched).is_ok());
            match decode_nonempty(&compressed, len - 1, &sched) {
                Err(DecodeError::OutputTooLarge { cap, produced }) => {
                    prop_assert_eq!(cap, len - 1);
                    prop_assert!(produced > cap);
                }
                // A frame larger than the tightened compress bound may trip the
                // input bound first; both fail closed, neither yields bytes.
                Err(DecodeError::InputTooLarge { .. }) => {}
                other => prop_assert!(false, "cap len-1 must abort, got {other:?}"),
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn prop_zstd_truncation_and_trailing_bytes_fail_closed() {
    let strategy = (
        raw_content(),
        any::<prop::sample::Index>(),
        any::<u8>(),
        schedule(),
    );
    runner()
        .run(&strategy, |(raw, cut, extra, sched)| {
            let compressed = compress_zstd(&raw, 3).unwrap();
            let cap = raw.len() as u64;
            // Every STRICT prefix (including empty) fails closed - never a short Ok.
            let cut = cut.index(compressed.len());
            prop_assert!(
                decode_nonempty(&compressed[..cut], cap, &sched).is_err(),
                "a {cut}-byte prefix of a {}-byte frame decoded",
                compressed.len()
            );
            // One trailing byte after a complete frame is a framing violation.
            let mut trailing = compressed.clone();
            trailing.push(extra);
            prop_assert!(decode_nonempty(&trailing, cap, &sched).is_err());
            Ok(())
        })
        .unwrap();
}

#[test]
fn prop_zstd_mutated_stream_outcome_is_chunking_independent() {
    // For ANY byte stream (here: a valid frame with one byte flipped), whether it
    // decodes and to what must not depend on wire chunking. Error KINDS may differ
    // (which bound trips first depends on chunk size), acceptance may not.
    let strategy = (
        raw_content(),
        any::<prop::sample::Index>(),
        1u8..=255,
        schedule(),
        schedule(),
    );
    runner()
        .run(&strategy, |(raw, at, xor, a, b)| {
            let mut stream = compress_zstd(&raw, 3).unwrap();
            let i = at.index(stream.len());
            stream[i] ^= xor;
            let cap = raw.len() as u64;
            let left = decode_nonempty(&stream, cap, &a).ok();
            let right = decode_nonempty(&stream, cap, &b).ok();
            prop_assert_eq!(left, right);
            Ok(())
        })
        .unwrap();
}

#[test]
fn prop_streaming_encoder_frames_decode_exactly() {
    let strategy = (raw_content(), 1i32..=6, schedule(), any::<bool>());
    runner()
        .run(&strategy, |(raw, level, blocks, pledge)| {
            let pledged = pledge.then_some(raw.len() as u64);
            let mut encoder = StreamingZstdEncoder::new(level, pledged).unwrap();
            let mut frame = Vec::new();
            let mut offset = 0usize;
            let mut step = 0usize;
            while offset < raw.len() {
                let n = blocks[step % blocks.len()].max(1);
                step += 1;
                let end = (offset + n).min(raw.len());
                encoder
                    .compress_block(&raw[offset..end], &mut frame)
                    .unwrap();
                offset = end;
            }
            encoder.finish(&mut frame).unwrap();
            let got = decode_nonempty(&frame, raw.len() as u64, &blocks)
                .map_err(|e| TestCaseError::fail(format!("streamed frame rejected: {e}")))?;
            prop_assert_eq!(got, raw);
            Ok(())
        })
        .unwrap();
}

#[test]
fn prop_zstd_empty_chunks_are_harmless() {
    // An empty push between real chunks must not change the outcome (the read
    // loop may hand the codec an empty slice around a frame boundary).
    runner()
        .run(&(raw_content(), schedule()), |(raw, sched)| {
            let compressed = compress_zstd(&raw, 3).unwrap();
            let mut with_zeros = Vec::new();
            for n in &sched {
                with_zeros.push(*n);
                with_zeros.push(0);
            }
            let got = decode_scheduled(&compressed, raw.len() as u64, &with_zeros)
                .map_err(|e| TestCaseError::fail(format!("empty chunk broke decode: {e}")))?;
            prop_assert_eq!(got, raw);
            Ok(())
        })
        .unwrap();
}
