# Directory capability pilot

Run `nix develop -c just security-capability` on Linux. The standalone
test crate shares the daemon's bounded file reader. Only the candidate
opener uses cap-std. Neither cap-std nor Loom enters the product graph.

The test compares 5,000 warm reads through a systemd-style root symlink.
It prints wall-clock nanoseconds per operation for orientation. Runner load,
filesystem caches and test order affect these numbers. No latency threshold
is enforced. The candidate must preserve the regular-file, nonblocking,
no-follow and size checks. Plain `Dir::open` follows a symlink inside the
root, so the pilot explicitly disables final symlink traversal.

The negative cases try parent traversal, absolute paths and nested links.
Linux inotify watches an outside sentinel before reads, writes and removals,
including reads during concurrent path exchange. A deliberate read afterwards
checks the watch. A pinned directory keeps referring to the original root if
the operator replaces the configured path. The current reader resolves the
configured root each time. This difference matters when rotating state.

Keep the pilot isolated pending an explicit root lifetime decision.
The existing entry path takes a validated single hash and the configured
root remains trusted. SEC-77 already pins the staging descriptor through
cleanup. SEC-53 protects separate testproxy staging and SEC-37 covers
benchmark cleanup in Python. Moving one cache reader to cap-std would not
protect those independent paths. The pilot makes no hard-link or mount
isolation claim.
