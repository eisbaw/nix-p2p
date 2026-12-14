//! Back every raw NAR URL the daemon hands out (TASK-310, TASK-353).
//!
//! A narinfo the daemon serves as `Compression: none` (rewritten from the upstream's because a
//! LAN peer holds the NAR, or a LAN-signed narinfo) promises `nar/<narhash>.nar`, FileHash ==
//! NarHash, FileSize == NarSize. The upstream has no such file, so forwarding that URL after a
//! peer failure was a 404 for Nix. Here:
//!
//! * [`BoundedRawPeer`] bounds the peer: headers within [`RAW_PEER_HEADERS_WITHIN`], then no
//!   body gap longer than [`RAW_PEER_BODY_IDLE`]. A peer over either bound is left for the
//!   upstream; a body that stalls after bytes went to Nix is continued from the upstream at
//!   the same offset (the bytes are the same NAR, Nix checks NarHash over all of them).
//! * [`UpstreamRawNar`] produces the promised raw bytes from the upstream: it fetches the
//!   upstream's narinfo for the same store path, requires the same NarHash and NarSize,
//!   streams the compressed file it names, decompresses it and checks NarSize and NarHash
//!   before the body ends (a mismatch ends the body with an error, never a clean EOF).
//!   The upstream answering 404 (a custom path) is passed on as 404, which Nix falls back on.
//!
//! Privacy: the upstream is asked for the store path only after the LAN could not serve it
//! (the peer failed, was over its bound, or no live peer lists it), the same rule as the
//! narinfo race. A NAR whose narinfo was not raw never reaches this module.

use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use http_body::{Body, Frame};
use http_body_util::BodyExt;
use sha2::{Digest, Sha256};

use crate::catalog::NarCatalog;
use crate::claim::NarHashKey;
use crate::source::{
    NarBody, NarCompression, NarKey, NarPathToken, NarSource, NarinfoSource, NarinfoTransport,
    SourceError, StoreHash, UpstreamResponse,
};

/// How long a peer may take to commit headers for a raw NAR. Discovery plus the peer's
/// first chunk takes 10-60 ms on a LAN; a peer still silent after this is busy or stuck,
/// and the upstream (one narinfo plus one file round trip) is the faster bet.
pub const RAW_PEER_HEADERS_WITHIN: Duration = Duration::from_secs(1);
/// The longest gap between two body chunks from a peer before the rest of the NAR is taken
/// from the upstream.
pub const RAW_PEER_BODY_IDLE: Duration = Duration::from_secs(1);
/// Decompressed chunks buffered between the decoder thread and the HTTP body.
const CHANNEL_DEPTH: usize = 4;

type Chunk = Result<Bytes, io::Error>;

/// The upstream file that carries a raw NAR, and how to decode it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamFile {
    pub token: NarPathToken,
    pub codec: Codec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    None,
    Zstd,
    Xz,
}

/// Why the upstream cannot back a raw NAR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoUpstreamFile {
    /// Its narinfo has no usable URL/NarHash/NarSize.
    Malformed,
    /// It describes different NAR bytes than the raw narinfo promised.
    OtherNar,
    /// Its compression is not one the daemon decodes.
    Unsupported(String),
}

/// Pure: which upstream file backs the raw NAR `want` (NarHash, NarSize), from the
/// upstream's narinfo for the same store path.
pub fn upstream_file(
    narinfo: &[u8],
    want: &NarHashKey,
    want_size: u64,
) -> Result<UpstreamFile, NoUpstreamFile> {
    let c = crate::catalog::parse_correlation(narinfo).ok_or(NoUpstreamFile::Malformed)?;
    let hash = NarHashKey::try_from(&c.nar_hash).map_err(|_| NoUpstreamFile::Malformed)?;
    if hash != *want || c.nar_size != want_size {
        return Err(NoUpstreamFile::OtherNar);
    }
    let compression = String::from_utf8_lossy(narinfo)
        .lines()
        .find_map(|l| l.strip_prefix("Compression:").map(|v| v.trim().to_owned()))
        .unwrap_or_else(|| "bzip2".to_owned()); // Nix's default when the line is absent
    let codec = match compression.as_str() {
        "none" => Codec::None,
        "zstd" => Codec::Zstd,
        "xz" => Codec::Xz,
        other => return Err(NoUpstreamFile::Unsupported(other.to_owned())),
    };
    Ok(UpstreamFile {
        token: c.token,
        codec,
    })
}

