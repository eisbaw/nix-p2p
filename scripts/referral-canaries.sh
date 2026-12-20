#!/usr/bin/env bash
# All test traffic, including public IP controls, stays on isolated loopback.
set -euo pipefail
out=artifacts/referral-canaries.txt
mkdir -p artifacts
printf 'phase=build\n' >"$out"
cargo test --locked -p daemon-libp2p --lib --no-run
cargo test --locked -p fabric-libp2p --test lan_inbound --lib --no-run
printf 'phase=namespace\n' >>"$out"
unshare -Urn bash -euo pipefail <<'NETNS'
ip link set lo up
for ip in 10.77.0.2 10.77.0.3 10.77.0.4 169.254.77.2 1.1.1.1; do
    ip addr add "$ip/32" dev lo
done
export ISOLATED_CANARIES=1
# cargo exits successfully on zero matches. Require each sentinel by name.
run_suite() {
    local expected=$1 status=0 name
    shift
    local log
    log=$(mktemp)
    cargo test --offline --locked "$@" | tee "$log" || status=$?
    for name in $expected; do
        if grep -Eq "^test ([[:alnum:]_]+::)*${name} \.\.\. ok$" "$log"; then
            echo "$name passed"
        else
            echo "$name missing or failed"
            status=1
        fi
    done >>artifacts/referral-canaries.txt
    rm -f "$log"
    return "$status"
}
run_suite 'security_sec17_public_discovery_must_not_dial_internal_hosts security_sec17_public_discovery_tcp_canaries security_sec22_private_and_link_local_canaries security_sec22_public_lookup_does_not_probe_a_loopback_referral' \
    -p daemon-libp2p --lib mainline_bootstrap::tests::security_sec -- --include-ignored
run_suite security_sec86_real_swarm_referral_canary \
    -p fabric-libp2p --lib security_sec86_real_swarm_referral_canary -- --ignored
run_suite security_egress_sec90_relay_cannot_trigger_loopback_hole_punch \
    -p fabric-libp2p --lib security_egress_sec90_relay_cannot_trigger_loopback_hole_punch
ip route replace local 10.77.0.2/32 dev lo src 1.1.1.1 table local
ip route replace local 10.77.0.4/32 dev lo src 10.77.0.3 table local
run_suite 'security_sec12_scoped_kad_checks_inbound_source security_sec92_autonat_cannot_redirect_dial_back_to_loopback task281_confined_dial_stays_on_lan' \
    -p fabric-libp2p --test lan_inbound -- --ignored
NETNS
