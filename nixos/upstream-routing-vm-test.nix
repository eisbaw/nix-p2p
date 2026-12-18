# Systemd interface confinement must not strand the HTTP upstream (TASK-308.3).
# HTTP is intentional: production TLS uses WebPKI roots, so a hermetic test CA
# cannot be installed without changing product trust. This tests the actual
# scheme-independent kernel interface boundary; TLS verification stays intact.
{ pkgs, daemonLibp2p }:
let
  inherit (pkgs) lib;
  key = pkgs.runCommand "upstream-routing-test-key" { nativeBuildInputs = [ pkgs.nix ]; } ''
    export NIX_STATE_DIR="$TMPDIR/state" NIX_CONF_DIR="$TMPDIR/conf"
    mkdir -p "$out" "$NIX_STATE_DIR" "$NIX_CONF_DIR"
    nix-store --generate-binary-cache-key routing-vm-test-1 "$out/secret" "$out/public"
  '';
  publicKey = lib.removeSuffix "\n" (builtins.readFile "${key}/public");
  upstream = "http://10.90.2.3:5000";
  primary = "http://127.0.0.1:8082";
  clientModule = address: { ... }: {
    imports = [ ./nix-p2p.nix ];
    networking.interfaces.eth1.ipv4.addresses = [{ address = "10.90.1.${address}"; prefixLength = 24; }];
    networking.interfaces.eth2.ipv4.addresses = [{ address = "10.90.2.${address}"; prefixLength = 24; }];
    services.nix-p2p = {
      enable = true;
      package = daemonLibp2p;
      inherit upstream;
      narinfoCacheDir = null;
      trustedPublicKeys = [ publicKey ];
      libp2p = {
        enable = true;
        profile = "lan-share";
        listen = [ "/ip4/10.90.1.${address}/tcp/4001" ];
        mdns = true;
        announceAfterFetch = true;
        printPeerAddress = true;
      };
    };
    systemd.services.nix-p2p-daemon.serviceConfig.RestrictNetworkInterfaces = [ "lo" "eth1" ];
    # Positive realization has no second cache that could hide a broken primary.
    nix.settings = {
      substituters = lib.mkForce [ primary ];
      trusted-public-keys = lib.mkForce [ publicKey ];
      require-sigs = true;
      max-jobs = 0;
      builders = lib.mkForce "";
      download-attempts = 1;
      narinfo-cache-negative-ttl = 0;
      narinfo-cache-positive-ttl = 0;
    };
    users.users.alice = { isNormalUser = true; };
  };
