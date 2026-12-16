//! AC#2 (task-13 hardening): PIN the daemon's response-header hygiene policy.
//!
//! The daemon is a transparent proxy, so its header policy is
//! deny-a-fixed-set/forward-everything-else (documented on `server::HOP_BY_HOP`
//! and `forward_headers`). These tests assert the EXACT forwarded/stripped
//! split at the wire, so a future change to the hop-by-hop list or an accidental
//! decoding layer trips a red test rather than silently mangling metadata.
//!
//! Coverage split (kept DRY): the gzip `Content-Encoding` verbatim-body leg is
//! pinned by `passthrough.rs::gzip_nar_is_forwarded_verbatim_no_auto_decompression`;
//! `server.rs`'s unit test pins `transfer-encoding`/`connection` stripping and
//! `content-encoding` survival in isolation. Here we pin (a) the broader
//! end-to-end allowlist through the real serving stack, (b) the RFC 7230 §6.1
//! `Connection:`-listed-token stripping (with a bite), and (c) the HTTP/2-upstream
//! gap - that an h2-only upstream fails CLOSED (a fast 502), never hangs.

mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{MockResponse, MockUpstream, get, spawn_daemon};
use daemon_core::{NarinfoSource, SourceError, StoreHash, UpstreamHttp};

/// The full end-to-end allowlist: forward every end-to-end header verbatim,
/// strip every hop-by-hop one. Driven over the real serving stack via a
/// passthrough (`/log/*`) route so no narinfo Content-Length recompute is in play.
#[tokio::test]
async fn forwarded_and_stripped_header_allowlist_is_pinned() {
    // The upstream returns a rich, representative header set on a passthrough path.
    let upstream = MockUpstream::start(|_method, _path| {
        MockResponse::ok("application/x-nix-nar", b"body".to_vec())
            // -- end-to-end: MUST be forwarded verbatim --
            .with_header("Content-Encoding", "gzip") // header pin; body-leg is in passthrough.rs
            .with_header("Cache-Control", "public, max-age=0")
            .with_header("ETag", "\"deadbeef\"")
            .with_header("Age", "5")
            .with_header("Last-Modified", "Wed, 21 Oct 2026 07:28:00 GMT")
            .with_header("X-Served-By", "cache-fra-1")
            // -- hop-by-hop: MUST be stripped --
            .with_header("Keep-Alive", "timeout=5, max=100")
            .with_header("Proxy-Authenticate", "Basic realm=\"x\"")
        // NOTE: `Connection: close` is injected by the mock itself and must also
        // be stripped; `transfer-encoding` is excluded here because it conflicts
        // with the mock's Content-Length framing (pinned in the server.rs unit test).
    });
    let (daemon, _h) = spawn_daemon(&upstream.base_url()).await;

    // `/log/*` is the RawUpstream passthrough route (forward() -> forward_headers).
    let resp = get(daemon, "/log/foo.drv").await;
    assert_eq!(resp.status, Some(200));

    let forwarded = [
        ("content-encoding", "gzip"),
        ("cache-control", "public, max-age=0"),
        ("etag", "\"deadbeef\""),
        ("age", "5"),
        ("last-modified", "Wed, 21 Oct 2026 07:28:00 GMT"),
        ("x-served-by", "cache-fra-1"),
        ("content-type", "application/x-nix-nar"),
    ];
    for (name, want) in forwarded {
        assert_eq!(
            resp.header(name),
            Some(want),
            "end-to-end header {name:?} must be forwarded verbatim"
        );
    }

    // The UPSTREAM's hop-by-hop headers must not leak through. `connection` is
    // deliberately NOT asserted absent here: hyper's SERVER layer sets its own
    // `Connection: close` for the client hop (the test client sends
    // `Connection: close`), which is correct end-of-hop behaviour, not a leaked
    // upstream header. Keep-Alive / Proxy-Authenticate are never re-added, so
    // their absence cleanly proves the upstream hop-by-hop set was stripped.
    for name in ["keep-alive", "proxy-authenticate"] {
        assert!(
            resp.header(name).is_none(),
            "upstream hop-by-hop header {name:?} must be stripped, saw {:?}",
            resp.header(name)
        );
    }
}

