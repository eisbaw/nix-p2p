# The complete pinned mpv closure, including paths already present on a VM.
# Fetch the same fixed-output files as the tournament and verify the NARs too.
{ pkgs }:
let
  inherit (pkgs) lib;
  lock = lib.importJSON ./vm-tournament/closure.json;
  unpack = path: text:
    let
      field = key: lib.removePrefix "${key}: " (lib.findFirst
        (lib.hasPrefix "${key}: ") (throw "missing ${key} for ${path}") (lib.splitString "\n" text));
      url = field "URL";
      file = builtins.fetchurl {
        url = "https://cache.nixos.org/${url}";
        sha256 = lib.removePrefix "sha256:" (field "FileHash");
        name = baseNameOf url;
      };
      digest = builtins.convertHash {
        hash = lib.removePrefix "sha256:" (field "NarHash");
        hashAlgo = "sha256";
        toHashFormat = "base16";
      };
      name = builtins.substring 0 32 (baseNameOf path);
    in assert field "Compression" == "zstd"; ''
      zstd -dq -c ${file} > "$out/${name}"
      echo "${digest}  $out/${name}" | sha256sum -c --quiet
    '';
in pkgs.runCommand "lan-codec-corpus" { nativeBuildInputs = [ pkgs.zstd ]; } ''
  mkdir "$out"
  ${lib.concatStringsSep "\n" (lib.mapAttrsToList unpack lock.narinfos)}
''
