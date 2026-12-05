# TASK-352: redirect NARs the daemon sends upstream

## Nix's redirect behaviour (nixos/nar-redirect-vm-test.nix, Nix 2.34.8 in the guest)
nginx plays the substituter (priority 10) and answers `nar/` with a 302; the plain cache is at priority 50.
| redirect target | Nix |
|---|---|
| the upstream file | follows it, substitutes (`8081 ... nar/x 302`, then `80 ... nar/x 200`) |
| 404 on the upstream | warning `file 'nar/...' does not exist in binary cache 'http://cache:8082'`, falls back to the next substituter at once |
| connection refused | `HTTP error 302 (curl error: Could not connect to server)`, 5 attempts with backoff (~4.5 s), then falls back; the redirecting substituter is NOT disabled (the next path tries it again) |
Log: nar-redirect-vm-test.log.gz.

## Change
`daemon-core/src/nar_redirect.rs`: `UpstreamNarRedirect` wraps the upstream NarSource behind the p2p
source. It answers `302 Location: <upstream base>/nar/<token>` exactly when today's code would proxy that
URL without asking a peer: the narinfo went out as upstream's own (Compression != none), or the token is
uncorrelated (including after a restart, TASK-339). Raw keys (Compression: none) keep peer-then-proxy,
because a raw URL may come from a LAN-signed narinfo and the server cannot prove the upstream has it.
Wired only under `--profile lan-share` (daemon-libp2p/src/main.rs), where the module lists the upstream
as Nix's direct fallback, so Nix demonstrably reaches it. Other profiles may sit behind a chain or relay
that only the daemon can reach, so they keep proxying.

## VM tournament, quick (1 repeat), cold/warm ms and % of direct in the same run
Before = 9c994ab (daemon identical to master 918b4ee), after = 3b4a077. "via" = KiB of NAR bodies the
consumer daemon fetched from upstream itself (nginx log, no Nix User-Agent). CPU = daemon CPU ms per
realise (systemd CPUUsageNSec), consumer / peer. Load = host 1-min load at start/end of the run.

### graphviz, 1 ms LAN
| arm | before % c/w | after % c/w | via KiB before -> after | consumer CPU c/w before -> after | peer CPU before -> after |
|---|---|---|---|---|---|
| direct | 100/100 (2715/4874 ms) | 100/100 (7901/6625 ms) | 0 -> 0 | 51/1202 -> 141/187 | 24/139 -> 35/29 |
| none | 208/90 | 75/77 | 15605 -> 0 | 718/572 -> 200/111 | 103/111 -> 37/29 |
| half | 118/64 | 605/136 (stall, see below) | 15125 -> 0 | 965/873 -> 747/256 | 190/157 -> 452/182 |
| full | 84/80 | 29/60 | 0 -> 0 | 1244/1549 -> 746/546 | 1557/2172 -> 1087/609 |
| frozen | 183/57 | 36/39 | 15605 -> 0 | 768/571 -> 194/43 | 9/62 -> 5/2 |
Load: before 11.5 -> 17.0; after 40.9 -> 18.7 (after direct cold 7901 ms is load-inflated).

### graphviz, 20 ms LAN
| arm | before % c/w | after % c/w | via KiB before -> after | consumer CPU before -> after | peer NARs c/w before -> after |
|---|---|---|---|---|---|
| direct | 100/100 (3274/4999) | 100/100 (2960/3094) | 0 -> 0 | 190/1543 -> 33/40 | - |
| none | 152/121 | 104/177 | 15605 -> 0 | 697/1178 -> 201/1179 | 0/0 -> 0/0 |
| half | 940/87 (stall) | 305/127 | 15552 -> 1 | 1203/822 -> 981/700 | 1/3 -> 4/12 |
| full | 156/79 | 190/91 | 15605 -> 0 | 1168/997 -> 1654/828 | 0/0 -> 26/26 |
| frozen | 112/63 | 113/86 | 15605 -> 0 | 856/662 -> 154/162 | 0/0 -> 0/0 |
Load: before 16.2 -> 37.9; after 28.5 -> 21.1.

