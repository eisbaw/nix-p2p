//! A plain static-file HTTP origin - the mock upstream the fixture caches in
//! front of.
//!
//! Task-3 ships the real signed fixture cache as a static tree; `just
//! fixtures-serve` serves it with Python. This origin is the same idea in-
//! process, used by the integration bite tests so they exercise the real wire
//! path (proxy -> upstream over TCP) without touching the gitignored generated
//! fixture output tree (which is absent inside a Nix build sandbox - the
//! source guard forbids Rust referencing it). Tests build their own tiny cache
//! tree in a temp dir and point this at it.

use crate::http::{self, Request};
use crate::server::{self, Server};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};

/// Serve `root` as a static binary cache on `127.0.0.1:port` (`port` 0 =
/// OS-assigned). Returns the running server; read its `addr` for the base URL.
pub fn spawn(root: PathBuf, port: u16) -> io::Result<Server> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    server::spawn(addr, move |request, stream| {
        handle(&root, request, stream);
    })
}

fn handle(root: &Path, request: Request, mut stream: TcpStream) {
    let not_found = |stream: &mut TcpStream| {
        let body = b"not found\n";
        if request.is_head() {
            http::write_head(
                stream,
                404,
                &[
                    ("Content-Type", "text/plain".into()),
                    ("Content-Length", body.len().to_string()),
                ],
            )
        } else {
            http::write_response(stream, 404, "text/plain", body)
        }
    };
    let relative = request.path().strip_prefix('/').unwrap_or("");
    // Same traversal guard as the cache: refuse anything that could escape.
    if relative.is_empty()
        || relative
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
    {
        let _ = not_found(&mut stream);
        return;
    }

    let path = root.join(relative);
    let content_type = content_type_for(relative);
    if request.is_head() {
        // Check readability and type just as GET does, without loading the file.
        let length = match std::fs::File::open(&path).and_then(|file| file.metadata()) {
            Ok(meta) if meta.is_file() => meta.len(),
            _ => {
                let _ = not_found(&mut stream);
                return;
            }
        };
        let headers = [
            ("Content-Type", content_type.to_string()),
            ("Content-Length", length.to_string()),
        ];
        let _ = http::write_head(&mut stream, 200, &headers);
    } else if let Ok(bytes) = std::fs::read(&path) {
        let _ = http::write_response(&mut stream, 200, content_type, &bytes);
    } else {
        let _ = not_found(&mut stream);
    }
}

fn content_type_for(path: &str) -> &'static str {
    if path == "nix-cache-info" {
        "text/x-nix-cache-info"
    } else if path.ends_with(".narinfo") {
        "text/x-nix-narinfo"
    } else if path.contains("/nar/") || path.starts_with("nar/") {
        "application/x-nix-nar"
    } else {
        "application/octet-stream"
    }
}

/// The base URL a proxy should use to reach a server on `addr`.
pub fn base_url(addr: SocketAddr) -> String {
    format!("http://{addr}")
}

/// Convenience for tests/manual use: fetch a full response body over HTTP.
/// Returns `(status, body)`. Small-response helper - not for NAR streaming.
pub fn get(addr: SocketAddr, path: &str) -> io::Result<(u16, Vec<u8>)> {
    use std::io::{Read, Write};
    let mut stream = TcpStream::connect(addr)?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no header terminator"))?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no status"))?;
    Ok((status, raw[split + 4..].to_vec()))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::Read;

    // Count bytes returned to this thread even when the file is in page cache.
    fn read_bytes() -> u64 {
        std::fs::read_to_string("/proc/thread-self/io")
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("rchar: "))
            .unwrap()
            .parse()
            .unwrap()
    }

    fn assert_metadata_only(label: &str, serve: impl FnOnce(&Path, Request, TcpStream)) {
        const SIZE: u64 = 8 * 1024 * 1024;
        let root = std::env::temp_dir().join(format!(
            "testproxy-perf23-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("nar")).unwrap();
        std::fs::File::create(root.join("nar/sparse.nar"))
            .unwrap()
            .set_len(SIZE)
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        let request = Request {
            method: "HEAD".into(),
            target: "/nar/sparse.nar".into(),
            headers: Vec::new(),
        };
        let before = read_bytes();
        serve(&root, request, server);
        let read = read_bytes() - before;
        std::fs::remove_dir_all(root).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200 "));
        assert!(
            head.lines()
                .any(|line| line == format!("Content-Length: {SIZE}"))
        );
        assert!(body.is_empty());
        assert!(read < 64 * 1024, "{label} HEAD read {read} bytes");
    }

    #[test]
    fn perf23_origin_head_does_not_read_nar() {
        assert_metadata_only("origin", handle);
    }

    #[test]
    fn perf23_cached_head_does_not_read_nar() {
        assert_metadata_only("cached", |root, request, stream| {
            let state = crate::proxy::State::new(crate::config::Config {
                cache_dir: root.to_owned(),
                ..Default::default()
            })
            .unwrap();
            crate::proxy::handle(&state, request, stream);
        });
    }
}
