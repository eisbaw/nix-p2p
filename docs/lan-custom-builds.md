# Opt-in LAN custom builds

`daemon-libp2p` can supply metadata for a valid local store path even when
cache.nixos.org has no narinfo for it. Local signing is **off by default**.
Enable it explicitly on each producer, and configure the producer's public key
on consumers. Nix signature enforcement remains enabled.

**The configured upstream learns every store hash requested through the
daemon's LAN metadata service, including custom builds.** The daemon needs a
response from that upstream even if a trusted peer has the output. A pool with
no Internet access needs a reachable, trusted cache inside its network that
can answer these checks.

Create a Nix binary-cache key on the producer:

```sh
umask 077
nix-store --generate-binary-cache-key lan-builder-a-1 /secure/lan.sec /secure/lan.pub
```

Keep the secret on the producer. Distribute only the public key through your
normal trusted configuration channel. The daemon does not learn trust from
mDNS advertisements or peer responses.

For NixOS, select the `daemon-libp2p` package and configure:

```nix
services.nix-p2p.enable = true;
services.nix-p2p.upstream = "https://cache.nixos.org";
services.nix-p2p.package = inputs.nix-p2p.packages.${pkgs.stdenv.hostPlatform.system}.daemon-libp2p;
services.nix-p2p.libp2p = {
  enable = true;
  profile = "lan-share";
  stateDir = "/var/lib/nix-p2p/libp2p";
  listen = [ "/ip4/<this-machine-LAN-address>/tcp/0" ];
  customBuilds = {
    enable = true; # producer only; default false
    signingKeyFile = "/secure/lan.sec"; # runtime file, not a Nix path literal
    trustedPublicKeys = [ "lan-builder-a-1:<public-key-base64>" ];
  };
};
```

Consumers can set `customBuilds.trustedPublicKeys` with `customBuilds.enable`
false and `signingKeyFile` unset. This permits downloading trusted custom outputs.
To serve them too, set both `announceAfterFetch = true;` and
`customBuilds.relaySigned = true;` (CLI `--libp2p-announce-after-fetch` and
`--lan-relay-signed`). A relay verifies the original signatures and carries
them intact. It cannot sign an unsigned output. Only a builder needs the
secret signing key. The module adds those public keys to Nix's
existing `trusted-public-keys`, preserving the public cache key. It passes the
producer secret through a systemd credential rather than copying it into the
Nix store. Custom sharing requires the default LAN scope and cannot be combined
with the public publication allowlist.

The equivalent producer CLI additions are:

```sh
--lan-share-custom-builds \
--lan-signing-key-file /secure/lan.sec \
--lan-trusted-public-key 'lan-builder-a-1:<public-key-base64>' \
--libp2p-state-dir /var/lib/nix-p2p/libp2p
```

They accompany the normal `--profile lan-share` and explicit private LAN listen
address. Consumers use only `--lan-trusted-public-key` in addition to their LAN
configuration and also configure the same key in Nix. Removing the enable flag
and signing-key flag stops local custom-output publication and serving after
restart. Existing copies on other machines remain their own store contents.

## Discovery across private routed networks

mDNS discovers peers on a shared physical link. It does not provide discovery
across an ordinary routed WireGuard tunnel. For that case configure
`libp2p.bootstrap` (CLI `--libp2p-bootstrap`) entries as
`<PeerId>@/ip4/<private-tunnel-address>/tcp/<port>`. Keep the default LAN scope.
Every entry must be a direct private, loopback or link-local IP address using TCP
or QUIC-v1. Public addresses, DNS names, relay circuits, wildcard and compound
addresses are refused, including when mixed with valid entries. Provider-address
injection remains forbidden. The existing scoped connection and publication
guards still apply to all subsequently learned peers.

Use a stable tunnel address, port and durable peer identity. This avoids a
dependency on physical-LAN DHCP addresses or hostnames. mDNS may remain enabled
for local discovery, or be disabled when explicit private bootstrap peers are
configured. A reachable bootstrap is needed for useful peer discovery. HTTP
readiness does not prove a peer connection: failed initial dial scheduling can
fail startup, but later connection or bootstrap failures can leave the daemon
running without peers. A genesis provider with
no bootstrap can start with mDNS enabled before any other peer appears.