/// The store hash of `/nix/store/<hash>-<name>`.
fn store_hash_of(store_path: &str) -> Option<StoreHash> {
    let name = store_path.rsplit('/').next()?;
    let hash = name.get(..32)?;
    (name.as_bytes().get(32) == Some(&b'-')).then(|| StoreHash::new(hash))
}

fn raw_key(key: &NarKey) -> Option<(&crate::source::NarHash, &NarPathToken)> {
    match key {
        NarKey::SignedNarHash {
            hash,
            upstream_hint,
            transport,
        } if transport.compression == NarCompression::Raw => Some((hash, upstream_hint)),
        _ => None,
    }
}

fn status_only(status: u16) -> UpstreamResponse {
    UpstreamResponse {
        status,
        headers: http::HeaderMap::new(),
        body: crate::body::empty(),
    }
}

/// An HTTP body fed by a channel; a terminal `Err` is delivered as a body error.
struct ChannelBody {
    rx: tokio::sync::mpsc::Receiver<Chunk>,
}

impl Body for ChannelBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        self.get_mut()
            .rx
            .poll_recv(cx)
            .map(|chunk| chunk.map(|c| c.map(Frame::data)))
    }
}

fn channel_body(rx: tokio::sync::mpsc::Receiver<Chunk>) -> NarBody {
    ChannelBody { rx }.boxed()
}

/// Blocking `Read` over the compressed body chunks.
struct ChannelReader {
    rx: tokio::sync::mpsc::Receiver<Chunk>,
    buf: Bytes,
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.buf.is_empty() {
            match self.rx.blocking_recv() {
                Some(Ok(bytes)) => self.buf = bytes,
                Some(Err(error)) => return Err(error),
                None => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len());
        out[..n].copy_from_slice(&self.buf.split_to(n));
        Ok(n)
    }
}

/// Blocking `Write` of the decoded NAR: hashes and counts every byte, drops the first
/// `skip` (already sent by a peer), forwards the rest.
struct VerifyingSink {
    tx: tokio::sync::mpsc::Sender<Chunk>,
    hasher: Sha256,
    written: u64,
    limit: u64,
    skip: u64,
}

impl Write for VerifyingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written += buf.len() as u64;
        if self.written > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "upstream NAR is longer than its NarSize",
            ));
        }
        self.hasher.update(buf);
        let skipped = (self.skip.min(buf.len() as u64)) as usize;
        self.skip -= skipped as u64;
        if skipped < buf.len() {
            self.tx
                .blocking_send(Ok(Bytes::copy_from_slice(&buf[skipped..])))
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client went away"))?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Decode `input` with `codec` into `sink`; then check NarSize and NarHash.
fn decode_and_verify(
    codec: Codec,
    input: ChannelReader,
    mut sink: VerifyingSink,
    want: NarHashKey,
) -> io::Result<()> {
    let mut input = io::BufReader::new(input);
    match codec {
        Codec::None => {
            io::copy(&mut input, &mut sink)?;
        }
        Codec::Zstd => zstd::stream::copy_decode(&mut input, &mut sink)?,
        Codec::Xz => lzma_rs::xz_decompress(&mut input, &mut sink)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("xz: {e}")))?,
    }
    if sink.written != sink.limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "upstream NAR has {} bytes, NarSize is {}",
                sink.written, sink.limit
            ),
        ));
    }
    let got = NarHashKey::from_sha256_bytes(sink.hasher.finalize().into());
    if got != want {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("upstream NAR hashes to {got}, narinfo promised {want}"),
        ));
    }
    Ok(())
}

/// The upstream's own narinfo and file endpoints, as [`UpstreamRawNar`] needs them.
pub struct UpstreamFiles {
    pub narinfo: Arc<dyn NarinfoSource>,
    /// Proxies the file (a redirect would hand Nix the compressed bytes).
    pub nar: Arc<dyn NarSource>,
}