/// RFC 7230 §6.1: a field named in a `Connection:` header value is hop-by-hop
/// for THIS message and must be stripped. BITE: the same header survives when it
/// is NOT listed in Connection, so the strip is caused by the listing, not by a
/// static denylist entry.
#[tokio::test]
async fn connection_listed_token_is_stripped_but_survives_when_unlisted() {
    // Armed: X-Custom-Hop IS listed in Connection -> must be stripped.
    let listed = MockUpstream::start(|_m, _p| {
        MockResponse::ok("text/plain", b"x".to_vec())
            .with_header("Connection", "X-Custom-Hop")
            .with_header("X-Custom-Hop", "secret-per-connection-value")
    });
    let (d1, _h1) = spawn_daemon(&listed.base_url()).await;
    let r1 = get(d1, "/log/a").await;
    assert_eq!(r1.status, Some(200));
    assert!(
        r1.header("x-custom-hop").is_none(),
        "a Connection-listed token must be stripped, saw {:?}",
        r1.header("x-custom-hop")
    );

    // Bite control: identical header, NOT listed in Connection -> must survive.
    let unlisted = MockUpstream::start(|_m, _p| {
        MockResponse::ok("text/plain", b"x".to_vec())
            .with_header("X-Custom-Hop", "secret-per-connection-value")
    });
    let (d2, _h2) = spawn_daemon(&unlisted.base_url()).await;
    let r2 = get(d2, "/log/a").await;
    assert_eq!(
        r2.header("x-custom-hop"),
        Some("secret-per-connection-value"),
        "an UNLISTED end-to-end header must be forwarded (proves the strip is \
         caused by the Connection listing - the bite)"
    );
}

/// The HTTP/2-upstream gap (documented on `UpstreamHttp`): the daemon's upstream
/// client speaks HTTP/1.1 only. Against an h2-ONLY upstream it must fail CLOSED -
/// a fast [`SourceError`] (which the serving layer turns into a 502), never a
/// hang or a mis-parsed body. Pins the fail-closed ceiling, not h2 support.
#[tokio::test]
async fn h2_only_upstream_fails_closed_not_hang() {
    // A raw "h2-only" origin: on connect it drains the h1 request line and then
    // writes an HTTP/2 SETTINGS frame (the first thing a real h2 server emits),
    // which is binary garbage to an HTTP/1.1 parser.
    let listener = TcpListener::bind("127.0.0.1:0").expect("h2 mock binds");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut stream) = incoming else { continue };
            std::thread::spawn(move || {
                // Read whatever the h1 client sends (its request), ignore it.
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                // HTTP/2 SETTINGS frame: 9-byte frame header, length=0, type=0x4
                // (SETTINGS), flags=0, stream id=0. No HTTP/1 status line anywhere.
                let settings_frame = [0u8, 0, 0, 4, 0, 0, 0, 0, 0];
                let _ = stream.write_all(&settings_frame);
                let _ = stream.flush();
                // Hold the socket briefly so the client observes frames, not EOF.
                std::thread::sleep(Duration::from_millis(200));
            });
        }
    });

    let client = UpstreamHttp::new(&format!("http://{addr}")).expect("valid base");
    let hash = StoreHash::new("00000000000000000000000000000000");

    let started = Instant::now();
    let result = client.fetch(&hash).await;
    let elapsed = started.elapsed();

    assert!(
        result.is_err(),
        "an h2-only upstream must fail closed, got {:?}",
        result.map(|r| r.status)
    );
    // Fail-CLOSED discipline (S2): the error is a transport SourceError the
    // serving layer maps to 502, and it arrives fast - a handshake/parse failure,
    // not a header-wait timeout, so it is well within the 2 s bound below (and
    // unaffected by TASK-111 raising the header-timeout default to 15 s) - not a hang.
    assert!(
        matches!(
            result,
            Err(SourceError::Upstream(_)) | Err(SourceError::Unreachable(_))
        ),
        "expected a transport SourceError (-> 502 to Nix)"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "must fail fast, not hang; took {elapsed:?}"
    );
    let _ = addr; // silence unused on some cfgs
}

/// A raw byte-exact origin: every connection gets `response` verbatim after the
/// request head is drained. Needed for wire cases the String-keyed MockUpstream
/// cannot express - obs-text (0x80-0xFF) header bytes and a real chunked
/// Transfer-Encoding.
fn raw_origin(response: &'static [u8]) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("raw origin binds");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut stream) = incoming else { continue };
            std::thread::spawn(move || {
                // Drain the request head so the client's write completes.
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(response);
                let _ = stream.flush();
            });
        }
    });
    addr
}