The listener still needs an explicit address: mDNS does not automatically
rebind it after a DHCP change. Order a tunnel-bound service after tunnel setup,
permit its port on that tunnel interface, and include the interface in any
service network restrictions. A private IP is a network boundary, not a signing
authority: the configured Nix keys remain required for custom metadata.

`RestrictNetworkInterfaces` applies to the whole process, including HTTPS.
A VPN route change can therefore leave an unrestricted client able to reach
cache.nixos.org while the confined daemon times out. For this configuration,
enable the separate HTTP upstream process:

```nix
services.nix-p2p.upstreamRelay.enable = true;
# Optional if loopback port 8083 is occupied:
# services.nix-p2p.upstreamRelay.port = 18083;
```

Keep `services.nix-p2p.upstream` set to the real external cache, and keep
loopback plus the intended peer interfaces in the main service's restrictions.
The main daemon forwards upstream requests to `nix-p2p-upstream.service` on
loopback. That service runs the same daemon in `upstream-only` mode, follows
normal host routing, verifies upstream HTTPS normally, and receives no peer
configuration or LAN signing credentials. It has a separate DynamicUser and no
persistent metadata cache. External-cache signatures and NAR hashes still pass
through Nix's normal verification.

The helper is opt-in and its port must differ from the main daemon's port.
Do not point the configured external upstream back at either local listener
(including through a hostname alias). The main service wants the helper but
does not require it. If the helper fails, existing peer serving can continue,
but the daemon cannot authorize new LAN metadata requests through that route.
Nix retains the external cache as its direct fallback for public paths.

## Trust and disclosure

With LAN trust enabled, the daemon checks the configured upstream (default
`https://cache.nixos.org`) for every requested `/<store-hash>.narinfo`,
including daemon disk-cache hits. The check has a 20-second deadline or the
caller's remaining budget, whichever is shorter. A fast peer, a certified
holdings entry and a previous miss all leave that check in place.

| Upstream result | What the consumer can use |
| --- | --- |
| 200 with a valid upstream signature and matching store hash | The upstream's signed metadata. A peer can serve the matching NAR. Rewriting the transport fields preserves the upstream signature. |
| Complete 404 from the configured upstream | A matching narinfo signed by any configured LAN key. Without a trusted answer the custom path is unavailable. |
| Timeout, connection failure, truncated or delegated response, other status, invalid signature or mismatched path | The daemon declines the lookup. A LAN signature cannot override the failure. |

Trust the endpoint to report absence honestly. A 404 authorizes the LAN
signers to attest that path. Use HTTPS for the external cache and protect any
local relay. The daemon requires HTTPS and the built-in key when connecting
directly to cache.nixos.org.

For an isolated fixture with its own signed cache, set `--upstream` to that
cache and supply its public key with `--lan-upstream-public-key`. This
repeatable flag replaces the default upstream key set for the alternate
origin. Configure Nix to trust that cache too. Both the names and key material
of custom builders (`--lan-trusted-public-key`) must be distinct from the
upstream authorities. Nix trusts configured signing keys across store paths,
so choose builders as carefully as binary cache operators.

A producer signs unsigned local builds. When relaying a signed path it keeps
the existing `Sig:` lines and does not sign it again. Consumers must already
trust the original signer. Peer identity, connection security and holdings
certificates cannot substitute for a Nix signature.

Nix maintains its own narinfo cache. When Nix reuses a cached URL it may
request only the NAR, so the daemon receives no metadata request to check.
Custom NAR URLs remain LAN-only even after the producer disconnects or the
daemon restarts. This protects the payload request, while the metadata check
discloses the store hash to the upstream.

LAN confinement restricts network reachability. It does not authenticate
pool membership. Any reachable LAN peer that knows a store hash can ask
whether the producer holds it. The [holdings exchange](lan-holdings.md)
also discloses store fingerprints and custom-path hints to connected LAN
peers. Only join a pool you trust with this inventory. mDNS announces node
presence, and custom provider records stay in the LAN scope.

## Data flow and bounds

1. The consumer checks upstream metadata under the policy above. A public
   path can still use a peer for the NAR when the transfer estimate favors it.
2. After an upstream 404, the consumer can use a trusted LAN answer. Holdings
   help select peers for exact store-hash requests over
   `/nix-p2p/lan-share.v1/narinfo/1`. With `--lan-min-peer-bandwidth <B/s>`
   (NixOS `libp2p.lanMinPeerBandwidth`, default off), a custom path whose
   holders are all measured below the threshold is declined. Nix can then
   build it or try the next substituter.
