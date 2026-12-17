//! AC#4: each of the seven TESTING.md fault modes, with a bite test proving the
//! fault is ACTUALLY emitted - every test contrasts fault-on against fault-off
//! so it cannot pass without the fault changing observable wire behaviour, and
//! also checks the in-process log tagged the fault (the fault-emitted oracle).

mod common;

use common::{Fixture, get, raw_request, raw_request_with_timeout};

use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use testproxy::http::Request;
use testproxy::{Config, origin, server};

/// How long [`await_fault_count`] will wait for the server thread to catch up.
/// This bounds a HANG - it is not a timing assertion, and the value is not a
/// tuned constant: any value large enough to survive scheduling noise does.
const LOG_VISIBILITY_DEADLINE: Duration = Duration::from_secs(60);

/// The latency the mode-1 fault injects. Referenced rather than repeated so the
/// fault query and the assertion that reads it can never drift apart.
const LATENCY_FAULT: Duration = Duration::from_millis(400);

/// How many narinfo samples the scoping assertion takes the MINIMUM of. More
/// samples cost ~one loopback round-trip each and make a spurious failure require
/// every sample to be slow at once; see the assertion for why the minimum is the
/// right statistic for a fault that imposes a floor.
const NARINFO_SAMPLES: usize = 5;

/// Count how many log records carry a given fault tag.
fn fault_count(fx: &Fixture, name: &str) -> u64 {
    fx.state
        .log
        .lock()
        .unwrap()
        .stats()
        .faults
        .get(name)
        .copied()
        .unwrap_or(0)
}

/// Wait for `name` to have been counted `want` times with no active handler,
/// then assert both facts.
///
/// WHY THIS IS NOT `assert_eq!(fault_count(..), want)` (task-109). The client and
/// the proxy's bookkeeping are not ordered with respect to each other: the proxy
/// pushes its log record in `proxy.rs` AFTER `serve()` has already written the
/// response - or, for a reset, after it has already dropped the connection. So
/// `get()` can return, having fully observed the fault, while the server thread
/// has not yet reached the push. Measured consequence: 6 of 10 failing instances
/// in the task-109 baseline (45% gate failure rate at N=20) were this, split
/// across `connection-reset` and `truncated-nar`.
///
/// This is a WAIT, not a retry: it re-reads a counter that the design guarantees
/// will be written, and FAILS if the deadline passes. It never re-runs the request
/// and never re-rolls the fault, so a fault that genuinely never fired still fails
/// the test - just `LOG_VISIBILITY_DEADLINE` later than it would have.
///
/// The in-flight count reaches zero only after the completion record is pushed.
/// Waiting for both makes the final EQUALITY conclusive: a duplicate handler
/// cannot still be active and append another matching record after acceptance.
#[track_caller]
fn await_fault_count(fx: &Fixture, name: &str, want: u64) {
    let deadline = Instant::now() + LOG_VISIBILITY_DEADLINE;
    while (fx.state.in_flight() != 0 || fault_count(fx, name) != want) && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        fx.state.in_flight(),
        0,
        "proxy still has a non-admin request in flight after {LOG_VISIBILITY_DEADLINE:?}"
    );
    assert_eq!(
        fault_count(fx, name),
        want,
        "fault {name:?} count after waiting up to {LOG_VISIBILITY_DEADLINE:?} for the \
         proxy to record it"
    );
}

fn admin_in_flight(fx: &Fixture) -> u64 {
    let response = raw_request(fx.proxy_addr, "GET", "/__testproxy/in-flight")
        .expect("in-flight endpoint reachable");
    assert_eq!(response.status, Some(200));
    let body = response.body_string();
    body.strip_prefix("{\"in_flight\":")
        .and_then(|value| value.strip_suffix('}'))
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("in-flight endpoint returned malformed JSON: {body:?}"))
}

/// The admin oracle observes delayed work without counting itself, and zero is
/// published only after that work's completion record is visible.
#[test]
fn in_flight_endpoint_tracks_only_unrecorded_non_admin_requests() {
    let fx = Fixture::with_nar(4096);
    fx.reset_log();
    fx.set_faults("latency_narinfo_ms=2000");

    let proxy_addr = fx.proxy_addr;
    let request = thread::spawn(move || {
        get(proxy_addr, "/test.narinfo").expect("delayed narinfo request completes")
    });

    let deadline = Instant::now() + LOG_VISIBILITY_DEADLINE;
    while fx.state.in_flight() != 1 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        fx.state.in_flight(),
        1,
        "delayed narinfo handler becomes observably active"
    );
    assert_eq!(
        admin_in_flight(&fx),
        1,
        "admin endpoint observes the active non-admin handler"
    );
    assert_eq!(
        fx.state.in_flight(),
        1,
        "the admin observation itself is excluded from in-flight activity"
    );

    assert_eq!(
        request
            .join()
            .expect("request thread does not panic")
            .status,
        Some(200)
    );
    await_fault_count(&fx, "latency-narinfo", 1);
    assert_eq!(
        admin_in_flight(&fx),
        0,
        "endpoint reports quiescence after the completion record is visible"
    );
}

