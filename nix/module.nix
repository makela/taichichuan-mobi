# NixOS module running copies of the site as hardened systemd services, one
# per instance. Import it in the server's configuration.nix, e.g. from a clone
# of this repository. With a domain, nginx serves the site there with a Let's
# Encrypt certificate:
#
#   imports = [ /srv/taichichuan-mobi/nix/module.nix ];
#   services.taichichuan-mobi.instances = {
#     www = {
#       domain = "www.taichichuan.mobi";
#       # The lessons and the members' pages; without this, the front page only.
#       contentDir = "/srv/taichichuan-mobi-course";
#       # Through Mailjet's SMTP relay, which the privacy notice names; the
#       # emails ask it not to track them. The user is the API key, the
#       # password its secret key.
#       smtp = {
#         host = "in-v3.mailjet.com";
#         port = 587;
#         encryption = "starttls";
#         user = "<Mailjet API key>";
#         passwordFile = "/var/lib/secrets/taichichuan-mobi/smtp-password";
#       };
#       stripe = {
#         secretKeyFile = "/var/lib/secrets/taichichuan-mobi/stripe-secret-key";
#         webhookSecretFile = "/var/lib/secrets/taichichuan-mobi/stripe-webhook-secret";
#         # Each form's course, by its slug in the content's course.toml.
#         coursePrices = { slow-set = "price_..."; };
#       };
#       # Those with the development tools.
#       developersFile = "/var/lib/secrets/taichichuan-mobi/developers";
#       # Notes about things to do by hand, e.g. in Stripe's dashboard.
#       adminEmail = "timo@taichichuan.mobi";
#     };
#     test = {
#       package = pkgs.callPackage /srv/taichichuan-mobi-test/nix/package.nix { };
#       port = 3101;
#       domain = "test.taichichuan.mobi";
#     };
#   };
#
# Let's Encrypt needs security.acme.acceptTerms and security.acme.defaults.email,
# once per server. Anything else a host needs, such as a password or a redirect,
# goes to its nginx virtual host as usual, next to what the module sets,
# e.g. a password for a test site, which Stripe's webhook is left without:
#
#   services.nginx.virtualHosts."test.taichichuan.mobi".basicAuthFile = "/var/lib/secrets/taichichuan-mobi-test/htpasswd";
#
# Without a domain the module leaves nginx alone, for a virtual host of your own
# with the instance's nginxLocations.
#
# Each instance runs as the service taichichuan-mobi-<name>, with its members'
# database in /var/lib/taichichuan-mobi-<name>. The course directory is read
# through the group taichichuan-mobi, so give it to that group:
#
#   chgrp -R taichichuan-mobi /srv/taichichuan-mobi-course
#   chmod -R g+rX,o-rwx /srv/taichichuan-mobi-course
#
# The secret files stay outside the Nix store; the service reads them through
# systemd credentials, so they can be readable by root only.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  instances = lib.filterAttrs (_: instance: instance.enable) config.services.taichichuan-mobi.instances;

  # A file outside the Nix store, such as a secret: an absolute path as a
  # string. A path literal is refused, as Nix would copy the file into the
  # store, where everyone can read it.
  absoluteFile = lib.types.nullOr (lib.types.strMatching "/.*");

  # The files an instance's service loads as credentials, by their names and
  # options. A missing one stops the service from starting.
  credentialsOf =
    instance:
    let
      members = instance.contentDir != null;
    in
    lib.optional (members && instance.smtp.passwordFile != null) {
      name = "smtp-password";
      option = "smtp.passwordFile";
      file = instance.smtp.passwordFile;
    }
    ++ lib.optional (members && instance.developersFile != null) {
      name = "developers";
      option = "developersFile";
      file = instance.developersFile;
    }
    ++ lib.optionals (members && instance.stripe.secretKeyFile != null) [
      {
        name = "stripe-secret-key";
        option = "stripe.secretKeyFile";
        file = instance.stripe.secretKeyFile;
      }
      {
        name = "stripe-webhook-secret";
        option = "stripe.webhookSecretFile";
        file = instance.stripe.webhookSecretFile;
      }
    ];

  # Warns while switching to the configuration of each credential file that
  # isn't there, rather than leaving only systemd's "Failed at step
  # CREDENTIALS" in the service's log.
  checkCredentials = lib.concatStrings (
    lib.mapAttrsToList (
      name: instance:
      lib.concatMapStrings (credential: ''
        if [ ! -e ${lib.escapeShellArg credential.file} ]; then
          echo ${lib.escapeShellArg "warning: services.taichichuan-mobi.instances.${name}.${credential.option}: ${credential.file} doesn't exist; taichichuan-mobi-${name} won't start"} >&2
        fi
      '') (credentialsOf instance)
    ) instances
  );

  listenAddressOf =
    host: port: if lib.hasInfix ":" host then "[${host}]:${toString port}" else "${host}:${toString port}";

  hostName = lib.types.strMatching "[a-zA-Z0-9.-]+" // {
    description = "host name without https:// or a path, such as www.taichichuan.mobi";
  };

  instanceOptions =
    { name, config, ... }:
    {
      options = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Whether to run this instance.";
        };

        package = lib.mkOption {
          type = lib.types.package;
          default = pkgs.callPackage ./package.nix { };
          defaultText = lib.literalExpression "pkgs.callPackage ./package.nix { }";
          description = "The site package, including its static files.";
        };

        domain = lib.mkOption {
          type = lib.types.nullOr hostName;
          default = null;
          example = "www.taichichuan.mobi";
          description = ''
            Domain where nginx serves the site, with a Let's Encrypt certificate.
            Leave null to configure the reverse proxy yourself.
          '';
        };

        siteUrl = lib.mkOption {
          type = lib.types.str;
          default = if config.domain != null then "https://${config.domain}" else "https://www.taichichuan.mobi";
          defaultText = lib.literalExpression ''"https://''${domain}", or "https://www.taichichuan.mobi" without a domain'';
          description = "Public address of the site, used in the page's search engine and link preview tags and in links in emails.";
        };

        host = lib.mkOption {
          type = lib.types.str;
          default = "127.0.0.1";
          description = "Address to listen on. The default only accepts local connections, e.g. from a reverse proxy.";
        };

        port = lib.mkOption {
          type = lib.types.port;
          default = 3100;
          description = "Port to listen on (instance ${name}).";
        };

        nginxLocations = lib.mkOption {
          type = lib.types.attrsOf (lib.types.attrsOf lib.types.str);
          readOnly = true;
          default =
            let
              proxyPass = "http://${listenAddressOf config.host config.port}";
              # Each address may send the forms that email a link a few
              # times a minute (the site limits the emails too, also those
              # from one network, for which it needs the sender's address)
              emailsLinks = {
                inherit proxyPass;
                extraConfig = "limit_req zone=taichichuan_mobi_links burst=5 nodelay; limit_req_status 429; proxy_set_header X-Link-Sender $remote_addr;";
              };
            in
            {
              "/".proxyPass = proxyPass;
              # Stripe can't log in: its webhook stays open though the rest of
              # the host asks for a password (basicAuthFile).
              "= /stripe/webhook" = {
                inherit proxyPass;
                extraConfig = "auth_basic off;";
              };
              "= /login" = emailsLinks;
              "= /register" = emailsLinks;
              # The emailed links have their secret in the address: not logged
              "= /login/confirm" = {
                inherit proxyPass;
                extraConfig = "access_log off;";
              };
            };
          defaultText = lib.literalExpression ''
            {
              "/".proxyPass = "http://127.0.0.1:3100";
              "= /stripe/webhook" = { proxyPass = "http://127.0.0.1:3100"; extraConfig = "auth_basic off;"; };
              "= /login" = { proxyPass = "http://127.0.0.1:3100"; extraConfig = "limit_req zone=taichichuan_mobi_links burst=5 nodelay; limit_req_status 429; proxy_set_header X-Link-Sender $remote_addr;"; };
              "= /register" = { …the same as /login… };
              "= /login/confirm" = { proxyPass = "http://127.0.0.1:3100"; extraConfig = "access_log off;"; };
            }
          '';
          description = ''
            The instance's nginx locations: everything to the site, the static
            files included. For an nginx virtual host:
            locations = config.services.taichichuan-mobi.instances.<name>.nginxLocations;
            With a password on the host (basicAuthFile, e.g. for a test
            site), Stripe's webhook is left without one. The forms that
            email links are limited per address with the zone
            taichichuan_mobi_links, which the module adds to nginx's http
            block, and the links' addresses are left out of the access log.
          '';
        };

        memoryMax = lib.mkOption {
          type = lib.types.strMatching "[1-9][0-9]*[KMGT]|infinity";
          default = "256M";
          example = "infinity";
          description = ''
            The most memory the instance may use (MemoryMax).
            One that needs more is killed and started again, so a fault in it can't take
            the memory of the server's other services. The site uses some tens of megabytes. infinity is no limit.
          '';
        };

        logLevel = lib.mkOption {
          type = lib.types.str;
          default = "taichichuan_mobi=info,tower_http=info";
          description = "Log filter (RUST_LOG). Logs go to the journal.";
        };

        contentDir = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "/srv/taichichuan-mobi-course";
          description = ''
            Directory with the course (CONTENT_DIR), outside the Nix store and
            not under /home, readable by the group taichichuan-mobi. Set, the
            site has the lessons and the members' pages, which need smtp.host;
            null, only the front page.
          '';
        };

        developersFile = lib.mkOption {
          type = absoluteFile;
          default = null;
          example = "/var/lib/secrets/taichichuan-mobi/developers";
          description = ''
            File with the email addresses of those helping to develop the
            school, one per line (# starts a comment). Their accounts have
            the development tools: owning every course, starting a form at
            any lesson, passing quizzes by a button, waiting out pauses. Only their own progress changes. Read
            when the service starts: restart it after a change.
          '';
        };

        mailFrom = lib.mkOption {
          type = lib.types.str;
          default = "TaiChiChuan.mobi <timo@taichichuan.mobi>";
          description = "Who the login emails are from (MAIL_FROM). The mail server must be allowed to send for its domain (SPF, DKIM).";
        };

        adminEmail = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "timo@taichichuan.mobi";
          description = "Where notes about things to do by hand go (ADMIN_EMAIL), e.g. a Stripe customer to delete in Stripe's dashboard; each at most once a day. Without it they are only logged.";
        };

        smtp = {
          host = lib.mkOption {
            type = lib.types.nullOr lib.types.str;
            default = null;
            example = "localhost";
            description = "SMTP server the login emails are sent through; needed with contentDir.";
          };
          port = lib.mkOption {
            type = lib.types.nullOr lib.types.port;
            default = null;
            description = "Port of the SMTP server, or null for 465 with tls and 587 otherwise.";
          };
          encryption = lib.mkOption {
            type = lib.types.enum [
              "tls"
              "starttls"
              "none"
            ];
            default = "tls";
            description = "tls (usually port 465, as Gmail), starttls (usually 587), or none for a local relay.";
          };
          user = lib.mkOption {
            type = lib.types.nullOr lib.types.str;
            default = null;
            description = "SMTP login, or null for a server that needs none.";
          };
          passwordFile = lib.mkOption {
            type = absoluteFile;
            default = null;
            example = "/var/lib/secrets/taichichuan-mobi/smtp-password";
            description = "File with the SMTP password. Needed with a user.";
          };
        };

        stripe = {
          secretKeyFile = lib.mkOption {
            type = absoluteFile;
            default = null;
            example = "/var/lib/secrets/taichichuan-mobi/stripe-secret-key";
            description = "File with the Stripe secret key (sk_live_...), or null for no payments: courses can't then be bought.";
          };
          webhookSecretFile = lib.mkOption {
            type = absoluteFile;
            default = null;
            description = "File with the signing secret (whsec_...) of the Stripe webhook endpoint at <siteUrl>/stripe/webhook.";
          };
          coursePrices = lib.mkOption {
            type = lib.types.attrsOf lib.types.str;
            default = { };
            example = {
              slow-set = "price_...";
            };
            description = "The ID of each course's one-time price in Stripe (price_...), by the slug of its form in the content's course.toml. A form without a price isn't on sale; the practices are open to all.";
          };
          automaticTax = lib.mkOption {
            type = lib.types.bool;
            default = false;
            description = "Whether Stripe Tax adds VAT by the customer's address; needs Stripe Tax set up.";
          };
        };
      };
    };

  service =
    name: instance:
    let
      members = instance.contentDir != null;
      smtpPassword = members && instance.smtp.passwordFile != null;
      developers = members && instance.developersFile != null;
      stripe = members && instance.stripe.secretKeyFile != null;
    in
    lib.nameValuePair "taichichuan-mobi-${name}" {
      description = "taichichuan.mobi site (${name})";
      wantedBy = [ "multi-user.target" ];
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      # Keep restarting after failures, e.g. while the network isn't up yet
      # at boot, rather than giving up after a few quick ones.
      startLimitIntervalSec = 0;

      environment = {
        HOST = instance.host;
        PORT = toString instance.port;
        SITE_URL = instance.siteUrl;
        STATIC_DIR = "${instance.package}/share/taichichuan-mobi/dist";
        RUST_LOG = instance.logLevel;
      }
      // lib.optionalAttrs members {
        CONTENT_DIR = instance.contentDir;
        DATABASE_URL = "sqlite:///var/lib/taichichuan-mobi-${name}/taichichuan-mobi.db";
        MAIL_FROM = instance.mailFrom;
        SMTP_HOST = instance.smtp.host;
        SMTP_ENCRYPTION = instance.smtp.encryption;
      }
      // lib.optionalAttrs (members && instance.smtp.port != null) {
        SMTP_PORT = toString instance.smtp.port;
      }
      // lib.optionalAttrs (members && instance.smtp.user != null) {
        SMTP_USER = instance.smtp.user;
      }
      // lib.optionalAttrs (members && instance.adminEmail != null) {
        ADMIN_EMAIL = instance.adminEmail;
      }
      // lib.optionalAttrs members {
      }
      // lib.optionalAttrs developers {
        DEVELOPERS_FILE = "%d/developers";
      }
      // lib.optionalAttrs smtpPassword {
        # %d is the service's credentials directory, see LoadCredential.
        SMTP_PASSWORD_FILE = "%d/smtp-password";
      }
      // lib.optionalAttrs stripe {
        STRIPE_SECRET_KEY_FILE = "%d/stripe-secret-key";
        STRIPE_WEBHOOK_SECRET_FILE = "%d/stripe-webhook-secret";
        STRIPE_COURSE_PRICES = lib.concatStringsSep " " (
          lib.mapAttrsToList (set: price: "${set}=${price}") instance.stripe.coursePrices
        );
        STRIPE_AUTOMATIC_TAX = if instance.stripe.automaticTax then "true" else "false";
      };

      serviceConfig = {
        ExecStart = lib.getExe instance.package;
        Restart = "on-failure";
        RestartSec = "5s";

        # The server reads from the Nix store and listens on a port; with the
        # lessons, it also reads the course, keeps the members in its state
        # directory, and sends emails and asks Stripe over the network.
        DynamicUser = true;
        WorkingDirectory = "/";
        CapabilityBoundingSet = "";
        NoNewPrivileges = true;
        PrivateDevices = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ProtectClock = true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        ProtectControlGroups = true;
        ProtectProc = "invisible";
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
        ]
        # Looking up the SMTP server's and Stripe's addresses, e.g. through nscd.
        ++ lib.optional members "AF_UNIX";
        RestrictNamespaces = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        MemoryMax = instance.memoryMax;
        SystemCallArchitectures = "native";
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
        ];
        UMask = "0077";
      }
      // lib.optionalAttrs members {
        StateDirectory = "taichichuan-mobi-${name}";
        SupplementaryGroups = [ "taichichuan-mobi" ];
        LoadCredential = map (credential: "${credential.name}:${credential.file}") (
          credentialsOf instance
        );
      };
    };

  # host:port of each instance, to catch two instances on the same port.
  addresses = lib.mapAttrsToList (_: instance: "${instance.host}:${toString instance.port}") instances;

  # Each instance's settings that must go together.
  instanceAssertions =
    name: instance:
    let
      option = "services.taichichuan-mobi.instances.${name}";
      stripe = instance.stripe;
    in
    [
      {
        assertion = instance.contentDir == null || instance.smtp.host != null;
        message = "${option}: contentDir needs smtp.host, to send the login emails.";
      }
      {
        assertion = instance.smtp.user == null || instance.smtp.passwordFile != null;
        message = "${option}.smtp: a user needs a passwordFile.";
      }
      {
        assertion =
          stripe.secretKeyFile == null
          || (stripe.webhookSecretFile != null && stripe.coursePrices != { });
        message = "${option}.stripe: a secretKeyFile needs webhookSecretFile and coursePrices.";
      }
      {
        assertion = instance.developersFile == null || instance.contentDir != null;
        message = "${option}: developersFile is for the members' pages, which need contentDir.";
      }
      {
        assertion = stripe.secretKeyFile == null || instance.contentDir != null;
        message = "${option}.stripe: payments are for the members' pages, which need contentDir.";
      }
    ];

  # The instances nginx serves, each at its domain
  hosted = lib.filterAttrs (_: instance: instance.domain != null) instances;
