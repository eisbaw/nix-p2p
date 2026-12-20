# Synthetic peers inside a single Linux guest. No forwarded host ports.
{ pkgs, craneLib, commonArgs, workspaceArtifacts }:
let
  probes = craneLib.mkCargoDerivation (commonArgs // {
    pnameSuffix = "-security-fairness";
    cargoArtifacts = workspaceArtifacts;
    doInstallCargoArtifacts = false;
    nativeBuildInputs = commonArgs.nativeBuildInputs ++ [ pkgs.jq ];
    buildPhaseCargoCommand = ''
      build_probe() {
        cargo test --release --locked -p fabric-libp2p --lib --no-run \
          --message-format=json-render-diagnostics >messages.json
        binary=$(jq -r 'select(.target.name=="fabric_libp2p" and .executable!=null) | .executable' messages.json)
        install -Dm755 "$binary" "$out/bin/$1"
      }
      build_probe production
      # Mutation lives only in this derivation's disposable source tree.
      substituteInPlace fabric-libp2p/src/nar.rs \
        --replace-fail 'let per_peer = max.div_ceil(2).max(25);' 'let per_peer = max;'
      build_probe weak
    '';
    installPhaseCommand = "test -x $out/bin/weak";
  });
in pkgs.testers.runNixOSTest {
  name = "nix-p2p-fairness${builtins.getEnv "FAIRNESS_RUN"}";
  nodes.lab = {
    virtualisation = { memorySize = 1536; cores = 2; vlans = []; };
    environment.systemPackages = [ probes pkgs.iproute2 ];
  };
  testScript = ''
    lab.start()
    lab.wait_for_unit("multi-user.target")
    args = "--ignored --exact swarm::fairness_vm::healthy_nar_during_abuse --nocapture"
    with subtest("A provider without the peer cap must exclude the healthy request"):
        rc, output = lab.execute("FAIRNESS_CONTROL=weak timeout 60 weak " + args + " 2>&1")
        print(output)
        assert rc == 101 and "healthy NAR excluded" in output and "occupied=32" in output, output
    with subtest("Healthy transfers during saturation, disconnect and redial"):
        output = lab.succeed("timeout 60 production " + args)
        print(output)
        assert "1 passed" in output and "round=2" in output, output
    with subtest("Holdings and metadata also reserve peer capacity"):
        for probe in ("security_sec62_one_identity", "security_sec63_one_peer"):
            result = lab.succeed("timeout 60 production " + probe)
            print(result)
            assert "1 passed" in result, result
    lab.succeed("test -z \"$(ss -H -ltnp | grep -E 'production|weak')\"")
    lab.shutdown()
  '';
}