/// Mode 1: added latency per path-kind.
#[test]
fn latency_fault_delays_only_the_targeted_kind() {
    let fx = Fixture::with_nar(4096);

    // Baseline: fault off, warm the cache, measure a fast NAR.
    get(fx.proxy_addr, "/nar/testnar.nar").unwrap();
    let t0 = Instant::now();
    get(fx.proxy_addr, "/nar/testnar.nar").unwrap();
    let baseline = t0.elapsed();

    // Fault on: LATENCY_FAULT adds a known floor to NAR requests only.
    fx.reset_log();
    fx.set_faults(&format!("latency_nar_ms={}", LATENCY_FAULT.as_millis()));
    let t1 = Instant::now();
    get(fx.proxy_addr, "/nar/testnar.nar").unwrap();
    let delayed = t1.elapsed();
    // A LOWER bound, so CPU contention can only make it more true - a loaded host
    // makes the request slower, never faster. Safe to state in absolute time.
    assert!(
        delayed >= LATENCY_FAULT - Duration::from_millis(50),
        "latency fault not felt: {delayed:?} (baseline {baseline:?})"
    );

    // A narinfo request is NOT delayed: the fault is scoped to the nar kind.
    //
    // THE MINIMUM OF SEVERAL SAMPLES, not one sample, and compared against the
    // INJECTED FLOOR rather than a hand-picked constant (task-109, second
    // attempt). Two earlier forms of this assertion were both wrong:
    //   `narinfo < 150ms`          - a claim about how fast the HOST is.
    //   `narinfo + 200ms < delayed` - my first fix. Still two SINGLE samples, so
    //     one scheduling hiccup beats it: the task-109 AFTER run caught it at
    //     narinfo 278ms vs nar 405ms, a spurious failure on correct code.
    // The sound formulation uses what the fault actually does: it imposes a FLOOR
    // on every request of the targeted kind. So if scoping were broken, EVERY
    // narinfo sample would be >= LATENCY_FAULT and so would their minimum. Taking
    // the min means a spurious failure needs ALL samples to be independently
    // slow, while a genuine scoping break is still caught by construction.
    // The threshold is not tuned - it IS the injected latency.
    let mut fastest_narinfo = Duration::MAX;
    for _ in 0..NARINFO_SAMPLES {
        let t2 = Instant::now();
        get(fx.proxy_addr, "/test.narinfo").unwrap();
        fastest_narinfo = fastest_narinfo.min(t2.elapsed());
    }
    assert!(
        fastest_narinfo < LATENCY_FAULT,
        "narinfo wrongly delayed: the fastest of {NARINFO_SAMPLES} narinfo requests \
         took {fastest_narinfo:?}, at or above the {LATENCY_FAULT:?} floor the fault \
         injects into the nar kind - so narinfo is receiving a fault scoped to nar \
         (nar sample {delayed:?}, unfaulted baseline {baseline:?})"
    );

    await_fault_count(&fx, "latency-nar", 1);
}

/// Mode 2: HTTP 500/503.
#[test]
fn http_error_fault_returns_the_status() {
    let fx = Fixture::with_nar(4096);

    // Fault off: a real 200.
    assert_eq!(
        get(fx.proxy_addr, "/nar/testnar.nar").unwrap().status,
        Some(200)
    );

    fx.reset_log();
    fx.set_faults("http_error=503&http_error_kind=nar");
    let resp = get(fx.proxy_addr, "/nar/testnar.nar").unwrap();
    assert_eq!(resp.status, Some(503), "fault-on must return 503");
    // Scoped to nar: narinfo is unaffected.
    assert_eq!(
        get(fx.proxy_addr, "/test.narinfo").unwrap().status,
        Some(200)
    );
    await_fault_count(&fx, "http-error-503", 1);
}

