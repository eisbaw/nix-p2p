# Only disposable VM builds get policy changes. Start every variant from
# the identical v0.2.0 package, including its original dependency closure.
{ release, variant, run }:
let
  system = "x86_64-linux";
  pkgs = import release.inputs.nixpkgs { inherit system; overlays = [ (import release.inputs.rust-overlay) ]; };
  daemon = release.packages.${system}.daemon-libp2p;
  patches = {
    raw = ''
      substituteInPlace peer-fabric/src/codec.rs \
        --replace-fail 'lz4_enabled: true,' 'lz4_enabled: false,' \
        --replace-fail 'zstd_enabled: true,' 'zstd_enabled: false,'
    '';
    lz4-1 = ''
      substituteInPlace fabric-libp2p/src/nar_v4.rs \
        --replace-fail 'CompressionMode::FAST(4)' 'CompressionMode::FAST(1)'
    '';
    lz4-32 = ''
      substituteInPlace fabric-libp2p/src/nar_v4.rs \
        --replace-fail 'CompressionMode::FAST(4)' 'CompressionMode::FAST(32)'
    '';
    zstd-1 = ''
      substituteInPlace fabric-libp2p/src/transport.rs \
        --replace-fail 'peer_fabric::ACCEPT_RAW_AND_LZ4' 'peer_fabric::ACCEPT_RAW_AND_ZSTD'
      substituteInPlace peer-fabric/src/codec.rs \
        --replace-fail 'level: DEFAULT_ZSTD_LEVEL,' 'level: 1,'
    '';
  };
in import ./vm-tournament-test.nix {
  inherit pkgs;
  daemonLibp2p = if variant == "release" then daemon else daemon.overrideAttrs (old: {
    postPatch = (old.postPatch or "") + "\n" + patches.${variant};
  });
  parity = "keyless";
  loadNote = "${run}-${variant}";
  probeLinks = true;
  recordPeerBytes = true;
  arms = [ "direct" "full" "restarted" ];
  runs = 3;
}
