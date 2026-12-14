# Development and testing

Recipes, CI, and the kinds of test that gate a change. Moved verbatim from the README; what "good" and "bad" mean is [TESTING.md](../TESTING.md).

## Development

```sh
just                    # list recipes
just build              # cargo build, all targets
just clippy fmt-check   # clippy -D warnings; rustfmt drift
just ruff-check ruff-format-check  # the same for scripts/
just cargo-test         # cargo test incl. multi-node discovery/transfer + Rust property
                        # tests at a FIXED seed
just script check-no-floats      # one source-policy guard or container-free check
just script measure --self-test  # (the full list is the CI matrix in .gitlab-ci.yml)
just prop               # the Rust property tests at a FREE seed — exploration, run deliberately
```

Each recipe runs one check. CI runs each as its own job, in parallel, and
`.gitlab-ci.yml` is the list of what gates a change.

Slow tier (containers / VMs):

```sh
just e2e-list    # e2e scenario names
just e2e-scenario s1-byte-and-counts  # one rootless-podman scenario
just e2e-vm      # NixOS VM test (needs /dev/kvm)
just e2e-nat-vm  # relay circuit over real NAT, NixOS VMs
just lan-overhead  # lan-share cost vs direct in podman; fails if slower than direct beyond the noise
just vm-tournament # nix-p2p vs direct on a real closure, NixOS VMs (variants: wg, small, large, bloom, ...)
just measure     # egress / latency / gap report
just profile --discovery-only  # discovery arm; the swarm/size/speedup arms are not ported to libp2p yet
just bench-criterion  # criterion microbenchmark
just bench-hyperfine  # hyperfine wall-clock A/B
just profile-cpu # flamegraph (or callgrind) CPU attribution
just profile-ram # dhat allocation profile
```

`nix flake check` re-runs build, clippy, rustfmt, ruff, the source guards and cargo
tests in the Nix sandbox. CI runs `nix develop -c just <recipe>` jobs on a self-hosted
GitLab (`.gitlab-ci.yml`, mirrored in `.github/workflows/ci.yml`): every lint, test and
e2e-scenario job, the commit-message policy and an upstream-routing VM test block;
`just audit` is informational.

## Testing

Correctness is gated, not asserted — the suite spans several kinds of test:

- **Unit + property tests** — per-crate, with focused coverage of the security-critical
  surfaces (multiaddr LAN-provenance grammar, per-connection serve provenance, the identify
  scope gate, dial veto, scope-as-audience). Property tests run at a **fixed** seed in
  `just cargo-test`, and at a **free** seed in `just prop` for exploration.
- **Integration / multi-node** — subprocess and in-process multi-daemon discovery and
  transfer.
- **End-to-end (rootless podman)** — real `nix build`s served across separate daemon
  containers: discovery, transfer, the LAN↔public isolation bridge, and adversarial negative
  controls (dead-holder fail-over, a bounded concurrency soak). `just e2e-scenario <name>`,
  one CI job per scenario.
- **NixOS VM tests** (`just e2e-vm`, needs `/dev/kvm`) — a real multi-host / NAT topology,
  beyond container netns.
- **Fuzzing** — two tiers over the wire/parse surfaces. Structured proptest fuzzing (the
  multiaddr classifier, `/nar/4` bao decode, the async `/nar/4` fetch and serve framing
  loops, signed provider records, narinfo): `just fuzz-smoke`, or one target with
  `just fuzz-proptest <name>`. Coverage-guided cargo-fuzz / libFuzzer + ASan on an
  isolated nightly (narinfo, the claim decoders, provider records, the bounded zstd
  decoder, binary multiaddrs): `just fuzz`. Never the fast loop; CI runs every target,
  and each crate's `just prop` exploration, as its own job. See `fuzz/README.md`.
- **Mutation-bite discipline** — a security oracle counts only if reverting the *production*
  guard turns it RED; a test that stays green regardless is treated as a defect.
- **Frozen-wire golden vectors** — the addressed unit, the claim schema, and the discovery
  key / provider record are pinned in bytes.
- **Guards (`just clippy`, `just script <guard>`)** — clippy `-D warnings`, rustfmt, a no-float rule on every
  gate/decision field, daemon/testproxy independence, and discovery / DHT-isolation source
  scans.
- **Cross-model review** — security- and measurement-critical changes are gated by an
  independent build/test runner, an architecture review, *and* a separate cross-model
  reviewer, because same-model self-review repeatedly passes real defects.
- **Measurement** — egress / latency / throughput and CPU / RAM profiling (`just measure` ·
  `just profile` · `just bench-criterion` · `just profile-cpu` · `just profile-ram`), the lan-share
  overhead gate (`just lan-overhead`) and the VM tournament (`just vm-tournament`); see
  `docs/profiling.md`.

The `testproxy/` crate is a permanent fixture over a deliberately disjoint TLS stack, owning
all fault injection so the product and the fixture stay independent witnesses. `TESTING.md`
defines what "good" and "bad" observably mean.

## Documents

- **`PRD.md`** — the durable design record: decisions, the irreversibility map, risks.
- **`docs/status.md`** — the full capability inventory.
- **`docs/peer-fabric-seam.md`** — the `PeerFabric` seam design.
- **`docs/lan-custom-builds.md`** — sharing locally built outputs in a LAN pool: keys, config, trust.
- **`docs/lan-holdings.md`** — the lan-share holdings exchange, liveness, and the per-NAR peer-or-upstream rule.
- **`docs/profiling.md`** — benchmarks, profiling, and the overhead and tournament measurements.
- **`docs/task-282-value-thesis.md`** — the peer-vs-CDN bytes measurement.
- **`TESTING.md`** — what "good" and "bad" observably mean; the oracles the gates enforce.
- **`backlog/`** — the task tracker (use the `backlog` CLI, not direct edits).
