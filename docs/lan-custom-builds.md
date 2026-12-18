# Opt-in LAN custom builds

`daemon-libp2p` can supply metadata for a valid local store path even when
cache.nixos.org has no narinfo for it. Local signing is **off by default**.
Enable it explicitly on each producer, and configure the producer's public key
on consumers. Nix signature enforcement remains enabled.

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

Consumers set `customBuilds.trustedPublicKeys` but leave `customBuilds.enable`
false and `signingKeyFile` unset. Even with announce-after-fetch enabled, these
consumers do not re-share custom outputs; their fetched supply requires a
cache.nixos.org signature. Enabling custom sharing authorizes both locally built
and fetched custom outputs. The module adds those public keys to Nix's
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
does not require it: helper failure leaves peer serving active, and Nix retains
the real external cache as its direct fallback. Fallback can still incur Nix's
normal retries during a genuine outage. TASK-308.3 records the VM and deployment
verification; configuration alone is not evidence of a successful fetch.

## Trust and disclosure

The LAN key replaces the missing upstream signature; it does not waive a
signature check. Nix signing keys authorize arbitrary store paths, not a name
prefix or a particular derivation. Trust a producer only if it may attest those
outputs. The signer and its local store are trusted for custom-build metadata;
untrusted transport peers remain subject to content verification. Public-cache
behavior and trust are unchanged when this feature is disabled.

LAN confinement is a network boundary, not authenticated pool membership.
Any reachable LAN peer that knows a store hash can ask whether the producer
holds it. A lan-share node also pushes its LAN-connected peers
the fingerprints of the paths it can serve ([lan-holdings.md](lan-holdings.md)), with a
bit that marks each as custom or public: any peer on
the LAN-confined pool learns that list, so the pool is trusted with the
inventory of servable paths. Nothing is listed outside LAN confinement. mDNS
announces node presence, and custom provider records stay in the existing
LAN-only scope. Private authenticated pools remain a separate feature.

## Data flow and bounds

1. The consumer asks the known LAN peers whose pushed holdings contain the
   store hash (a peer that never pushed holdings is asked as before) for exactly
   one store hash using `/nix-p2p/lan-share.v1/narinfo/1`. Each request uses an
   exact LAN-authorized connection. Candidate selection rotates between requests.
   When the upstream has no answer either, the peers the holdings ruled out are
   asked once (holdings lag a store change by one rescan and one push). A custom
   path is never asked of the upstream first. With `--lan-min-peer-bandwidth <B/s>`
   (NixOS `libp2p.lanMinPeerBandwidth`, default off) a custom path whose holders are
   all measured below that bandwidth is answered 404 (Nix then builds it or tries
   its next substituter)
   ([lan-holdings.md](lan-holdings.md#peer-or-upstream-per-nar-task-341)).
2. The producer answers from its store index: every path that appears in the
   store while the daemon runs is signed (standard Nix fingerprint, including
   References), verified and published in the background, so a held path is
   answered from the pre-signed map without a first slow lookup. A path present
   before startup is resolved from the index and admitted on demand. A build that
   completed after daemon startup is eligible without a fetch or restart.
3. Admission registers and verifies the NAR using the existing availability
   index and publishes its existing LAN provider record; metadata is returned
   only after successful publication.
4. The consumer verifies the configured LAN signature and requested store hash,
   normalizes unsigned transport fields, and uses the existing provider
   discovery and `/nar/4` payload path. Nix independently verifies the signature,
   size, references and NAR hash when realizing the output.

Metadata responses are capped at 64 KiB; queries have a 20-second deadline,
eight-peer fanout, and four concurrent accepted streams. Local verification
has two work slots and propagates its deadline to supervised dump processes.
The existing derive ledger charges peer-requested metadata work and dump bytes;
background admission of new store paths is this node's own work and is bounded
by the two work slots and the path budget. The store index lists the store
directory only when its mtime changes, at most once per 20x the last listing's
duration (a 130k-entry store lists in ~200 ms).

Custom supply persists registrations and verified digests, not NAR bodies.
Its path budget is `--libp2p-announce-budget`, capped at 150,000 registrations
with deterministic LRU eviction once full; the canonical index and verified-path
alias registry each have a 64 MiB load bound. Paths with identical NAR contents
share one publication owner; deleting one alias does not withdraw another live
alias's supply. Known paths are refreshed
periodically, and surviving aliases remain available across restart. The same owner handles optional
announce-after-fetch, avoiding competing dynamic publication lifecycles.
Static seeds/provisions retain their existing owners and remain explicit operator
sharing choices. With custom sharing disabled but LAN trust configured, the
automatic fetched-output gate recognizes cache.nixos.org signatures only. Its
public-proof set is in memory: after a daemon restart, an output requested only
through Nix's warm metadata cache is not re-shared until its public metadata is
seen again. This does not prevent consuming that output.

Consumer metadata and URL correlation use a disk-cache namespace derived from
the configured LAN public keys. Changing/removing trust cannot reuse metadata
from an old LAN trust set. Nix has its own narinfo cache and must also have its
trusted keys updated. Disabling the daemon's metadata disk cache forfeits warm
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
copied into the consumer or served by a fixture. Its local upstream is empty.
Additional arms exercise signer trust, tampering, disabling, expiry and restart.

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
