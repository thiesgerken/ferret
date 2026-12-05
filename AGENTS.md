# AGENTS.md

## Project overview

ferret is a personal search index: keyword (BM25) and semantic search over notes, documents, mail,
chats and agent memory, pointing back to where each piece lives. Rust (axum, sqlx) on Postgres with
ParadeDB `pg_search` and pgvector, embeddings from an OpenAI-compatible endpoint per model (TEI in
development), Next.js frontend.

Read before working on a feature:

- `docs/conception/`: the design (`README.md` incl. "v1 scope", `architecture.md`, `auth.md`,
  `embeddings.md`, `plugins.md`)
- `docs/glossary.md`: the domain vocabulary. Use its terms in code, tests, commits and PRs, and
  avoid the ones it lists under _Avoid_.
- `docs/adr/`: decisions and why they were made
- `docs/*.md`, `docs/api/` and `docs/plugins/`: the user and operator docs, the maintained
  documentation of current behavior (configuration, operations, indexing, search, embeddings,
  the APIs, each plugin)

Every PR must assess whether the maintained documentation (not `docs/conception/`) needs updating and update it when applicable.

## Commands

- Enter pinned host tooling: `nix develop` or `direnv allow` (nix-direnv).
- Build images and run the development stack: follow `docs/quickstart.md`; local changes use
  `docker-compose.local.yml`, plus `docker-compose.arm.yml` on Apple Silicon.
- Run all checks/packages/images: bootstrap `nix-fast-build` from the locked nixpkgs and build
  `ciBuilds.x86_64-linux` (Linux x64) or `ciBuilds.aarch64-darwin` (Apple Silicon).
  Exact commands and image smoke instructions are in `docs/development.md`.
- Host iteration inside `nix develop`:
  - Start only the database (for tests and `cargo run`): `docker compose up -d paradedb`, plus
    `docker compose up -d --scale dovecot=1 dovecot` for the IMAP plugin's tests and
    `docker compose up -d --scale tuwunel=1 tuwunel` for the Matrix plugin's.
  - Build: `cargo build --workspace`.
  - Run the server on the host: `FERRET_DATABASE_URL=postgres://ferret:ferret@localhost:5439/ferret FERRET_CONFIG_FILE=<config.yaml> FERRET_SESSION_SECRET=<32+ bytes> FERRET_WORKER_SECRET=<32+ bytes> FERRET_CONFIG_KEY=<base64 of 32 bytes> FERRET_BOOTSTRAP_PASSWORD=<16+ chars> cargo run -p ferret-server`.
    The config file's endpoint URLs must be reachable from the host (compose's `docker/ferret.yaml`
    uses `http://tei:80/v1` and `http://tei-bge:80/v1`, which only work inside compose). `tei-bge`
    (bge-m3) is scaled to 0: `docker compose up -d --scale tei-bge=1 tei-bge` starts it.
  - Test: `cargo test --workspace` (needs the Compose ParadeDB/Dovecot/tuwunel, see Testing).
  - Lint: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings`.
  - Frontend: `npm --prefix frontend ci`, then `npm --prefix frontend run dev`.
- Regenerate the GraphQL schema for the frontend: `cargo run -p ferret-server -- schema > frontend/schema.graphql`.
- After changing a query or a migration, refresh the sqlx query metadata (using the dev shell's
  sqlx CLI and a migrated database):
  `DATABASE_URL=postgres://ferret:ferret@localhost:5439/ferret cargo sqlx migrate run --source crates/ferret-server/migrations`,
  then the same `DATABASE_URL` with `cargo sqlx prepare --workspace`, and commit `.sqlx/`.
- Refresh the `pg_search` binary pins after a version change: `python3 scripts/update-pg-search-pins.py` inside the dev shell.

## Project structure

```text
crates/
  ferret-server/     binary `ferret`: APIs, scheduling, embed pump
    migrations/      sqlx migrations, embedded and applied at startup
    tests/           black-box tests against the server's APIs
  ferret-plugins/    binary `ferret-plugins`: plugin worker and plugin implementations
  ferret-api/        shared request and response types, plus a small HTTP client
frontend/            Next.js UI
docs/                conception, glossary, ADRs
docker-compose.yml   development only, the deployment is the Helm chart
```

