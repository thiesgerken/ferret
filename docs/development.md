# Development

Use the [quickstart](quickstart.md) to try the app. The [contribution rules](../AGENTS.md), [glossary](glossary.md) and [ADRs](adr/) cover conventions and design decisions.

## Tooling

The committed Nix flake and lockfile own builds and checks. Rust comes from `rust-toolchain.toml`, Node (with npm) from the locked nixpkgs. Frontend dependencies come from `frontend/package-lock.json` through `importNpmLock`, which fetches each package by the integrity hash in the lockfile. Enter the native host toolchain with:

```sh
nix develop
```

With direnv and nix-direnv, run `direnv allow` once per checkout or worktree to load the same shell automatically.

The shell includes Rust, Node (with npm), sqlx, Git, Helm and Skopeo. Compose v2.24.4 or newer provides the local service environment.

## Repository map

| Path | Responsibility |
| --- | --- |
| `crates/ferret-server/src` | axum routers, GraphQL, auth, ingestion, search, scheduling and embed pump |
| `crates/ferret-server/migrations` | embedded sqlx migrations, applied before startup listens |
| `crates/ferret-server/tests` | real-Postgres HTTP integration tests, one module per area in the single `integration` test binary, plus fixtures/helpers |
| `crates/ferret-api` | shared public/internal wire types and clients |
| `crates/ferret-plugins` | worker orchestration, schemas and origin implementations |
| `frontend/src` | static Next.js UI, GraphQL operations and unit tests |
| `frontend/schema.graphql` | checked generated server schema |
| `.sqlx` | checked offline query metadata |
| `docker`, `scripts/demo-seed.sh` | local config, origin fixtures and demo ingestion |
| `charts/ferret` | deployment templates and canonical Helm values |

## Apple Silicon: build native ARM Linux images