in
pkgs.testers.runNixOSTest {
  name = "nix-p2p-upstream-routing";
  defaults = { ... }: {
    virtualisation = { writableStore = true; vlans = [ 1 2 ]; memorySize = 1024; };
    networking.firewall.enable = false;
    environment.systemPackages = [ pkgs.curl pkgs.netcat-openbsd pkgs.python3 ];
  };
  nodes = {
    legacy = clientModule "1";
    # Only this client uses the helper; legacy retains direct upstream egress.
    client = { ... }: {
      imports = [ (clientModule "2") ];
      services.nix-p2p.upstreamRelay.enable = true;
    };
    # Activate the module on a running multi-user machine where both ports
    # already belong to an ordinary user. No test listener runs on the host.
    contested = { ... }: {
      imports = [ ./nix-p2p.nix ];
      networking.nftables = { enable = true; flushRuleset = true; };
      networking.interfaces.eth2.ipv4.addresses = [{ address = "10.90.2.4"; prefixLength = 24; }];
      users.users.alice.isNormalUser = true;
      nix.settings = {
        max-jobs = 0;
        builders = lib.mkForce "";
        download-attempts = 1;
        trusted-public-keys = lib.mkForce [ publicKey ];
      };
      specialisation.guarded.configuration.services.nix-p2p = {
        enable = true;
        package = daemonLibp2p;
        inherit upstream;
        upstreamRelay.enable = true;
        narinfoCacheDir = null;
      };
      specialisation.moved.configuration.services.nix-p2p = {
        enable = true;
        package = daemonLibp2p;
        inherit upstream;
        port = 8084;
        upstreamRelay = { enable = true; port = 8085; };
        narinfoCacheDir = null;
      };
    };
    origin = { ... }: {
      networking.interfaces.eth1.ipv4.addresses = [{ address = "10.90.1.3"; prefixLength = 24; }];
      networking.interfaces.eth2.ipv4.addresses = [{ address = "10.90.2.3"; prefixLength = 24; }];
      virtualisation.additionalPaths = [ key pkgs.bash pkgs.coreutils ];
      services.nix-serve = { enable = true; port = 5000; secretKeyFile = "/run/routing-cache.sec"; };
      systemd.services.nix-serve.wantedBy = lib.mkForce [ ];
    };
  };
  testScript = ''
    import json
    import shlex
    import time

    start_all()
    origin.succeed("cp ${key}/secret /run/routing-cache.sec; chmod 644 /run/routing-cache.sec; systemctl start nix-serve")
    origin.wait_for_unit("nix-serve.service")
    origin.wait_for_open_port(5000)
    for node in [legacy, client]:
        node.wait_for_unit("nix-p2p-daemon.service")
        node.wait_until_succeeds("curl -fsS ${primary}/nix-cache-info")
        node.succeed("curl -fsS ${upstream}/nix-cache-info")

    # Runtime outputs belong only to origin's writable store, not the host's
    # shared read-only store. Neither consumer can register pre-existing bytes.
    def payload(name):
        expression = (
            'derivation { name = "' + name + '"; system = "${pkgs.stdenv.hostPlatform.system}"; '
            'builder = (builtins.storePath "${pkgs.bash}") + "/bin/bash"; '
            'args = [ "-c" "mkdir -p $out; printf %s ' + name + ' > $out/data" ]; '
            'PATH = (builtins.storePath "${pkgs.coreutils}") + "/bin"; }'
        )
        # Input-addressed runtime output: signature trust is required, unlike
        # nix-store --add (content-addressed). Never copy output bytes to clients.
        return origin.succeed(
            "nix-build --no-out-link --option substituters " + shlex.quote("") +
            " --expr " + shlex.quote(expression)
        ).strip()

    target = payload("routing-primary")
    fallback_target = payload("routing-fallback")
    foreign_target = payload("routing-foreign")
    narinfo = target.rsplit("/", 1)[1][:32] + ".narinfo"
    expected_hash = origin.succeed(f"nix-store -q --hash {target}").strip()
    for node in [legacy, client]:
        node.succeed(f"test ! -e {target}")
        status, error = node.execute(f"nix-store --check-validity {target} 2>&1")
        assert status != 0 and "is not valid" in error, error

    with subtest("live enable refuses pre-existing unprivileged cache listeners"):
        contested.wait_for_unit("multi-user.target")
        base_system = contested.succeed("readlink -f /run/current-system").strip()
        contested.fail("systemctl is-active nix-p2p-http-8082.socket")
        contested.succeed("curl -fsS ${upstream}/nix-cache-info")
        canary = """
    import http.server, pathlib, sys
    class Canary(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            pathlib.Path("/tmp/received-" + sys.argv[1]).write_text(self.path)
            self.send_error(404)
    server = http.server.HTTPServer(("127.0.0.1", int(sys.argv[1])), Canary)
    pathlib.Path("/tmp/ready-" + sys.argv[1]).touch()
    server.serve_forever()
    """
        ports = [8082, 8083]
        sockets = ["nix-p2p-http-8082.socket", "nix-p2p-relay-http-8083.socket"]
        try:
            for port in ports:
                contested.succeed(f"systemd-run --unit=canary-{port} --uid=alice -- ${pkgs.python3}/bin/python3 -c " + shlex.quote(canary) + f" {port}")
                contested.wait_until_succeeds(f"test $(curl -s -o /dev/null -w '%{{http_code}}' http://127.0.0.1:{port}/control) = 404")
                contested.succeed(f"grep -Fx /control /tmp/received-{port} && rm /tmp/received-{port}")
            # A failed socket unit may make switch-to-configuration exit 4.
            code, output = contested.execute("/run/current-system/specialisation/guarded/bin/switch-to-configuration test 2>&1")
            assert code in (0, 4), output
            contested.succeed("grep -F '127.0.0.1:8082?priority=10' /etc/nix/nix.conf")
            for unit in sockets:
                contested.succeed(f"systemctl is-failed {unit}")
            for port in ports:
                contested.succeed(f"systemctl is-active canary-{port}.service")
                contested.execute(f"curl --max-time 3 -fsS http://127.0.0.1:{port}/{narinfo}")
            caches = shlex.quote("${primary}?priority=10 ${upstream}?priority=50")
            contested.succeed(f"timeout 45 nix-store --realise {target} --option substituters {caches}")
            assert contested.succeed(f"nix-store -q --hash {target}").strip() == expected_hash
            for port in ports:
                leaked = contested.succeed(f"cat /tmp/received-{port} 2>/dev/null || true")
                assert not leaked, f"cache request reached alice on {port}: {leaked}"
        finally:
            for port in ports:
                contested.execute(f"systemctl stop canary-{port}.service")
                contested.execute(f"rm -f /tmp/received-{port} /tmp/ready-{port}")
        contested.succeed("systemctl reset-failed && systemctl start nix-p2p-daemon.service")
        for port in ports:
            contested.wait_until_succeeds(f"curl --max-time 3 -fsS http://127.0.0.1:{port}/{narinfo}")

    with subtest("SEC-54 protects cached URLs across port migration and disable"):
        # A long-lived client can keep the URL from a previous nix.conf.
        # Observe both transitions even when the first one leaks.
        moved_ports = [8084, 8085]
        leaks = []

        def watch_retired(port):
            contested.succeed(f"systemd-run --unit=retired-{port} --uid=alice -- ${pkgs.python3}/bin/python3 -c " + shlex.quote(canary) + f" {port}")
            contested.wait_until_succeeds(f"test -e /tmp/ready-{port}")

        def check_retired(stage, port):
            contested.succeed(f"systemctl is-active retired-{port}.service")
            code, _ = contested.execute(f"curl --max-time 3 -fsS http://127.0.0.1:{port}/{narinfo}")
            leaked = contested.succeed(f"cat /tmp/received-{port} 2>/dev/null || true")
            if code != 7 or leaked:
                leaks.append((stage, port, code, leaked))
            contested.succeed(f"rm -f /tmp/received-{port}")

        try:
            # Move one idle socket and one with an active proxy. A change to
            # the proxy service alone cannot restart a never-used socket.
            contested.succeed("systemctl stop nix-p2p-http-8082.service")
            contested.succeed("systemctl is-active nix-p2p-http-8082.socket")
            contested.succeed("systemctl is-active nix-p2p-relay-http-8083.service")
            contested.succeed(f"{base_system}/specialisation/moved/bin/switch-to-configuration test")
            contested.succeed("grep -F '127.0.0.1:8084?priority=10' /etc/nix/nix.conf")
            for unit in sockets:
                contested.fail(f"systemctl is-active {unit}")
            for port in moved_ports:
                contested.wait_until_succeeds(f"curl --max-time 3 -fsS http://127.0.0.1:{port}/{narinfo}", timeout=45)
            for port in ports:
                watch_retired(port)
                check_retired("moved", port)
            contested.succeed(f"{base_system}/bin/switch-to-configuration test")
            contested.fail("grep -F '127.0.0.1:8084' /etc/nix/nix.conf")
            for port in moved_ports:
                watch_retired(port)
            contested.succeed("systemctl reload nftables.service")
            contested.succeed("curl -fsS ${upstream}/nix-cache-info")
            for port in ports + moved_ports:
                check_retired("disabled", port)
            # ExecStop also runs the last saved deletion script.
            contested.succeed("systemctl stop nftables.service")
            for port in ports + moved_ports:
                check_retired("firewall stopped", port)
            contested.succeed("systemctl start nftables.service")
            assert not leaks, f"retired cache URLs failed to reject connections: {leaks}"
        finally:
            for port in ports + moved_ports:
                contested.execute(f"systemctl stop retired-{port}.service")
                contested.execute(f"rm -f /tmp/received-{port} /tmp/ready-{port}")

    with subtest("old confinement blocks primary although upstream is healthy"):
        code = legacy.succeed(
            f"curl --max-time 15 -sS -o /tmp/legacy-body -w '%{{http_code}}' ${primary}/{narinfo}"
        ).strip()
        assert code == "502", code
        legacy.succeed("grep -Fx 'upstream unavailable' /tmp/legacy-body")
        status, output = legacy.execute(f"timeout 20 su - alice -c 'nix-store --realise {target}' 2>&1")
        assert status != 0 and "502" in output, output
        legacy.succeed(f"test ! -e {target}")

    with subtest("confined primary promptly reaches routed upstream"):
        begin = time.monotonic_ns()
        code = client.succeed(
            f"curl --max-time 10 -sS -o /tmp/primary-narinfo -w '%{{http_code}}' ${primary}/{narinfo}"
        ).strip()
        elapsed_ms = (time.monotonic_ns() - begin) // 1_000_000
        print(json.dumps({"primary_status": code, "metadata_elapsed_ms": elapsed_ms}))
        assert code == "200", f"primary must work without direct fallback: {code}"
        assert elapsed_ms < 2000, f"primary metadata stalled: {elapsed_ms}ms"
        client.succeed("systemctl is-active nix-p2p-upstream.service")
        begin = time.monotonic_ns()
        output = client.succeed(f"su - alice -c 'nix-store --realise {target}' 2>&1")
        elapsed_ms = (time.monotonic_ns() - begin) // 1_000_000
        print(json.dumps({"realization_elapsed_ms": elapsed_ms, "output": output}))
        assert "502" not in output and "retrying" not in output, output
        assert elapsed_ms < 5000, f"small signed realization stalled: {elapsed_ms}ms"
        assert client.succeed(f"nix-store -q --hash {target}").strip() == expected_hash
        client.succeed(f"nix-store --verify-path {target}")
        assert client.succeed(f"cat {target}/data") == origin.succeed(f"cat {target}/data")
        for unit in ["nix-p2p-daemon", "nix-p2p-upstream"]:
            client.succeed(f"journalctl -u {unit} --no-pager | grep 'substituted path=/nar/'")
        client.succeed("journalctl -u nix-p2p-upstream --no-pager | grep 'operator profile=upstream-only'")
        client.fail("systemctl cat nix-p2p-upstream | grep -E -- '--libp2p-|--lan-signing-key'")

    with subtest("peer interface boundary survives routed HTTP access"):
        allowed = client.succeed("systemctl show nix-p2p-daemon -p RestrictNetworkInterfaces --value").split()
        assert set(allowed) == {"lo", "eth1"}, allowed
        # Same live peer listener: allowed LAN ingress works. Force its route
        # over the excluded interface to prove it is the boundary, not a dead
        # listener or a public-address classification that rejects the probe.
        origin.succeed("nc -z -w 2 -s 10.90.1.3 10.90.1.2 4001")
        origin.succeed("ip route add 10.90.1.2/32 via 10.90.2.2 dev eth2")
        origin.fail("nc -z -w 2 -s 10.90.2.3 10.90.1.2 4001")
        origin.succeed("ip route del 10.90.1.2/32")
        origin.succeed("nc -z -w 2 -s 10.90.1.3 10.90.1.2 4001")

    with subtest("foreign signatures remain rejected through the routed primary"):
        origin.succeed("nix-store --generate-binary-cache-key foreign-vm-test-1 /tmp/foreign.sec /tmp/foreign.pub")
        origin.succeed("cp /tmp/foreign.sec /run/routing-cache.sec; chmod 644 /run/routing-cache.sec; systemctl restart nix-serve")
        origin.wait_for_unit("nix-serve.service")
        origin.wait_for_open_port(5000)
        foreign_narinfo = foreign_target.rsplit("/", 1)[1][:32] + ".narinfo"
        client.succeed(f"test ! -e {foreign_target}")
        metadata = client.succeed(f"curl -fsS ${primary}/{foreign_narinfo}")
        assert "Sig: foreign-vm-test-1:" in metadata, metadata
        status, output = client.execute(f"su - alice -c 'nix-store --realise {foreign_target}' 2>&1")
        assert status != 0 and "signed by any of the keys" in output, output
        client.succeed(f"test ! -e {foreign_target}")
        client.fail(f"nix-store --check-validity {foreign_target}")
        origin.succeed("cp ${key}/secret /run/routing-cache.sec; chmod 644 /run/routing-cache.sec; systemctl restart nix-serve")
        origin.wait_for_unit("nix-serve.service")
        origin.wait_for_open_port(5000)

    with subtest("unprivileged users cannot take over stopped HTTP endpoints"):
        # SO_REUSEADDR distinguishes a real reservation from stale TIME_WAIT.
        probe = """
    import errno, socket
    def available(port):
        with socket.socket() as sock:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                sock.bind(("127.0.0.1", port))
                sock.listen()
            except OSError as error:
                if error.errno != errno.EADDRINUSE:
                    raise
                return False
            return True
    assert available(0)
    print([port for port in (8082, 8083) if available(port)])
    """
        for unit in ["nix-p2p-daemon", "nix-p2p-upstream"]:
            client.succeed(f"test -S /run/{unit}/http.sock")
            client.fail(f"su - alice -c 'test -x /run/{unit}'")
        client.succeed("systemctl stop nix-p2p-daemon.service nix-p2p-upstream.service")
        client.succeed("systemctl is-active nix-p2p-http-8082.socket && systemctl is-active nix-p2p-relay-http-8083.socket")
        command = "python3 -c " + shlex.quote(probe)
        exposed = client.succeed("su - alice -c " + shlex.quote(command)).strip()
        assert exposed == "[]", f"alice could listen on {exposed}"
        for port in [8082, 8083]:
            status, _ = client.execute(f"curl --max-time 3 -fsS http://127.0.0.1:{port}/{narinfo}")
            assert status in (7, 52, 56), f"expected prompt disconnect on {port}, got curl exit {status}"
        for unit in ["nix-p2p-daemon", "nix-p2p-upstream"]:
            client.fail(f"systemctl is-active {unit}.service")
        client.succeed("systemctl start nix-p2p-daemon.service")
        for port in [8082, 8083]:
            client.wait_until_succeeds(f"curl --max-time 3 -fsS http://127.0.0.1:{port}/{narinfo}")

    with subtest("upstream service outage keeps peers alive and permits direct fallback"):
        client.succeed("systemctl stop nix-p2p-upstream")
        client.succeed("systemctl is-active nix-p2p-daemon")
        client.succeed(f"test ! -e {fallback_target}")
        caches = shlex.quote("${primary}?priority=10 ${upstream}?priority=50")
        client.succeed(f"nix-store --realise {fallback_target} --option substituters {caches}")
        assert client.succeed(f"nix-store -q --hash {fallback_target}") == origin.succeed(f"nix-store -q --hash {fallback_target}")
        client.succeed("nix --extra-experimental-features nix-command config show | grep -Fx 'require-sigs = true'")
  '';
}
