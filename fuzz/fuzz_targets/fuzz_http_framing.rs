//! Coverage-guided fuzz target for HTTP framing and hop-by-hop header hygiene.
//!
//! Exercises `connection_header_is_malformed`, `has_unsupported_transfer_coding`,
//! `has_ambiguous_framing`, `connection_listed_tokens`, and `forward_headers`.
//! Invariants: never panics; any `Connection` member with internal whitespace (or
//! non-tchar bytes) fails closed; any empty `Transfer-Encoding` member fails
//! closed; `Transfer-Encoding` + `Content-Length` is flagged ambiguous;
//! `forward_headers` strips all static and `Connection`-listed hop-by-hop headers.
#![no_main]

use daemon_core::fuzz_support::{
    connection_header_is_malformed, connection_listed_tokens, forward_headers,
    has_ambiguous_framing, has_unsupported_transfer_coding,
};
use http::header::{
    HeaderName, HeaderValue, CONNECTION, CONTENT_LENGTH, TRANSFER_ENCODING, UPGRADE,
};
use http::HeaderMap;
use libfuzzer_sys::fuzz_target;

const STATIC_HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

fn check_headers(headers: &HeaderMap) {
    let conn_malformed = connection_header_is_malformed(headers);
    let unsupported_te = has_unsupported_transfer_coding(headers);
    let ambiguous = has_ambiguous_framing(headers);

    // Ambiguous framing: both Transfer-Encoding and Content-Length present.
    assert_eq!(
        ambiguous,
        headers.contains_key(TRANSFER_ENCODING) && headers.contains_key(CONTENT_LENGTH),
        "has_ambiguous_framing disagreed with TE+CL presence"
    );

    // Connection header invariant: any member with internal whitespace (or any
    // non-tchar byte after outer ASCII whitespace trimming) must fail closed.
    let mut expected_conn_malformed = false;
    for value in headers.get_all(CONNECTION) {
        for member in value.as_bytes().split(|&b| b == b',') {
            let trimmed = member.trim_ascii();
            if trimmed.iter().any(|b| b.is_ascii_whitespace()) {
                assert!(
                    conn_malformed,
                    "Connection member with internal whitespace did not fail closed: {:?}",
                    value
                );
            }
            if trimmed.iter().any(|&b| !is_tchar(b)) {
                expected_conn_malformed = true;
            }
        }
    }
    assert_eq!(
        conn_malformed, expected_conn_malformed,
        "connection_header_is_malformed disagreed with RFC 7230 token-list oracle"
    );

    // Transfer-Encoding invariant: any empty member or multiple members must fail closed.
    let mut te_members = 0usize;
    let mut saw_empty_te_member = false;
    for value in headers.get_all(TRANSFER_ENCODING) {
        for member in value.as_bytes().split(|&b| b == b',') {
            let trimmed = member.trim_ascii();
            if trimmed.is_empty() {
                saw_empty_te_member = true;
            } else {
                te_members += 1;
            }
        }
    }
    if saw_empty_te_member {
        assert!(
            unsupported_te,
            "empty Transfer-Encoding member did not fail closed"
        );
    }
    if te_members > 1 {
        assert!(
            unsupported_te,
            "multiple Transfer-Encoding members did not fail closed"
        );
    }

    // Hop-by-hop stripping invariant on forward_headers / connection_listed_tokens.
    let listed = connection_listed_tokens(headers);
    let mut forwarded = HeaderMap::new();
    forward_headers(&mut forwarded, headers);
    for (name, _) in &forwarded {
        let lower = name.as_str();
        assert!(
            !STATIC_HOP_BY_HOP.contains(&lower),
            "forward_headers leaked static hop-by-hop header {lower}"
        );
        assert!(
            !listed.contains(lower.as_bytes()),
            "forward_headers leaked Connection-listed header {lower}"
        );
    }
}

fn build_tagged_headers(data: &[u8]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for record in data.split(|&b| b == b'\n') {
        let Some((&tag, rest)) = record.split_first() else {
            continue;
        };
        let name = match tag % 10 {
            0 => CONNECTION,
            1 => TRANSFER_ENCODING,
            2 => CONTENT_LENGTH,
            3 => HeaderName::from_static("keep-alive"),
            4 => HeaderName::from_static("te"),
            5 => HeaderName::from_static("trailer"),
            6 => UPGRADE,
            7 => HeaderName::from_static("x-hop"),
            8 => HeaderName::from_static("x-end-to-end"),
            _ => {
                let Some(colon) = rest.iter().position(|&b| b == b':') else {
                    continue;
                };
                let Ok(name) = HeaderName::from_bytes(&rest[..colon]) else {
                    continue;
                };
                if let Ok(val) = HeaderValue::from_bytes(&rest[colon + 1..]) {
                    headers.append(name, val);
                }
                continue;
            }
        };
        if let Ok(val) = HeaderValue::from_bytes(rest) {
            headers.append(name, val);
        }
    }
    headers
}

fn build_colon_headers(data: &[u8]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for line in data.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            continue;
        };
        let Ok(name) = HeaderName::from_bytes(line[..colon].trim_ascii()) else {
            continue;
        };
        let Ok(val) = HeaderValue::from_bytes(line[colon + 1..].trim_ascii()) else {
            continue;
        };
        headers.append(name, val);
    }
    headers
}

fuzz_target!(|data: &[u8]| {
    check_headers(&build_tagged_headers(data));
    check_headers(&build_colon_headers(data));
});