## Testing

- Nix runs the complete workspace suite against isolated PostgreSQL 18 with `pg_search` and
  `pgvector`, plus disposable Dovecot and tuwunel. No Compose services or personal data are needed.
- Server tests are black-box HTTP tests against the real database; `#[sqlx::test(migrations = false)]`
  gives each test a database migrated by server startup.
- Queries use checked sqlx macros (ADR 0005), except QueryBuilder-based search. Builds use `.sqlx/`
  offline metadata.
- Plugin parsers use fixtures; frontend tests use `node --test`.
- Focused host tests are a convenience: start Compose ParadeDB/Dovecot/tuwunel and use
  `cargo test --workspace --locked`. `.cargo/config.toml` supplies non-forced service defaults.
  Linux mounted-files tests also require an empty disposable mount at `FERRET_TEST_FILES_ROOT`.

## CI

`ci.yml` calls `nix-verify.yml`, which realizes `ciBuilds.x86_64-linux` and smokes the hardened
runtime images. `publish-pr.yml` publishes verified PR images/charts with `pr<N>` and SHA tags.
`release.yml` releases every push to `main` with Presswerk (declared in the flake's
`presswerk.default`): the push run prepares and pushes the release commit, verifies it with
`nix-verify.yml` and publishes tag, images, chart and GitHub Release from Cachix. Dispatching
the workflow with a release commit as `candidate` repeats verification and publication.
Publishing tools run from trusted refs. Same-repository PRs push their builds to Cachix, so the
release verification substitutes the checks (they see a placeholder version, see
`nix/version-stable.nix`); fork PRs receive no credentials and only read the cache.

## Conventions

- The Rust toolchain is pinned in `rust-toolchain.toml`; Nix consumes it for tooling, checks and
  runtime binaries. Nix is the single build/check definition.
- Migrations are never edited after they are merged: the server refuses to start when an applied
  migration's checksum changed. Add a new one instead.
- Migration versions are creation timestamps (`cargo sqlx migrate add --source
  crates/ferret-server/migrations <name>`, current UTC), never invented dates: parallel branches
  that pick round numbers collide, and sqlx runs only one migration per version. Some migrations
  are dated ahead of the clock. While the newest version on integration/v1 or in an open PR still
  lies in the future, take the day after it, with the current UTC time of day, so a migration
  still sorts after the ones it builds on.
- Invalid state fails loudly: required config and fields stay required, no silent defaults.
- Keep hints, examples, fixtures and demo data independent of the maintainer's deployment: use reserved example domains, not personal hostnames, local checkout paths or provider-specific setup instructions.

### Commits

Commit messages and PR titles use [gitmoji](https://gitmoji.dev/) in the form
`<emoji> <type>(<scope>): <message>`, e.g. `✨ feat(server): add health endpoint`. The release
pipeline derives the version bump from the emoji (Presswerk's Gitmoji analyzer, with ♻️ and 👷
raised to patch):

| emoji | type | release |
|---|---|---|
| 💥 | breaking change | major |
| ✨ | `feat` | minor |
| 🐛 | `fix` | patch |
| 🚑 | `fix` (hotfix) | patch |
| ♻️ | `refactor` | patch |
| ⚡ | `perf` | patch |
| 🔒 | `fix` (security) | patch |
| 🩹 | `fix` (minor) | patch |
| ⬆️ | `chore` (upgrade dependencies) | patch |
| 🔧 | `chore` (config) | patch |
| 💄 | `style` (UI) | patch |
| 🗑️ | `chore` (deprecate, remove) | patch |
| 👷 | `ci` | patch |
| ⚗️ 👽️ ⬇️ 🍱 🗃️ 📈 🚸 💫 🥚 🌐 🥅 ➖ ➕ 📱 🏷️ 🔍️ 👔 📦️ 🛂 ✏️ 📌 ⏪️ 💬 🚩 ♿️ | other changes that ship | patch |
| ✅ 📝 and others | `test`, `docs`, ... | none |

[Presswerk's Gitmoji catalog](https://presswerk.dev/reference/analyzers/gitmoji/) is authoritative;
the table mirrors it for v0.16.0.

Keep commits isolated: one fix or feature per commit.
