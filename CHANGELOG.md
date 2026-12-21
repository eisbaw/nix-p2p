# Release notes

## v0.2.0

A LAN peer can now serve verified public NARs from its existing Nix store without holding a cache signing key. It keeps the original signatures. The default upstream-only profile still shares nothing.

### Before upgrading

- **Review what you share.** With `libp2p.profile = "lan-share"` and `libp2p.announceAfterFetch = true`, peers can discover and fetch eligible paths already on disk, including those installed directly from upstream. For public downloads without serving, use `consume-only` with peer discovery or bootstrap configured and announcements disabled. Custom builder trust requires `lan-share`.
- **Keep state for fast restarts.** Set `libp2p.stateDir` to a persistent directory. The daemon rechecks stored entries against the current store and trusted signatures. Without persistent state it rebuilds the index in the background. The default announcement budget covers 256 paths.
- **Choose who can share custom builds.** A builder needs a private signing key. A keyless relay needs `announceAfterFetch`, `customBuilds.relaySigned` and trusted builder public keys, with local signing disabled. A relay preserves original signatures and cannot publish an unsigned local build. Consumers accept custom metadata only after an upstream 404. A timeout does not qualify. The upstream learns requested store hashes, including custom ones.

See the [NixOS example](README.md#opt-into-lan-sharing) and [custom build configuration](docs/lan-custom-builds.md).

### Security

- Enforce the configured zstd decoder window limit even when a complete frame arrives in a single read. Empty reads can no longer clear the end-of-frame check and allow an extra frame.
- For users upgrading from v0.1.0, this release also includes the v0.1.1 restrictions on peer-directed connections, relay resource limits and a release check against fresh RustSec advisories.

### Performance

Across two NixOS VM comparisons, a full keyless LAN peer delivered a 1.83–1.91× warm speedup over direct upstream, and 1.86–1.91× after restarting the supplier. These measurements cover a 182-path mpv closure after peer readiness. Restart to index readiness took an additional 2.36–2.39 seconds. Some requests can still fall back to upstream.

See [LAN performance](README.md#lan-performance) for cold results, limitations and the reproduction command.
