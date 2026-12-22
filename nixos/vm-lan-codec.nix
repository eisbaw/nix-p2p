# Only disposable VM builds get policy changes. Start every variant from
# the identical v0.2.0 package, including its original dependency closure.
{ release, variant, run }:
let
  system = "x86_64-linux";
  pkgs = import release.inputs.nixpkgs { inherit system; overlays = [ (import release.inputs.rust-overlay) ]; };
  daemon = release.packages.${system}.daemon-libp2p;
  # Both isolated VM endpoints use a distinct protocol. Two 128 KiB leaves
  # (one queued, one in flight) retain the 256 KiB fetch handoff limit.
  largerLeaves = ''
    substituteInPlace fabric-libp2p/src/swarm.rs \
      --replace-fail '/{scope}/nar/4"' '/{scope}/nar/bench128"'
    substituteInPlace fabric-libp2p/src/nar.rs \
      --replace-fail 'const FETCH_OUT_CHANNEL_DEPTH: usize = 3;' 'const FETCH_OUT_CHANNEL_DEPTH: usize = 1;'
    substituteInPlace fabric-libp2p/src/nar_v4.rs \
      --replace-fail 'BlockSize::from_chunk_log(6)' 'BlockSize::from_chunk_log(7)' \
      --replace-fail 'raw_size.div_ceil(64 * 1024)' 'raw_size.div_ceil(128 * 1024)' \
      --replace-fail '(64 * 1024) + ((64 * 1024) / 128)' '(128 * 1024) + ((128 * 1024) / 128)' \
      --replace-fail 'geometry_log.clamp(ZSTD_MIN_WINDOW_LOG, 16)' 'geometry_log.clamp(ZSTD_MIN_WINDOW_LOG, 17)'
  '';
  patches = {
    lz4-128k = largerLeaves;
    zstd-1-128k = largerLeaves + patches.zstd-1;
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
