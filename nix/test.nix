# Runs nix/module.nix in a NixOS virtual machine: two instances start, serve
# the page with their own addresses, the test one through nginx behind a
# password but for Stripe's webhook, and the sandbox holds. A third has the
# test course: a developer registers, logs in with the emailed link and opens a
# lesson and its video. A fourth has a misspelled credential file, which
# switching to the configuration warns about. Run with
# `nix flake check` or `nix build .#checks.x86_64-linux.module -L`.
{ pkgs, self }:
(pkgs.testers.runNixOSTest {
  name = "taichichuan-mobi";
  nodes.machine = { config, ... }: {
    imports = [ self.nixosModules.default ];
    services.taichichuan-mobi.instances = {
      www.package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      test = {
        package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        port = 3101;
        siteUrl = "https://test.taichichuan.mobi";
      };
      members = {
        package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        port = 3103;
        contentDir = "/srv/course";
        developersFile = "${pkgs.writeText "developers" "# Helping\nann@example.fi\n"}";
        adminEmail = "admin@example.test";
        # The local stand-in below, which logs the emails.
        smtp = {
          host = "127.0.0.1";
          port = 2525;
          encryption = "none";
        };
      };
      # Its developers file is misspelled: the service won't start.
      typo = {
        package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        port = 3104;
        contentDir = "/srv/course";
        developersFile = "/var/lib/secrets/taichichuan-mobi/develoeprs";
        smtp = {
          host = "127.0.0.1";
          port = 2525;
          encryption = "none";
        };
      };
      off = {
        enable = false;
        package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        port = 3102;
      };
    };
    environment.systemPackages = [ pkgs.curl ];

    # The test site behind a password, by the instance's own locations.
    services.nginx = {
      enable = true;
      virtualHosts."test.taichichuan.mobi" = {
        basicAuth.timo = "secret";
        locations = config.services.taichichuan-mobi.instances.test.nginxLocations;
      };
    };

    # The course, readable by the group only, as on a server.
    systemd.tmpfiles.rules = [
      "C+ /srv/course - - - - ${../tests/lessons}"
      "Z /srv/course 0750 root taichichuan-mobi"
    ];

    systemd.services.smtp-sink = {
      wantedBy = [ "multi-user.target" ];
      before = [ "taichichuan-mobi-members.service" ];
      # The emails it prints reach the journal at once.
      environment.PYTHONUNBUFFERED = "1";
      serviceConfig.ExecStart = "${
        pkgs.python3.withPackages (python: [ python.aiosmtpd ])
      }/bin/python -m aiosmtpd -n -l 127.0.0.1:2525";
    };
  };
  testScript = ''
    import re

    machine.wait_for_unit("taichichuan-mobi-www.service")
    machine.wait_for_unit("taichichuan-mobi-test.service")
    machine.wait_for_open_port(3100)
    machine.wait_for_open_port(3101)

    with subtest("switching warns of a missing credential file"):
        output = machine.succeed("/run/current-system/activate 2>&1")
        assert "services.taichichuan-mobi.instances.typo.developersFile: /var/lib/secrets/taichichuan-mobi/develoeprs doesn't exist; taichichuan-mobi-typo won't start" in output, output
        assert "instances.members" not in output, output

    with subtest("site serves the page in both languages"):
        # grep reads the pages whole: with -q, it could stop at the match while
        # curl is still writing, and fail curl with exit code 23.
        machine.succeed("curl -sf 'http://127.0.0.1:3100/?lang=en' | grep >/dev/null 'Online Tai Chi Teaching'")
        machine.succeed("curl -sf 'http://127.0.0.1:3100/?lang=fi' | grep >/dev/null 'Taijiopetusta'")
        machine.succeed("curl -sf -H 'Accept-Language: fi' http://127.0.0.1:3100/ | grep >/dev/null '<html lang=\"fi\">'")

    with subtest("security headers are sent"):
        headers = machine.succeed("curl -sfI http://127.0.0.1:3100/")
        assert re.search(r"(?im)^strict-transport-security: max-age=31536000", headers), headers
        assert re.search(r"(?im)^x-content-type-options: nosniff", headers), headers
        assert re.search(r"(?im)^content-security-policy: default-src 'none'", headers), headers

    with subtest("static files are served from the package"):
        page = machine.succeed("curl -sf http://127.0.0.1:3100/")
        styles = re.search(r'href="(/static/styles.css\?v=[0-9a-f]{16})"', page)
        assert styles is not None, page
        machine.succeed(f"curl -sfI 'http://127.0.0.1:3100{styles.group(1)}' | grep -i >/dev/null 'cache-control: public, max-age=31536000, immutable'")
        machine.succeed("curl -sf http://127.0.0.1:3100/static/styles.css | grep >/dev/null 'max-width'")
        # Saved first, as head would close a pipe before curl is done
        machine.succeed("curl -sf -o /tmp/font.woff2 http://127.0.0.1:3100/static/fonts/nunito-latin.woff2")
        machine.succeed("head -c4 /tmp/font.woff2 | grep >/dev/null wOF2")
        machine.succeed("curl -sf -o /dev/null http://127.0.0.1:3100/favicon.ico")
        machine.succeed("test \"$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:3100/missing)\" = 404")

    with subtest("a developer registers, logs in by email and opens lessons"):
        machine.wait_for_unit("taichichuan-mobi-members.service")
        machine.wait_for_open_port(2525)
        machine.wait_for_open_port(3103)
        members = "http://127.0.0.1:3103"
        machine.succeed(f"curl -sf -m 60 '{members}/lessons?lang=en' | grep >/dev/null 'Slow Set'")
        machine.succeed(f"curl -sf -m 60 -d 'email=ann%40example.fi&terms=yes' '{members}/register?lang=en' | grep >/dev/null 'on its way'")
        machine.wait_until_succeeds("journalctl -u smtp-sink --no-pager -o cat | grep >/dev/null 'ann@example.fi'", timeout=60)
        mail = machine.succeed("journalctl -u smtp-sink --no-pager -o cat")
        # Undo quoted-printable line breaks and escapes.
        mail = mail.replace("=\n", "").replace("=3D", "=")
        token = re.search(r"token=([0-9a-f]{64})", mail)
        assert token is not None, mail
        # As the browser sends it from the confirm page
        reply = machine.succeed(f"curl -si -m 60 -H 'Sec-Fetch-Site: same-origin' -d 'token={token.group(1)}' '{members}/login/confirm?lang=en'")
        cookie = re.search(r"(?im)^set-cookie: (session=[0-9a-f]{64});.*; Secure", reply)
        assert cookie is not None, reply
        session = cookie.group(1)
        # Opening, free too, opens once Preparation is passed, by opening it.
        machine.fail(f"curl -sf -m 60 -b '{session}' '{members}/lessons/slow-set/opening/videos/video.mp4?lang=en'")
        machine.succeed(f"curl -sf -m 60 -b '{session}' '{members}/lessons/slow-set/preparation?lang=en' | grep >/dev/null 'Stand still'")
        machine.succeed(f"curl -sf -m 60 -b '{session}' '{members}/lessons/slow-set/opening/videos/video.mp4?lang=en' | grep >/dev/null 'not a real video'")
        machine.succeed(f"curl -sf -m 60 -b '{session}' -d 'q0=single-whip&q1=To+shoulder+height' '{members}/lessons/slow-set/opening/answer?lang=en'")
        # Single Whip needs the course, and Opening pauses; Ann helps to
        # develop the school, and owns the course and skips the pauses by the
        # development tools.
        machine.fail(f"curl -sf -m 60 -b '{session}' '{members}/lessons/slow-set/single-whip?lang=en'")
        machine.succeed(f"curl -sf -m 60 -o /dev/null -b '{session}' -H 'Sec-Fetch-Site: same-origin' --data-binary @/dev/null '{members}/lessons/slow-set/dev-course?lang=en'")
        machine.succeed(f"curl -sf -m 60 -o /dev/null -b '{session}' -H 'Sec-Fetch-Site: same-origin' --data-binary @/dev/null '{members}/lessons/slow-set/dev-skip-pauses?lang=en'")
        machine.succeed(f"curl -sf -m 60 -b '{session}' '{members}/lessons/slow-set/single-whip?lang=en' | grep >/dev/null 'Hook the hand'")
        machine.succeed(f"curl -sf -m 60 -b '{session}' '{members}/lessons/slow-set?lang=en' | grep >/dev/null 'Development: stop skipping'")
        machine.succeed(f"curl -sf -m 60 -o /dev/null -b '{session}' -H 'Sec-Fetch-Site: same-origin' -d 'action=start-here' '{members}/lessons/slow-set/opening/dev?lang=en'")
        machine.succeed("test -s /var/lib/taichichuan-mobi-members/taichichuan-mobi.db")
        # The link's token isn't logged.
        machine.fail(f"journalctl -b --no-pager -u taichichuan-mobi-members | grep >/dev/null {token.group(1)}")

    with subtest("each instance has its own address"):
        machine.succeed("curl -sf http://127.0.0.1:3100/ | grep >/dev/null 'https://www.taichichuan.mobi/?lang=en'")
        test = machine.succeed("curl -sf http://127.0.0.1:3101/")
        assert "https://test.taichichuan.mobi/?lang=en" in test, test
        assert "www.taichichuan.mobi" not in test, test

    with subtest("nginx asks the test site's password, but not Stripe's webhook"):
        machine.wait_for_unit("nginx.service")
        machine.wait_for_open_port(80)
        host = "-H 'Host: test.taichichuan.mobi' http://127.0.0.1"
        status = lambda args: machine.succeed(f"curl -s -o /dev/null -w '%{{http_code}}' {args}")
        assert status(f"{host}/") == "401"
        page = machine.succeed(f"curl -sf -u timo:secret {host}/")
        assert "https://test.taichichuan.mobi/?lang=en" in page, page
        webhook = status(f"-d '{{}}' {host}/stripe/webhook")
        assert webhook != "401", webhook

    with subtest("a disabled instance does not run"):
        machine.fail("systemctl cat taichichuan-mobi-off.service")
        machine.fail("ss -ltnH | grep >/dev/null ':3102 '")

    with subtest("instances only listen locally"):
        machine.succeed("ss -ltnH | grep >/dev/null '127.0.0.1:3100 '")
        machine.fail("ss -ltnH | grep >/dev/null '0.0.0.0:3100 '")

    with subtest("services stop cleanly"):
        machine.succeed("systemctl stop taichichuan-mobi-test.service")
        machine.succeed("journalctl -b --no-pager -u taichichuan-mobi-test.service | grep >/dev/null 'HTTP server stopped'")

    with subtest("no sandbox violations"):
        machine.fail("journalctl -b --no-pager | grep -E 'type=1326|SIGSYS|Bad system call'")
        machine.fail("journalctl -b --no-pager -u 'taichichuan-mobi-*' | grep -iE 'error|panic|denied'")
        machine.succeed("test -z \"$(systemctl list-units --failed --plain --no-legend 'taichichuan-mobi-*')\"")
  '';
}).overrideTestDerivation (_: {
  # Also on machines without KVM, where QEMU emulates the CPU: slower, a few
  # minutes, but it works. QEMU still uses KVM when there is one.
  requiredSystemFeatures = [ "nixos-test" ];
})
