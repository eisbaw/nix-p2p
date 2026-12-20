# Fuzzing the wire/parse surfaces (TASK-282 AC#4, TASK-296)

This directory holds the **seed corpora**, this runbook, and the coverage-guided
**cargo-fuzz crate** (`Cargo.toml`, `fuzz_targets/`). The structured proptest
targets live **next to the code they exercise** (as `#[cfg(test)]` `src/fuzz.rs` /
`nar_framing_fuzz.rs` modules), so they can reach `pub(crate)` parse functions
without widening any production API; the lifecycle targets also use hooks enabled only in fuzz or test builds.

This work **folds and supersedes TASK-113** (coverage-guided fuzzing): see
"Relationship to TASK-113" below for what carries over and what changed.

## Two engines, two tiers

| Tier | Recipe | Engine | Toolchain | Targets |
|---|---|---|---|---|
| structured, bounded | `just fuzz-smoke` (one: `just fuzz-proptest <name>`) | proptest (generation + shrinking) | pinned stable (`rust-toolchain.toml`) | `src/fuzz.rs` + `fabric-libp2p/src/nar_framing_fuzz.rs`, `#[ignore]`d tests |
| coverage-guided | `just fuzz` | cargo-fuzz / libFuzzer + AddressSanitizer | locked NIGHTLY, only in `nix develop .#fuzz` | `fuzz/fuzz_targets/*.rs` |

Both are BROAD/SLOW: neither is part of `just cargo-test` or `nix flake check`.
GitLab CI runs both, plus `just prop`, as ONE JOB PER TARGET (stage `fuzz`: jobs
`fuzz-proptest`, `fuzz-libfuzzer`, `fuzz-stateful`, `prop`, each a parallel matrix with `needs: []`),
so the targets spread over the runners instead of queueing in one job. Every
pipeline explores at a fresh seed; a failing job keeps its reproducer as an
artifact (`<crate>/proptest-regressions/`, `fuzz/artifacts/<target>/`).
`scripts/check-ci-fuzz.py` (a `lint-script` job) fails when a target registered in
`scripts/fuzz_proptest.sh` or `fuzz/Cargo.toml`, or a crate in `just prop-crates`,
has no CI job or has two.

### Structured tier: proptest on stable

proptest gives the three things a fuzzer needs on the pinned stable toolchain:

1. **Structured generation** — grammar-aware strategies, not just random bytes.
2. **Shrinking** = automatic **crash minimisation** (the triage requirement).
3. A **`proptest-regressions/<module>.txt`** persistence file that, on a discovered
   failure, records the minimal seed — a **committed crash corpus** replayed on the
   next run.

