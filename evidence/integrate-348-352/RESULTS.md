# integrate-348-352: review fixes and gates

Branch integrate-348-352 = master + task-348 + task-352 (merge 05d8a73), plus the review fixes.
Reviews: gpt, argon, opus (three static reviews of 05d8a73).

## Fixes

| commit | finding (reviewer) | fix | test that fails without it |
|---|---|---|---|
| e94f376 | `data_received` reset `missed` of a DOWN peer: the next failed ping flipped it UP with no ping answer and no kad re-add (gpt, opus) | data does nothing to a DOWN peer | `data_never_brings_a_down_peer_back` |
| e94f376 | `data_received` cleared `suspect`: NAR bytes masked a hung metadata service (gpt, opus) | suspect is cleared only by an answer or a ping | `data_does_not_clear_suspect` |
| e94f376 | liveness lock taken on every `poll_read` (opus) | `LivenessReader` reports at most once per 100 ms per stream | (perf only) |
| b93cccf | `min_rtt` never reset: one fast ping chose raw NARs forever, also after moving to Wi-Fi/VPN (gpt, argon, opus) | rtt/srtt/min_rtt forgotten on last disconnect and when the remote host changes (an inbound ephemeral port is not a new path) | `a_new_path_forgets_the_old_rtts` |
| 3ae1fc5 | `Sampling::claim` computed wire bytes and the holders closure (fabric locks, a Vec) on every redirected NAR (argon) | staleness and claim window checked first (`sampling_open`) | `holders_are_not_looked_up_while_sampling_is_closed` |
| 3ae1fc5 | sampling test asserted on the global TransferStats (vacuous if another test recorded) (argon, opus) | tests call the redirect directly with their own stats; claim timeout covered | - |
| b0c94cd | no way to turn the redirect off; a non-loopback listener breaks remote clients (opus) | `--no-nar-redirect`, NixOS `libp2p.narRedirect`; redirect only on a loopback listener | `nar_redirect_only_under_lan_share_on_a_loopback_listener_unless_disabled` |
| b0c94cd | http loopback daemon -> https upstream redirect untested (opus) | `nar-redirect-vm-test` case `https`: nginx on 127.0.0.1:8090 stands in for the daemon, 302 to https://cache (throwaway CA, trusted by the test VM only). Nix 2.34.8 follows it: `443 ... "GET /nar/....nar.xz HTTP/2.0" 200`, no NAR over :80 | VM test (Nix behaviour) |

Note: the e2e harness runs daemons with `--listen 0.0.0.0:...`, so e2e now exercises the
proxy path, not the redirect; the VM tournament uses the NixOS module (127.0.0.1) and still
redirects.

## Gates (b0c94cd), runner.log

| gate | result | load before -> after |
|---|---|---|
| cargo fmt --all --check | ok | 23.9 -> 22.3 |
| just lint | 18/18 stages | 22.3 -> 23.3 |
| just test | rc 0, cargo 1211 passed / 0 failed | 23.3 -> 31.8 |
| nar-redirect-vm-test | rc 0, all 5 cases (nar-redirect-vm-test.log.gz) | 8.2 -> 18.3 |
| e2e libp2p-lan-custom-build | PASS 37/37 (e2e-lan-custom.log, inside the measure lock) | 18.0 -> 27.9 |
| e2e libp2p-lan-custom-private-bootstrap | PASS 38/38 | (same run) |

The first e2e attempt in runner.log failed on the harness's argument syntax (scenarios need
`--only`), not on the code; rerun in runner2.log.

## Quick tournaments (b0c94cd, one repeat each, host load from other sessions)

graphviz 20 ms, all arms (20261205T172447Z-vm-tournament-quick-small-wg-all), load 27.7 -> 36.7:

| arm | cold/warm % of direct | NARs upstream c/w | NARs peer c/w | consumer CPU ms c/w |
|---|---|---|---|---|
| direct | 100/100 (7826/8605 ms) | 28/28 | 0/0 | 142/1213 |
| none | 67/83 | 28/28 | 0/0 | 277/343 |
| half | 73/40 | 28/28 | 0/0 | 461/329 |
| full | 52/45 | 28/28 | 0/0 | 285/1120 |
| frozen | 89/40 | 28/28 | 0/0 | 313/156 |

mpv 1 ms, all arms (20261205T175237Z-vm-tournament-quick-mpv-all), load 36.7 -> 15.6 (5-min avg peaked 46):

| arm | cold/warm % of direct | NARs upstream c/w | NARs peer c/w | consumer CPU ms c/w | peer CPU ms c/w |
|---|---|---|---|---|---|
| direct | 100/100 (32304/23798 ms) | 182/182 | 0/0 | 2307/4983 | 518/622 |
| none | 120/101 | 182/182 | 0/0 | 8529/6685 | 1691/1475 |
| half | 195/204 | 137/143 | 62/59 | 9473/8384 | 15255/13828 |
| full | 199/142 | 274/70 | 44/146 | 5501/11595 | 7228/18982 |
| frozen | 83/97 | 182/182 | 0/0 | 2056/687 | 163/117 |

Consumer p2p misses (raw keys whose peer fetch failed; each falls back to an upstream 404 on
the raw URL, TASK-310/353), by arm:

| run | half | full |
|---|---|---|
| this run (b0c94cd) | 37 (5 "no live LAN peer holds", 3 "stopped answering", 22 "none yielded verified bytes", 7 directory deadline) | 170 (114 / 28 / 24 / 4) |
| task-352 sampling quick (pre-fix code, load 45 -> 33) | 0 | 143 (74 / 19 / 49 / 1) |

"no live LAN peer holds" means the holder was unusable (down, overdue or suspect) at NAR
time; there was no DOWN transition in the full arm, so it was overdue or suspect. With data no
longer clearing suspect, a busy holder whose metadata answer overran the 20 ms RTT timeout
stays unusable until its next answer or ping. A/B on the pre-fix merge 05d8a73 in ab-05d8a73/.

## A/B: the same quick mpv tournament on the pre-fix merge 05d8a73 (ab-05d8a73/), load 27.9 -> 33.2

| arm | 05d8a73 cold/warm % | b0c94cd cold/warm % | 05d8a73 NARs peer c/w | b0c94cd NARs peer c/w | p2p misses 05d8a73 / b0c94cd |
|---|---|---|---|---|---|
| direct | 100/100 (23658/22843 ms) | 100/100 (32304/23798 ms) | 0/0 | 0/0 | - |
| none | 109/100 | 120/101 | 0/0 | 0/0 | 0 / 0 |
| half | 229/184 | 195/204 | 41/80 | 62/59 | 61 (34 "no live LAN peer holds") / 37 |
| full | 193/105 | 199/142 | 19/19 | 44/146 | 0 / 170 (114 "no live LAN peer holds") |
| frozen | 152/110 | 83/97 | 0/0 | 0/0 | 0 / 0 |

One repeat each, sequential (not interleaved), host load 28-46 from other sessions: the
wall-time differences are inside the noise of these runs. The half and full penalty
(~2x direct cold) exists without the fixes too. The full-arm miss count did rise (0 to 170,
mostly "no live LAN peer holds": holder unusable at NAR time). In the 05d8a73 run the full
arm took only 19 NARs from the peer: it lost the narinfo race and never asked, so it had
nothing to miss. Whether data no longer clearing suspect makes a busy holder unusable more
often needs paired medians (TASK-352 AC#1 harness). If it does, the fix direction is a
metadata RTT timeout that tolerates load, not clearing suspect from data again.
