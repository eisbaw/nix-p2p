//! Record NAR transfer samples ([`peer_fabric::transfer_stats`]) as bodies stream (TASK-337).
//!
//! A sample is recorded when the body ends, or when it is dropped after every byte the
//! response promised was delivered (Nix often closes once it has `Content-Length` bytes,
//! before the final empty poll). A body abandoned short of that records nothing here; the
//! caller records explicit failures with [`record_failure`].

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Bytes;
use http_body::{Body, Frame};
use http_body_util::BodyExt;
use peer_fabric::transfer_stats::{self, Sample};

use crate::source::{NarBody, UpstreamResponse};

struct StatsBody {
    inner: NarBody,
    stats: &'static transfer_stats::TransferStats,
    source: String,
    started: Instant,
    ttfb_ms: u64,
    expected: Option<u64>,
    bytes: u64,
    recorded: bool,
}

impl StatsBody {
    fn record(&mut self) {
        if self.recorded {
            return;
        }
        self.recorded = true;
        self.stats.record(
            &self.source,
            Sample {
                ttfb_ms: self.ttfb_ms,
                bytes: self.bytes,
                total_ms: self.started.elapsed().as_millis() as u64,
            },
        );
    }
}

impl Body for StatsBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        let polled = Pin::new(&mut self.inner).poll_frame(cx);
        match &polled {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    self.bytes += data.len() as u64;
                }
                if self.inner.is_end_stream() {
                    self.record();
                }
            }
            Poll::Ready(None) => self.record(),
            _ => {}
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for StatsBody {
    fn drop(&mut self) {
        if self.expected.is_some_and(|n| n > 0 && self.bytes >= n) {
            self.record();
        }
    }
}

/// Wrap a 200 response so its body is recorded under `source` when it completes. `started`
/// is when the request began; the headers arriving now give the TTFB.
pub fn measured(response: UpstreamResponse, source: String, started: Instant) -> UpstreamResponse {
    measured_at(response, source, started, transfer_stats::global())
}

/// [`measured`] into `stats` instead of the global table (the raw fallback meters its own
/// compressed file body and injects a private table in tests).
pub fn measured_at(
    response: UpstreamResponse,
    source: String,
    started: Instant,
    stats: &'static transfer_stats::TransferStats,
) -> UpstreamResponse {
    if response.status != 200 {
        return response;
    }
    let expected = response
        .headers
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let UpstreamResponse {
        status,
        headers,
        body,
        source: response_source,
    } = response;
    UpstreamResponse {
        status,
        headers,
        body: StatsBody {
            inner: body,
            stats,
            source,
            started,
            ttfb_ms: started.elapsed().as_millis() as u64,
            expected,
            bytes: 0,
            recorded: false,
        }
        .boxed(),
        source: response_source,
    }
}

/// Remember an upstream narinfo's FileSize and NarSize for the peer-or-upstream estimate
/// (TASK-341). Only compressed narinfos count: a raw one may be a LAN-signed narinfo,
/// whose FileSize is the peer's raw wire, not the upstream's.
pub fn observe_upstream_narinfo(correlation: &crate::catalog::Correlation, body: &[u8]) {
    if correlation.transport.compression != crate::source::NarCompression::Compressed {
        return;
    }
    let (Some(file_size), Ok(key)) = (
        crate::catalog::file_size(body),
        correlation
            .nar_hash
            .as_str()
            .parse::<crate::claim::NarHashKey>(),
    ) else {
        return;
    };
    transfer_stats::global().observe_upstream_narinfo(
        *key.as_bytes(),
        correlation.nar_size,
        file_size,
    );
}

/// Record a failed attempt at `source` (no bytes after `started`): a zero-bandwidth sample, so
/// a peer that keeps failing loses the "faster than upstream" comparison.
pub fn record_failure(source: &str, started: Instant) {
    let ms = started.elapsed().as_millis() as u64;
    transfer_stats::global().record(
        source,
        Sample {
            ttfb_ms: ms,
            bytes: 0,
            total_ms: ms,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_completed_body_is_recorded_and_a_short_drop_is_not() {
        let key = format!("test-{}", std::process::id());
        let body = crate::body::full(Bytes::from_static(b"0123456789"));
        let mut headers = http::HeaderMap::new();
        headers.insert(http::header::CONTENT_LENGTH, 10u64.into());
        let resp = measured(
            UpstreamResponse {
                status: 200,
                headers: headers.clone(),
                body,
                source: None,
            },
            key.clone(),
            Instant::now(),
        );
        let got = resp.body.collect().await.unwrap().to_bytes();
        assert_eq!(got.len(), 10);
        let s = transfer_stats::global().summary(&key).unwrap();
        assert_eq!(s.samples, 1);

        // Dropped before any byte: nothing recorded.
        let short = measured(
            UpstreamResponse {
                status: 200,
                headers,
                body: crate::body::full(Bytes::from_static(b"0123456789")),
                source: None,
            },
            key.clone(),
            Instant::now(),
        );
        drop(short);
        assert_eq!(transfer_stats::global().summary(&key).unwrap().samples, 1);
    }
}