/// Mode 3: connection reset - no valid HTTP response at all.
#[test]
fn connection_reset_fault_yields_no_response() {
    let fx = Fixture::with_nar(4096);

    assert_eq!(
        get(fx.proxy_addr, "/nar/testnar.nar").unwrap().status,
        Some(200)
    );

    fx.reset_log();
    fx.set_faults("connection_reset=nar");
    let resp = get(fx.proxy_addr, "/nar/testnar.nar").unwrap();
    assert_eq!(
        resp.status, None,
        "reset must not produce a valid HTTP response"
    );
    assert!(resp.body.is_empty() || resp.short);
    await_fault_count(&fx, "connection-reset", 1);
}

/// Mode 4: truncated NAR at N%.
#[test]
fn truncated_nar_fault_short_reads() {
    let size = 100_000;
    let fx = Fixture::with_nar(size);

    let full = get(fx.proxy_addr, "/nar/testnar.nar").unwrap();
    assert!(full.complete(), "baseline is a complete transfer");

    fx.reset_log();
    fx.set_faults("truncate_pct=40");
    let resp = get(fx.proxy_addr, "/nar/testnar.nar").unwrap();
    // Content-Length still advertises the full size; the body is short.
    assert_eq!(resp.content_length, Some(size as u64));
    assert!(
        !resp.complete(),
        "truncated body must be shorter than Content-Length"
    );
    assert!(resp.body.len() < size, "body was truncated");
    assert!(!resp.body.is_empty(), "some bytes still sent");
    // ~40% of the payload, within one stream buffer.
    let expected = size * 40 / 100;
    assert!(
        (resp.body.len() as i64 - expected as i64).abs() <= 64 * 1024,
        "truncated at ~40%: got {} want ~{expected}",
        resp.body.len()
    );
    await_fault_count(&fx, "truncated-nar", 1);

    // The CACHE is NOT corrupted by the fault: the stored NAR is whole+correct.
    assert_eq!(fx.cached_nar().as_deref(), Some(fx.origin_nar().as_slice()));
}

/// Mode 5: corrupted NAR bytes (same length, different content).
#[test]
fn corrupt_nar_fault_alters_bytes_not_length() {
    let size = 20_000;
    let fx = Fixture::with_nar(size);
    let origin = fx.origin_nar();

    let clean = get(fx.proxy_addr, "/nar/testnar.nar").unwrap();
    assert_eq!(clean.body, origin, "baseline bytes are correct");

    fx.reset_log();
    fx.set_faults("corrupt_nar=1");
    let resp = get(fx.proxy_addr, "/nar/testnar.nar").unwrap();
    assert_eq!(resp.status, Some(200));
    assert_eq!(
        resp.body.len(),
        origin.len(),
        "length unchanged (Content-Length matches)"
    );
    assert_ne!(resp.body, origin, "bytes corrupted");
    await_fault_count(&fx, "corrupt-nar", 1);

    // Cache integrity holds even though the fault served corrupt bytes.
    assert_eq!(fx.cached_nar().as_deref(), Some(origin.as_slice()));
}

/// Mode 6: wrong/stale narinfo.
#[test]
fn wrong_narinfo_fault_mutates_the_metadata() {
    let fx = Fixture::with_nar(4096);
    let origin_info = std::fs::read(fx.origin_dir.join("test.narinfo")).unwrap();

    let clean = get(fx.proxy_addr, "/test.narinfo").unwrap();
    assert_eq!(clean.body, origin_info, "baseline narinfo is verbatim");

    fx.reset_log();
    fx.set_faults("wrong_narinfo=1");
    let resp = get(fx.proxy_addr, "/test.narinfo").unwrap();
    assert_eq!(resp.status, Some(200));
    assert_ne!(resp.body, origin_info, "narinfo mutated");
    // Specifically the NarHash line differs.
    let served = resp.body_string();
    assert!(served.contains("NarHash:"), "still a narinfo");
    assert!(
        !served.contains("1111111111111111111111111111111111111111111111111111"),
        "the original NarHash value is gone"
    );
    await_fault_count(&fx, "wrong-narinfo", 1);

    // Cache keeps the correct narinfo.
    assert!(fx.cached_nar().is_none()); // nar not fetched
    let cached_info = std::fs::read(fx.cache_dir.join("test.narinfo")).unwrap();
    assert_eq!(cached_info, origin_info, "cached narinfo stays correct");
}

