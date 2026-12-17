# kani.nix -- the Kani Rust model checker, pinned.
#
# Kani is a rustc driver (kani-compiler) linked against one nightly's
# librustc_driver, plus CBMC and a SAT solver. Both inputs are fixed-output:
#
#  - the release bundle (kani-driver, kani-compiler, cbmc, goto-cc,
#    goto-instrument, kissat, and the prebuilt kani/std rlibs), by hash;
#  - the nightly named in its `rust-toolchain-version` file, via fenix, by hash.
#
# The nightly stays private to Kani: it is never put on PATH in the default dev
# shell, so plain cargo/rustc stay on the stable toolchain from rust-toolchain.toml.
{ pkgs, fenixPkgs }:
let
  version = "0.68.0";
  bundleHash = "sha256-MuK0hNc+3gu/ZKLPCHnEJZQiSX2K7E7mfUSN6a54Q9M=";
  nightlyDate = "2026-08-21";
  nightlyHash = "sha256-PDDMZVp1SdCzABXNAy+Unocj2lrQOfZy0EUgu66k520=";

  nightly = (fenixPkgs.toolchainOf {
    channel = "nightly";
    date = nightlyDate;
    sha256 = nightlyHash;
  }).withComponents [ "cargo" "rustc" "rust-std" "rust-src" ];
in
pkgs.stdenv.mkDerivation {
  pname = "kani";
  inherit version;
  src = pkgs.fetchurl {
    url = "https://github.com/model-checking/kani/releases/download/kani-${version}/kani-${version}-x86_64-unknown-linux-gnu.tar.gz";
    hash = bundleHash;
  };
  nativeBuildInputs = [ pkgs.autoPatchelfHook pkgs.makeWrapper ];
  # libstdc++ for CBMC and goto-*; librustc_driver for kani-compiler.
  buildInputs = [ pkgs.stdenv.cc.cc.lib pkgs.zlib ];
  preFixup = ''
    addAutoPatchelfSearchPath ${nightly}/lib
  '';
  dontConfigure = true;
  dontBuild = true;
  dontStrip = true;
  installPhase = ''
    runHook preInstall
    expected="nightly-${nightlyDate}-x86_64-unknown-linux-gnu"
    if [ "$(cat rust-toolchain-version)" != "$expected" ]; then
      echo "kani.nix: the bundle wants $(cat rust-toolchain-version), nightlyDate gives $expected" >&2
      exit 1
    fi
    mkdir -p $out/share/kani $out/bin
    cp -r . $out/share/kani/
    ln -s ${nightly} $out/share/kani/toolchain
    # `cargo kani` runs `cargo-kani kani ...`; kani-driver reads that shape
    # itself. CBMC is the bundle's, not whatever cbmc is on PATH.
    makeWrapper $out/share/kani/bin/kani-driver $out/bin/cargo-kani \
      --prefix PATH : $out/share/kani/bin
    makeWrapper $out/share/kani/bin/kani-driver $out/bin/kani \
      --prefix PATH : $out/share/kani/bin
    runHook postInstall
  '';
  meta = {
    description = "Kani Rust model checker ${version} with its pinned nightly and CBMC";
    homepage = "https://github.com/model-checking/kani";
    platforms = [ "x86_64-linux" ];
    mainProgram = "cargo-kani";
  };
}
