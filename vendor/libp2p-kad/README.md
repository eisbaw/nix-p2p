# libp2p-kad 0.49.0

Upstream [rust-libp2p protocols/kad](https://github.com/libp2p/rust-libp2p/tree/7171dce2f90c05ba7892d4ba926abb1881db27c7/protocols/kad).
The crates.io release archive has SHA-256
`973caa45045e53f3cf1cf3d596888b82602b30640fd75485836c81aa66e7c38a`.
The MIT license comes from src/lib.rs. Cargo uses the repository lockfile.

The local test-injection feature lets fabric-libp2p submit rejected records to
the regular inbound handler and measure retained replication skip entries.

SEC-44 records hints after successful automatic insertion only. The job
keeps at most 4,096 keys of up to 64 bytes until the next run. Keys outside
that budget still replicate. Local publication and expired record removal
are independent of remote hints.

SEC-45 and SEC-47 queue identifiers across polls. Both jobs check the live
store before expiring or sending a record so a withdrawal or replacement
that occurred between polls takes effect.

SEC-48 limits each received peer to eight distinct addresses and 512 bytes
after adding peer IDs. The provider store applies the same limits on insert.

SEC-49 bounds each reply before query address insertion and iterative
dialing. Closer peers use K and providers use the configured replication
factor. Each list counts distinct, successfully decoded, nonlocal peers.

SEC-51 keeps outbound Kademlia payloads within the configured decoder limit.
Oversized replies preserve the record and prioritize providers over closer
peers. Address selection accounts for protobuf length prefixes. Oversized
requests and records that cannot fit on their own fail locally.

SEC-89 exposes the existing connection provenance to the Identify receive
handler. The lookup requires the exact live peer and connection ID.
