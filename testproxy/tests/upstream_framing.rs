//! Upstream framing honesty: a coded (Transfer-Encoding: chunked) upstream
//! response, or a body short of its declared Content-Length, is REFUSED before
//! it can be forwarded or cached. This proxy is the mock upstream that Nix
//! integration tests trust; silently delivering chunk framing as if it were
//! body bytes, or caching a truncated metadata object as a "complete" 200,
//! would poison every test built on it.

mod common;

use common::get;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use testproxy::Config;

/// A raw origin answering every request with the canned `response` bytes,
/// draining the request head to its terminator first (an origin that answers
/// mid-write hands the code under test EPIPE).
fn raw_origin(response: &'static [u8]) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("origin binds");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut stream) = incoming else { continue };
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => head.push(byte[0]),
                    }
                }
                let _ = stream.write_all(response);
                let _ = stream.flush();
            });
        }
    });
    addr
}

fn scratch_cache(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "testproxy-framing-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn spawn_proxy(origin: std::net::SocketAddr, cache_dir: PathBuf) -> testproxy::Server {
    let config = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        upstream: format!("http://{origin}"),
        cache_dir,
        ..Config::default()
    };
    testproxy::spawn(config).expect("proxy binds").0
}

/// A chunked framing of a narinfo body. Decoded, the body is a plain narinfo;
/// forwarded RAW (the defect), the client and the cache receive the chunk sizes
/// and CRLFs as if they were object bytes.
const CHUNKED_NARINFO: &[u8] = b"HTTP/1.1 200 OK\r\n\
     Content-Type: text/plain\r\n\
     Transfer-Encoding: chunked\r\n\
     Connection: close\r\n\
     \r\n\
     4\r\n\
     Stor\r\n\
     1c\r\n\
     ePath: /nix/store/x\nURL: nar/x.nar\n\r\n\
     0\r\n\
     \r\n";

fn check_before_origin_eof(path: &'static str, status: u16, cached_body: bool) {
    use std::sync::mpsc;
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dir = scratch_cache("nar-length");
    let proxy = spawn_proxy(listener.local_addr().unwrap(), dir.clone());
    let addr = proxy.addr;
    let (tx, rx) = mpsc::channel();
    let client = std::thread::spawn(move || {
        let _ = tx.send(get(addr, path));
    });
    let timeout = Duration::from_secs(5);
    let deadline = std::time::Instant::now() + timeout;
    listener.set_nonblocking(true).unwrap();
    let mut origin = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(e) => panic!("missing origin request: {e}"),
        }
    };
    origin.set_nonblocking(false).unwrap();
    origin.set_read_timeout(Some(timeout)).unwrap();
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        origin.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    write!(
        origin,
        "HTTP/1.1 {status} response\r\nContent-Length: 1\r\n\r\nXexcess"
    )
    .unwrap();
    // A one-byte response is complete even if the origin keeps writing.
    // The test client collects every forwarded byte through downstream EOF.
    let response = rx.recv_timeout(Duration::from_secs(3));
    drop(origin);
    drop(listener);
    client.join().unwrap();
    let cached = std::fs::read(dir.join(path.trim_start_matches('/')));
    let _ = std::fs::remove_dir_all(dir);
    let response = response
        .expect("complete body waited for upstream EOF")
        .unwrap();
    assert_eq!(response.status, Some(status));
    assert_eq!(response.body, b"X");
    if cached_body {
        assert_eq!(cached.unwrap(), b"X");
    } else {
        assert_eq!(cached.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }
}

#[test]
fn security_sec36_nar_finishes_at_declared_length_before_origin_eof() {
    check_before_origin_eof("/nar/test.nar", 200, true);
}

#[test]
fn security_sec36_metadata_finishes_before_origin_eof() {
    check_before_origin_eof("/test.narinfo", 200, true);
}

#[test]
fn security_sec36_error_finishes_before_origin_eof() {
    check_before_origin_eof("/nar/test.nar", 404, false);
}

#[test]
fn security_sec36_passthrough_finishes_before_origin_eof() {
    check_before_origin_eof("/unknown", 200, false);
}

