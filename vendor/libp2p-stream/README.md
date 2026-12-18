# Vendored libp2p-stream 0.4.0-alpha

This directory contains the source of `libp2p-stream` 0.4.0-alpha from the
[`rust-libp2p`](https://github.com/libp2p/rust-libp2p) repository.

- crates.io checksum: `1d6bd8025c80205ec2810cfb28b02f362ab48a01bee32c50ab5f12761e033464`
- upstream git commit: `7b9a558e3188eaf20a14bd8388d5e9b6e2aa9a23`
- upstream path: `protocols/stream`
- license: MIT; the upstream license text is preserved in `LICENSE`

TASK-519 caps outbound requests at 64 queued opens per connection or
pending peer dial across all control clones. The handler skips cancelled
opens before negotiating and processes at most one queue of stale requests
per poll. Both open APIs return `io::ErrorKind::WouldBlock` when the queue
is full. A new peer dial also fails immediately if the swarm cannot queue
it. Exact-connection opens never trigger a dial.

TASK-517 forwards the receiver's `size_hint` through `IncomingStreams` so
concurrent delivery tests can observe queued streams before polling them.
The local `Control::accept_with_backlog` API also lets a listener absorb a
bounded burst of negotiated streams. The single sender has one guaranteed
slot, and the channel permits at most 24 extra slots per protocol. The
holdings listeners request four slots total each and LAN metadata requests
25. Plain `accept` retains its original single slot. The swarm still drops
overflow immediately, and queued streams remain subject to admission checks.

TASK-280 carries one further local production-source delta:

- Inbound streams carry the exact `ConnectionId` they arrived on. `IncomingStreams` yields
  `(PeerId, ConnectionId, Stream)` (upstream: `(PeerId, Stream)`); `Shared::on_inbound_stream` and
  the inbound-protocol sender map thread the id from the `Handler` (which now stores its
  `ConnectionId`). This lets a caller authorize the SERVE per connection rather than per peer — a
  peer with one authorized connection cannot be served over a second, differently-provenanced
  connection. Purely additive to the item type; no upstream logic changed.

TASK-219 carries three local production-source deltas:

- It adds the deliberately narrow API
  `Control::open_stream_on_connection(peer, connection_id, protocol)`. It selects the sender for
  that exact live connection while holding the shared-state lock, rejects a stale or wrong-peer ID
  with `io::ErrorKind::NotConnected`, and never randomly selects another connection or auto-dials.
- It removes the matching handler sender when a connection closes, so a closed ID cannot retain
  stale channel state.
- It replaces the upstream deprecated `Receiver::try_next` calls with the equivalent
  `Receiver::try_recv` API. The dial-failure regression test verifies that every queued open
  request still receives the terminal error.

The manifest drops upstream's `rust-version = "1.83.0"`. As a workspace member it set the MSRV
the resolver targets (Cargo.toml `resolver = "3"`), so `cargo update` downgraded dependencies to
suit rustc 1.83 although the project builds only with the toolchain in `rust-toolchain.toml`
(the trap recorded in TASK-265). With no member declaring one, the resolver targets that toolchain.

TASK-265 raises the manifest's requirements to libp2p-core 0.44, libp2p-swarm 0.48 and
libp2p-identity 0.3 so the crate builds against libp2p 0.57. Upstream did the same as 0.5.0-alpha,
whose source differs from 0.4.0-alpha only by import order, the `try_recv` change already carried
here, and `rand` 0.10.

All other production source remains the upstream 0.4.0-alpha implementation. The standalone
manifest is normalized for this workspace and omits upstream dev-only dependencies and test files
that are not shipped here; focused local unit tests cover the exact-connection and drain deltas.