3. The producer uses its store index and prepared metadata, preserving the
   original signatures or signing an unsigned build. Admission verifies the
   NAR, registers it in the availability index and publishes its provider
   record. This also covers builds completed after startup.
4. The consumer verifies the requested store hash and signature, normalizes
   unsigned transport fields and fetches peer bytes via `/nar/4`. Nix
   independently verifies the signature, size, references and NAR hash.

LAN metadata responses are capped at 64 KiB. After the upstream 404, the
LAN query has at most 20 seconds, capped by the remaining caller budget,
with eight-peer fanout, up to 25 active requests per peer and 32 overall.
Local verification
has two work slots and propagates its deadline to supervised dump processes.
The derive ledger charges peer-requested metadata work and dump bytes.
Background admission of new store paths is this node's own work and is bounded
by the two work slots and the path budget. The store index lists the store
directory only when its mtime changes, at most once per 20x the last listing's
duration (a 130k-entry store lists in ~200 ms).

Custom supply persists registrations and verified digests. NAR bodies stay in the store.
Its path budget is `--libp2p-announce-budget`, capped at 150,000 registrations
with deterministic LRU eviction once full; the canonical index and verified-path
alias registry each have a 64 MiB load bound. Paths with identical NAR contents
share one publication owner; deleting one alias does not withdraw another live
alias's supply. Known paths are refreshed
periodically, and surviving aliases remain available across restart. The same owner handles optional
announce-after-fetch, avoiding competing dynamic publication lifecycles.
Static seeds/provisions retain their existing owners and remain explicit operator
sharing choices. Keyless LAN providers with announce-after-fetch enabled also scan
the store for paths signed by the configured upstream. They verify the
signatures even if Nix downloaded the NAR directly. The state directory
retains a separate supply journal for each set of trusted relay and upstream
keys. On restart the daemon checks the original signatures before opening
the network supplier. A missing state directory requires background backfill.

Consumer metadata and URL correlation use a versioned disk-cache namespace
derived from the upstream URL, upstream authority keys and LAN public keys.
Changing these settings isolates the previous entries. Update Nix's own
trusted keys as well. Disabling the daemon's metadata disk cache forfeits warm
URL correlation across daemon restarts, as with the existing cache behavior.

## Upgrading LAN state

Stop the daemon and back up the state directory before upgrading. Despite
their filenames, `lan-custom-supply.json` and `lan-custom-supply.aliases.json`
now use a versioned journal after migration. Each file holds a snapshot and
subsequent changes. The daemon reads legacy JSON and compacts the journal
periodically. Keep a single writer per directory. Older binaries cannot read
the new files. Avoid rolling back publication sequence counters when restoring
older supply files.

Refresh cached Nix metadata for private paths on upgrade. Newly generated
private NAR URLs use the `nar/nix-p2p-lan-` prefix so they stay private even
when the daemon loses its URL mapping. An older unmarked URL can look like
a public request after the mapping expires.

## Regression

The `libp2p-lan-custom-build` Podman scenario is its own CI e2e job. Run it on a
suitable host with:

```sh
nix develop -c just e2e-scenario libp2p-lan-custom-build
```

It builds a runtime nonce derivation after producer startup, uses separate
stores and an internal network, disables consumer builds, and verifies actual
Nix realization and provider payload serving. No custom output or narinfo is
copied into the consumer or served by a fixture. The test checks the local
origin's 404 for the exact custom hash and verifies that a 503 cannot authorize
a peer answer. Additional arms exercise signer trust, private NAR requests,
tampering, disabling, expiry and restart.

`libp2p-lan-custom-private-bootstrap` repeats the custom-build checks with mDNS
disabled on every process and a content-free private bootstrap router. It is
also a CI e2e job. Its separate containers share an internal bridge: this proves
explicit discovery without multicast, not WireGuard routing itself. Deployment
verification must separately demonstrate the actual tunnel path.

For the historical failure, run the scenario script against `b980fac` with
`NIX_P2P_LAN_CUSTOM_BASELINE=1`. This omits new CLI flags so the failure occurs at
metadata lookup and Nix realization, rather than argument parsing. The observed
baseline returned 404 on both nodes and failed consumer realization because
local builds were disabled. Passing evidence belongs in TASK-305 and the commit
message; a registered test alone is not proof that these arms have passed.
