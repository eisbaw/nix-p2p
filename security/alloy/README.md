# Trust and capacity assumptions

Run `nix develop -c just security-alloy`. The driver checks the inventory and
scope of the commands in `policy.als`. It must find counterexamples after
authorizing a timeout as a miss and after removing the per-peer reservation.
Inspect the synthetic witnesses in `artifacts/alloy/`. The unmodified policy
must satisfy every assertion and admit all five examples.

The model considers one request, including the classification of an
origin response, verification under trusted keys and optional disclosures.
A non-delegated 404 is the only modeled path to custom LAN authorization.
Compare `authority_action` in `daemon-libp2p/src/lan_metadata.rs` and the
public allowlist in `daemon-core/src/public_allowlist.rs`. The proof assumes
that origin classification, signature verification, local provenance and
content-specific allowlist grants are sound. It does not execute Rust.

The admission example groups 64 slots into four 16-slot blocks and models
two peer identities. `PeerServeCounts::admit` in `fabric-libp2p/src/nar.rs`
caps one identity at 32 in that configuration. The Sybil example allows
one actor to control both identities and fill all four blocks. At a small
16-slot provider the floor of 25 permits one identity to fill every slot.
These are limits on the fairness claim. The check covers whole blocks
and admission decisions, with no scheduler, timing or throughput guarantee.
