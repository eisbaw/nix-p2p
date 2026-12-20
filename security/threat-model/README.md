# Trust boundaries for nix-p2p

Run `nix develop -c just threat-model` on x86-64 Linux with rootless
Podman. Nix supplies Python and PyYAML. The script pulls the pinned
Threagile 1.0.0 image (20240730113903) and runs it offline with a
temporary model directory. Use abstract roles only. Never copy a deployment
configuration, capture, host identifier, secret or real store hash here.

## Review a change

1. Read the model diff. Verify the origin lookup, custom signer, LAN
   transfer and public publication decisions separately. The model combines
   possible deployments. A LAN-only node does not join the public overlay.
2. Inspect both PNG diagrams and `risk-diff.json` in
   `artifacts/threat-model/`. A positive count means a new rule match,
   a negative count means one disappeared. Matches are keyed by category,
   severity and synthetic ID references. Moving a match to another asset
   changes the diff even when the total stays constant.
3. Investigate changed categories. If justified, explain the disposition
   in the MR and update `risk-counts.json` from the reviewed `counts`
   object. Any unresolved count change fails the job. Never auto-approve
   new findings. Keep the version pin and baseline changes visible together.

Threagile sees generic components. Its initial counts include web
authentication, browser and at-rest controls, some inapplicable to a
headless binary protocol. A match prompts review and does not establish
exploitability. For example, the SSRF rule calls for checking actual
outbound sockets with `just referral-canaries`. Peer transport identity
does not authenticate a NAR and the generic authentication field does
not describe Noise, QUIC or Nix signatures.

## Policy and limitations

The script checks permitted **data classes** for both endpoints of every
flow and for processing and storage. Negative fixtures remove an origin
and inject custom metadata into each direction of public discovery.
These must fail independently of the risk baseline. Diagram labels derive
from approved IDs. Only the two diagrams, per-risk counts, signed count
changes and stage/runtime summary belong in CI artifacts. Raw reports
stay in the temporary directory.

- The configured HTTPS origin learns the requested hash, request time
  and network source, potentially even for a custom path. Treat its
  retention as unknown. Prohibiting this disclosure conflicts with
  checking the origin before asking LAN peers.
- A non-delegated 404 authorizes looking for custom metadata. A timeout,
  delegation or malformed response cannot authorize it. See
  `authority_action` in `daemon-libp2p/src/lan_metadata.rs` and the
  Kani proof `proof_only_origin_404_allows_lan_metadata`.
- A configured LAN signer can authorize custom metadata. Content still
  needs verification against signed metadata. Public publication also
  requires operator opt-in and an upstream allowlist grant. See
  `daemon-core/src/public_allowlist.rs`.
- A relay may infer timing, endpoints and volume. Local logs assume
  default redaction. Operator debug output, external retention and traffic
  analysis warrant separate reviews.

The model checks declared flows. It cannot prove the runtime follows
them, check the timing of an authorization decision, or detect side
channels. Preserve the Rust tests, proofs and isolated network checks.

## Initial review of the 42 baseline matches

These are prompts for review. Keep the IDs stable so a newly affected
asset requires a fresh decision even when counts stay constant.

- The six browser scripting and request-forgery matches concern machine
  protocols. There is no browser session or administrative UI in the
  model. Revisit if an HTML viewer or cookie-based endpoint is added.
- The thirteen authentication and second-factor matches include public
  caches and automated clients. Peer identity does not authorize metadata.
  Check the origin and signer policy above. Discovery records, including
  DHT addresses (one registry-poisoning match), are untrusted hints.
  Keep isolated referral canaries and content verification enabled.
- Three traversal matches and one file-validation match depend on direct
  store children, validated cache keys and no-follow staging. Review
  `daemon-core/src/narinfo_cache.rs` and store handling in
  `daemon-libp2p/src/lib.rs` if these boundaries change. The configured
  cache root and log destination remain operator-controlled.
- The origin request-forgery match depends on configured connection and Host
  targets in `daemon-core/src/upstream.rs`. Use a dedicated cache origin.
  Other GET paths can reach that origin. Avoid aliases back to the proxy.
- One cleartext local channel uses loopback. The NixOS module protects
  listener ownership, tested by `nixos/upstream-routing-vm-test.nix`.
  Local callers can query the service. Nine asset-encryption matches
  remain deployment concerns. Do not assume store paths, logs or peer
  metadata are confidential on disk.
- Seven build, cloud, host, vault and firewall matches cover infrastructure
  outside this runtime model. Review runner access, builder key isolation,
  host permissions and upstream controls with the deployment owner.
  The model cannot attest to any of them.