in
{
  options.services.taichichuan-mobi.instances = lib.mkOption {
    type = lib.types.attrsOf (lib.types.submodule instanceOptions);
    default = { };
    description = "Copies of the site to run, by name.";
  };

  config = lib.mkIf (instances != { }) {
    assertions = [
      {
        assertion = lib.length addresses == lib.length (lib.unique addresses);
        message = "services.taichichuan-mobi.instances: each instance needs its own port (${lib.concatStringsSep ", " addresses}).";
      }
    ]
    ++ lib.concatLists (lib.mapAttrsToList instanceAssertions instances)
    # nginx refuses a repeated setting, but only when it starts: extraConfig is
    # joined from all its definitions
    ++ lib.mapAttrsToList (name: instance: {
      assertion =
        lib.length (
          lib.splitString "auth_basic off"
            config.services.nginx.virtualHosts.${instance.domain}.locations."= /stripe/webhook".extraConfig
        ) <= 2;
      message = "services.taichichuan-mobi.instances.${name}: domain sets the locations of services.nginx.virtualHosts.\"${instance.domain}\" itself, remove your own locations from it.";
    }) hosted;

    # Reads the course directories.
    users.groups.taichichuan-mobi = lib.mkIf (lib.any (instance: instance.contentDir != null) (
      lib.attrValues instances
    )) { };

    services.nginx = lib.mkMerge [
      {
        # The zone of nginxLocations' limit on the forms that email links:
        # only sending a form counts, per client address
        appendHttpConfig = ''
          map $request_method $taichichuan_mobi_link_sender {
            POST $binary_remote_addr;
            default "";
          }
          limit_req_zone $taichichuan_mobi_link_sender zone=taichichuan_mobi_links:1m rate=6r/m;
        '';
      }
      # Defaults, so that a host can have e.g. a certificate of its own
      (lib.mkIf (hosted != { }) {
        enable = true;
        virtualHosts = lib.mkMerge (
          lib.mapAttrsToList (_: instance: {
            ${instance.domain} = {
              enableACME = lib.mkDefault true;
              forceSSL = lib.mkDefault true;
              locations = instance.nginxLocations;
            };
          }) hosted
        );
      })
    ];
    networking.firewall.allowedTCPPorts = lib.mkIf (hosted != { }) [
      80
      443
    ];

    systemd.services = lib.mapAttrs' service instances;

    system.activationScripts.taichichuan-mobi-credentials = checkCredentials;
  };
}
