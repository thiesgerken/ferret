{
  description = "Ferret packages, checks, runtime images, and developer tooling";

  # Release CI pushes its x86_64-linux builds here.
  nixConfig = {
    extra-substituters = [ "https://thiesgerken.cachix.org" ];
    extra-trusted-public-keys = [
      "thiesgerken.cachix.org-1:SpR6r/0v3OYrmAITqLiN+XxzJLKZg+zT4nzs4GlpTGE="
    ];
  };

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    sqlx-src = {
      url = "tarball+https://static.crates.io/crates/sqlx-cli/sqlx-cli-0.9.0.crate";
      flake = false;
    };
    # The CLI runs from this input (`nix run --inputs-from . presswerk`), so CLI and declaration
    # schema always move together. Its own nixpkgs stays: that is the combination upstream tests.
    presswerk.url = "github:jkuball/presswerk/v0.30.2";
  };

  outputs =
    {
      self,
      nixpkgs,
      crane,
      rust-overlay,
      sqlx-src,
      presswerk,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forSystems = nixpkgs.lib.genAttrs systems;
      linuxSystems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forLinux = nixpkgs.lib.genAttrs linuxSystems;
      linuxFor = system: if system == "aarch64-darwin" then "aarch64-linux" else system;
      project = forSystems (
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };
          # The dev stack's local embedding model, the weights TEI serves for Qwen3-Embedding-0.6B.
          embeddingModel = pkgs.fetchurl {
            url = "https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF/resolve/370f27d7550e0def9b39c1f16d3fbaa13aa67728/Qwen3-Embedding-0.6B-f16.gguf";
            hash = "sha256-Qhon5Y0WVHjMesuYSmiMKqQUBJaLAgPnzXQ+zkTFQ0A=";
          };
          postgres = pkgs.postgresql_18.withPackages (ps: [
            (import ./nix/pg-search.nix { inherit pkgs; })
            ps.pgvector
          ]);
          rust = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
          craneLib = (crane.mkLib pkgs).overrideToolchain rust;
          tools = import ./nix/tools.nix {
            inherit
              pkgs
              craneLib
              sqlx-src
              ;
          };
          backend = import ./nix/rust.nix {
            inherit pkgs craneLib tools postgres;
          };
          frontend = import ./nix/frontend.nix {
            inherit pkgs;
            inherit (tools) nodejs;
          };
          images = import ./nix/images.nix {
            inherit pkgs;
            inherit (backend) server plugins whatsapp-archive signal-archive;
            inherit (frontend) frontend;
          };
          # The version comes from the committed Chart.yaml, which the release commit bumps.
          chart =
            pkgs.runCommand "ferret-chart.tgz"
              {
                nativeBuildInputs = [ pkgs.kubernetes-helm ];
                src = ./charts/ferret;
              }
              ''
                helm package "$src" --destination .
                mv ferret-*.tgz "$out"
              '';
        in
        {
          inherit
            pkgs
            embeddingModel
            postgres
            rust
            tools
            backend
            frontend
            images
            chart
            ;
        }
      );
    in
    {
      packages = forSystems (
        system:
        let
          p = project.${system};
        in
        {
          inherit (p.tools) sqlx;
          ci-tools = p.tools.ci;
        }
        // nixpkgs.lib.optionalAttrs (builtins.elem system linuxSystems) (
          {
            inherit (p.backend) server plugins whatsapp-archive signal-archive;
            inherit (p.frontend) frontend;
            inherit (p) chart;
            default = p.backend.server;
          }
          // p.images
        )
      );
      checks = forLinux (
        system:
        let
          p = project.${system};
        in
        p.backend.checks
        // p.frontend.checks
        // {
          helm =
            p.pkgs.runCommand "ferret-helm"
              {
                nativeBuildInputs = [ p.pkgs.kubernetes-helm ];
                src = (import ./nix/version-stable.nix { inherit (p) pkgs; }).toSource {
                  root = ./.;
                  fileset = nixpkgs.lib.fileset.unions [
                    ./charts
                    ./scripts/check-chart.sh
                  ];
                };
              }
              ''
                cp -R "$src" source
                chmod -R u+w source
                cd source
                bash scripts/check-chart.sh
                touch "$out"
              '';
        }
      );
      ciBuilds = forSystems (
        system:
        let
          linux = linuxFor system;
          p = project.${linux};
        in
        self.checks.${linux}
        // {
          inherit (p.backend) server plugins whatsapp-archive signal-archive;
          inherit (p.frontend) frontend;
          inherit (p) chart;
          tools = project.${system}.tools.ci;
        }
        // p.images
        # The release jobs run there and substitute the CLI from our cache, not a third party's.
        // nixpkgs.lib.optionalAttrs (system == "x86_64-linux") {
          presswerk = presswerk.packages.${system}.default;
        }
      );
      devShells = forSystems (
        system:
        let
          inherit (project.${system}) pkgs embeddingModel postgres rust tools;
          linux = linuxFor system;
        in
        {
          default = pkgs.mkShell {
            packages = [
              rust
              tools.nodejs
              pkgs.pkg-config
              pkgs.git
              pkgs.curl
              pkgs.python3
              pkgs.jq
              pkgs.kubernetes-helm
              pkgs.skopeo
              tools.sqlx
              pkgs.process-compose
              pkgs.dovecot
              # ponytail: its quantization snapshot test fails on macOS, so nixpkgs caches no build
              # there and the check would stop ours, which compiles it locally once. Drop the
              # override once the test passes again.
              (
                if pkgs.stdenv.hostPlatform.isDarwin then
                  pkgs.llama-cpp.overrideAttrs { doCheck = false; }
                else
                  pkgs.llama-cpp
              )
            ]
            # nix has no pg_search for macOS and marks tuwunel broken there, so macOS stacks run
            # both in containers (scripts/services) and need only PostgreSQL's client tools.
            ++ (
              if pkgs.stdenv.hostPlatform.isLinux then
                [
                  postgres
                  pkgs.matrix-tuwunel
                ]
              else
                [ pkgs.postgresql_18 ]
            );
            FERRET_DEV_EMBEDDING_GGUF = embeddingModel;
            # The process-compose dev stack's ports (docs/development.md#dev-stack), and the test
            # services' addresses for `cargo test`. Only the FERRET_DEV_STACK key of .env is read,
            # never the whole file, so the shell gets no secrets.
            shellHook = ''
              ferret_root=$(git rev-parse --show-toplevel 2>/dev/null || pwd)
              ferret_stack=$(sed -n 's/^FERRET_DEV_STACK=//p' "$ferret_root/.env" 2>/dev/null | tail -n 1)
              ferret_stack=''${ferret_stack:-0}
              if [[ $ferret_stack =~ ^[0-9]$ ]]; then
                ferret_base=$((7600 + 10 * ferret_stack))
                export FERRET_DEV_STACK=$ferret_stack
                export FERRET_DEV_FRONTEND_PORT=$ferret_base
                export FERRET_DEV_SERVER_PORT=$((ferret_base + 1))
                export FERRET_DEV_INTERNAL_PORT=$((ferret_base + 2))
                export FERRET_DEV_POSTGRES_PORT=$((ferret_base + 3))
                export FERRET_DEV_IMAP_PORT=$((ferret_base + 4))
                export FERRET_DEV_MATRIX_PORT=$((ferret_base + 5))
                export FERRET_DEV_EMBEDDING_PORT=$((ferret_base + 6))
                export PC_PORT_NUM=$((ferret_base + 8))
                export FERRET_DEV_INSTANCE="ferret-dev-$ferret_stack-$(basename "$ferret_root" | tr -c 'A-Za-z0-9_.\n-' '-')"
                export DATABASE_URL="postgres://ferret@localhost:$FERRET_DEV_POSTGRES_PORT/ferret"
                export FERRET_TEST_IMAP="localhost:$FERRET_DEV_IMAP_PORT"
                export FERRET_TEST_MATRIX="http://localhost:$FERRET_DEV_MATRIX_PORT"
              else
                printf '\033[31mFERRET_DEV_STACK=%s in .env is not a digit 0-9; the dev stack is not configured.\033[0m\n' "$ferret_stack" >&2
              fi
              unset ferret_root ferret_stack ferret_base
              printf '🦦 \033[1m\033[38;2;243;156;18mf\033[38;2;233;136;23me\033[38;2;223;116;28mr\033[38;2;212;97;33mr\033[38;2;202;77;38me\033[38;2;192;57;43mt\033[0m  \033[2m%s\033[0m\n' 'Rust ${rust.version} · node ${tools.nodejs.version} · 📖 docs/development.md'
              printf '  \033[32m%s\033[0m \033[2m%s\033[0m\n' 'process-compose up' "stack ''${FERRET_DEV_STACK:-?} · http://localhost:''${FERRET_DEV_FRONTEND_PORT:-?}"
              printf '  \033[32m%s\033[0m \033[2m·\033[0m \033[32m%s\033[0m\n' 'cargo test --workspace (against the stack)' 'nix build .#checks.${linux}.<check>'
            '';
          };
        }
      );
      presswerk.default = presswerk.lib.mkRelease {
        sourceRoot = self.outPath;
        # Presswerk cannot read the pre-0.21 credential schema. Trust only this completed release.
        trustedPredecessor = {
          tag = "v0.43.2";
          commit = "862217abaf34d5c77d33479cfb13a4d6ce28f776";
        };
        versionFiles = {
          cargoWorkspace.ferret = { };
          json = {
            frontend = {
              path = "frontend/package.json";
              key = "version";
            };
            frontend-lock = {
              path = "frontend/package-lock.json";
              key = "version";
            };
            frontend-lock-root = {
              path = "frontend/package-lock.json";
              key = ''packages."".version'';
            };
          };
          regex = {
            chart = {
              path = "charts/ferret/Chart.yaml";
              pattern = ''^version: (?<version>\S+)$'';
            };
            chart-app = {
              path = "charts/ferret/Chart.yaml";
              pattern = ''^appVersion: "(?<version>[^"]+)"$'';
            };
          };
        };
        analyzer.gitmoji = {
          enable = true;
          # Refactorings and CI changes ship in the images, so they release a patch like fixes do.
          catalog.recycle.semver = "patch";
          catalog.construction_worker.semver = "patch";
        };
        # The format python-semantic-release wrote, so the existing sections stay recognized.
        changelog.heading = "## v{version} ({date})";
        publishers =
          let
            # The packages are public, so `plan` and `prepare` check the previous release anonymously.
            ghcr = {
              public = true;
              username.env = "GITHUB_ACTOR";
              password.env = "GITHUB_TOKEN";
            };
            artifacts = self.packages.x86_64-linux;
          in
          {
            oci-image =
              nixpkgs.lib.mapAttrs
                (
                  name: image:
                  ghcr
                  // {
                    repository = "ghcr.io/thiesgerken/${name}";
                    platforms."linux/amd64" = image;
                    aliases = [ "latest" ];
                  }
                )
                {
                  ferret = artifacts.server-image;
                  ferret-plugins = artifacts.plugins-image;
                  ferret-whatsapp-archive = artifacts.whatsapp-archive-image;
                  ferret-signal-archive = artifacts.signal-archive-image;
                  ferret-frontend = artifacts.frontend-image;
                };
            oci-helm.ferret = ghcr // {
              repository = "ghcr.io/thiesgerken/charts/ferret";
              inherit (artifacts) chart;
            };
            github-release.default = {
              repository = "thiesgerken/ferret";
              body = ''
                {{ notes }}

                ## Docker Images

                ```
                docker pull ghcr.io/thiesgerken/ferret:{{ version }}
                docker pull ghcr.io/thiesgerken/ferret-plugins:{{ version }}
                docker pull ghcr.io/thiesgerken/ferret-whatsapp-archive:{{ version }}
                docker pull ghcr.io/thiesgerken/ferret-signal-archive:{{ version }}
                docker pull ghcr.io/thiesgerken/ferret-frontend:{{ version }}
                ```

                ## Helm Chart

                ```
                helm install ferret oci://ghcr.io/thiesgerken/charts/ferret --version {{ version }}
                ```
              '';
            };
          };
      };
    };
}