#[test]
fn security_sec36_nar_early_eof_stays_uncached_and_close_delimited_still_streams() {
    let responses: [(&[u8], bool); 2] = [
        (b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nxy", false),
        (b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nxy", true),
    ];
    for (response, complete) in responses {
        let dir = scratch_cache("nar-eof");
        let proxy = spawn_proxy(raw_origin(response), dir.clone());
        let received = get(proxy.addr, "/nar/test.nar").unwrap();
        let cached = std::fs::read(dir.join("nar/test.nar"));
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!(received.status, Some(200));
        assert_eq!(received.body, b"xy");
        if complete {
            assert_eq!(cached.unwrap(), b"xy");
        } else {
            assert_eq!(cached.unwrap_err().kind(), std::io::ErrorKind::NotFound);
        }
    }
}

#[test]
fn security_sec32_passthrough_preserves_a_complete_upstream_miss() {
    let origin =
        raw_origin(b"HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\nmiss");
    let dir = scratch_cache("passthrough-404");
    let proxy = spawn_proxy(origin, dir.clone());
    let response = get(proxy.addr, "/unknown").unwrap();
    let _ = std::fs::remove_dir_all(dir);
    assert_eq!(response.status, Some(404));
    assert_eq!(response.body, b"miss");
}

#[test]
fn security_sec32_refuses_short_error_and_passthrough_bodies() {
    let origin =
        raw_origin(b"HTTP/1.1 404 Not Found\r\nContent-Length: 8\r\nConnection: close\r\n\r\nmiss");
    let dir = scratch_cache("short-errors");
    let proxy = spawn_proxy(origin, dir.clone());
    let statuses = ["/unknown", "/x.narinfo", "/nar/test.nar"]
        .map(|path| get(proxy.addr, path).unwrap().status);
    assert!(!dir.join("nar/test.nar").exists());
    let _ = std::fs::remove_dir_all(dir);
    assert_eq!(statuses, [Some(502); 3]);
}

#[test]
fn security_sec32_refuses_oversized_close_delimited_bodies() {
    const OVERSIZE: &[u8] = &[b'x'; 1024 * 1024 + 1];
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dir = scratch_cache("oversize-errors");
    let proxy = spawn_proxy(listener.local_addr().unwrap(), dir.clone());
    let origin = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = Vec::new();
            let mut byte = [0];
            while !head.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n")
                .unwrap();
            let _ = stream.write_all(OVERSIZE);
        }
    });
    let statuses = ["/unknown", "/x.narinfo"].map(|path| get(proxy.addr, path).unwrap().status);
    origin.join().unwrap();
    let _ = std::fs::remove_dir_all(dir);
    assert_eq!(statuses, [Some(502); 2]);
}

#[test]
fn a_chunked_upstream_response_is_refused_and_never_cached() {
    // BITE on the old client: it never looked at Transfer-Encoding, so the chunk
    // framing itself was forwarded to the client (a 200 whose bytes are wrong)
    // AND committed to the cache. Refusal must be visible (a 502) and leave the
    // cache cold.
    let origin = raw_origin(CHUNKED_NARINFO);
    let cache_dir = scratch_cache("chunked");
    let proxy = spawn_proxy(origin, cache_dir.clone());

    let first = get(proxy.addr, "/x.narinfo").unwrap();
    assert_eq!(
        first.status,
        Some(502),
        "a chunked upstream body must be refused, not forwarded with its framing"
    );
    assert!(
        std::fs::metadata(cache_dir.join("x.narinfo")).is_err(),
        "chunk framing bytes must never be committed to the cache"
    );

    // Still refused on the retry: nothing poisoned was committed.
    let second = get(proxy.addr, "/x.narinfo").unwrap();
    assert_eq!(second.status, Some(502));

    let _ = std::fs::remove_dir_all(&cache_dir);
    let _ = TcpStream::connect(origin); // nudge the accept loop toward exit
}

#[test]
fn metadata_short_of_its_declared_length_is_refused_and_never_cached() {
    // Declares 10 bytes, sends 2, closes: the same premature-EOF honesty the
    // NAR path already enforces, now for metadata - a truncated narinfo must
    // not be cached and replayed as a self-consistent "complete" 200.
    let origin = raw_origin(
        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhe".as_slice(),
    );
    let cache_dir = scratch_cache("short");
    let proxy = spawn_proxy(origin, cache_dir.clone());

    let first = get(proxy.addr, "/x.narinfo").unwrap();
    assert_eq!(
        first.status,
        Some(502),
        "a metadata body short of its declared Content-Length must be refused"
    );
    assert!(
        std::fs::metadata(cache_dir.join("x.narinfo")).is_err(),
        "a truncated narinfo must NOT be committed to the cache"
    );

    // Nothing was committed, so the retry refetches and is refused again -
    // it is NOT served a poisoned cache hit.
    let second = get(proxy.addr, "/x.narinfo").unwrap();
    assert_eq!(
        second.status,
        Some(502),
        "the retry must not serve a poisoned cache hit"
    );

    let _ = std::fs::remove_dir_all(&cache_dir);
    let _ = TcpStream::connect(origin); // nudge the accept loop toward exit
}
