# Using nix-p2p

Running the daemon as a substituter, the NixOS module and the sharing profiles. Moved verbatim from the README.

## Quick start

```sh
nix develop          # pinned toolchain; the Justfile refuses any other
just e2e-scenario s7-libp2p  # see it work: containers discover a peer and serve a real nix build
```

That scenario stands up separate daemon containers — a bootstrap router holding no content,
a provider, and a consumer told *only* the bootstrap — and drives a real `nix build`
whose NAR is discovered over the DHT, resolved, fetched, and served from the peer, with
no injected addresses and upstream untouched on a hit.

**Run it as your substituter.** The daemon is additive: it advertises priority 30, so Nix
prefers it over cache.nixos.org (40). Configure a second cache and the client error-fallback policy
below so a failed preferred cache does not strand older Nix clients.

```sh
nix run .#daemon-libp2p -- --listen 127.0.0.1:8082 --upstream https://cache.nixos.org
```

```
# /etc/nix/nix.conf  — nix-p2p first, the real cache as fallback
substituters = http://127.0.0.1:8082 https://cache.nixos.org
fallback = true
```

Nix 2.31.2 can abort on a narinfo 502/503 before trying the second cache when
`fallback` is false; Nix 2.34.8 already continues to the next cache. The NixOS
module sets `nix.settings.fallback = lib.mkDefault true` for compatibility. An
explicit `nix.settings.fallback = false` overrides that policy. This setting
also permits building from source after substitution failures; it never disables
signature or content verification. A real upstream 404 remains 404, while
transport failures remain 502 and received upstream 503 responses remain 503.

On NixOS, use the module instead:

```nix
services.nix-p2p = {
  enable = true;
  port = 8082;                        # loopback only; it is a substituter, not a service
  libp2p.enable = true;
  libp2p.profile = "lan-share";       # serve your LAN peers and discover theirs (mDNS on)
};                                    # profiles: upstream-only (default) | consume-only
                                      #           | lan-share | public-share | router
```

**A fresh install gives nothing away.** The default profile is `upstream-only`: no
serving, no announcing, no DHT participation, no discovery traffic at all. Sharing is
an explicit opt-in, and a profile that contradicts an explicit flag fails closed at
startup. Opting into `lan-share` additionally turns on LAN mDNS by default: the node then
multicasts its presence, NodeId, and libp2p listen multiaddrs to the local link so same-pin
peers find it with zero config — decline that LAN presence disclosure with
`services.nix-p2p.libp2p.mdns = false` (`--libp2p-no-mdns`).

**Lone `lan-share` provider with `consume-only` peers.** A `consume-only` node runs
Kademlia strictly in client mode (it serves nothing and never stores DHT records). If a
`lan-share` provider starts alone on a LAN — or when its only LAN peers are
`consume-only` — initial DHT announcement has no Kademlia server peer for put quorum. The
`lan-share` node stays running instead of exiting, continues serving its local HTTP proxy,
`/nar`, and LAN holdings, and retries DHT announcement in the background so its records
publish automatically as soon as a second `lan-share` or `router` node joins the LAN.
Content verification, eligibility, and configuration errors still fail startup closed.