/// The raw NAR from the upstream's compressed file (module docs). As a [`NarSource`] it is the
/// fallback behind the p2p source: a raw key is served here, any other key by `other` (the
/// upstream proxy or redirect, unchanged).
pub struct UpstreamRawNar {
    /// The upstream's narinfos (no LAN, no disk cache: the upstream's own answer).
    narinfo: Arc<dyn NarinfoSource>,
    /// The upstream's files, proxied (never redirected: the bytes are decoded here).
    files: Arc<dyn NarSource>,
    /// Raw URL token -> store path, learned when the raw narinfo was served.
    catalog: Arc<NarCatalog>,
    other: Arc<dyn NarSource>,
}

impl UpstreamRawNar {
    pub fn new(
        narinfo: Arc<dyn NarinfoSource>,
        files: Arc<dyn NarSource>,
        catalog: Arc<NarCatalog>,
        other: Arc<dyn NarSource>,
    ) -> Self {
        Self {
            narinfo,
            files,
            catalog,
            other,
        }
    }

    /// The raw NAR `key` names, from the upstream, without its first `skip` bytes. `Ok(404)`
    /// when the upstream does not hold that NAR. `None` when the daemon does not know the
    /// store path behind the raw token (the caller keeps its old path).
    async fn open(
        &self,
        key: &NarKey,
        nar_size: u64,
        skip: u64,
        budget: Option<Duration>,
    ) -> Option<Result<UpstreamResponse, SourceError>> {
        let (hash, token) = raw_key(key)?;
        let store_hash = self
            .catalog
            .meta_for_token(token.as_str())
            .and_then(|meta| meta.store_path)
            .and_then(|path| store_hash_of(&path))?;
        Some(
            self.open_store_hash(hash, &store_hash, nar_size, skip, budget)
                .await,
        )
    }

    async fn open_store_hash(
        &self,
        hash: &crate::source::NarHash,
        store_hash: &StoreHash,
        nar_size: u64,
        skip: u64,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        let want = NarHashKey::try_from(hash)
            .map_err(|e| SourceError::Upstream(format!("raw NAR key {}: {e}", hash.as_str())))?;
        let narinfo = self.narinfo.fetch_within(store_hash, budget).await?;
        if narinfo.status != 200 {
            eprintln!(
                "daemon: raw NAR {want}: upstream narinfo for {} is {}; answering {}",
                store_hash.as_str(),
                narinfo.status,
                narinfo.status
            );
            return Ok(status_only(narinfo.status));
        }
        let narinfo = http_body_util::Limited::new(narinfo.body, crate::source::MAX_NARINFO_BYTES)
            .collect()
            .await
            .map_err(|e| SourceError::Upstream(format!("reading upstream narinfo: {e}")))?
            .to_bytes();
        let file = match upstream_file(&narinfo, &want, nar_size) {
            Ok(file) => file,
            Err(why) => {
                eprintln!(
                    "daemon: raw NAR {want}: the upstream cannot back it ({why:?}); answering 404"
                );
                return Ok(status_only(404));
            }
        };
        let compression = if file.codec == Codec::None {
            NarCompression::Raw
        } else {
            NarCompression::Compressed
        };
        let file_key = NarKey::SignedNarHash {
            hash: hash.clone(),
            upstream_hint: file.token.clone(),
            transport: NarinfoTransport { compression },
        };
        let response = self
            .files
            .resolve_within(&file_key, Some(nar_size), budget)
            .await?;
        if response.status != 200 {
            eprintln!(
                "daemon: raw NAR {want}: upstream file nar/{} is {}",
                file.token.as_str(),
                response.status
            );
            return Ok(status_only(response.status));
        }
        println!(
            "daemon: raw NAR {want} served from upstream nar/{} ({:?}), skipping {skip} bytes",
            file.token.as_str(),
            file.codec
        );
        Ok(self.decoded(response.body, file.codec, want, nar_size, skip))
    }