/// Mode 7: upstream unreachable - fast, clean gateway failure, no upstream
/// contacted.
///
/// "Fails fast" is NOT stated as "< N ms of wall clock" - that is a clock the
/// test does not own under CI load (a loaded host can push a healthy fast-fail
/// past any fixed bound). It is stated as the identity the bound stood for: the
/// gateway answers WITHOUT contacting the upstream. The second proxy below sits
/// in front of an upstream that ACCEPTS and never answers, so a proxy that
/// contacted it (the mutation: drop the fast-fail) parks at the upstream's
/// never-arriving response until its 60 s idle timeout - the client read bound
/// fires instead of a 502, and the contact counter is nonzero.
#[test]
fn unreachable_fault_fails_fast_without_contacting_the_upstream() {
    let fx = Fixture::with_nar(4096);

    // Fault off: a real 200 through a healthy upstream.
    assert_eq!(
        get(fx.proxy_addr, "/nar/testnar.nar").unwrap().status,
        Some(200)
    );

    fx.reset_log();
    fx.set_faults("unreachable=1");
    let resp = get(fx.proxy_addr, "/nar/testnar.nar").unwrap();
    assert_eq!(resp.status, Some(502), "unreachable surfaces as 502");
    await_fault_count(&fx, "unreachable", 1);

    // The fast-fail identity against an upstream that would hang a proxy that
    // waited on it. The 30 s read bound is a HANG GUARD between the two
    // behaviours (immediate 502 vs parked ~60 s at the upstream), not the
    // claim; the claim is the 502 plus a contact count of zero.
    let contacts = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&contacts);
    let hanging_upstream = server::spawn(
        "127.0.0.1:0".parse().unwrap(),
        move |_request: Request, _stream: TcpStream| {
            counted.fetch_add(1, Ordering::SeqCst);
            // Never answer; bound the leak of a detached handler thread.
            let deadline = Instant::now() + Duration::from_secs(120);
            while Instant::now() < deadline {
                thread::sleep(Duration::from_secs(1));
            }
        },
    )
    .expect("hanging upstream binds");
    let cache_dir =
        std::env::temp_dir().join(format!("testproxy-unreachable-{}", std::process::id()));
    std::fs::create_dir_all(&cache_dir).unwrap();
    let config = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        upstream: origin::base_url(hanging_upstream.addr),
        cache_dir: cache_dir.clone(),
        ..Config::default()
    };
    let (proxy, _state) = testproxy::spawn(config).expect("proxy binds");
    let armed = raw_request(proxy.addr, "POST", "/__testproxy/faults?unreachable=1").unwrap();
    assert_eq!(
        armed.status,
        Some(200),
        "fault armed: {}",
        armed.body_string()
    );

    let resp = raw_request_with_timeout(
        proxy.addr,
        "GET",
        "/nar/testnar.nar",
        Duration::from_secs(30),
    )
    .expect("the 502 arrives without parking at the hanging upstream");
    assert_eq!(resp.status, Some(502), "unreachable surfaces as 502");
    assert_eq!(
        contacts.load(Ordering::SeqCst),
        0,
        "the fault answers WITHOUT contacting the upstream (that is what fails \
         fast means: no wait on a down upstream)"
    );
    proxy.shutdown();
    let _ = std::fs::remove_dir_all(&cache_dir);
}

fn admin_held(fx: &Fixture) -> (Option<u64>, Option<String>) {
    let response =
        raw_request(fx.proxy_addr, "GET", "/__testproxy/held").expect("held endpoint reachable");
    assert_eq!(response.status, Some(200));
    let body = response.body_string();
    let inner = body
        .strip_prefix("{\"held_at\":")
        .and_then(|value| value.strip_suffix('}'))
        .unwrap_or_else(|| panic!("held endpoint returned malformed JSON: {body:?}"));
    let (held_at_raw, narinfo_raw) = inner
        .split_once(",\"narinfo_held\":")
        .unwrap_or_else(|| panic!("held endpoint missing narinfo_held field: {body:?}"));
    let held_at = (held_at_raw != "null").then(|| {
        held_at_raw
            .parse()
            .unwrap_or_else(|_| panic!("held endpoint returned a non-integer: {body:?}"))
    });
    let narinfo_held = (narinfo_raw != "null").then(|| {
        narinfo_raw
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or_else(|| panic!("held endpoint returned malformed narinfo_held: {body:?}"))
            .to_string()
    });
    (held_at, narinfo_held)
}

fn admin_held_at(fx: &Fixture) -> Option<u64> {
    admin_held(fx).0
}

fn admin_held_narinfo(fx: &Fixture) -> Option<String> {
    admin_held(fx).1
}

