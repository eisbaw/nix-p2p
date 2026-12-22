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
    let mode = if codec == WireCodec::Lz4 && level < 0 {
        CompressionMode::HIGHCOMPRESSION(-level)
    } else if codec == WireCodec::Lz4 {
        CompressionMode::FAST(level)
    } else {
        LZ4_MODE
    };
    let (_, size, wire) = encode_with_mode(raw, outboard, &mut body, codec, level, mode).unwrap();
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

#[cfg(target_os = "linux")]
fn timed<T>(run: impl FnOnce() -> T) -> (T, u128, i128) {
    use rustix::time::{ClockId, clock_gettime};
    let cpu = || {
        let t = clock_gettime(ClockId::ThreadCPUTime);
        i128::from(t.tv_sec) * 1_000_000_000 + i128::from(t.tv_nsec)
    };
    let start = std::time::Instant::now();
    let before = cpu();
    let result = run();
    let cost = cpu() - before;
    (result, start.elapsed().as_nanos(), cost)
}

/// Single-threaded Bao body CPU and wall time. Excludes outboard preparation,
/// store reads, network waits, allocation of the consumer's destination and
/// the final equality assertion. The VM comparison covers those system costs.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires the locked NAR corpus from just lan-codec-sweep"]
fn measure_lan_codecs() {
    use WireCodec::{Lz4, Raw, Zstd};
    use std::fs;
    use std::io::Write;

    let mut arms = vec![(Raw, 0)];
    // Positive LZ4 parameters select FAST acceleration, negative select HC.
    arms.extend([1, 2, 4, 8, 16, 32, 64, -3, -9].map(|n| (Lz4, n)));
    arms.extend([-12, -6, -3, -1, 1, 2, 3, 5, 9].map(|n| (Zstd, n)));
    let mut files: Vec<_> = fs::read_dir(std::env::var_os("LAN_CORPUS").unwrap())
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect();
    files.sort();
    assert!(!files.is_empty());
    let mut rows =
        io::BufWriter::new(fs::File::create(std::env::var_os("LAN_ROWS").unwrap()).unwrap());
    writeln!(rows, "path,trial,codec,level,raw_bytes,body_bytes,encode_wall_ns,encode_cpu_ns,decode_wall_ns,decode_cpu_ns").unwrap();
    let mut total = 0;
    for file in &files {
        let raw = fs::read(file).unwrap();
        let size = raw.len() as u64;
        total += size;
        let name = file.file_name().unwrap().to_str().unwrap();
        let outboard = create_outboard(&mut io::Cursor::new(&raw), size).unwrap();
        for trial in 0..3 {
            arms.rotate_left(7);
            for &(codec, level) in &arms {
                let (body, ew, ec) = timed(|| sweep_body(&raw, &outboard, codec, level));
                let mut decoded = Vec::with_capacity(raw.len());
                let (_, dw, dc) = timed(|| {
                    decode_verified(
                        &mut io::Cursor::new(&body),
                        outboard.root,
                        size,
                        codec,
                        |leaf| {
                            decoded.extend_from_slice(&leaf);
                            Ok(())
                        },
                    )
                    .unwrap()
                });
                assert!(
                    decoded == raw,
                    "round trip failed for {name} {codec:?} {level}"
                );
                writeln!(
                    rows,
                    "{name},{trial},{codec:?},{level},{size},{},{ew},{ec},{dw},{dc}",
                    body.len()
                )
                .unwrap();
            }
        }
        rows.flush().unwrap();
    }
    println!(
        "Verified {} NARs ({total} bytes) across {} settings",
        files.len(),
        arms.len()
    );
}