Install [Determinate Nix](https://docs.determinate.systems/) and authorize its Native Linux Builder with a free FlakeHub account:

```sh
determinate-nixd auth login
determinate-nixd status
nix build .#packages.aarch64-linux.{server,plugins,frontend}-image --out-link result-image
for image in result-image*; do docker load -i "$image"; done
export COMPOSE_FILE=docker-compose.yml:docker-compose.local.yml:docker-compose.arm.yml
```

The local overlay selects `:local` images with `pull_policy: never`. The ARM overlay pins all services to `linux/arm64` and selects native TEI. No x86 emulation is needed.

## Compose development

Follow the [quickstart](quickstart.md) for initial startup and demo data.

`latest` is the last release and may not match the checkout's configuration; set `FERRET_IMAGE_TAG` to the matching release/PR tag, or use local images.

To use local images on x64:

```sh
nix build .#server-image .#plugins-image .#frontend-image --out-link result-image
for image in result-image*; do docker load -i "$image"; done
export COMPOSE_FILE=docker-compose.yml:docker-compose.local.yml
```

On Apple Silicon, keep the three-file `COMPOSE_FILE` above. Rebuild an individual component and restart it with:

```sh
nix build .#packages.aarch64-linux.server-image && docker load -i result && docker compose up -d server
# On x64 Linux: nix build .#server-image && docker load -i result && docker compose up -d server
```

Use `plugins-image`/`plugins` or `frontend-image`/`frontend` for the other components. The UI is at <http://127.0.0.1:3380>, the server at 8380 and the database at 5439. Inspect `docker compose logs -f server plugins` and Activity for diagnostics.

Optional carapace demo:

```sh
export CARAPACE_KNOWLEDGE_DIR=/absolute/path/to/knowledge-repository
COMPOSE_FILE="${COMPOSE_FILE:-docker-compose.yml}:docker-compose.demo.yml" docker compose up -d
scripts/demo-seed.sh
```

The overlay mounts that local Git repository into workers and explicitly permits file transport for the demonstration. Only committed/mirrored content is indexed. Keep this exception out of untrusted deployments.

### Standalone embedding maps

The [Embedding Atlas scripts](../scripts/embedding-atlas/README.md) export one user's existing
embeddings from local Postgres or Kubernetes and serve a private snapshot on localhost. The
adjacent README covers prerequisites, commands, snapshot retention and production read load.
This is separate from Explore and changes neither Ferret's schema nor its deployment.

## Host iteration

Inside `nix develop`, start the database and run the server:

```sh
docker compose up -d paradedb
export FERRET_DATABASE_URL=postgres://ferret:ferret@localhost:5439/ferret
export FERRET_CONFIG_FILE=/absolute/path/to/host-ferret.yaml
export FERRET_SESSION_SECRET='development session secret, not for production'
export FERRET_WORKER_SECRET='development worker secret, not for production'
export FERRET_CONFIG_KEY=ZGV2ZWxvcG1lbnQgY29uZmlnIGtleSwgbm90IHByb2Q=
export FERRET_BOOTSTRAP_PASSWORD=ferret-development
cargo run -p ferret-server
```

Create host-ferret.yaml from the [configuration example](configuration.md#complete-server-yaml), with embedding endpoints reachable from the host. Compose's `http://tei:80/v1` names resolve only inside its network. The host server listens on public port 8080 and internal port 8081.

In another dev shell:

```sh
FERRET_INTERNAL_URL=http://127.0.0.1:8081 \
FERRET_SERVER_URL=http://127.0.0.1:8080 \
FERRET_WORKER_SECRET='development worker secret, not for production' \
cargo run -p ferret-plugins
```

Host listeners are fixed at public8080/internal8081. If another local app owns8080, either stop your own conflicting instance or keep Ferret containerized with mapped host ports. There is no implemented listener override variable.

For frontend iteration:

```sh
npm --prefix frontend ci
npm --prefix frontend run dev
```

Next serves port 3000 and proxies API requests to the Compose server at 8380. Set `FERRET_SERVER_URL=http://127.0.0.1:8080` for a host server. Production is a static export served by nginx. GraphQL client artifacts regenerate before dev, build and test; do not edit `frontend/src/gql/`.

## Tests and checks

`ciBuilds.<host-system>` contains every mandatory check, runtime package/image, the Helm chart archive and the CI tool profile; `ciBuilds.x86_64-linux` also holds the Presswerk CLI the release jobs run. Checks cover Rust fmt/Clippy/tests, SQLx metadata and GraphQL schema freshness, frontend lint/tests/build/type checking and Helm validation. Database tests use isolated PostgreSQL 18 with `pg_search`/`pgvector`, Dovecot and the tuwunel Matrix homeserver inside the Nix sandbox, without Docker or existing developer data.

For individual outputs, replace `<system>` with `x86_64-linux` or `aarch64-linux` (also on Apple Silicon):

| Output | Command |
| --- | --- |
| Checks: `rust-fmt`, `rust-clippy`, `rust-test`, `sqlx`, `graphql-schema`, `frontend-lint`, `frontend-test`, `frontend-build`, `helm` | `nix build .#checks.<system>.<check>` |
| Packages and images | `nix build .#packages.<system>.{server,plugins,whatsapp-archive,signal-archive,frontend}{,-image}` |
| Helm chart archive | `nix build .#packages.<system>.chart` |

Bootstrap the locked runner:

```sh
nix build --inputs-from . nixpkgs#nix-fast-build --out-link result-build-tool
```

On x64 Linux:

```sh
result-build-tool/bin/nix-fast-build --no-nom --flake .#ciBuilds.x86_64-linux --systems x86_64-linux --out-link result-ci
```

On Apple Silicon:

```sh
result-build-tool/bin/nix-fast-build --no-nom --flake .#ciBuilds.aarch64-darwin --systems "aarch64-darwin aarch64-linux" --out-link result-ci
```

Load the images and exercise the runtime restrictions:

```sh
for image in result-ci-{server,plugins,whatsapp-archive,signal-archive,frontend}-image; do docker load -i "$image"; done
result-ci-tools/bin/python scripts/smoke-images.py
```

The smoke uses disposable volumes and dynamic ports. It checks server health/login, Git ingestion and keyword search, frontend/static/404 responses, archive health and an authenticated read, and non-root/read-only execution. It requires no model download or WhatsApp account.

For focused host tests, `.cargo/config.toml` supplies development database/mailbox/homeserver defaults. Start `paradedb`, `docker compose up -d --scale dovecot=1 dovecot` and `docker compose up -d --scale tuwunel=1 tuwunel`, then use `cargo test --workspace --locked`. Linux files-plugin tests additionally require `FERRET_TEST_FILES_ROOT` to name an empty disposable mount. Nix checks supply their own isolated tmpfs. Never use personal files as test fixtures.

The Gitea regression suite (`cargo test -p ferret-server --test integration gitea_plugin::`) uses the real Ferret server/ParadeDB, temporary Git repositories served over authenticated HTTP, and deterministic Gitea API responses. It does not need a Gitea account or container. It covers discovery pagination, repository/file patterns, threaded discussions/reviews, edits/deletions, rename/exclusion behavior and the connection-wide sweep/cursor failure gate.

## Migrations and generated contracts

Create a migration instead of editing an applied one; follow AGENTS.md's timestamp ordering rule:

```sh
cargo sqlx migrate add --source crates/ferret-server/migrations describe_change
DATABASE_URL=postgres://ferret:ferret@localhost:5439/ferret cargo sqlx migrate run --source crates/ferret-server/migrations
DATABASE_URL=postgres://ferret:ferret@localhost:5439/ferret cargo sqlx prepare --workspace
```

Commit `.sqlx/` with query/migration changes. Builds use offline metadata; regeneration needs a migrated database. For GraphQL changes:

```sh
cargo run --locked -q -p ferret-server -- schema > frontend/schema.graphql
npm --prefix frontend run codegen
```

Update the relevant maintained [topic/API/plugin guide](README.md) with behavior changes.

## Native Linux Builder constraints

See the [builder prerequisites and known issues](https://docs.determinate.systems/troubleshooting/native-linux-builder/). Its shared store must be case-sensitive for case-colliding outputs. `cp --no-preserve=mode` can fail on the shared filesystem; concurrent guest-store initialization failures may require a retry with `--max-jobs 1`.

## Dependency updates and CI

[Renovate](../renovate.json) updates dependencies and `flake.lock`. Digest pinning is disabled for the `helm-values` manager in `charts/ferret/values.yaml` so the application images' empty tags keep selecting `Chart.AppVersion`. Version updates remain enabled for external chart images, and digest pinning remains enabled outside this file.

Frontend updates need no Nix follow-up: the Nix build reads `frontend/package-lock.json` directly, so there is no separate dependency hash to refresh. npm blocks dependency install scripts unless `allowScripts` in `frontend/package.json` lists the package. When an update introduces a new install script, `npm install` names it; review it, then record the decision with `npm install-scripts approve --no-allow-scripts-pin <pkg>` or `npm install-scripts deny <pkg>`.

`engines.npm` makes Renovate write the lockfile with npm 11, the major that ships with `nodejs_24` in the dev shell and the Nix build; without it, Renovate installs the latest npm. Raise the range together with the Node.js major in `nix/tools.nix`; a Renovate rule keeps it from moving on its own.

The `overrides` entry in `frontend/package.json` lets the ESLint plugins bundled by `eslint-config-next` use the project's ESLint 10 although their peer ranges still end at 9. Without it, npm treats the conflict as unresolved and `npm ci` tries to reach the registry, which fails in the Nix sandbox. Drop it once those plugins declare ESLint 10 support.

`pg_search` uses SHA-256-pinned official PostgreSQL 18 binaries; the other packages come from stable nixpkgs. After a `pg_search` version change, refresh the binary pins inside the dev shell and commit them with the update:

```sh
python3 scripts/update-pg-search-pins.py
```

The refresh is manual on Renovate PRs, so `pg_search` updates are not auto-merged.

[CI](../.github/workflows/ci.yml) calls [Nix verification](../.github/workflows/nix-verify.yml). Workflows read the public [`thiesgerken` Cachix cache](https://thiesgerken.cachix.org) and skip outputs already in it. Release runs and same-repository PRs push to it; fork PRs get no secrets and only read it. A same-repository PR could poison the cache, but whoever can push a branch can push `main` today too (one collaborator plus Renovate's GitHub App for its `renovate/*` branches, no protection on `main`), so this grants nothing new. Revisit it once anyone else gets push access or `main` requires reviews. The flake offers the cache to local builds through `nixConfig` (accept it when Nix asks; it takes effect for trusted users). It holds only x86_64-linux outputs. [PR previews](../.github/workflows/publish-pr.yml) publish verified x64 images and charts only for PRs against `main`; [releases](../.github/workflows/release.yml) verify the release commit before publishing.

## Releases

Releases are made by [Presswerk](https://presswerk.dev/) on every push to `main` that brings a release-worthy commit since the last release. The release is declared in the flake's `presswerk.default` output: the version files, the Gitmoji analyzer (see the commit table in [AGENTS.md](../AGENTS.md#commits)), the changelog, and the publishers (the five images and the chart on GHCR, the GitHub Release). The CLI comes from the flake's pinned `presswerk` input.

The [release workflow](../.github/workflows/release.yml) runs on every push to `main`. Its prepare job makes a `🔖 Release vX.Y.Z` commit with the bumped version files and changelog and pushes it to `main`. The same run then verifies exactly that commit with Nix verification, which pushes the images and the chart to Cachix, and `presswerk publish` fetches them from there and pushes the tag, the images, the chart and the GitHub Release. In the normal path only push runs wait for each other, so a merge right after a release commit queues behind that run and loses nothing. Presswerk checks every destination before writing anything, so a failed, cancelled or partly published release is safe to repeat: rerun the failed jobs, or dispatch the release commit as the candidate while no release run is queued or running (a dispatch shares the push runs' concurrency group, so it would replace a waiting push run or be replaced by the next one):

```sh
gh workflow run release.yml --ref main -f candidate=<full SHA of the release commit>
```

A repeated release publishes the same images, since they are matched by store path. Until the release is published, the next push run fails because a release is pending. If the release commit itself cannot pass verification, revert it on `main` with git's standard revert message (`git revert <release commit>`), as Presswerk's recovery guide describes; the next push then prepares the release afresh. To see what the next release would contain, run `nix run --inputs-from . presswerk -- plan` on an up-to-date `main` (with `GITHUB_TOKEN="$(gh auth token)"`, since it checks the previous GitHub Release). See Presswerk's [recovery guide](https://presswerk.dev/guide/recovery/) for anything else.

The checks (Rust fmt, Clippy and tests, sqlx, frontend lint and tests, `helm`) see the version files with the placeholder version `0.0.0` ([`nix/version-stable.nix`](../nix/version-stable.nix)), so the release commit leaves their hashes alone: its verification substitutes the checks the merged PR's CI already pushed, or that an earlier release built, instead of rerunning them. That needs the PR head to be up to date with `main` when it merges; otherwise only the checks whose inputs the merge left unchanged are hits. Only what ships the version rebuilds: the packages, images, chart and frontend build, and `graphql-schema`, which runs the server binary. A new check that reads a version file takes its source from `toSource` there; the module fails evaluation when a version file no longer has the expected layout.
