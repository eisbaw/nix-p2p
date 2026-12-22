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

/// Compare only the frame encoder, alternating order within each NAR and
/// checking the complete sequence of length-prefixed frames outside timing.
#[cfg(target_os = "linux")]
fn zstd_frames(raw: &[u8], level: i32, reuse: bool) -> Vec<u8> {
    let mut output = Vec::with_capacity(raw.len());
    let mut framed = Vec::with_capacity(MAX_ENCODED_LEAF_BYTES + 4);
    let mut encoder = reuse.then(|| ZstdFrameEncoder::new(level).unwrap());
    for leaf in raw.chunks(BAO_BLOCK_SIZE.bytes()) {
        if let Some(enc) = encoder.as_mut() {
            framed = encoded_leaf(leaf, enc, framed).unwrap();
        } else {
            framed.clear();
            framed.extend_from_slice(&[0; 4]);
            let mut enc =
                peer_fabric::StreamingZstdEncoder::new(level, Some(leaf.len() as u64)).unwrap();
            enc.compress_block(leaf, &mut framed).unwrap();
            enc.finish(&mut framed).unwrap();
            let len = (framed.len() - 4) as u32;
            framed[..4].copy_from_slice(&len.to_le_bytes());
        }
        output.extend_from_slice(&framed);
    }
    output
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
    let chunks = std::env::var_os("LAN_CHUNKS").is_some();
    let sizes: &[usize] = if chunks {
        &[64, 128, 256, 512, 1024]
    } else {
        &[0]
    };
    let mut settings: Vec<_> = arms
        .into_iter()
        .flat_map(|(codec, level)| sizes.iter().map(move |kib| (codec, level, kib * 1024)))
        .collect();
    let mut files: Vec<_> = fs::read_dir(std::env::var_os("LAN_CORPUS").unwrap())
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect();
    files.sort();
    assert!(!files.is_empty());
    if !chunks {
        for level in [1, 3] {
            for trial in 0..4 {
                let mut times = [(0u128, 0i128); 2];
                for (i, file) in files.iter().enumerate() {
                    let raw = fs::read(file).unwrap();
                    let first = (trial + i) % 2;
                    let (a, aw, ac) = timed(|| zstd_frames(&raw, level, first == 1));
                    let (b, bw, bc) = timed(|| zstd_frames(&raw, level, first == 0));
                    assert!(a == b, "Zstd frame mismatch for {file:?} at level {level}");
                    times[first].0 += aw;
                    times[first].1 += ac;
                    times[1 - first].0 += bw;
                    times[1 - first].1 += bc;
                }
                println!(
                    "ZSTD-PAIR level={level} trial={trial} (wall_ns,cpu_ns) fresh={:?} reuse={:?}",
                    times[0], times[1]
                );
            }
        }
    }
    let mut rows =
        io::BufWriter::new(fs::File::create(std::env::var_os("LAN_ROWS").unwrap()).unwrap());
    let sizes = if chunks {
        "chunk_bytes,raw_bytes,compressed_bytes"
    } else {
        "raw_bytes,body_bytes"
    };
    writeln!(
        rows,
        "path,trial,codec,level,{sizes},encode_wall_ns,encode_cpu_ns,decode_wall_ns,decode_cpu_ns"
    )
    .unwrap();
    let mut total = 0;
    for file in &files {
        let raw = fs::read(file).unwrap();
        let size = raw.len() as u64;
        total += size;
        let name = file.file_name().unwrap().to_str().unwrap();
        let outboard = create_outboard(&mut io::Cursor::new(&raw), size).unwrap();
        for trial in 0..3 {
            settings.rotate_left(7);
            for &(codec, level, chunk) in &settings {
                if chunks {
                    let (bytes, ew, ec, dw, dc) = measure_chunks(&raw, codec, level, chunk);
                    writeln!(rows,"{name},{trial},{codec:?},{level},{chunk},{size},{bytes},{ew},{ec},{dw},{dc}").unwrap();
                    continue;
                }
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
        settings.len()
    );
}

/// Isolate independent compression blocks from Bao geometry, I/O and network scheduling.
/// Keep each NAR separate, including its short tail. Never send these blocks to a peer.
#[cfg(target_os = "linux")]
fn measure_chunks(
    raw: &[u8],
    codec: WireCodec,
    level: i32,
    chunk: usize,
) -> (usize, u128, i128, u128, i128) {
    let (blocks, ew, ec) = timed(|| {
        raw.chunks(chunk)
            .map(|part| match codec {
                WireCodec::Lz4 => {
                    let mode = if level < 0 {
                        CompressionMode::HIGHCOMPRESSION(-level)
                    } else {
                        CompressionMode::FAST(level)
                    };
                    compress(part, Some(mode), false).unwrap()
                }
                WireCodec::Zstd => {
                    let mut out = Vec::new();
                    let mut encoder =
                        peer_fabric::StreamingZstdEncoder::new(level, Some(part.len() as u64))
                            .unwrap();
                    encoder.compress_block(part, &mut out).unwrap();
                    encoder.finish(&mut out).unwrap();
                    out
                }
                WireCodec::Raw => part.to_vec(),
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(blocks.len(), raw.len().div_ceil(chunk));
    let (decoded, dw, dc) = timed(|| {
        blocks
            .iter()
            .zip(raw.chunks(chunk))
            .map(|(block, part)| match codec {
                WireCodec::Lz4 => lz4::block::decompress(block, Some(part.len() as i32)).unwrap(),
                WireCodec::Zstd => {
                    let mut decoder =
                        BoundedZstdDecoder::with_window_log_max(part.len() as u64, chunk.ilog2())
                            .unwrap();
                    decoder.push(block).unwrap();
                    decoder.finish().unwrap()
                }
                WireCodec::Raw => block.clone(),
            })
            .collect::<Vec<_>>()
    });
    assert!(decoded.iter().map(Vec::as_slice).eq(raw.chunks(chunk)));
    (blocks.iter().map(Vec::len).sum(), ew, ec, dw, dc)
}
