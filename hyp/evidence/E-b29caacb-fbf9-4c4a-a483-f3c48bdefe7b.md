---
id: E-b29caacb-fbf9-4c4a-a483-f3c48bdefe7b
title: Four isolated tests and Clippy passed after bounded batching
tags: []
archived: false
created_at: 2026-12-18T21:49:22.753133101+00:00
updated_at: 2026-12-18T21:49:22.753134052+00:00
kind: evidence
source: fabric-libp2p/src/nar.rs isolated pump harness with Cargo.lock and placeholder content identifier
locator: ''
observed_at: ''
---
Four isolated tests and Clippy passed after bounded batching. 4096-byte fragments yielded nine handoffs. Errors, cancellation and stalled output covered. Extract pump_bao_wire, VerifiedNarWireSink, BaoWireItem, chunk and idle constants and the fragment tests. Real futures and Tokio, no network or cryptography. Full CI pending.