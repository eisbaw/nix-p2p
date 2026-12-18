# libp2p-mdns 0.49.0

Upstream [rust-libp2p protocols/mdns](https://github.com/libp2p/rust-libp2p/tree/7171dce2f90c05ba7892d4ba926abb1881db27c7/protocols/mdns).
The crates.io release archive has SHA-256
`9e82fb6db53f8ba1642bc0695ee589f7bcc1ff9028a9d068a88ee0db5b94667f`.
MIT terms are reproduced from src/lib.rs. Cargo uses this repository's lockfile.

The local `test-injection` feature lets fabric-libp2p exercise discovery admission
without sending multicast packets. It calls the same discovery processing as poll.

SEC-34 bounds the discovery cache in src/behaviour.rs to 1,024 addresses
and 16 per peer. Remote TTLs are capped at six minutes, matching the default
advertised lifetime. Refreshes of known addresses still work at capacity.
The interface and behaviour both yield after 32 steps, and the interface
stops reading new packets while waiting for the swarm to drain its queue.
