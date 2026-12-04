# TASK-335 evidence

LAN holdings exchange, RTT-derived timeouts, precomputed peer side. Design:
`docs/lan-holdings.md`. Every directory holds `results.json`/`results.txt` from
`just vm-tournament`, `host-loadavg.txt` (1/5/15 min load before and after on the
shared 14-core host), `out-path.txt` (the Nix output with the daemon journals) and
`rev.txt` (the commit measured).

| dir | what |
|---|---|
| `baseline/` | before: daemon code of de77bd8. small + mpv at 79da1a8, large at tag `t335-baseline-harness` (0d010fc = de77bd8 daemon + the later harness). Their `daemon_usage` CPU columns are invalid (the first harness read `systemctl show --value` in the wrong order; fixed in 6a7d3fd). |
| `after/` | after, exact encoding, efcab5a (daemon code identical to b06e45b). |
| `after-bloom/` | after, Bloom encoding (`--lan-holdings-encoding bloom`). |
| `after-wg/` | after, small closure over a 20 ms and a 100 ms LAN round trip (AC#4). |
| `intermediate-ee114ff/`, `intermediate-6a7d3fd/`, `smoke/` | runs that exposed bugs fixed later (frozen-peer trust, silent admission losses, re-substituted paths); kept because the findings are in the TASK-335 notes. |
| `gates/` | e2e lan-custom scenarios, `just lan-overhead`. |
| `holdings-bench.txt`, `profile/` | `cargo run --release -p fabric-libp2p --example holdings_bench`, and a perf flamegraph of it. |
| `tournament-before-after.md`, `tournament-journal.md` | tables from `scripts/vm_tournament_summary.py` (plain and `--journal`). |

Closures (locked from cache.nixos.org, `nixos/vm-tournament/closure*.json`): small =
graphviz (64 paths, 28 fetched, 15 MiB), medium = mpv (288 paths, 182 fetched,
188 MiB), large = texliveSmall (496 paths, 413 fetched, 124 MiB; 19 narinfos have
FileHash/FileSize patched to the file cache.nixos.org now serves, see
`file_hash_patched`). Upstream shaped to 46 ms / 9.26 MB/s (cdn-link.json), LAN 1 ms
unless noted. Medians of 3 runs.

Not modelled: CDN edge behaviour, HTTP/2, TLS; the VM LAN is a userspace VDE switch
(~37 MB/s per transfer measured), much slower than a gigabit LAN.