    fn decoded(
        &self,
        mut compressed: NarBody,
        codec: Codec,
        want: NarHashKey,
        nar_size: u64,
        skip: u64,
    ) -> UpstreamResponse {
        let (in_tx, in_rx) = tokio::sync::mpsc::channel::<Chunk>(CHANNEL_DEPTH);
        let (out_tx, out_rx) = tokio::sync::mpsc::channel::<Chunk>(CHANNEL_DEPTH);
        tokio::spawn(async move {
            while let Some(frame) = compressed.frame().await {
                let chunk = match frame {
                    Ok(frame) => match frame.into_data() {
                        Ok(data) => Ok(data),
                        Err(_) => continue,
                    },
                    Err(error) => Err(error),
                };
                let terminal = chunk.is_err();
                if in_tx.send(chunk).await.is_err() || terminal {
                    break;
                }
            }
        });
        tokio::task::spawn_blocking(move || {
            let sink = VerifyingSink {
                tx: out_tx.clone(),
                hasher: Sha256::new(),
                written: 0,
                limit: nar_size,
                skip,
            };
            let reader = ChannelReader {
                rx: in_rx,
                buf: Bytes::new(),
            };
            if let Err(error) = decode_and_verify(codec, reader, sink, want) {
                if error.kind() != io::ErrorKind::BrokenPipe {
                    eprintln!("daemon: raw NAR {want} from upstream failed: {error}");
                }
                let _ = out_tx.blocking_send(Err(error));
            }
        });
        let mut headers = http::HeaderMap::new();
        headers.insert(http::header::CONTENT_LENGTH, (nar_size - skip).into());
        UpstreamResponse {
            status: 200,
            headers,
            body: channel_body(out_rx),
        }
    }
}

#[async_trait]
impl NarSource for UpstreamRawNar {
    async fn resolve(
        &self,
        key: &NarKey,
        expected_size: Option<u64>,
    ) -> Result<UpstreamResponse, SourceError> {
        self.resolve_within(key, expected_size, None).await
    }

    async fn resolve_within(
        &self,
        key: &NarKey,
        expected_size: Option<u64>,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        if let Some(nar_size) = expected_size
            && let Some(result) = self.open(key, nar_size, 0, budget).await
        {
            return result;
        }
        self.other.resolve_within(key, expected_size, budget).await
    }
}

/// The p2p source under the raw-NAR bounds (module docs). Non-raw keys pass through.
pub struct BoundedRawPeer {
    peer: Arc<dyn NarSource>,
    upstream: Arc<UpstreamRawNar>,
    headers_within: Duration,
    body_idle: Duration,
}

impl BoundedRawPeer {
    pub fn new(peer: Arc<dyn NarSource>, upstream: Arc<UpstreamRawNar>) -> Self {
        Self {
            peer,
            upstream,
            headers_within: RAW_PEER_HEADERS_WITHIN,
            body_idle: RAW_PEER_BODY_IDLE,
        }
    }

    /// Forward the peer's body; when it stalls or fails, continue from the upstream.
    fn continued(&self, peer: UpstreamResponse, key: NarKey, nar_size: u64) -> UpstreamResponse {
        let (tx, rx) = tokio::sync::mpsc::channel::<Chunk>(CHANNEL_DEPTH);
        let upstream = self.upstream.clone();
        let idle = self.body_idle;
        let UpstreamResponse {
            status,
            headers,
            body: mut peer_body,
        } = peer;
        tokio::spawn(async move {
            let mut sent: u64 = 0;
            let why = loop {
                match tokio::time::timeout(idle, peer_body.frame()).await {
                    Ok(None) => return,
                    Ok(Some(Ok(frame))) => {
                        if let Ok(data) = frame.into_data() {
                            sent += data.len() as u64;
                            if tx.send(Ok(data)).await.is_err() {
                                return;
                            }
                        }
                    }
                    Ok(Some(Err(error))) => break error.to_string(),
                    Err(_) => break format!("no body bytes for {idle:?}"),
                }
            };
            drop(peer_body);
            eprintln!(
                "daemon: peer NAR body stopped after {sent} of {nar_size} bytes ({why}); \
                 continuing from the upstream"
            );
            let opened = upstream.open(&key, nar_size, sent, None).await;
            match opened {
                Some(Ok(mut rest)) if rest.status == 200 => {
                    while let Some(frame) = rest.body.frame().await {
                        let chunk = match frame {
                            Ok(frame) => match frame.into_data() {
                                Ok(data) => Ok(data),
                                Err(_) => continue,
                            },
                            Err(error) => Err(error),
                        };
                        let terminal = chunk.is_err();
                        if tx.send(chunk).await.is_err() || terminal {
                            return;
                        }
                    }
                }
                other => {
                    let why = match other {
                        Some(Ok(r)) => format!("upstream answered {}", r.status),
                        Some(Err(e)) => e.to_string(),
                        None => "store path unknown".to_owned(),
                    };
                    let _ = tx
                        .send(Err(io::Error::other(format!(
                            "peer NAR stalled and the upstream cannot continue it: {why}"
                        ))))
                        .await;
                }
            }
        });
        UpstreamResponse {
            status,
            headers,
            body: channel_body(rx),
        }
    }
}