/// Malformed Connection header (codex re-gate #1): a `Connection` value that is
/// not a clean comma-separated list of TOKENS - an obs-text/control byte in a
/// token, whether next to a comma OR fused into the token with no comma, or
/// INTERNAL WHITESPACE inside one member (an obs-fold the parser unfolded into a
/// space, or a whitespace-separated multi-token smuggle: `X-Hop X-Other` names no
/// field, so a real `X-Hop` was forwarded) - is un-parseable, so the daemon FAILS
/// CLOSED (502) rather than forward-verbatim on a parse anomaly (which leaked
/// `X-Hop`). All shapes must 502, and X-Hop must never be forwarded.
#[tokio::test]
async fn malformed_connection_value_fails_closed() {
    // (a) obs-text as its own token after a comma.
    let comma: &[u8] = b"HTTP/1.1 200 OK\r\n\
        Content-Length: 2\r\n\
        Connection: X-Hop, \xff\r\n\
        X-Hop: leak\r\n\r\nok";
    // (b) obs-text FUSED into the token, no comma (the case that previously leaked).
    let fused: &[u8] = b"HTTP/1.1 200 OK\r\n\
        Content-Length: 2\r\n\
        Connection: X-Hop\xff\r\n\
        X-Hop: leak\r\n\r\nok";
    // (c) INTERNAL WHITESPACE inside one comma member: two tokens fused into one
    // (obs-fold unfolded into SP, or a plain whitespace smuggle). The member
    // `X-Hop X-Other` names no header, so a real X-Hop survived and was forwarded.
    let whitespace: &[u8] = b"HTTP/1.1 200 OK\r\n\
        Content-Length: 2\r\n\
        Connection: X-Hop X-Other\r\n\
        X-Hop: leak\r\n\r\nok";
    for (label, response) in [
        ("comma", comma),
        ("fused", fused),
        ("whitespace", whitespace),
    ] {
        let addr = raw_origin(response);
        let (daemon, _h) = spawn_daemon(&format!("http://{addr}")).await;
        let r = get(daemon, "/log/x").await;
        assert_eq!(
            r.status,
            Some(502),
            "malformed Connection ({label}) must fail closed, got {:?}",
            r.status
        );
        assert!(
            r.header("x-hop").is_none(),
            "X-Hop must never be forwarded on a malformed Connection ({label})"
        );
    }
}

/// Multi-coding Transfer-Encoding (codex re-gate #2b): hyper strips only ONE
/// final `chunked` framing, so ANY additional coding leaves a body it did not
/// fully decode. `gzip, chunked` (non-chunked coding) AND `chunked, chunked`
/// (duplicate coding) must both FAIL CLOSED (502) - never a 200 forwarding a
/// mis-framed/undecoded body.
#[tokio::test]
async fn multi_coding_transfer_encoding_fails_closed() {
    let gzip_chunked: &[u8] = b"HTTP/1.1 200 OK\r\n\
        Transfer-Encoding: gzip, chunked\r\n\
        \r\n5\r\nhello\r\n0\r\n\r\n";
    // Double-chunked: hyper de-chunks once, the inner chunk records remain.
    let chunked_chunked: &[u8] = b"HTTP/1.1 200 OK\r\n\
        Transfer-Encoding: chunked, chunked\r\n\
        \r\n5\r\nhello\r\n0\r\n\r\n";
    for (label, response) in [
        ("gzip,chunked", gzip_chunked),
        ("chunked,chunked", chunked_chunked),
    ] {
        let addr = raw_origin(response);
        let (daemon, _h) = spawn_daemon(&format!("http://{addr}")).await;
        let r = get(daemon, "/log/x").await;
        assert_eq!(
            r.status,
            Some(502),
            "unsupported Transfer-Encoding ({label}) must fail closed, got {:?}",
            r.status
        );
        assert_ne!(
            r.body_string().trim(),
            "hello",
            "the daemon must NOT forward the undecoded/mis-framed body ({label})"
        );
    }
}

