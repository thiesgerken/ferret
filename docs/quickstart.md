# Quickstart

This walkthrough deploys ferret on one host with Docker Compose, then optionally fills it with disposable demo data and finds a known document. For a cluster, use the [Helm chart](../charts/ferret/README.md) instead; for working on ferret itself, the [dev stack](development.md#dev-stack).

## Prerequisites

- Git, Docker with Compose v2.24.4 or newer, and OpenSSL; Bash, curl and jq for the demo data. Run commands from the repository root.
- Published images support Linux x64 only. On Apple Silicon and other ARM hosts, build native images with Nix (below).
- The first start downloads model weights. Allow disk space, memory, registry/Hugging Face network access, and time.
- Port 3380 on 127.0.0.1 must be free.

Check out the release you deploy, so that the Compose file and the server configuration match its images, and pin the images to it:

```sh
git checkout v<version>   # a release from https://github.com/thiesgerken/ferret/releases
echo FERRET_IMAGE_TAG=<version> >> .env
```

Without `FERRET_IMAGE_TAG`, Compose pulls `latest`, the last release, which may not match the checkout.

## Generate the secrets

Compose reads the secrets from `.env` and refuses to start without them. Generate each once:

```sh
cat >> .env <<EOF
FERRET_DATABASE_PASSWORD=$(openssl rand -hex 32)
FERRET_SESSION_SECRET=$(openssl rand -hex 32)
FERRET_WORKER_SECRET=$(openssl rand -hex 32)
FERRET_CONFIG_KEY=$(openssl rand -base64 32)
FERRET_BOOTSTRAP_PASSWORD=$(openssl rand -base64 18)
EOF
chmod 600 .env
```

The session and worker secrets need at least 32 bytes, the config key is 32 random bytes in base64 and encrypts plugin credentials, and the bootstrap password needs at least 16 characters. Keep `.env` and its backups private: whoever has the config key and a database dump can read the stored credentials. Changing the database password later requires changing it inside the database too. [Configuration](configuration.md) explains each variable.

## Apple Silicon: build native images

Install [Determinate Nix](https://docs.determinate.systems/) and authorize its Native Linux Builder with a free FlakeHub account, then build and load the images and select the ARM overlay:

```sh
determinate-nixd auth login
nix build .#packages.aarch64-linux.{server,plugins,frontend}-image --out-link result-image
for image in result-image*; do docker load -i "$image"; done
echo COMPOSE_FILE=docker-compose.yml:docker-compose.arm.yml >> .env
```

The overlay runs these `:local` images without pulling replacements, and native ARM supporting services. Rebuild and reload them after checking out another release.

## Start and sign in

```sh
docker compose up -d
docker compose ps
docker compose logs -f server tei
```

`tei` computes Qwen/Qwen3-Embedding-0.6B. A second model, bge-m3, is configured too, but its TEI (`tei-bge`) starts only with `docker compose up -d --scale tei-bge=1 tei-bge`: until then Admin shows its endpoint as unreachable. A healthy database does not mean the embedding model is ready.

Open <http://127.0.0.1:3380> and sign in as `admin` with the bootstrap password (`grep FERRET_BOOTSTRAP_PASSWORD .env`). On an empty database the server creates this admin; changing the password in `.env` later does not reset an existing account. The proxy routes browser and API requests to the frontend and server; nothing else is published. To reach ferret from other machines, put a TLS-terminating reverse proxy in front of port 3380: sessions only work over HTTPS outside localhost.

## Seed and find a known document

Demo data belongs in a disposable deployment, not the index you keep:

```sh
FERRET_URL=http://127.0.0.1:3380 FERRET_PASSWORD="$(sed -n 's/^FERRET_BOOTSTRAP_PASSWORD=//p' .env)" scripts/demo-seed.sh
```

The script signs in, creates a temporary ingestion key for `demo`, puts every JSON document in `docker/demo`, revokes the key, and creates a git connection named **ferret docs** at source `ferret`. Re-running updates the sample documents and skips an existing connection at that source. Expected per-file outcomes are `created` on a fresh index, and `unchanged` when nothing changed.

In the search UI enter `Brocken`. Turn **Semantic** off while leaving **Keyword** on to make the first result independent of model loading. Filter to source `demo/chat` if needed. A hit contains **“And a Brocken hike on Saturday if the weather holds?”**, authored by Anna. The demo groups this message with other messages in the `harz-trip` thread. Search collapses matching messages into the best hit; open its title and use the thread outline (left of the message on a wide screen, above it on a narrow one) to read the others. For a thread that branches, open any mail in `demo/mail` (search `offsite`): its outline shows who answered whom.

Click the hit title (the external id when no title exists) to open Ferret's document viewer at the matching passage. This sample has no `url`, so the viewer is its origin. Ferret stores searchable text, not the original application's attachments or access controls.

## Inspect a real git connection

Open **Connections**. The seed script has already created a real public-git connection using:

```json
{
  "remote": "https://github.com/thiesgerken/ferret.git",
  "include": ["README.md", "docs/**"],
  "url_template": "https://github.com/thiesgerken/ferret/blob/{commit}/{path}"
}
```

Its schedule is `0 * * * *`; creation makes the first run due immediately. If creating it manually instead, select plugin `git`, choose a name and icon, use a new source root such as `my-ferret`, and enter these fields in the generated form. Do not create two connections at the same or overlapping roots.

Open **Activity**, select this connection's run, and inspect status, log and put/unchanged/deleted counts. A successful run clones a commit and reports the full sync. If it stays due, check `docker compose logs plugins`: a worker must register `git` and claim the run. If cloning fails, check worker network access and the run error. **Run now** schedules another attempt; it is not a browser-side clone.

After the run succeeds, search `discovery` in keyword mode and filter to source `ferret`. Find the repository README and use **Open in origin** (the external-link icon next to the title) to open GitHub at the indexed commit. The title opens Ferret's local viewer. Confirm the origin URL contains `/blob/<commit>/README.md`, not a fabricated local path. The [git guide](plugins/git.md) explains private repositories and custom origins.

## Update and stop

To update, check out the new release, set `FERRET_IMAGE_TAG` in `.env` to it (on ARM, rebuild and reload the images), then `docker compose pull` (x64) and `docker compose up -d`. The server migrates the database on start; back it up first ([backups](operations.md#backups-and-restore-responsibilities)).

`docker compose stop` stops the deployment. Its named volumes keep the database and model cache. Removing the database volume deletes your index and users; never run volume-removal commands against a project you intend to keep.

## Next steps

- [Connections](connections.md) and the individual plugin guides explain how to connect your own data with minimal origin credentials.
- [HTTP ingestion](ingestion.md) provides a complete write and reconciliation example.
- [MCP](api/mcp.md) connects an agent with a source-scoped search key.
- [Kubernetes deployment](kubernetes.md) and the [Helm chart](../charts/ferret/README.md) cover clusters.
- [Development](development.md) covers the dev stack, host tooling and tests.

Implementation: [Compose](../docker-compose.yml), [ARM overlay](../docker-compose.arm.yml), [server configuration](../docker/ferret.yaml), [seed script](../scripts/demo-seed.sh), [sample message](../docker/demo/chat-harz-4.json), [proxy routing](../docker/traefik-dynamic.yml).
