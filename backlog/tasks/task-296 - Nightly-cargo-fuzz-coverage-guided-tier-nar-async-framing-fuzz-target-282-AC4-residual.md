---
id: TASK-296
title: >-
  Nightly cargo-fuzz coverage-guided tier + /nar async framing fuzz target (282
  AC#4 residual)
status: Done
assignee: []
created_date: 2026-08-21 06:31
updated_date: '2026-12-08T07:29:00Z'
labels:
  - hardening
  - testing
  - follow-up
dependencies:
  - TASK-282
priority: low
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
TASK-282 AC#4 delivered structured proptest fuzzing (bounded random). Deferred: (1) a coverage-guided libFuzzer/cargo-fuzz tier with ASan - blocked on the no-nightly constraint (pinned stable toolchain + 113 AC#9); would need an opt-in nightly fuzz-only toolchain isolated from the crane build. (2) a fuzz target for the /nar async request/response FRAMING loop (tokio + idle timeouts) - only decode_verified (the body verifier) is covered now.
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [x] #1 Either a nightly-isolated cargo-fuzz coverage-guided tier is wired as an opt-in BROAD job (not in the stable devshell/crane build), OR a decision is recorded that proptest structured fuzzing is sufficient and cargo-fuzz is rejected with rationale.
- [x] #2 A bounded fuzz target exercises the /nar async framing loop (malformed length prefixes, truncation, idle-timeout) without hanging the harness.
<!-- AC:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
AC#1: coverage-guided cargo-fuzz tier added. fuzz/ is its own cargo workspace (own Cargo.lock = root lock versions + libfuzzer-sys + arbitrary), excluded from the root workspace; nightly confined to devShells.fuzz (latest nightly in the LOCKED rust-overlay, rustc 1.99.0-nightly 2026-08-06) with its own target dir; default shell stays on stable 1.97.1, crane/nix flake check untouched. `just fuzz [target]` (scripts/fuzz.sh): time-boxed (FUZZ_SECONDS), per-input timeout, RSS cap, committed seeds read-only, grown corpus + artifacts git-ignored, non-masking exit. Targets (public APIs only): narinfo_to_raw, claim_decode, provider_record_decode, zstd_bounded_decode, multiaddr_lan_provenance.
FINDINGS (zstd_bounded_decode, each within a 60 s run): (1) zstd default 'legacy' feature compiled v0.1-v0.7 legacy decoders into the peer-body path; a 13-byte v0.5 frame was accepted whole, rejected byte-by-byte. Fixed: peer-fabric zstd default-features = false. (2) a v1 frame declaring Frame_Content_Size 256 but decoding 3 bytes: libzstd checks the declared size only on single-call decode, so chunked pushes accepted it. Fixed: BoundedZstdDecoder::finish checks the declared size. Both pinned by non-ignored regression tests in codec.rs (each failed before its fix) and kept as corpus seeds. Neither could pass wrong bytes end to end (Bao/BLAKE3 gate), both broke the codec's fail-closed chunking-independent contract.
Final run after fixes, 60 s each, exit 0: claim_decode 3.83M execs cov 3786; multiaddr 8.09M cov 621; narinfo 2.57M cov 410; provider_record 2.29M cov 879; zstd 0.43M cov 166 (+ a 300 s zstd run 1.87M execs clean). Limit: libzstd C code is not coverage-instrumented.
AC#2: fabric-libp2p/src/nar_framing_fuzz.rs: fuzz_nar_response_framing (read_response_streamed_since over a scripted socket: chunking, flips, truncation, lying size prefix, status/codec rewrite, trailing bytes, stall without FIN; harness HANG bound 2 s) and fuzz_nar_serve_request_framing (serve_stream with short/stalled/arbitrary requests). Wired into just fuzz-smoke. Mutation-checked: no body idle timeout -> HANG caught; accept-mask check skipped -> caught; signed-size check skipped -> caught; no serve request deadline -> HANG caught; negotiator serving unoffered raw -> caught. Free-seed 2000 fetch / 1000 serve cases clean.
Also added fast-loop prop_* tests (fixed seed in just test, free in just prop): nixbase32 (round-trip at 20/32/64 bytes, canonical-only decode, wrong length) and peer-fabric props.rs (hex canonical decode; zstd chunking independence, exact cap, truncation/trailing fail closed, streaming encoder frames, empty pushes). Mutation-checked: removing the decoder's mid-frame truncation check fails a property.
Gates: just lint 18/18 PASS; just test EXIT 0 (90 cargo suites, 1224 passed, 0 failed); just fuzz-smoke all 6 targets OK; just prop OK.
<!-- SECTION:NOTES:END -->
