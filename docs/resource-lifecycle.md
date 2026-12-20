# Resource lifecycle checks

Run `nix develop -c just resource-lifecycle mr` for 32 cases per property
with seed 539. The stream model fills a 25-slot peer share and a 32-slot
global pool, then mixes cancellation, EOF, retry and gate replacement.
Paused Tokio time drives the real five-second header timeout. Decoder tests
use real blocking workers and verify all permits return. Relay tests exercise
SEC-91 and generated disconnects during each retry.

Run `nix develop -c just resource-lifecycle mutation` on a clean committed
tree to check sensitivity. Only a temporary archive of HEAD loses the serve
counter release. The script requires the reservation assertion to fail before
running the unmodified suite. A build error or timeout cannot pass the check.

For scheduled runs use `nix develop -c just resource-lifecycle stress`.
Compilation stays outside the workload scope. The tests require cgroup v2
and a user systemd manager delegating memory and pids. Limits are 512 MiB
and 128 kernel tasks. On kernels lacking pids.peak the runner samples
pids.current every 20 ms, so the recorded maximum is a lower bound.
Each test process has a 240-second deadline. Each property runs 2048 cases
seeded by CI_PIPELINE_ID. Supply RESOURCE_SEED to replay a specific seed.

The artifacts/resource-lifecycle directory holds only test names, numeric
seeds, budgets, status, elapsed seconds, minimized numeric cases on failure
and stress peaks. A timeout may leave only the seed. Full process output
stays out of the artifacts.

The GitLab schedule uses the default branch and the schedule variable
`SECURITY_SUITE=resources`. It selects only the stress job. The regular
merge request job selects the bounded `mr` profile.