/// Mode 9: the armed hold stops exactly one NAR stream mid-body, at or past the
/// offset, until the fault is cleared; the stream then completes byte-correct.
/// A second stream under the same arming is not held.
#[test]
fn hold_nar_fault_stops_one_stream_mid_body_until_cleared() {
    let size = 2 * 1024 * 1024;
    let hold_at: u64 = 512 * 1024;
    let fx = Fixture::with_nar(size);
    // Prime the cache so the held stream and the second one are independent hits
    // (a same-path miss would otherwise wait on the held leader).
    assert!(get(fx.proxy_addr, "/nar/testnar.nar").unwrap().complete());

    fx.reset_log();
    fx.set_faults(&format!("hold_nar_at_bytes={hold_at}"));
    assert_eq!(
        admin_held_at(&fx),
        None,
        "nothing held before a stream starts"
    );

    let proxy_addr = fx.proxy_addr;
    let held = thread::spawn(move || {
        common::raw_request_with_timeout(
            proxy_addr,
            "GET",
            "/nar/testnar.nar",
            Duration::from_secs(60),
        )
        .expect("held NAR request completes after release")
    });

    let deadline = Instant::now() + LOG_VISIBILITY_DEADLINE;
    let mut held_at = admin_held_at(&fx);
    while held_at.is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
        held_at = admin_held_at(&fx);
    }
    let held_at = held_at.expect("the armed hold stops the stream");
    assert!(
        held_at >= hold_at && held_at < size as u64,
        "held mid-body at or past the offset: held_at={held_at} offset={hold_at} size={size}"
    );
    // Held, not finished: the stream stays in flight well past a loopback transfer.
    thread::sleep(Duration::from_millis(300));
    assert!(
        !held.is_finished(),
        "the held stream does not complete while armed"
    );
    assert_eq!(
        fx.state.in_flight(),
        1,
        "the held stream is still in flight"
    );

    let second = get(fx.proxy_addr, "/nar/testnar.nar").unwrap();
    assert!(
        second.complete(),
        "one stream per arming: a second stream is not held"
    );
    assert_eq!(second.body, fx.origin_nar());

    fx.clear_faults();
    let resumed = held.join().expect("request thread does not panic");
    assert!(resumed.complete(), "the released stream completes");
    assert_eq!(
        resumed.body,
        fx.origin_nar(),
        "the released stream is byte-correct"
    );
    await_fault_count(&fx, "held-nar", 1);
    assert_eq!(
        admin_held_at(&fx),
        None,
        "clearing the faults resets the hold"
    );
}

/// Mode 10: the armed narinfo hold stops exactly one narinfo request before any
/// response bytes are written until the fault is cleared; a second narinfo under
/// the same arming is not held, and clearing the fault releases the held request
/// byte-correct.
#[test]
fn hold_narinfo_fault_stops_one_narinfo_until_cleared() {
    let fx = Fixture::with_nar(1024);
    let expected = std::fs::read(fx.origin_dir.join("test.narinfo")).unwrap();

    fx.reset_log();
    fx.set_faults("hold_narinfo=1");
    assert_eq!(
        admin_held_narinfo(&fx),
        None,
        "nothing held before a narinfo request arrives"
    );

    let proxy_addr = fx.proxy_addr;
    let held = thread::spawn(move || {
        common::raw_request_with_timeout(
            proxy_addr,
            "GET",
            "/test.narinfo",
            Duration::from_secs(60),
        )
        .expect("held narinfo request completes after release")
    });

    let deadline = Instant::now() + LOG_VISIBILITY_DEADLINE;
    let mut held_path = admin_held_narinfo(&fx);
    while held_path.is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
        held_path = admin_held_narinfo(&fx);
    }
    assert_eq!(
        held_path.as_deref(),
        Some("/test.narinfo"),
        "the armed hold reports the held narinfo path"
    );

    // Held, not finished: the request stays in flight until explicitly released.
    thread::sleep(Duration::from_millis(300));
    assert!(
        !held.is_finished(),
        "the held narinfo does not complete while armed"
    );
    assert_eq!(
        fx.state.in_flight(),
        1,
        "the held narinfo request is still in flight"
    );

    // One request per arming: a second narinfo request is not held.
    let second = get(fx.proxy_addr, "/test.narinfo").unwrap();
    assert_eq!(second.status, Some(200));
    assert_eq!(second.body, expected);

    fx.clear_faults();
    let resumed = held.join().expect("request thread does not panic");
    assert_eq!(resumed.status, Some(200));
    assert_eq!(
        resumed.body, expected,
        "the released narinfo completes byte-correct"
    );
    await_fault_count(&fx, "held-narinfo", 1);
    assert_eq!(
        admin_held_narinfo(&fx),
        None,
        "clearing the faults resets the narinfo hold"
    );
}