#[async_trait]
impl NarSource for BoundedRawPeer {
    async fn resolve(
        &self,
        key: &NarKey,
        expected_size: Option<u64>,
    ) -> Result<UpstreamResponse, SourceError> {
        self.resolve_within(key, expected_size, None).await
    }

    async fn resolve_within(
        &self,
        key: &NarKey,
        expected_size: Option<u64>,
        budget: Option<Duration>,
    ) -> Result<UpstreamResponse, SourceError> {
        let (Some(_), Some(nar_size)) = (raw_key(key), expected_size) else {
            return self.peer.resolve_within(key, expected_size, budget).await;
        };
        let started = Instant::now();
        let headers = tokio::time::timeout(
            self.headers_within,
            self.peer.resolve_within(key, expected_size, budget),
        )
        .await;
        match headers {
            Err(_) => Err(SourceError::Unreachable(format!(
                "peer sent no NAR headers within {:?}",
                self.headers_within
            ))),
            Ok(Ok(response)) if response.status == 200 => {
                tracing::debug!(
                    target: "request_timing",
                    headers_ms = started.elapsed().as_millis() as u64,
                    "RAW-PEER-HEADERS"
                );
                Ok(self.continued(response, key.clone(), nar_size))
            }
            Ok(other) => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::FallbackNarSource;
    use crate::source::NarHash;
    use std::sync::Mutex;

    const STORE_PATH: &str = "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-x";
    const RAW_TOKEN: &str = "raw.nar";

    fn nar() -> Vec<u8> {
        (0..200_000u32).map(|i| (i % 251) as u8).collect()
    }

    fn nar_hash(bytes: &[u8]) -> NarHashKey {
        NarHashKey::from_raw_nar(bytes)
    }

    fn upstream_narinfo(raw: &[u8], url: &str, compression: &str) -> Vec<u8> {
        format!(
            "StorePath: {STORE_PATH}\nURL: {url}\nCompression: {compression}\n\
             NarHash: {}\nNarSize: {}\nReferences: \n",
            nar_hash(raw),
            raw.len()
        )
        .into_bytes()
    }

    fn raw_key_for(raw: &[u8]) -> NarKey {
        NarKey::SignedNarHash {
            hash: nar_hash(raw).to_nar_hash(),
            upstream_hint: NarPathToken::new(RAW_TOKEN),
            transport: NarinfoTransport {
                compression: NarCompression::Raw,
            },
        }
    }

    fn catalog_for(raw: &[u8]) -> Arc<NarCatalog> {
        let catalog = Arc::new(NarCatalog::new());
        catalog.record(
            NarPathToken::new(RAW_TOKEN),
            nar_hash(raw).to_nar_hash(),
            raw.len() as u64,
            NarinfoTransport {
                compression: NarCompression::Raw,
            },
            Some(STORE_PATH.to_owned()),
        );
        catalog
    }

    /// The upstream's narinfo endpoint; records which store hashes were asked.
    struct Narinfos {
        body: Option<Vec<u8>>,
        asked: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl NarinfoSource for Narinfos {
        async fn fetch(&self, h: &StoreHash) -> Result<UpstreamResponse, SourceError> {
            self.asked.lock().unwrap().push(h.as_str().to_owned());
            Ok(match &self.body {
                Some(body) => UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: crate::body::full(Bytes::from(body.clone())),
                },
                None => status_only(404),
            })
        }
    }

    /// The upstream's files: serves `file` for `token`, 404 for anything else.
    struct Files {
        token: String,
        file: Vec<u8>,
    }

    #[async_trait]
    impl NarSource for Files {
        async fn resolve(
            &self,
            key: &NarKey,
            _: Option<u64>,
        ) -> Result<UpstreamResponse, SourceError> {
            let token = match key {
                NarKey::SignedNarHash { upstream_hint, .. } => upstream_hint.as_str(),
                NarKey::UpstreamPath(t) => t.as_str(),
            };
            Ok(if token == self.token {
                UpstreamResponse {
                    status: 200,
                    headers: http::HeaderMap::new(),
                    body: crate::body::full(Bytes::from(self.file.clone())),
                }
            } else {
                status_only(404)
            })
        }
    }

    /// A p2p source that fails, hangs, or sends `prefix` and then stalls.
    enum Peer {
        Fails,
        Hangs,
        StallsAfter(Vec<u8>),
    }

    #[async_trait]
    impl NarSource for Peer {
        async fn resolve(
            &self,
            _: &NarKey,
            _: Option<u64>,
        ) -> Result<UpstreamResponse, SourceError> {
            match self {
                Peer::Fails => Err(SourceError::Unreachable("peer declined".into())),
                Peer::Hangs => std::future::pending().await,
                Peer::StallsAfter(prefix) => {
                    let (tx, rx) = tokio::sync::mpsc::channel(1);
                    let prefix = Bytes::from(prefix.clone());
                    tokio::spawn(async move {
                        tx.send(Ok(prefix)).await.ok();
                        std::future::pending::<()>().await;
                        drop(tx);
                    });
                    Ok(UpstreamResponse {
                        status: 200,
                        headers: http::HeaderMap::new(),
                        body: channel_body(rx),
                    })
                }
            }
        }
    }

    fn chain(peer: Peer, narinfo: Arc<Narinfos>, files: Files, raw: &[u8]) -> FallbackNarSource {
        let other = Arc::new(Files {
            token: String::new(),
            file: Vec::new(),
        });
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo,
            Arc::new(files),
            catalog_for(raw),
            other,
        ));
        FallbackNarSource::new(
            Arc::new(BoundedRawPeer::new(Arc::new(peer), upstream.clone())),
            upstream,
        )
    }

