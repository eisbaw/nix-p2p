//! The admission cap recovers once the inbound header-read phase is bounded.
//!
//! `server::serve` hands every accepted connection to the task supervisor,
//! whose registry is capped, so a connection that never finishes its request
//! head used to hold a slot FOREVER: enough slow-partial-header clients shed
//! every NEW connection indefinitely. `serve` now arms hyper's per-head
//! `header_read_timeout` (with the `Timer` it needs to take effect), which
//! hyper drops the moment the head completes - the bound covers the header
//! phase only, never a long NAR body.
//!
//! The oracle: saturate the cap with partial-head connections, prove a
//! well-formed NEW request is shed, then let the header deadline expire
//! (mock-advanced, so the bound costs no real wait) and prove the SAME request
//! is served - the recovery that never happens without the bound.
//!
//! BITE: before the bound, the stalled clients hold the cap forever; the
//! slot count never drops below it and the recovery request is shed too, so
//! the test fails at the final assertions.

mod common;

use std::time::{Duration, Instant};

use common::{MockResponse, MockUpstream, get, spawn_daemon};
use proc_supervisor::MAX_OWNED_TASKS;
use tokio::io::AsyncWriteExt;

/// Lift the soft fd limit to the hard limit, best effort. Saturation holds
/// two fds per slot (the stalled client's socket plus its accepted server
/// side), so a default 1024-soft limit would fail the setup for a reason
/// unrelated to what this test pins.
fn raise_fd_soft_limit() {
    let current = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    let raised = rustix::process::Rlimit {
        current: current.maximum,
        maximum: current.maximum,
    };
    let _ = rustix::process::setrlimit(rustix::process::Resource::Nofile, raised);
}

#[tokio::test]
async fn partial_head_saturation_sheds_then_recovers_after_the_bound() {
    raise_fd_soft_limit();

    // Never hit: a partial head never dispatches, and the recovery request
    // reads the locally-generated cache-info.
    let upstream = MockUpstream::start(|_, _| MockResponse::status(404));
    let (addr, daemon) = spawn_daemon(&upstream.base_url()).await;

    // Saturate: one incomplete request head per admission slot, then stall.
    let mut stalled = Vec::new();
    for _ in 0..MAX_OWNED_TASKS {
        let mut sock = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connect to daemon");
        // INCOMPLETE: no final blank line, so the head never finishes.
        sock.write_all(b"GET /nix-cache-info HTTP/1.1\r\nHost: stalled\r\n")
            .await
            .expect("write partial head");
        stalled.push(sock);
    }
    // Wait until the cap is genuinely full (every connection accepted and
    // registered), bounded so a broken setup fails instead of hanging.
    let deadline = Instant::now() + Duration::from_secs(10);
    while daemon.active_task_count() < MAX_OWNED_TASKS {
        assert!(
            Instant::now() < deadline,
            "the partial-head connections never filled the admission cap"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // SHED: past the cap, a well-formed request gets an immediate EOF - no
    // HTTP response at all.
    let shed = get(addr, "/nix-cache-info").await;
    assert!(
        shed.status.is_none(),
        "a connection past the admission cap must be shed, got status {:?}",
        shed.status
    );

    // Let the header-read bound expire. Time is paused so the 30 s bound costs
    // no real wait: the pending header deadlines fire, hyper closes every
    // stalled connection, and the slots drain back.
    tokio::time::pause();
    // Advance past the LAST-armed deadline (all of them are within the setup
    // window above).
    tokio::time::sleep(daemon_core::server::HEADER_READ_TIMEOUT + Duration::from_secs(5)).await;
    // The registry reaps finished tasks asynchronously; give the mock clock
    // room - bounded, so the pre-fix behaviour (slots never freed) fails here
    // instead of hanging.
    for _ in 0..1000 {
        if daemon.active_task_count() < MAX_OWNED_TASKS {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        daemon.active_task_count() < MAX_OWNED_TASKS,
        "the stalled connections' slots must free once the header bound expires"
    );

    // RECOVERY: the same well-formed request is now served.
    let recovered = get(addr, "/nix-cache-info").await;
    assert_eq!(
        recovered.status,
        Some(200),
        "recovery request must be served"
    );
    assert!(
        recovered.body_string().starts_with("StoreDir:"),
        "recovery must return a real cache-info, got {:?}",
        recovered.body_string()
    );

    drop(stalled);
}
