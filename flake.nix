{
  description = "nix-p2p - decentralized Nix binary cache: dev environment and packages";

  inputs = {
    # crane refuses anything older than nixpkgs-26.05 (it warns loudly at
    # eval). Independent of the host channel, which is 25.11.
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    # Test the affected deployed Nix exactly, independently of the main toolchain.
    nixpkgs-compat.url = "github:NixOS/nixpkgs/44bae273f9f82d480273bab26f5c50de3724f52f";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
  };

  outputs = { self, nixpkgs, nixpkgs-compat, rust-overlay, fenix, crane }:
    let
      # Linux-first per PRD scope; the NixOS VM tests (task-10) are
      # x86_64-linux only anyway. Widen deliberately, not speculatively.
      system = "x86_64-linux";

      pkgs = import nixpkgs {
        inherit system;
        overlays = [ (import rust-overlay) ];
      };
      fenixPkgs = fenix.packages.${system};
      kani = import ./nix/kani.nix { inherit pkgs fenixPkgs; };

      # rust-toolchain.toml is the single source of truth. rustc, cargo, clippy
      # and rustfmt therefore all come from ONE derivation - a clippy built
      # against a different rustc yields failures that reproduce nowhere else.
      rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

      craneLib = (crane.mkLib pkgs).overrideToolchain rustToolchain;
      # TASK-284: the client-only vendored `mainline` patch. It is a global
      # `[patch.crates-io]` path replacement, so it must be put back into the workspace
      # dummy sources below (crane would otherwise dummify it and hide its real API from
      # its dependant `mainline-rendezvous`).
      mainlinePatchSource = craneLib.cleanCargoSource ./vendor/mainline;
      # SEC-34 also patches a transitive crate whose API libp2p needs.
      dcutrPatchSource = craneLib.cleanCargoSource ./vendor/libp2p-dcutr;
      kadPatchSource = craneLib.cleanCargoSource ./vendor/libp2p-kad;
      mdnsPatchSource = craneLib.cleanCargoSource ./vendor/libp2p-mdns;

      # Cargo.toml owns the version; duplicating it here would let the store
      # path (daemon-0.0.1) drift from what the binary reports.
      cargoVersion =
        (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;

      # cleanCargoSource keeps only Cargo manifests and *.rs. Task-1 left a
      # note here to widen it once fixtures existed; task-3 did not, because
      # the fixture cache is a GENERATED, gitignored artifact and is invisible
      # to flakes however wide this filter gets. Instead no Rust test may
      # depend on it - scripts/check-fixtures.py enforces that, and its
      # docstring carries the tradeoff.
      #
      # Task-48 widens it by exactly one class: the COMMITTED golden vectors
      # (daemon-core/tests/golden/*.json), which `daemon-core/tests/golden_vectors.rs`
      # `include_str!`s so the frozen addressed-unit encoding is conformance-tested
      # inside the sandbox. TASK-219 also keeps the exact README + MIT license of the
      # reproducibly vendored libp2p-stream patch.
      # TASK-120 widens it by one more committed class: the frozen operator
      # profile-budget artifact (artifacts/profile-budget-v1.json), which
      # `daemon-core/src/profile_budget.rs` `include_str!`s so the daemon
      # fail-closes on it inside the sandbox and its content hash is verified
      # against the reviewed EXPECTED_PROFILE_BUDGET_HASH at build/test time.
      # These are tracked source inputs (unlike the fixture cache).
      src = pkgs.lib.cleanSourceWith {
        src = ./.;
        name = "source";
        filter = path: type:
          (builtins.match ".*/tests/golden/.*\\.json$" path != null)
          # TASK-254: the vendored REAL cache.nixos.org narinfo corpus, which
          # daemon-core/tests/real_corpus_narinfo.rs `include_str!`s so the shipped
          # parse+rewrite path is conformance-tested against real xz/zstd shapes
          # inside the sandbox - not only the mock `Compression: none` fixtures.
          # Tracked source inputs (unlike the generated fixture cache).
          || (builtins.match ".*/tests/real-corpus/.*\\.narinfo$" path != null)
          || (builtins.match ".*/artifacts/profile-budget-v1\\.json$" path != null)
          || (builtins.match ".*/vendor/libp2p-stream/(README\\.md|LICENSE)$" path != null)
          || (builtins.match ".*/vendor/libp2p-(mdns|kad|dcutr)/(README\\.md|LICENSE|\\.cargo_vcs_info\\.json)$" path != null)
          # TASK-284: keep the client-only mainline patch's provenance (README, upstream
          # README/CHANGELOG, MIT license, vcs info) in the sandboxed source tree.
          || (builtins.match ".*/vendor/mainline/(README\\.md|UPSTREAM-README\\.md|CHANGELOG\\.md|LICENSE|\\.cargo_vcs_info\\.json)$" path != null)
          || craneLib.filterCargoSources path type;
      };

      # Crane normally dummifies every workspace path dependency. Because mainline
      # is a global crates.io path patch, that hides its real public API from its
      # dependant `mainline-rendezvous` while building deps. Put the cleaned real
      # (client-only) patch back into workspace dummy sources at the root.
      workspaceDummySrc = craneLib.mkDummySrc {
        inherit src;
        extraDummyScript = ''
          mkdir -p "$out/vendor"
          rm -rf "$out/vendor/libp2p-dcutr"
          rm -rf "$out/vendor/libp2p-kad"
          cp -R --no-preserve=mode,ownership "${dcutrPatchSource}" "$out/vendor/libp2p-dcutr"
          cp -R --no-preserve=mode,ownership "${kadPatchSource}" "$out/vendor/libp2p-kad"
          rm -rf "$out/vendor/libp2p-mdns"
          cp -R --no-preserve=mode,ownership "${mdnsPatchSource}" "$out/vendor/libp2p-mdns"
          rm -rf "$out/vendor/mainline"
          cp -R --no-preserve=mode,ownership "${mainlinePatchSource}" "$out/vendor/mainline"
        '';
      };

      # The mock upstream's payload set (task-3). Read from a file rather than
      # inlined so the Nix expression, the generator and TESTING.md all quote
      # one version string; check-fixtures.py asserts TESTING.md still names
      # this one. The J2 measurement baseline is frozen against it.
      workloadVersion = builtins.replaceStrings [ "\n" ] [ "" ]
        (builtins.readFile ./fixtures/WORKLOAD_VERSION);
      wideWorkloadVersion = builtins.replaceStrings [ "\n" ] [ "" ]
        (builtins.readFile ./fixtures/WIDE_WORKLOAD_VERSION);

      fixtureWorkloads = import ./fixtures/workload.nix {
        inherit pkgs workloadVersion wideWorkloadVersion;
      };
      # Keep every existing e2e/VM consumer on the frozen four-path workload.
      # The wide family is exported only as packages and selected explicitly by
      # the dedicated wide-fixture tooling.
      fixtureWorkload = fixtureWorkloads.canonical;

      # Python for the fixture scripts. cryptography derives the fixture
      # signing key from a seed phrase, which is what keeps key material out of
      # the repository (scripts/fixturelib.py). blake3 re-derives the task-48
      # golden vector from the fixture NAR bytes (scripts/check-golden-vectors.py)
      # - the "a second impl matches byte-for-byte" half of AC#1, which needs the
      # fixture and so cannot live in a sandboxed cargo test. The independence
      # check below keeps plain python3 - it needs no third-party module and
      # should not wait on one.
      #
      # hypothesis drives the Python PROPERTY tests (scripts/prop_tests.py,
      # TASK-112). It is added here and does NOT force pytest: hypothesis's
      # `@given` wraps a plain function this repo calls directly through the same
      # `--check`/`--explore` convention the other gate scripts use, so no test
      # framework enters the closure (AC#5). pyyaml: scripts/check-ci-scenarios.py
      # parses the CI files to prove every e2e scenario has its job.
      pythonEnv = pkgs.python3.withPackages (ps: [ ps.cryptography ps.blake3 ps.jsonschema ps.hypothesis ps.pyyaml ]);

      commonArgs = {
        inherit src;
        # Fail loudly on host-leakage instead of building a package that only
        # works on this machine.
        strictDeps = true;
        # Workspace root has no [package]; crane must be told explicitly.
        pname = "nix-p2p-workspace";
        version = cargoVersion;
        # A stale Cargo.lock is a hard error, never a silent regeneration.
        cargoExtraArgs = "--locked";
        # native-tls (TASK-22): testproxy's TLS upstream uses the openssl-backed
        # native-tls (a crate DISJOINT from the daemon's rustls). openssl-sys
        # links the system openssl found via pkg-config, so both are build-time
        # deps of the workspace. strictDeps keeps the split honest: pkg-config is
        # a build tool (nativeBuildInputs), openssl a link target (buildInputs).
        # The devShell inherits these via `checks`, so `nix develop` builds too.
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.openssl ];
      };

      buildWorkspaceDeps = args: craneLib.buildDepsOnly (args // {
        dummySrc = workspaceDummySrc;
      });

      # Workspace-wide dependency closure. Used ONLY by workspace-level checks
      # (clippy/test), never by the two packages - see memberPackage.
      workspaceArtifacts = buildWorkspaceDeps commonArgs;

      # Per-member argument set. Each package gets its OWN dependency closure,
      # so a broken testproxy dependency no longer fails `nix build .#daemon`
      # once task-2/task-4 pick different HTTP stacks. Two couplings remain and
      # are accepted, not overlooked: one Cargo.lock means one shared vendor
      # derivation (a crate that fails to FETCH still breaks both), and `src`
      # is the whole workspace, so editing testproxy invalidates daemon's
      # build cache. Splitting either would mean two workspaces, which the PRD
      # does not ask for.
      memberArgs = name: commonArgs // {
        pname = name;
        cargoExtraArgs = "--locked --package ${name}";
      };

      memberPackage = name:
        let args = memberArgs name;
        in craneLib.buildPackage (args // {
          cargoArtifacts = buildWorkspaceDeps args;
          meta.mainProgram = name;
        });

      testproxy = memberPackage "testproxy";
      # The shipped daemon (docs/peer-fabric-seam.md): daemon-core + fabric-libp2p,
      # a pure single-stack libp2p node. Built as its OWN crane package (own
      # dependency closure, meta.mainProgram = "daemon-libp2p" so lib.getExe
      # resolves /bin/daemon-libp2p).
      daemonLibp2p = memberPackage "daemon-libp2p";
      # `daemon` is the public-ish attribute name the NixOS module, the VM tests
      # and the e2e image consume; it is the same derivation as daemon-libp2p.
      daemon = daemonLibp2p;

      # TASK-258 SPIKE: the Mainline rendezvous prototype's `rendezvous-spike` bin. Its own
      # crane package (own dependency closure incl. the `mainline` crate), mainProgram set to
      # the bin name (which differs from the crate name) so lib.getExe resolves it. Consumed by
      # nixos/mainline-rendezvous-vm-test.nix — NOT depended on by the shipped daemon packages.
      mainlineRendezvous =
        let args = memberArgs "mainline-rendezvous";
        in craneLib.buildPackage (args // {
          cargoArtifacts = buildWorkspaceDeps args;
          meta.mainProgram = "rendezvous-spike";
        });

      # Static /etc for the e2e image. A real /etc/passwd is what lets the
      # AC#3 scenarios drop from the container root (which runs nix-daemon) to
      # an UNTRUSTED user (uid 1000) via `setpriv --reuid 1000 --regid 1000
      # --clear-groups`: that is the whole point of the daemon-side-enforcement
      # proof - a caller whose trusted-public-keys nix-daemon must ignore.
      # (setpriv, NOT runuser/su: those need a PAM stack this minimal image has
      # none of and abort immediately.) hosts entry keeps loopback name
      # resolution from reaching for DNS. No nix.conf here on purpose: the
      # scenarios template a writable NIX_CONF_DIR at runtime (system config
      # differs per scenario), and an /etc symlink into the read-only store
      # cannot be rewritten.
      # Evaluate the shipped module for the container's real nix-daemon policy.
      # Keeping this tied to the module makes the regression fail if its fix is removed.
      e2eClientPolicy = enable: extra: let
        evaluated = nixpkgs.lib.nixosSystem {
          inherit system;
          modules = [ ./nixos/nix-p2p.nix {
            services.nix-p2p = {
              inherit enable;
              package = daemonLibp2p;
              upstream = "http://127.0.0.1:8080";
            };
          } extra ];
        };
        settings = evaluated.config.nix.settings;
      in {
        fallback = settings.fallback or false;
        requireSigs = settings.require-sigs;
      };
      e2eClientPolicies = pkgs.writeText "nix-p2p-client-policies.json" (builtins.toJSON {
        enabled = e2eClientPolicy true { };
        disabled = e2eClientPolicy false { };
        optOut = e2eClientPolicy true { nix.settings.fallback = false; };
      });
      e2eCompatNix =
        let candidate = (import nixpkgs-compat { inherit system; }).nixVersions.nix_2_31;
        in assert candidate.version == "2.31.2"; candidate;
      e2eEtc = pkgs.runCommand "nix-p2p-e2e-etc" { } ''
        mkdir -p $out/etc
        cp ${e2eClientPolicies} $out/etc/nix-p2p-client-policies.json
        # The 2.31 client reproduces the affected deployed Nix behavior. The
        # main image's newer Nix already tries other caches on metadata errors.
        ln -s ${e2eCompatNix} $out/etc/nix-p2p-compat-nix
        cat > $out/etc/passwd <<'EOF'
        root:x:0:0:root:/root:/bin/bash
        client:x:1000:1000:untrusted test client:/home/client:/bin/bash
        nobody:x:65534:65534:nobody:/nonexistent:/bin/false
        EOF
        cat > $out/etc/group <<'EOF'
        root:x:0:
        client:x:1000:
        nogroup:x:65534:
        EOF
        cat > $out/etc/nsswitch.conf <<'EOF'
        passwd: files
        group: files
        hosts: files
        EOF
        cat > $out/etc/hosts <<'EOF'
        127.0.0.1 localhost
        ::1 localhost
        EOF
      '';

      # ONE image, four roles (origin / testproxy / daemon / client), selected
      # by the command the harness runs. A single image keeps the slow-tier
      # build to one dockerTools invocation and guarantees every role sees the
      # exact same nix, coreutils and binaries. buildImageWithNixDb (NOT plain
      # buildImage) is mandatory: a plain image ships an empty
      # /nix/var/nix/db, so every store path is "invalid" and the client's nix
      # would try to substitute its own coreutils from the world. The nix db
      # here registers the IMAGE's own closure only - the fixture store paths
      # are deliberately absent, so the client genuinely substitutes them
      # through the chain under test.
      e2eImage = pkgs.dockerTools.buildImageWithNixDb {
        name = "nix-p2p-e2e";
        # No fixed tag: nixpkgs derives it from the content, so concurrent e2e runs
        # loading different builds into one podman never share a mutable name.
        copyToRoot = pkgs.buildEnv {
          name = "nix-p2p-e2e-root";
          paths = with pkgs; [
            nix
            bashInteractive
            coreutils
            python3Minimal # origin: `python3 -m http.server`; stdlib only
            utillinux # setpriv: drop to the untrusted client uid, no PAM
            daemon
            testproxy
            e2eEtc
          ];
          pathsToLink = [ "/bin" "/etc" "/share" ];
        };
        # dockerTools images ship only the store; create the mutable dirs the
        # roles write to. tmp is 1777 so the UNTRUSTED client user (uid 1000)
        # can put its HOME/XDG_CACHE there - chowning home/client here would run
        # in the single-uid build sandbox and fail, so the client's writable
        # home is a runtime concern (a /tmp path), not an image one.
        extraCommands = ''
          mkdir -p tmp var/tmp root run
          chmod 1777 tmp var/tmp
        '';
        config = {
          Cmd = [ "/bin/bash" ];
          Env = [
            "PATH=/bin"
            # sandbox=false: nested user namespaces in rootless podman cannot be
            # relied on, and wave 1 only SUBSTITUTES (never builds) inside the
            # container, so the build sandbox is unnecessary. experimental
            # features enable `nix copy`/`nix path-info`. This is the DEFAULT
            # config; the daemon-enforcement scenarios override it via a
            # writable NIX_CONF_DIR.
            "NIX_CONFIG=experimental-features = nix-command flakes\nsandbox = false\nbuild-users-group ="
          ];
        };
      };

    in
    {
      # The NixOS module (task-10). System-independent, so it lives outside the
      # per-system sets. Consumers wire `services.nix-p2p.package` to
      # `packages.<system>.daemon`; the VM test does exactly that.
      nixosModules.nix-p2p = import ./nixos/nix-p2p.nix;
      nixosModules.default = self.nixosModules.nix-p2p;

      packages.${system} = {
        # Consumed by the container images (task-5) and the NixOS module
        # (task-10). These attribute names are a public-ish interface: renaming
        # them breaks those consumers.
        inherit daemon testproxy;
        # The same derivation under its crate name (TASK-207 consumers).
        daemon-libp2p = daemonLibp2p;
        # The e2e container image (task-5). Slow-tier: built by `just e2e-scenario`, kept
        # out of `checks` so `nix flake check` and the devshell closure stay
        # lean (like the 110 MiB fixture payload).
        e2e-image = e2eImage;
        # The NixOS VM test (task-10): real nix-daemon + systemd, the S2 truth
        # layer. A PACKAGE, not a check, on purpose (task-1 codex finding 4):
        # `nix flake check` builds every `checks` attr and the devshell pulls
        # their inputs, so a VM test under `checks` would make every fast gate
        # boot QEMU. `just e2e-vm` builds THIS attr directly and nothing else
        # does. Runs only on x86_64-linux with /dev/kvm.
        vm-test = import ./nixos/vm-test.nix {
          inherit pkgs daemon;
          fixtures = fixtureWorkload;
        };

        security-fairness-vm = import ./nixos/security-fairness.nix {
          inherit pkgs craneLib commonArgs workspaceArtifacts;
        };

        upstream-routing-vm-test = import ./nixos/upstream-routing-vm-test.nix {
          inherit pkgs daemonLibp2p;
        };

        # TASK-352: does Nix follow a 302 for a substituter's NAR, and fall back when the
        # redirected fetch fails? nginx only, no daemon. `nix build .#nar-redirect-vm-test`.
        nar-redirect-vm-test = import ./nixos/nar-redirect-vm-test.nix { inherit pkgs; };

        # The NAT-traversal NixOS VM test (TASK-207): two VMs each behind its own
        # NAT + a public circuit-v2 relay, driving the SHIPPED `services.nix-p2p`
        # module + daemon-libp2p. GATED proofs: the real-NAT boundary, relay
        # reservation, kad record discovery, byte-identical NAR carriage through the
        # relay, and the warm relay-UP succeeds / relay-DOWN circuit-unreachable
        # load-bearing bite. Only after that bite, the same consumer proves production
        # upstream fallback for an already-raw Compression:none fixed-point URL against
        # a runtime-activated NAR at the unchanged HTTP URL. Compressed-to-raw fallback
        # remains a separate product gap. A PACKAGE, not a check, like vm-test (needs
        # /dev/kvm; `just e2e-nat-vm` builds it).
        nat-vm-test = import ./nixos/nat-vm-test.nix {
          inherit pkgs daemonLibp2p;
        };

        # TASK-282 AC#3: the value-thesis PEER arm — a lean three-node LAN KVM test that
        # measures peer discovery latency + a byte-identical warm NAR transfer over a real
        # VM link (not a container netns), emitting a float-free peer-measure.json that
        # scripts/value_thesis.py finalize ingests. A PACKAGE, not a check (needs /dev/kvm;
        # `just value-thesis-vm` builds it). The CDN arm is measured REAL from the host.
        value-thesis-vm-test = import ./nixos/value-thesis-vm-test.nix {
          inherit pkgs daemonLibp2p;
        };

        # TASK-340: nix-p2p vs direct on the real mpv closure, cold and warm, through a
        # real nix-daemon; upstream shaped to the host's measured cache.nixos.org link.
        # PACKAGES, not checks (need /dev/kvm); `just vm-tournament [wg]` builds them.
        vm-tournament = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
        };
        # The same with a WireGuard-like 20 ms LAN round trip.
        vm-tournament-wg = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          lanRttMs = 20;
        };
        # TASK-335 closure-size axis: small (graphviz) and large (texliveSmall, 496 paths).
        vm-tournament-small = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
        };
        vm-tournament-large = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-texliveSmall.json;
          minFetched = 300;
        };
        # The small closure over WireGuard-like LAN round trips (TASK-335 AC#4).
        vm-tournament-small-wg = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
          lanRttMs = 20;
        };
        vm-tournament-small-wg100 = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
          lanRttMs = 100;
        };
        # mpv, direct + full only, one run, plus the link probe (TASK-335 throughput question).
        vm-tournament-probe = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          runs = 1;
          arms = [ "direct" "full" ];
          probeLinks = true;
        };
        # Quick iterations (TASK-341): one repeat, direct + half + full only.
        vm-tournament-quick-small-wg = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
          lanRttMs = 20;
          runs = 1;
          arms = [ "direct" "half" "full" ];
        };
        # The lan-share daemon's own floor (TASK-347): direct + none only.
        vm-tournament-quick-small-none = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
          runs = 1;
          arms = [ "direct" "none" ];
        };
        # No usable peer (holds nothing, or frozen) vs direct, more repeats: the arms where
        # nix-p2p can only cost, never win.
        vm-tournament-small-nowin = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
          runs = 5;
          arms = [ "direct" "none" "frozen" ];
        };
        # Cold realises paired with a direct one right before (drift-robust ratio).
        vm-tournament-small-paired = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
          runs = 7;
          arms = [ "direct" "none" "frozen" ];
          pairedCold = true;
        };
        vm-tournament-mpv-paired = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          runs = 5;
          arms = [ "direct" "none" ];
          pairedCold = true;
        };
        vm-tournament-small-wg-nowin = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
          lanRttMs = 20;
          arms = [ "direct" "none" "frozen" ];
        };
        vm-tournament-small-none = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
          arms = [ "direct" "none" ];
        };
        vm-tournament-mpv-none = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          arms = [ "direct" "none" ];
        };
        # mpv peer-serve capacity (TASK-348): medians of 3, direct + half + full.
        vm-tournament-mpv-serve = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          arms = [ "direct" "half" "full" ];
        };
        vm-tournament-quick-mpv = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          runs = 1;
          arms = [ "direct" "full" ];
        };
        # Every arm, one repeat (TASK-352 iterations).
        vm-tournament-quick-small-all = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
          runs = 1;
        };
        vm-tournament-quick-small-wg-all = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
          lanRttMs = 20;
          runs = 1;
        };
        # The same under host CPU load the runner starts (2x the 14 host cores).
        vm-tournament-quick-small-all-cpu28 = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
          runs = 1;
          loadNote = "host: stress-ng --cpu 28 for the whole run";
        };
        vm-tournament-quick-mpv-all = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          runs = 1;
        };
        # The same three closures with the Bloom holdings encoding (exact is the default).
        vm-tournament-bloom = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          holdingsEncoding = "bloom";
        };
        vm-tournament-small-bloom = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-graphviz.json;
          minFetched = 15;
          holdingsEncoding = "bloom";
        };
        vm-tournament-large-bloom = import ./nixos/vm-tournament-test.nix {
          inherit pkgs daemonLibp2p;
          closureFile = ./nixos/vm-tournament/closure-texliveSmall.json;
          minFetched = 300;
          holdingsEncoding = "bloom";
        };

        # TASK-258 SPIKE: the Mainline peer-address rendezvous KVM VM e2e — two NAT'd VMs that
        # cannot connect directly + a LOCAL Mainline DHT node on the public segment; node A
        # announces, node B boots ~10s later and discovers A via BEP5 despite the NAT. A
        # PACKAGE, not a check (needs /dev/kvm); `nix build .#mainline-rendezvous-vm-test`.
        mainline-rendezvous-vm-test = import ./nixos/mainline-rendezvous-vm-test.nix {
          inherit pkgs;
          rendezvousSpike = mainlineRendezvous;
        };

        mainline-rendezvous = mainlineRendezvous;

        inherit kani;

        default = self.packages.${system}.daemon;
      }
      # Both fixture families as packages.fixture-<name>, so `nix flake check`
      # type-checks them for free: it evaluates every package but builds only
      # `checks` (verified). They are deliberately NOT added to checks - the
      # 110 MiB canonical payload and 256 MiB wide closure must stay out of both
      # `nix flake check` and the devshell closure and are built only by their
      # explicit fixture recipes.
      // pkgs.lib.mapAttrs' (n: v: pkgs.lib.nameValuePair "fixture-${n}" v)
        (fixtureWorkload // fixtureWorkloads.wide);

      # `nix flake check` must be able to fail, otherwise it is a rubber stamp.
      # These mirror the Justfile gates so CI has a single entry point; the
      # Justfile stays the fast local loop.
      checks.${system} = {
        inherit (self.packages.${system}) daemon testproxy;

        clippy = craneLib.cargoClippy (commonArgs // {
          cargoArtifacts = workspaceArtifacts;
          cargoClippyExtraArgs = "--workspace --all-targets -- -D warnings";
        });

        fmt = craneLib.cargoFmt { inherit src; pname = "nix-p2p-workspace"; version = cargoVersion; };

        test = craneLib.cargoTest (commonArgs // {
          cargoArtifacts = workspaceArtifacts;
          # buildDepsOnly leaves dependency-shaped dummy binaries in the
          # restored target tree. Point the cross-package fault-loop test at
          # the real packaged fixture instead of letting it mistake that dummy
          # for a runnable testproxy.
          TESTPROXY_BIN = "${self.packages.${system}.testproxy}/bin/testproxy";
        });

        # The independence guard is safety-critical and cargo will never lint
        # it, so it gets the same treatment the Rust gets.
        scripts = pkgs.runCommand "check-scripts" { nativeBuildInputs = [ pkgs.ruff ]; } ''
          ruff check --no-cache ${./scripts}
          ruff format --no-cache --check ${./scripts}
          touch $out
        '';

        # Runs here as well as in the CI lint gate, because it is a check on SOURCE
        # and needs no generated fixture - so there is no reason for it to be
        # reachable only from a developer's local loop. Plain python3: the
        # guard deliberately has no third-party dependency so it can live in
        # both places. `src` is the cleaned cargo source, which is exactly the
        # set of *.rs files a nix build would compile.
        source-guard = pkgs.runCommand "check-source-guard"
          { nativeBuildInputs = [ pkgs.python3 ]; } ''
          python3 ${./scripts/check-source-guard.py} ${src}
          touch $out
        '';

        # Enforces the round-8 single-runtime-source-of-truth boundary: the
        # authoritative fixture lock is resolved through current -> gen/lock.json,
        # and no runtime/gate code (nor publish()) opens the git-tracked baseline.
        # Stdlib-only AST check, so it runs in both `just script check-lock-sources` and here; passed
        # the scripts/ tree explicitly because a store copy has no siblings.
        lock-sources = pkgs.runCommand "check-lock-sources"
          { nativeBuildInputs = [ pkgs.python3 ]; } ''
          python3 ${./scripts/check-lock-sources.py} ${./scripts}
          touch $out
        '';

        # Same script `just script check-independence` runs - one implementation, two entry
        # points. Living only in the Justfile would let a shared crate fail the
        # local gate and sail through CI.
        independence = craneLib.mkCargoDerivation (commonArgs // {
          # null, not workspaceArtifacts: this reads manifests only, and
          # waiting on the whole dependency closure would mean losing the
          # independence signal exactly when a dependency build is broken.
          cargoArtifacts = null;
          pnameSuffix = "-independence";
          nativeBuildInputs = (commonArgs.nativeBuildInputs or [ ]) ++ [ pkgs.python3 ];
          doInstallCargoArtifacts = false;
          buildPhaseCargoCommand = "python3 ${./scripts/check-independence.py}";
          installPhaseCommand = "touch $out";
        });
      };

      devShells.${system} = {
        default = craneLib.devShell {
          # Pulls the checks' build inputs into the shell, so `nix develop` and
          # `nix flake check` cannot drift apart on toolchain or native deps.
          checks = self.checks.${system};
          # cargo-deny is the supply-chain advisory/license/ban/source gate driven
          # by `just audit` (deny.toml at the repo root). It is a standalone binary
          # from nixpkgs, not part of the pinned rust toolchain: it reads Cargo.lock
          # directly and does not invoke rustc, so it is independent of the
          # `_toolchain` pin. At runtime it fetches the RustSec advisory-db from
          # GitHub (fine for local `just audit` and Determinate-Nix CI).
          # TASK-253 profiling/benchmark toolchain (instrumentation on the PRIMARY libp2p
          # path). hyperfine: whole-process wall-clock A/B (`just bench`). cargo-flamegraph:
          # CPU flamegraph via perf (`just profile-cpu`); linuxPackages.perf supplies the
          # `perf` it drives. valgrind: the privilege-independent CPU-attribution fallback
          # (callgrind) when perf_event_paranoid forbids sampling. criterion + dhat are cargo
          # deps, not here. All are cached binaries (no source build), so they add fetch —
          # not compile — cost to the dev shell.
          packages = [
            pkgs.just
            pythonEnv
            pkgs.ruff
            pkgs.cargo-deny
            pkgs.cargo-mutants
            pkgs.hyperfine
            pkgs.iproute2
            pkgs.util-linux
            pkgs.cargo-flamegraph
            pkgs.perf
            pkgs.valgrind
            # cargo-sweep: `just reclaim` prunes STALE cargo artifacts (old dep versions from
            # dependency churn) while KEEPING the current dep cache - so a reclaim no longer forces
            # a cold rebuild of every dependency from source (the prior `rm -rf target` did).
            pkgs.cargo-sweep
          ];
          # Exact toolchain derivation, so the Justfile's `_toolchain` guard can
          # prove the tools come from THIS one rather than from any /nix/store
          # path that happens to be on PATH.
          NIX_P2P_TOOLCHAIN = "${rustToolchain}";
          # The fixture generator must compress with a PINNED nix: `nix copy`
          # does the xz/zstd itself, so using whatever `nix` is on PATH would
          # make the fixture bytes a function of the developer's host and break
          # the byte-stability the frozen workload depends on.
          NIX_P2P_NIX = "${pkgs.nix}";
          # Named explicitly rather than trusting PATH: the checks pulled in
          # above contribute their own plain python3, and which of the two wins
          # `command -v` is an ordering accident that would surface as a missing
          # `cryptography` module.
          NIX_P2P_PYTHON = "${pythonEnv}";
          # The gate scripts import a shared module; without this they would
          # leave a scripts/__pycache__ behind on every run.
          PYTHONDONTWRITEBYTECODE = "1";
          # TASK-54 root-cause fix: one SHARED cargo target dir for the main repo AND
          # every /tmp review/implementer worktree. Without this, each agent copy of
          # the tree builds into its OWN target dir - six concurrent reviewers = six
          # full builds of the same tree, which took the box to 0 MB (a single review
          # worktree measured 44 GB). Pointing them all here collapses N target dirs
          # to ONE (~44 GB -> ~3 GB) and SERIALISES concurrent builds on cargo's target
          # lock - which is CORRECT here: TASK-109 established that concurrent builds
          # are what make the gate non-deterministic. Under $HOME/.cache so it is
          # OUTSIDE any /tmp worktree and shared by every copy. This affects only
          # `nix develop` (interactive/agent builds); `nix build` / `nix flake check`
          # use crane's own sandboxed target, so frozen artifacts are unaffected.
          #
          # TASK-238 portability fix: this MUST be set in the shellHook, not as an env
          # ATTR. A Nix string literal in the env attrs is baked at eval time and does
          # NOT expand $HOME, so a literal froze the author's home path into the shell
          # and every cargo invocation on any other machine/user (e.g. the CI runner,
          # home /home/runner) failed with `failed to create directory
          # '/home/mpedersen/.cache', Permission denied`. Setting it in the shellHook
          # (bash, where $HOME expands) makes it portable while keeping the persistent,
          # out-of-tree, shared target intent. The `:-` keeps a caller-provided
          # CARGO_TARGET_DIR authoritative. This is an `export`, not an `echo`, so it
          # respects the owner's no-spammy-shellHook rule. `just reclaim` reads the
          # same var and clears it.
          shellHook = ''
            export CARGO_TARGET_DIR="''${CARGO_TARGET_DIR:-$HOME/.cache/nix-p2p-target}"
          '';
        };

        # TASK-296 AC#1 (TASK-113 AC#9): the COVERAGE-GUIDED fuzz tier's shell. A
        # NIGHTLY toolchain is required by cargo-fuzz (libFuzzer + `-Zsanitizer=address`)
        # and is confined HERE: the default shell, `nix build` and `nix flake check` keep
        # the stable rust-toolchain.toml pin. The nightly is the latest one in the LOCKED
        # rust-overlay input, so it moves only with a deliberate `nix flake update
        # rust-overlay`. Its own target dir keeps sanitizer builds from evicting (or
        # being confused with) the stable dev artifacts. Used only by `just fuzz`.
        fuzz =
          let
            fuzzToolchain = pkgs.rust-bin.selectLatestNightlyWith (
              toolchain: toolchain.minimal.override { extensions = [ "rust-src" ]; }
            );
          in
          pkgs.mkShell {
            packages = [
              fuzzToolchain
              pkgs.cargo-fuzz
              pkgs.just
              pkgs.pkg-config
              pkgs.openssl
            ];
            NIX_P2P_FUZZ_TOOLCHAIN = "${fuzzToolchain}";
            shellHook = ''
              export CARGO_TARGET_DIR="''${NIX_P2P_FUZZ_TARGET_DIR:-$HOME/.cache/nix-p2p-fuzz-target}"
            '';
          };
        codeql = pkgs.mkShell {
          packages = [
            (pkgs.rust-bin.nightly."2026-08-07".minimal.override { extensions = [ "rust-src" ]; })
            pkgs.rustup pkgs.python3 pkgs.patchelf pkgs.zstd
          ];
          CODEQL_LOADER = pkgs.stdenv.cc.bintools.dynamicLinker;
          CODEQL_ARCHIVE = pkgs.fetchurl {
            url = "https://github.com/github/codeql-action/releases/download/codeql-bundle-v2.27.7/codeql-bundle-rust-linux64.tar.zst";
            hash = "sha256-3SbCs6w1WCtgAbZ6VRZfwzX5Z4ygFjS/BQaI0/TtXtk=";
          };
          PARALEGAL_ARCHIVE = self.devShells.${system}.flows.PARALEGAL_ARCHIVE;
        };
        flows = pkgs.mkShell {
          packages = [
            (pkgs.rust-bin.nightly."2026-04-20".default.override { extensions = [ "rustc-dev" "rust-src" ]; })
            pkgs.python3 pkgs.git pkgs.pkg-config pkgs.openssl
          ];
          PARALEGAL_ARCHIVE = pkgs.fetchurl {
            name = "para.tar.gz";
            url = "https://codeload.github.com/brownsys/paralegal/tar.gz/4f8e7587eef0a22e20fc669bc5a182d10c7e38fc";
            hash = "sha256-QuJEPpmFjJvp95XDIAT/EEt27Mz4WOGFIrQqzrEY9Mw=";
          };
        };
        alloy = pkgs.mkShell { packages = [ pkgs.alloy6 pkgs.python3 ]; };

        # Kani formal-verification shell: exposes the pinned Kani 0.68.0 model
        # checker (with its own private nightly + CBMC) without putting any
        # nightly on PATH in the default dev shell. Uses its own target dir so
        # Kani artifacts never collide with stable cargo builds.
        kani = pkgs.mkShell {
          packages = [
            kani
            pkgs.python3
            rustToolchain
            pkgs.just
            pkgs.pkg-config
            pkgs.openssl
          ];
          NIX_P2P_KANI = "${kani}";
          shellHook = ''
            export CARGO_TARGET_DIR="''${NIX_P2P_KANI_TARGET_DIR:-$HOME/.cache/nix-p2p-kani-target}"
          '';
        };
      };
    };
}