### mpv, 1 ms LAN
| arm | before % c/w | after % c/w | via KiB before -> after | consumer CPU before -> after | peer CPU before -> after | peer NARs before -> after |
|---|---|---|---|---|---|---|
| direct | 100/100 (23694/22831) | 100/100 (28190/29698) | 0 -> 0 | 1573/848 -> 571/295 | 466/260 -> 260/189 | - |
| none | 112/99 | 89/77 | 192910 -> 0 | 8024/8877 -> 846/1057 | 381/177 -> 135/330 | 0 -> 0 |
| half | 113/96 | 76/98 | 187476 -> 1 | 10651/10518 -> 5857/4729 | 2650/1194 -> 6353/9741 | 0/1 -> 82/64 |
| full | 170/118 | 136/101 | 188887 -> 8 | 14210/10641 -> 14164/8662 | 3815/1759 -> 18550/16555 | 11/19 -> 103/123 |
| frozen | 106/101 | 89/77 | 192910 -> 0 | 9965/5883 -> 1006/419 | 4/15 -> 46/38 | 0 -> 0 |
Load: before 27.2 -> 27.2; after 21.1 -> 12.2.

The 8-9 s of consumer CPU per mpv realise with no usable peer (none/frozen before) was the daemon
proxying 188 MiB of upstream NARs (TLS-free here, HTTP copy + accounting): the CPU sink TASK-347 could
not attribute. With the redirect it is 0.4-1.1 s.

### graphviz 1 ms under host CPU load (after only; stress-ng --cpu 28 on the 14-core host for the whole run)
after-stress-ng-cpu28/: direct 3175/2646 ms; none 122/98 %, half 114/101 %, full 71/51 %, frozen 95/118 %;
via 0 in every arm; consumer CPU none 199/83, frozen 160/39 ms. Load 14.5 at start (stress started
20 s before), 1-min 25.6 mid-run, 8.8 right after stress stopped.

## Half-arm stall (pre-existing, not in the redirect path)
after graphviz 1 ms half cold 47.9 s; before graphviz 20 ms half cold 30.8 s.
* The peer's half is still being admitted when the realise starts: each peer `LAN custom metadata
  published` takes verified_ms 12-17 s + announce 5-14 s, serially, under load; the harness's
  `peer_holds` settle rule (6 s without a new publication) ends inside that.
* The consumer nevertheless gets holders=1 and the LAN narinfo in ~7 ms (from_lan=true,
  head_start_ms=20), rewrites to raw and asks for the raw NAR.
* After run: 3 raw NAR requests at 178.76 s complete at 184.4/189.3/207.9 s (NAR-HEADERS headers_ms
  5674/10513/29119, a 4th 38421). kad get_providers is terminal in 5-8 ms; `discovered N provider
  record(s)` comes 5-38 s later, each ~1.5 s after the peer logs `published` for a path and then
  `in-memory NAR served`. The wait outlives the 5 s discovery deadline with no `p2p miss`, so it is in
  phase 2 (get_record, fabric-libp2p/src/directory.rs resolve) or in the peer answering only once its
  admission is done.
* Before run (20 ms): same root, but the stall was in the body (headers 28 ms, body stalled 28.8 s).
* Fallback would not help: the narinfo is already raw, and the upstream has no
  `/nar/<narhash>.nar` (frozen arm, 345 s: NAR-HEADERS status=404), i.e. TASK-310.

## Gates (code of 644d762)
cargo fmt --all --check ok; just lint 18/18; just test exit 0 (cargo 1195 passed / 0 failed, fixture
scripts ok after the fixture fix); e2e libp2p-lan-custom-build 37/37 + libp2p-lan-custom-private-bootstrap
38/38 (port base 28080); just lan-overhead run 1: realise arms all <= direct, FAIL on
unreachable narinfo p50/p99 78/83 vs direct 60/66 ms: the c16 narinfo probe pays one ~20 ms LAN head start
toward a SIGSTOPped holder (72-76 ms vs control 53-60 ms; narinfo path, unchanged by this work;
TASK-347 AC#3 / TASK-341 run 2 showed the same).