It reaches what libFuzzer cannot easily reach: the async `/nar/4` framing loops
(TASK-296 AC#2) need a tokio runtime, a scripted socket with chunking and stalls,
and crate-private entry points. It has **no coverage feedback**.

### Coverage-guided tier: cargo-fuzz on an isolated nightly (TASK-296 AC#1)

`cargo-fuzz` needs a **nightly** toolchain (`-Zsanitizer=address`), and TASK-113
AC#9 says *"No nightly enters the default devshell or crane build."* The nightly
is confined as follows:

* `fuzz/` is its **own cargo workspace** (`[workspace]` in `fuzz/Cargo.toml`, its
  own `fuzz/Cargo.lock`) and the root workspace `exclude`s it, so `cargo test
  --workspace`, clippy and crane never see it. Its lockfile pins the same versions
  as the root `Cargo.lock`, plus only `libfuzzer-sys` and `arbitrary`.
* The nightly comes from the flake's `devShells.<system>.fuzz`: the latest nightly
  in the LOCKED `rust-overlay` input (it moves only with a deliberate `nix flake
  update rust-overlay`). The default shell keeps the stable pin.
* Sanitizer builds use their own target dir (`~/.cache/nix-p2p-fuzz-target`,
  override with `NIX_P2P_FUZZ_TARGET_DIR`), so they never evict the shared
  stable dev artifacts.
* Targets call only the crates' **public** decode entry points; no production
  API is widened for fuzzing.

`just fuzz` (all targets) or `just fuzz <target>...` runs `scripts/fuzz.sh`:
`FUZZ_SECONDS` per target (default 60), libFuzzer per-input `-timeout`
(`FUZZ_INPUT_TIMEOUT`, default 10 s: a slow input is a DoS finding), and an RSS cap
(`FUZZ_RSS_MB`, default 2048: an allocation past it is a decompression-bomb-class
finding). The committed seeds `fuzz/corpus/<target>/` are read-only inputs; the
corpus libFuzzer grows goes to git-ignored `fuzz/corpus-gen/<target>/`, crashes to
git-ignored `fuzz/artifacts/<target>/`. The run fails if any target crashes.

| libFuzzer target | Surface | Invariant (beyond no-panic / no ASan report) |
|---|---|---|
| `narinfo_to_raw` | daemon-core `rewrite::to_raw` / `apply` / `is_well_formed_narinfo` | deterministic; on `Ok` the signed `NarHash` survives verbatim, identity fields non-empty |
| `claim_decode` | daemon-core claim / hold-query / hold-response / batch decoders (first byte selects) | anything ACCEPTED re-encodes, and the re-encoding decodes to the SAME value |
| `provider_record_decode` | peer-fabric `decode_provider_assertion` (decode + ed25519 verify) | arbitrary bytes never verify; a verified record's canonical encoding IS the input (no malleability) |
| `zstd_bounded_decode` | peer-fabric `BoundedZstdDecoder` (first 3 bytes choose cap + chunking) | output never exceeds the cap, never empty on `Ok`; acceptance and value independent of wire chunking |
| `multiaddr_lan_provenance` | fabric-libp2p `multiaddr_lan_provenance` over the BINARY multiaddr wire form | an ACCEPTED address has exactly one IP hop, LAN-only, no DNS, no relay circuit (independent oracle) |

Seed dirs: `narinfo_to_raw` reads `corpus/narinfo/`; `multiaddr_lan_provenance`
reads `corpus/multiaddr_lan_provenance_bin/` (binary wire form; the proptest
harness keeps its text seeds in `corpus/multiaddr_lan_provenance/`); the rest read
`corpus/<target>/`.

**Coverage limit:** cargo-fuzz instruments the RUST code only. The libzstd C library
(built by `zstd-sys` through `cc` with ordinary flags) carries no coverage counters,
so for `zstd_bounded_decode` libFuzzer steers by the Rust wrapper's branches; its
coverage number is small (~170 edges) for that reason, not because the target is
shallow.

**Not reached by libFuzzer (honest gaps):** `nar_v4::decode_verified` and the
`/nar/4` framing loops are `pub(crate)` and async, so they stay in the proptest
tier; the whole HTTP server path is not a fuzz target in either tier.

## Cadence: BROAD only — never the fast loop

Every proptest target is a `#[test]` marked **`#[ignore]`**, so `just cargo-test` /
`cargo test` (the fast loop) **never** runs it. They run **only** via:

```
just fuzz-smoke                  # every target in scripts/fuzz_proptest.sh
just fuzz-proptest <name>        # one target (what each CI job runs)
```

a **BROAD/SLOW tier** (TESTING.md fast/slow split). Each target runs under a
**bounded** `PROPTEST_CASES` with a `PROPTEST_FREE_SEED` (fresh entropy for
exploration) and a wall-clock `timeout` guard, and **fails on any crash**. The
test binary runs directly, not through `cargo test`, so concurrent CI jobs on one
runner share cargo's target-dir lock only while building. The two framing targets
re-check a failing case under relaxed timing (2 s idle, 30 s hang bound) and fail
only if it fails again, so a loaded runner cannot fail a correct case while a real
hang or invariant violation still fails.

## proptest targets and invariants (beyond "doesn't panic")

| Target | Surface | Crate / module | Load-bearing invariant |
|---|---|---|---|
| `fuzz_multiaddr_lan_provenance` | `multiaddr_lan_provenance` | fabric-libp2p `src/fuzz.rs` | an **ACCEPTED** multiaddr carries **no** routable/CGNAT/wildcard IP, **no** `/dns*`, **no** `/p2p-circuit`, and **exactly one** IP hop — re-derived by an **independent** oracle, so the compound-address bypass bites |
| `fuzz_nar_v4_decode_verified` | `nar_v4::decode_verified` (`/nar/4`) | fabric-libp2p `src/fuzz.rs` | a Bao-authenticated decode **never** returns `Ok` with content differing from the source; any tampered stream errors |
| `fuzz_decode_provider_assertion` | `decode_provider_assertion` | peer-fabric `src/fuzz.rs` | a decoder **never** returns `Ok` on bytes that fail signature/integrity: mutated bytes never verify to a *different* record; arbitrary bytes never forge one |
| `fuzz_narinfo_to_raw` | `rewrite::to_raw` | daemon-core `src/fuzz.rs` | no panic/overflow on adversarial narinfo; parse is **deterministic**; `NarSize` is an **integer** (no-floats rule); the signed `NarHash` survives the rewrite verbatim |
| `fuzz_nar_response_framing` | `nar::read_response_streamed_since` (async `/nar/4` FETCH loop) | fabric-libp2p `src/nar_framing_fuzz.rs` | over a scripted socket (arbitrary chunking, flipped bytes, truncation, lying size prefix, rewritten status/codec, trailing bytes, mid-stream stall without FIN): always TERMINATES; `Ok` only with exactly the source bytes, an offered codec and an agreeing signed size; a stall is never `Ok`; a pristine acceptable response succeeds under EVERY chunking |
| `fuzz_nar_serve_request_framing` | `nar::serve_stream` (async `/nar/4` SERVE loop) | fabric-libp2p `src/nar_framing_fuzz.rs` | a short/stalled request terminates within the serve deadline and gets NO bytes; a complete one gets exactly one well-formed answer: unknown digest -> `NOT_HELD`, unservable accept mask -> `DECLINED`, else a NAR in an OFFERED codec that decodes to the source |

The `/nar` **request/response framing** loops (surface 5) are covered end to end
by the two `nar_framing_fuzz` targets (TASK-296 AC#2), on top of
`fuzz_nar_v4_decode_verified` for the body verifier. Each fault class was checked
by mutation: removing the body idle timeout (HANG), skipping the accept-mask or
signed-size check (wrong `Ok`), removing the serve request deadline (HANG), and a
negotiator serving raw nobody offered (wrong codec) all make a target fail.

## Corpus

`corpus/<target>/` holds committed seeds — **valid** inputs (so the target proves
non-vacuity: a real input is accepted) and **adversarial** inputs (the compound
bypass, overflowing `NarSize`, truncated records, garbage bao streams). The harness
replays every corpus file through the same invariant **before** the proptest loop.
Multiaddr seeds are text (one address per line, `#` comments); the record and bao
seeds are raw bytes.

## Crash-triage runbook

When a target fails (a libFuzzer crash: `cargo fuzz tmin --fuzz-dir fuzz <target>
fuzz/artifacts/<target>/<crash>` minimises it, and `cargo fuzz run --fuzz-dir fuzz
<target> <file>` replays it, both inside `nix develop .#fuzz`):

1. **Reproduce.** proptest prints the shrunk (minimal) counterexample and writes it
   to `<crate>/proptest-regressions/fuzz.txt`. That file is the reproducer — commit
   it. libFuzzer writes the crashing input to `fuzz/artifacts/<target>/`.
2. **Minimise + save.** The shrunk input goes into `corpus/<target>/` as a named
   file so it is replayed deterministically going forward.
3. **Decide bug vs. expected.** An invariant violation on a parse surface is almost
   always a **real bug** (a security invariant — e.g. an accepted non-LAN address —
   is a real security bug; headline it).
4. **Fix the root cause**, not the symptom (per project standards).
5. **Pin a regression.** Add a **non-`#[ignore]`** `#[test]` (a named
   `regression_*` case) that replays the minimal input through the production path,
   so `just cargo-test` (the fast loop) guards it forever. This is what satisfies
   TASK-113 AC#4 ("every crash → a regression replayed by `just cargo-test`").

TASK-282 found **no crash**. TASK-296's coverage-guided tier found **two real
defects in `BoundedZstdDecoder`, each within a 60 s run**. First, `zstd_bounded_decode` reached a LEGACY zstd v0.5
frame (magic `25 b5 2f fd`). The zstd crate's default `legacy` feature had compiled
the v0.1-v0.7 legacy decoders into the peer-body decode path, and such a frame was
accepted when pushed whole but rejected when pushed byte by byte, so acceptance of
an untrusted body depended on TCP segmentation. Fixed at the root (peer-fabric's
zstd dependency is `default-features = false`, legacy decoders compiled out),
pinned by `codec::tests::regression_legacy_v05_frame_is_rejected_under_every_chunking`
in `just cargo-test`, and its input is kept as
`corpus/zstd_bounded_decode/regression-legacy-v05-frame.bin`. Second, a standard
frame whose header DECLARES a Frame_Content_Size its blocks do not produce: libzstd
checks the declared size only on a single-call decode, so pushed whole the frame
was rejected, pushed in pieces it was accepted short. `finish` now checks the
declared size itself (`regression_declared_content_size_mismatch_is_rejected_under_every_chunking`,
input `corpus/zstd_bounded_decode/regression-content-size-mismatch.bin`). Neither
could let wrong bytes through end to end (the Bao/BLAKE3 gate still verifies every
leaf), but both broke the codec's own fail-closed, chunking-independent contract.
The proptest tier, which only generates standard frames from real content, did not
reach either; coverage feedback did. After the fixes, `zstd_bounded_decode` ran
300 s (1.87 M executions) clean. Absence of further crashes in bounded fuzzing is
not proof of absence.

## Relationship to TASK-113

TASK-113 (coverage-guided fuzzing) is **folded into this work**:

- **Kept:** a dedicated fuzz tier behind its own recipe, named SLOW/BROAD in
  TESTING.md and kept out of `just cargo-test` (AC#1); ≥2 targets with real seed corpora
  (AC#2 — here: 4 targets); the crash → committed-regression → `just cargo-test` replay
  path (AC#4); honest statement of what is *not* reached (AC#6); the toolchain
  decision recorded (AC#9 — stable proptest for the structured tier; the nightly
  cargo-fuzz tier added by TASK-296, confined to `nix develop .#fuzz`).
- **Superseded/dropped:** the BitTorrent metainfo/infohash and Iroh
  framing/compression targets (AC#7/#8) are **dead** by the owner steer that
  deprioritised iroh/BitTorrent (the task's own note says to delete them when
  picked up); they are not implemented.
- **Preserved (AC#5):** the existing TASK-13/112 seeded loops (narinfo_cache
  `safe_key`, testproxy `cache.rs`, the narinfo-identity fuzz) are untouched and
  still run in `just cargo-test`; this adds targets, it does not replace them.

## Stateful peer tests (TASK-549)

Run `nix develop -c just fuzz peer_lifecycle relay_sessions`. GitLab runs
120 seconds per target on MRs and 900 seconds with the `lifecycle` schedule.
The five tracked seed files contain synthetic event bytes only. Preserve
minimized event sequences here when fixing a failure.

- `peer_lifecycle` feeds at most 64 events into the production identify
  filter, remote store and exact dial transitions. Two slots share a peer.
  Check address scope, refresh/expiry, late establishment, cancellation,
  relay permission, disconnects and reconnects. The driver models worker
  events without live sockets or network scheduling.
- `relay_sessions` drives up to 32 DCUtR sessions through one behaviour.
  Each byte modulo four selects retry exhaustion or the attempt at which
  to close the relay. The oracle checks retry count and retained state.

Run `nix develop -c just fuzz-lifecycle-control` on a staged tree to verify
the unknown-relay regression. The scheduled job changes the route decision
only in a disposable copy. It requires the planted failure, replays the
two-byte dial/unknown-relay trace, checks each one-byte deletion, restores
the implementation and repeats both positive runs.