    async fn body_of(response: UpstreamResponse) -> Result<Vec<u8>, io::Error> {
        Ok(response.body.collect().await?.to_bytes().to_vec())
    }

    fn zstd_of(raw: &[u8]) -> Vec<u8> {
        zstd::encode_all(raw, 3).unwrap()
    }

    #[test]
    fn upstream_file_requires_the_promised_nar() {
        let raw = nar();
        let want = nar_hash(&raw);
        let narinfo = upstream_narinfo(&raw, "nar/f.nar.zst", "zstd");
        assert_eq!(
            upstream_file(&narinfo, &want, raw.len() as u64),
            Ok(UpstreamFile {
                token: NarPathToken::new("f.nar.zst"),
                codec: Codec::Zstd
            })
        );
        assert_eq!(
            upstream_file(&narinfo, &want, raw.len() as u64 + 1),
            Err(NoUpstreamFile::OtherNar)
        );
        assert_eq!(
            upstream_file(&narinfo, &nar_hash(b"other"), raw.len() as u64),
            Err(NoUpstreamFile::OtherNar)
        );
        let bz = upstream_narinfo(&raw, "nar/f.nar.bz2", "bzip2");
        assert_eq!(
            upstream_file(&bz, &want, raw.len() as u64),
            Err(NoUpstreamFile::Unsupported("bzip2".into()))
        );
        assert_eq!(store_hash_of(STORE_PATH).unwrap().as_str().len(), 32);
        assert!(store_hash_of("/nix/store/short-x").is_none());
    }

