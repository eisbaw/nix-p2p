# Does Nix follow an HTTP redirect for a substituter's NAR URL, and what does it do when
# the redirected fetch fails? (TASK-352: the daemon answers NARs it sends upstream with a
# 302 to the upstream file instead of proxying the bytes.)
#
# `cache` runs nginx: :80 is a plain binary cache (the "upstream"); :8081-:8083 serve the
# same narinfos but answer every `nar/` request with a 302 to
#   :8081  the upstream file                       (the design)
#   :8082  a missing file on the upstream (404)    (redirect target answers an error)
#   :8083  a port nothing listens on (refused)     (redirect target unreachable)
# `client` substitutes with the redirector at priority 10 and the upstream at priority 50,
# as deployed (nix-p2p first, cache.nixos.org after). Reports only what Nix does; every
# case must still realise the path.
{ pkgs }:
let
  lib = pkgs.lib;
  redirector = port: target: {
    listen = [{ addr = "0.0.0.0"; inherit port; }];
    root = "/srv/cache";
    locations."/nar/".extraConfig = "return 302 ${target}$request_uri;";
  };
in
pkgs.testers.runNixOSTest {
  name = "nix-p2p-nar-redirect";
  nodes = {
    cache = { ... }: {
      networking.firewall.enable = false;
      virtualisation.writableStore = true;
      services.nginx = {
        enable = true;
        appendHttpConfig = ''
          log_format ports '$server_port $remote_addr "$request" $status';
          access_log /var/log/nginx/ports.log ports;
        '';
        virtualHosts = {
          upstream = { default = true; root = "/srv/cache"; };
          good = redirector 8081 "http://cache";
          missing = redirector 8082 "http://cache/missing";
          refused = redirector 8083 "http://cache:9";
        };
      };
    };
    client = { ... }: {
      virtualisation.writableStore = true;
      nix.settings = {
        substituters = lib.mkForce [ ];
        require-sigs = false;
        connect-timeout = 5;
        narinfo-cache-negative-ttl = 0;
      };
    };
  };

  testScript = ''
    start_all()
    cache.wait_for_unit("nginx.service")
    client.wait_for_unit("multi-user.target")
    print("client nix: " + client.succeed("nix --version").strip())

    # One fresh path per case, so no case sees another's narinfo cache entry.
    cases = ["good", "missing", "refused", "refused-again"]
    paths = {}
    for c in cases:
        paths[c] = cache.succeed(f"echo 'redirect case {c}' > /tmp/{c} && nix-store --add /tmp/{c}").strip()
    cache.succeed(
        "nix --extra-experimental-features nix-command copy --to 'file:///srv/cache?compression=xz' "
        + " ".join(paths.values())
    )
    cache.succeed("chmod -R a+rX /srv/cache && test -f /srv/cache/nix-cache-info")

    def log_mark():
        return int(cache.succeed("wc -l < /var/log/nginx/ports.log").strip())

    def log_since(mark):
        return cache.succeed(f"tail -n +{mark + 1} /var/log/nginx/ports.log")

    def realise(case, substituters):
        mark = log_mark()
        rc, out = client.execute(
            f"NIX_REMOTE=daemon nix-store --realise {paths[case]} --option substituters '{substituters}' 2>&1"
        )
        log = log_since(mark)
        print(f"=== case {case}: rc={rc}\n--- nix output:\n{out}\n--- cache log:\n{log}")
        return rc, out, log

    with subtest("a 302 to the upstream file is followed"):
        rc, out, log = realise("good", "http://cache:8081")
        assert rc == 0, "Nix did not substitute through the redirect"
        assert '8081 ' in log and '/nar/' in log and ' 302' in log, "no redirect was served"
        assert any(l.startswith("80 ") and "/nar/" in l and l.endswith(" 200") for l in log.splitlines()), \
            "the NAR was not fetched from the redirect target"

    fallback = "http://cache:{port}?priority=10 http://cache?priority=50"

    with subtest("redirect target answers 404: falls back to the next substituter"):
        rc, out, log = realise("missing", fallback.format(port=8082))
        assert rc == 0, "no fallback after a redirected 404"
        assert any(l.startswith("80 ") and "/missing/nar/" in l and l.endswith(" 404") for l in log.splitlines())
        assert any(l.startswith("80 ") and l.split('"')[1].startswith("GET /nar/") for l in log.splitlines()), \
            "the fallback substituter's NAR was not fetched"

    with subtest("redirect target refuses the connection: falls back"):
        rc, out, log = realise("refused", fallback.format(port=8083))
        assert rc == 0, "no fallback after a redirected connection refusal"
        # Does Nix now disable the redirecting substituter (it attributes the failure to it)?
        rc2, out2, log2 = realise("refused-again", fallback.format(port=8083))
        assert rc2 == 0
  '';
}
