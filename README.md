<p align="center"><img src="docs/assets/banner.svg" alt="nix-p2p: a decentralized Nix binary cache" width="100%"></p>

[![CI](https://github.com/eisbaw/nix-p2p/actions/workflows/ci.yml/badge.svg)](https://github.com/eisbaw/nix-p2p/actions/workflows/ci.yml) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE) [![Rust](https://img.shields.io/badge/built_with-Rust-b7410e?logo=rust)](Cargo.toml) [![Nix flake](https://img.shields.io/badge/Nix-flake-5277c3?logo=nixos&logoColor=white)](flake.nix) [![libp2p](https://img.shields.io/badge/p2p-libp2p-469ea2)](https://libp2p.io)

**nix-p2p is a decentralized Nix binary cache.** A localhost substituter passes signed narinfos through from cache.nixos.org and fetches the NAR bytes from peers it discovers over a DHT.

cache.nixos.org is a single point of failure for the Nix ecosystem's *bandwidth*. Signing narinfos is cheap to replicate; serving the bytes is not. nix-p2p decentralizes the bytes and leaves trust where it is:

- An unmodified Nix client still checks the ed25519 signature and the NarHash, so peers stay outside the trusted computing base.
- Every peer byte is BLAKE3/Bao-verified on arrival; a miss or a failing peer falls back to cache.nixos.org.
- A fresh install gives nothing away: the default profile serves, announces and discovers nothing.

One mechanism, three uses: trustless CDN offload, a LAN cache with no server, and a peer-to-peer cachix for [custom builds](docs/lan-custom-builds.md) signed by a key the pool trusts.

![How one store path is substituted: Nix asks the localhost daemon; the narinfo comes from cache.nixos.org with its signed fields kept; the NAR comes from a peer found on the libp2p-kad DHT, verified per leaf with BLAKE3/Bao, or from cache.nixos.org on a miss; Nix checks the signature and NarHash itself](docs/assets/fetch.svg)

> **Research preview.** LAN sharing is opt-in. NAT and relay tests use containers and VMs. Performance on a public internet swarm remains unmeasured.

## LAN performance

A full LAN peer gave a **1.70–1.86× warm speedup** in two NixOS VM runs of the same 182-path `mpv` closure at `ad298ad9`. Each factor is direct upstream time divided by time with nix-p2p in the same run. Higher is better.

| Paths on the LAN peer | Cold consumer | Warm consumer |
| --- | ---: | ---: |
| Direct upstream baseline | 1.00× | 1.00× |
| Empty (0 of 182) | 0.95–0.97× | 0.99–1.01× |
| Full (182 of 182) | 1.40–1.43× | 1.70–1.86× |

**Cold** clears the consumer's Nix and daemon metadata caches. **Warm** retains them. Both runs fetch the NAR bodies again. A full peer can still trigger upstream fallback. The two full-peer runs made 31 and 2 upstream NAR requests cold, and 2 and 0 warm.

The test shapes upstream to [46 ms RTT and 9.26 MB/s](nixos/vm-tournament/cdn-link.json) and uses a 1 ms LAN RTT. Host load affects results. These factors describe this workload and link, with direct traffic going through the same shaped upstream.

<details>
<summary>Reproduce the comparison on x86_64 Linux with KVM</summary>

From a clean checkout, run the following twice for two fresh samples. The command pins the daemon to the measured revision and uses the checkout's [VM harness](nixos/vm-tournament-test.nix). Omit the flake argument to measure the current commit.

```sh
rev=$(git rev-parse ad298ad9^{commit})
nix develop -c just vm-tournament lan-sample "git+file://$PWD?rev=$rev"
```

Each invocation forces a new VM run. Under `evidence/task-340/`, open the new sample's `results.json` and compare `arms.direct` with `arms.none` and `arms.full` using `cold_median_ms` and `warm_median_ms`. Check `upstream_gets.nar` in each run for fallbacks. See [the transport measurements](docs/overview.md#does-this-help) for the separate question of bytes transferred.

</details>

## Quick start

From a clone of this repository:

```sh
nix develop                     # the pinned toolchain; the Justfile refuses any other
just e2e-scenario s7-libp2p     # containers discover a peer over the DHT and serve a real nix build
```

Run the daemon as your substituter, with cache.nixos.org as the fallback:

```sh
nix run .#daemon-libp2p -- --version
nix run .#daemon-libp2p -- --listen 127.0.0.1:8082 --upstream https://cache.nixos.org
```

```
# /etc/nix/nix.conf
substituters = http://127.0.0.1:8082 https://cache.nixos.org
fallback = true
```

`fallback = true` keeps older Nix clients (2.31) going to the second cache when the first fails. Why, and the NixOS module: [docs/usage.md](docs/usage.md).

## A first fetch

The default profile, in front of cache.nixos.org. Real output, trimmed at "…":

```console
$ nix run .#daemon-libp2p -- --version
daemon-libp2p 0.1.0
$ nix run .#daemon-libp2p -- --listen 127.0.0.1:18090 --upstream https://cache.nixos.org
daemon-libp2p: UPSTREAM-ONLY started - pure HTTP fallback, NO libp2p swarm (no DHT participation: …)
daemon-libp2p: listening on 127.0.0.1:18090 -> upstream https://cache.nixos.org
…
$ curl -s http://127.0.0.1:18090/nix-cache-info
StoreDir: /nix/store
WantMassQuery: 1
Priority: 30
$ curl -s http://127.0.0.1:18090/9lmc8ad19psaj2cpwav6a0yzjqlrn00j.narinfo
StorePath: /nix/store/9lmc8ad19psaj2cpwav6a0yzjqlrn00j-hello-2.12.3
URL: nar/1i2wdg3ps36qw4g0nkkl9kwd52grg5kkyb1dyrl56cy99938pgpg.nar.zst
Compression: zstd
…
NarHash: sha256:1i2wdg3ps36qw4g0nkkl9kwd52grg5kkyb1dyrl56cy99938pgpg
NarSize: 279624
…
Sig: cache.nixos.org-1:dp0LpCz6oDqLqmzfcVgy/dJPZi2T+VlujvfJ2LhTjqcY9OAeZB5xVgdscu+C21O2gJiDIJOU19sRjBAjV8IODQ==
$ nix copy --from http://127.0.0.1:18090 --to /tmp/p2pstore /nix/store/9lmc8ad19psaj2cpwav6a0yzjqlrn00j-hello-2.12.3
copying path '/nix/store/8pf3c5kh87gpzyfm8cc3lym5j14npzyw-libidn2-2.3.8' from 'http://127.0.0.1:18090'...
copying path '/nix/store/znb3q6g1ik34454j3vcjx824h1871asg-glibc-2.42-84' from 'http://127.0.0.1:18090'...
copying path '/nix/store/9lmc8ad19psaj2cpwav6a0yzjqlrn00j-hello-2.12.3' from 'http://127.0.0.1:18090'...
```

`Priority: 30` puts the daemon ahead of cache.nixos.org (40). The signed narinfo is unchanged. With a sharing profile, a NAR found on a peer is served raw and only the transport fields (`URL`, `Compression`, `FileHash`, `FileSize`) describe it; the signed ones never change.

## Sharing profiles

### Upstream-only (default)

With just `services.nix-p2p.enable = true;`, peer sharing is a no-op. The daemon
never joins a swarm, discovers peers, advertises paths or serves other machines.
It still proxies Nix requests to the configured cache and caches narinfo metadata.
NAR bodies still come from upstream.

- **Isolation.** If you restrict a LAN daemon to LAN interfaces, set
  `services.nix-p2p.upstreamRelay.enable = true;` to send its upstream requests
  through a separate `upstream-only` process on loopback. The relay uses normal
  host routing and has no peer transport, signing credentials or persistent cache.
  Configure the interface restrictions separately. Nix retains its direct fallback.
- **Monitoring.** On NixOS, follow the daemon with `journalctl -fu nix-p2p-daemon`.
  When running the daemon directly, add `--status-listen 127.0.0.1:9090` to expose
  `/nix-p2p/status` and `/nix-p2p/metrics` locally. The module leaves this listener
  off by default. Requests that bypass the daemon also bypass its monitoring.

### Opt into LAN sharing

Replace the example address with this machine's private LAN address.

```nix
services.nix-p2p = {
  enable = true;
  libp2p.enable = true;
  libp2p.profile = "lan-share";
  libp2p.listen = [ "/ip4/192.168.1.20/tcp/4001" ];
  libp2p.announceAfterFetch = true;
  libp2p.stateDir = "/var/lib/nix-p2p/state";
};
```

This example needs no private cache signing key. It shares verified upstream-signed
paths already in the store and newly installed paths, including direct downloads.
The state directory retains the node identity and verified supply across restarts.
Without it, the daemon rebuilds the index in the background. The default budget
covers 256 paths. Increase `libp2p.announceBudget` for larger working sets.

- `lan-share`: serve LAN peers and find theirs; mDNS on (`libp2p.mdns = false` declines). Peers exchange holdings over the LAN so absent paths delegate straight to Nix's upstream substituter in RAM, and key-less peers can offload public NARs. Upstream fallback remains available.
- A profile that contradicts an explicit flag fails closed at startup.
- Store-backed serving regenerates NARs on demand. A configured state directory can retain Bao proofs on disk.
- With custom builds enabled, the configured upstream sees requested store hashes. Only an upstream 404 permits a LAN answer signed by a configured key. Keep signing keys on trusted builders and leave Nix signature checks enabled.

To relay custom outputs, explicitly enable `libp2p.customBuilds.relaySigned` and
configure `libp2p.customBuilds.trustedPublicKeys`. A relay preserves the builder's
original signatures. Trusting a builder for downloads alone leaves relaying off.

More: [docs/usage.md](docs/usage.md), [custom builds](docs/lan-custom-builds.md), [LAN holdings](docs/lan-holdings.md).

## Status

- Works across containers and VMs: kad discovery, address resolution with nothing injected, Bao-authenticated streaming transfer, byte-identical delivery to a real `nix build`, multi-provider fail-over, mid-transfer peer kill/stall continuation from upstream, and upstream fallback on a miss.
- Works: zero-config same-pin LAN sharing (including key-less compressed public offload), LAN custom-build sharing, the sharing profiles, a NixOS module, VM tournaments (`just vm-tournament`), and the fail-closed LAN overhead gate (`just lan-overhead`).
- Not yet: a public internet swarm at scale, residential NAT hole-punching, authenticated private pools.

Full inventory: [docs/status.md](docs/status.md).

## Development

```sh
just                 # list recipes
just build           # cargo build, all targets
just cargo-test      # unit, multi-node and property tests (fixed seed)
just e2e-list        # rootless-podman end-to-end scenarios
just lan-overhead    # fail-closed LAN performance gate (full, healthy, unreachable, control)
just fuzz-smoke      # structured fuzzing; `just fuzz` is the coverage-guided tier
```

CI runs each recipe as its own job, in parallel ([.github/workflows/ci.yml](.github/workflows/ci.yml), [.gitlab-ci.yml](.gitlab-ci.yml)). Every recipe, test kind and the slow tier: [docs/development.md](docs/development.md).

## Documentation

- [Overview](docs/overview.md): the why, the three uses, whether it helps (measured bytes and LAN speed, open WAN question), references.
- [Usage](docs/usage.md): the substituter, `fallback`, the NixOS module, the profiles.
- [Design](docs/design.md): the seams, discovery, bootstrapping, serving, the trust model.
- [Status](docs/status.md): what works and what does not, in full.
- [Development](docs/development.md): recipes, CI, testing; [TESTING.md](TESTING.md) defines good and bad; [fuzz/README.md](fuzz/README.md) the fuzzing tiers.
- [PRD.md](PRD.md): the durable design record. [peer-fabric-seam.md](docs/peer-fabric-seam.md), [profiling.md](docs/profiling.md).

## AI assistance

This project's code and documentation were developed with substantial assistance from an
AI coding agent (Anthropic's Claude). By project convention individual commits do **not**
carry AI co-author trailers — the disclosure lives here instead. Design decisions, the
trust model, and every merge remain human-owned; the AI implemented against a
human-reviewed backlog under gated, test-grounded review.

## License

MIT, see [LICENSE](LICENSE).