    /// TASK-310: the peer fails at NAR time; the raw URL is served from the upstream's
    /// zstd file, decompressed, byte-identical.
    #[tokio::test]
    async fn a_failed_peer_is_backed_by_the_upstream_file_decompressed() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let chain = chain(Peer::Fails, narinfo.clone(), files, &raw);
        let response = chain
            .resolve(&raw_key_for(&raw), Some(raw.len() as u64))
            .await
            .expect("served");
        assert_eq!(response.status, 200);
        assert_eq!(body_of(response).await.unwrap(), raw);
        assert_eq!(
            *narinfo.asked.lock().unwrap(),
            vec!["0123456789abcdfghijklmnpqrsvwxyz"]
        );
    }

    #[tokio::test]
    async fn xz_and_uncompressed_upstream_files_back_a_raw_url_too() {
        let raw = nar();
        let mut xz = Vec::new();
        lzma_rs::xz_compress(&mut io::Cursor::new(&raw), &mut xz).unwrap();
        for (url, compression, file) in [
            ("nar/f.nar.xz", "xz", xz),
            ("nar/f.nar", "none", raw.clone()),
        ] {
            let narinfo = Arc::new(Narinfos {
                body: Some(upstream_narinfo(&raw, url, compression)),
                asked: Mutex::new(Vec::new()),
            });
            let files = Files {
                token: url.trim_start_matches("nar/").into(),
                file,
            };
            let response = chain(Peer::Fails, narinfo, files, &raw)
                .resolve(&raw_key_for(&raw), Some(raw.len() as u64))
                .await
                .expect("served");
            assert_eq!(body_of(response).await.unwrap(), raw, "{compression}");
        }
    }

    /// A custom path: the upstream has no narinfo, so Nix gets a 404 it falls back on.
    #[tokio::test]
    async fn a_path_the_upstream_lacks_is_a_404() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: None,
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let response = chain(Peer::Fails, narinfo, files, &raw)
            .resolve(&raw_key_for(&raw), Some(raw.len() as u64))
            .await
            .expect("answered");
        assert_eq!(response.status, 404);
    }

    #[tokio::test]
    async fn an_upstream_file_with_other_bytes_ends_in_a_body_error() {
        let raw = nar();
        let mut wrong = raw.clone();
        wrong[1000] ^= 1;
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&wrong),
        };
        let response = chain(Peer::Fails, narinfo, files, &raw)
            .resolve(&raw_key_for(&raw), Some(raw.len() as u64))
            .await
            .expect("headers");
        let error = body_of(response).await.expect_err("hash mismatch");
        assert!(error.to_string().contains("narinfo promised"), "{error}");
    }

    /// TASK-353: a peer that never commits headers is left after the bound.
    #[tokio::test(start_paused = true)]
    async fn a_silent_peer_is_left_for_the_upstream_after_the_header_bound() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let started = tokio::time::Instant::now();
        let response = chain(Peer::Hangs, narinfo, files, &raw)
            .resolve(&raw_key_for(&raw), Some(raw.len() as u64))
            .await
            .expect("served");
        assert!(started.elapsed() < RAW_PEER_HEADERS_WITHIN + Duration::from_millis(100));
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    /// TASK-353: a peer body that stalls mid-NAR is continued from the upstream at the same
    /// offset; Nix receives the whole NAR once.
    #[tokio::test]
    async fn a_stalled_peer_body_is_continued_from_the_upstream() {
        let raw = nar();
        let narinfo = Arc::new(Narinfos {
            body: Some(upstream_narinfo(&raw, "nar/f.nar.zst", "zstd")),
            asked: Mutex::new(Vec::new()),
        });
        let files = Files {
            token: "f.nar.zst".into(),
            file: zstd_of(&raw),
        };
        let upstream = Arc::new(UpstreamRawNar::new(
            narinfo,
            Arc::new(files),
            catalog_for(&raw),
            Arc::new(Peer::Fails),
        ));
        let mut bounded = BoundedRawPeer::new(
            Arc::new(Peer::StallsAfter(raw[..70_001].to_vec())),
            upstream,
        );
        bounded.body_idle = Duration::from_millis(50);
        let response = bounded
            .resolve(&raw_key_for(&raw), Some(raw.len() as u64))
            .await
            .expect("headers");
        assert_eq!(body_of(response).await.unwrap(), raw);
    }

    #[tokio::test]
    async fn non_raw_keys_pass_straight_through() {
        let raw = nar();
        let key = NarKey::SignedNarHash {
            hash: NarHash::new(nar_hash(&raw).to_string()),
            upstream_hint: NarPathToken::new("f.nar.zst"),
            transport: NarinfoTransport {
                compression: NarCompression::Compressed,
            },
        };
        let narinfo = Arc::new(Narinfos {
            body: None,
            asked: Mutex::new(Vec::new()),
        });
        let upstream = UpstreamRawNar::new(
            narinfo.clone(),
            Arc::new(Peer::Fails),
            catalog_for(&raw),
            Arc::new(Files {
                token: "f.nar.zst".into(),
                file: b"compressed".to_vec(),
            }),
        );
        let response = upstream
            .resolve(&key, Some(raw.len() as u64))
            .await
            .unwrap();
        assert_eq!(body_of(response).await.unwrap(), b"compressed");
        assert!(narinfo.asked.lock().unwrap().is_empty());
    }
}
