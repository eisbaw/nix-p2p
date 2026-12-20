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
e2e-scenario job, the commit-message policy and an upstream-routing VM test block.
The general `just audit` job is informational.

## GitLab release audit

Before publishing, require a **successful** `release-audit` job for the exact tag
and commit. Tag creation itself remains possible without a passing job. Never
skip CI on a release commit or tag push. A missing, canceled or skipped job
leaves the release unverified. GitLab also runs this job on changes to its
implementation and on the default branch schedule with
`SECURITY_SUITE=advisories`.

Run `nix develop -c just release-audit` on the same checkout. The job fetches a
fresh RustSec database in a temporary directory, rejects a head older than
14 days or more than one hour ahead, then freezes it for both scans.
RustSec's empty test crate must trigger RUSTSEC-2019-0024. The workspace
scan must pass with the locked dependency graph. Neither scan builds crates.
Investigate data or network failures before retrying. Do not treat them as
clearance. The receipt in `artifacts/release-audit.json` records timing,
status, policy and lock hashes, advisory IDs and the database revision.
For historical diagnosis, check out that revision in a separate cargo-deny
advisory cache and run `cargo deny --locked check --disable-fetch advisories`
in the pinned development shell. Registry yank state can change independently.
Only a fresh run counts for publication.

Prefer upgrading the dependency. If the advisory cannot apply, record the
reachability analysis, reviewer and removal plan in a backlog task. Require
review of the corresponding `deny.toml` change. Each `advisories.ignore` entry
must be an inline table of the form
`{ id = "RUSTSEC-YYYY-NNNN", reason = "TASK-123 until YYYY-MM-DD explanation" }`.
Expiry is exclusive at midnight UTC, at most 30 days ahead. The job checks
format and expiry. Reviewers verify the justification and task.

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

## Security mutations

Run `nix develop -c just security-mutations list` to validate the selectors
or `nix develop -c just security-mutations full` to run eight mutations.
Stage edits first. The runner copies the Git index to a temporary directory
with a private Cargo target. Each group first runs the unmodified tests.

Merge requests changing a covered source file exercise its critical guards.
Changes to the pilot itself exercise all four. This is file-level selection,
with a 35-minute limit. A schedule with `SECURITY_SUITE=mutations` exercises
both mutations per group within 48 minutes. The selected tests must reject
relaxed LAN address checks, granting publication without an allowlist entry,
acceptance without verified signers and broken serve admission. The deeper
run also changes the opposite decisions, signature rejection and permit cleanup.

Review `artifacts/security-mutations.json` for caught, survived, timed-out
and unbuildable cases. Each selected mutation must be caught. A missing
selector, timeout or failed build leaves coverage unverified and blocks the
job. Replay survivors locally and strengthen the relevant test. Review any
change to the inventory against the production guard and its test before
accepting it. These samples do not measure a workspace-wide mutation score.
