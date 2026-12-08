<p align="center"><img src="docs/assets/banner.svg" alt="nix-p2p: a decentralized Nix binary cache" width="100%"></p>

[![CI](https://github.com/eisbaw/nix-p2p/actions/workflows/ci.yml/badge.svg)](https://github.com/eisbaw/nix-p2p/actions/workflows/ci.yml) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE) [![Rust](https://img.shields.io/badge/built_with-Rust-b7410e?logo=rust)](Cargo.toml) [![Nix flake](https://img.shields.io/badge/Nix-flake-5277c3?logo=nixos&logoColor=white)](flake.nix) [![libp2p](https://img.shields.io/badge/p2p-libp2p-469ea2)](https://libp2p.io)

**nix-p2p is a decentralized Nix binary cache.** A localhost substituter passes signed narinfos through from cache.nixos.org and fetches the NAR bytes from peers it discovers over a DHT.

cache.nixos.org is a single point of failure for the Nix ecosystem's *bandwidth*. Signing narinfos is cheap to replicate; serving the bytes is not. nix-p2p decentralizes the bytes and leaves trust where it is:

- An unmodified Nix client still checks the ed25519 signature and the NarHash, so peers stay outside the trusted computing base.
- Every peer byte is BLAKE3/Bao-verified on arrival; a miss or a failing peer falls back to cache.nixos.org.
- A fresh install gives nothing away: the default profile serves, announces and discovers nothing.

One mechanism, three uses: trustless CDN offload, a LAN cache with no server, and a peer-to-peer cachix for [custom builds](docs/lan-custom-builds.md) signed by a key the pool trusts.

![How one store path is substituted: Nix asks the localhost daemon; the narinfo comes from cache.nixos.org with its signed fields kept; the NAR comes from a peer found on the libp2p-kad DHT, verified per leaf with BLAKE3/Bao, or from cache.nixos.org on a miss; Nix checks the signature and NarHash itself](docs/assets/fetch.svg)

> **Research prototype.** No production deployment and no real public peer network. NAT and relay are proven only on container and VM NAT. On transport bytes, peers supplement the CDN at near-parity; they do not beat it. Speed is an open question. Details: [docs/overview.md](docs/overview.md#does-this-help).

## Quick start

From a clone of this repository:

```sh
nix develop                     # the pinned toolchain; the Justfile refuses any other
just e2e-scenario s7-libp2p     # containers discover a peer over the DHT and serve a real nix build
```

Run the daemon as your substituter, with cache.nixos.org as the fallback:

```sh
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

On NixOS:

```nix
services.nix-p2p = {
  enable = true;
  libp2p.enable = true;
  libp2p.profile = "lan-share";   # upstream-only (default) | consume-only | lan-share | public-share | router
};
```

- `upstream-only`: no serving, no announcing, no DHT, no discovery traffic.
- `lan-share`: serve LAN peers and find theirs; mDNS on, so the node announces its presence on the local link (`libp2p.mdns = false` declines).
- A profile that contradicts an explicit flag fails closed at startup.
- Serving costs no disk: a NAR is regenerated from `/nix/store` on demand.

More: [docs/usage.md](docs/usage.md), [custom builds](docs/lan-custom-builds.md), [LAN holdings](docs/lan-holdings.md).

## Status

- Works across containers and VMs: kad discovery, address resolution with nothing injected, Bao-authenticated streaming transfer, byte-identical delivery to a real `nix build`, multi-provider fail-over, upstream fallback on a miss.
- Works: zero-config same-pin LAN sharing, LAN custom-build sharing, the sharing profiles, a NixOS module and VM tests.
- Not yet: a public swarm at scale, residential NAT hole-punching, authenticated private pools.

Full inventory: [docs/status.md](docs/status.md).

## Development

```sh
just                 # list recipes
just build           # cargo build, all targets
just cargo-test      # unit, multi-node and property tests (fixed seed)
just e2e-list        # rootless-podman end-to-end scenarios
just fuzz-smoke      # structured fuzzing; `just fuzz` is the coverage-guided tier
```

CI runs each recipe as its own job, in parallel ([.gitlab-ci.yml](.gitlab-ci.yml)). Every recipe, test kind and the slow tier: [docs/development.md](docs/development.md).

## Documentation

- [Overview](docs/overview.md): the why, the three uses, whether it helps (measured bytes, open speed question), references.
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