/// An EMPTY member in the coding list (`chunked,`) is a MALFORMED list (RFC 7230
/// §7 #rule: a sender MUST NOT generate an empty list element), not a lone
/// `chunked`: trimming the emptiness away accepted a body whose declared framing
/// disagrees with the list actually sent. The daemon must FAIL CLOSED (502) and
/// never forward the body.
#[tokio::test]
async fn empty_transfer_encoding_member_fails_closed() {
    let response: &[u8] = b"HTTP/1.1 200 OK\r\n\
        Transfer-Encoding: chunked,\r\n\
        \r\n5\r\nhello\r\n0\r\n\r\n";
    let addr = raw_origin(response);
    let (daemon, _h) = spawn_daemon(&format!("http://{addr}")).await;
    let r = get(daemon, "/log/x").await;
    assert_eq!(
        r.status,
        Some(502),
        "an empty Transfer-Encoding member must fail closed, got {:?}",
        r.status
    );
    assert_ne!(
        r.body_string().trim(),
        "hello",
        "the daemon must NOT forward the body of a malformed coding list"
    );
}

/// Transfer-Encoding + conflicting Content-Length (codex re-gate, RFC 7230
/// §3.3.3): a response carrying BOTH is an ambiguous, smuggling-risk framing that
/// hyper does not reliably de-chunk, and forwarding the upstream `Content-Length:
/// 2` truncated the client to `he` of the 5-byte `hello`. The daemon must FAIL
/// CLOSED (a clean 502) - and in particular must NEVER emit the truncated `he`.
#[tokio::test]
async fn transfer_encoding_with_conflicting_content_length_fails_closed() {
    let response: &[u8] = b"HTTP/1.1 200 OK\r\n\
        Transfer-Encoding: chunked\r\n\
        Content-Length: 2\r\n\
        \r\n5\r\nhello\r\n0\r\n\r\n";
    let addr = raw_origin(response);
    let (daemon, _h) = spawn_daemon(&format!("http://{addr}")).await;
    let r = get(daemon, "/log/x").await;
    assert_eq!(
        r.status,
        Some(502),
        "TE + conflicting CL must fail closed, got status={:?} body={:?}",
        r.status,
        r.body_string()
    );
    assert_ne!(
        r.body_string(),
        "he",
        "must NEVER emit the body truncated to the bogus Content-Length"
    );
}

/// CAP BEFORE STATUS: a >2 MiB non-200 upstream response must reach the CLIENT as
/// its TRUE status (a 404 Nix retries correctly on), never as the size-cap error
/// (a spurious 502). RED on the old code: the narinfo fetch buffered the body
/// under the 2 MiB cap for EVERY status, so the cap fired first and the serving
/// layer turned it into a 502.
#[tokio::test]
async fn huge_non_200_narinfo_keeps_its_true_status_not_a_502() {
    let big = vec![b'x'; 3 * 1024 * 1024];
    let upstream = MockUpstream::start(move |_m, _p| MockResponse {
        status: 404,
        headers: vec![("Content-Type".to_string(), "text/plain".to_string())],
        body: big.clone(),
    });
    let (daemon, _h) = spawn_daemon(&upstream.base_url()).await;
    let r = get(daemon, "/00000000000000000000000000000000.narinfo").await;
    assert_eq!(
        r.status,
        Some(404),
        "a large non-200 body must keep its true status, got {:?} body {:?}",
        r.status,
        r.body_string()
    );
}

/// Bounded narinfo body (codex, task-13): an oversized narinfo must be rejected
/// (502), not buffered into OOM. MAX_NARINFO_BYTES is 2 MiB; serve 3 MiB.
#[tokio::test]
async fn oversized_narinfo_is_rejected_not_buffered() {
    let big = vec![b'x'; 3 * 1024 * 1024];
    let upstream =
        MockUpstream::start(move |_m, _p| MockResponse::ok("text/x-nix-narinfo", big.clone()));
    let (daemon, _h) = spawn_daemon(&upstream.base_url()).await;
    let r = get(daemon, "/00000000000000000000000000000000.narinfo").await;
    assert_eq!(
        r.status,
        Some(502),
        "a narinfo over the buffer bound must fail closed, got {:?}",
        r.status
    );
}

/// A local sanity assert that the mock/daemon plumbing above is not vacuous:
/// a plain end-to-end header with no special handling is forwarded.
#[tokio::test]
async fn plumbing_is_not_vacuous_plain_header_forwards() {
    let upstream: Arc<MockUpstream> = Arc::new(MockUpstream::start(|_m, _p| {
        MockResponse::ok("text/plain", b"ok".to_vec()).with_header("X-Plain", "kept")
    }));
    let (d, _h) = spawn_daemon(&upstream.base_url()).await;
    let r = get(d, "/log/x").await;
    assert_eq!(r.header("x-plain"), Some("kept"));
    let _bound: SocketAddr = d;
}
