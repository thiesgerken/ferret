#!/usr/bin/env python3
"""Exercise locally loaded images in an isolated, disposable Compose project."""

import base64
from contextlib import ExitStack, closing
import json
import os
from pathlib import Path
import re
import secrets
import socket
import sqlite3
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid

ROOT = Path(__file__).resolve().parent.parent


def run(*args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs).strip()


def request(url, payload=None, cookie=None):
    headers = {}
    if payload is not None:
        headers["Content-Type"] = "application/json"
    if cookie:
        headers["Cookie"] = cookie
    req = urllib.request.Request(
        url, data=json.dumps(payload).encode() if payload is not None else None, headers=headers
    )
    return urllib.request.urlopen(req, timeout=15)


def eventually(operation, timeout=120):
    deadline = time.monotonic() + timeout
    while True:
        try:
            return operation()
        except (AssertionError, OSError):
            if time.monotonic() >= deadline:
                raise
            time.sleep(1)


def smoke_whatsapp_archive(state, architecture):
    archive_dir = state / "archive"
    archive_dir.mkdir()
    database = archive_dir / "wacli.db"
    token = secrets.token_hex(32)
    token_file = state / "archive-token"
    token_file.write_text(token + "\n")
    token_file.chmod(0o644)
    name = f"ferret-archive-smoke-{uuid.uuid4().hex[:10]}"
    fixture = ROOT / "crates/ferret-whatsapp-archive/tests/fixtures/wacli-v0.22.0.sql"
    with closing(sqlite3.connect(database)) as db:
        db.executescript(fixture.read_text())
    database.chmod(0o644)
    with ExitStack() as cleanup:
        run("docker", "network", "create", name)
        cleanup.callback(run, "docker", "network", "rm", name)
        container = run(
            "docker", "run", "-d", "--name", name, "--network", name,
            "--platform", f"linux/{architecture}", "--read-only", "--cap-drop=ALL",
            "--security-opt=no-new-privileges", "--tmpfs", "/tmp:rw,nosuid,nodev,mode=1777",
            "--mount", f"type=bind,src={archive_dir},dst=/archive,readonly",
            "--mount", f"type=bind,src={token_file},dst=/run/secrets/archive-token,readonly",
            "-e", "WHATSAPP_ARCHIVE_DB=/archive/wacli.db",
            "-e", "WHATSAPP_ARCHIVE_TOKEN_FILE=/run/secrets/archive-token",
            "-p", "127.0.0.1::8080", "ferret-whatsapp-archive:local"
        )
        cleanup.callback(run, "docker", "rm", "--force", container)
        try:
            base = "http://" + run("docker", "port", container, "8080/tcp")
            eventually(lambda: request(base + "/healthz").read())

            def archive_get(route):
                return urllib.request.urlopen(urllib.request.Request(
                    base + route, headers={"Authorization": "Bearer " + token}
                ), timeout=15)

            archive = json.load(archive_get("/v1/archive"))
            assert archive["schema_version"] == 32, archive
            config = json.loads(run("docker", "inspect", container))[0]
            assert config["State"]["Running"], config["State"]
            assert config["Config"]["User"] == "65532:65532"
            assert config["HostConfig"]["ReadonlyRootfs"]
            assert config["HostConfig"]["CapDrop"] == ["ALL"]
            assert any(option.startswith("no-new-privileges") for option in config["HostConfig"]["SecurityOpt"])
            assert all(not mount["RW"] for mount in config["Mounts"] if mount["Type"] == "bind")
            print(f"PASS {architecture} WhatsApp archive: health, authenticated read, non-root/read-only runtime")
        except BaseException:
            subprocess.run(["docker", "logs", container], check=False)
            raise


def fake_signal_cli(received):
    """Serves one multi-account `signal-cli daemon --tcp --receive-mode manual` session on the host:
    `listAccounts`, empty `listContacts` and `listGroups`, then one `receive` result item per call."""
    server = socket.create_server(("0.0.0.0", 0))
    items = [[json.loads(line)] for line in received.splitlines()]

    def session():
        connection, _ = server.accept()
        with connection, connection.makefile("rwb") as stream:
            while items:
                request = json.loads(stream.readline())
                result = {
                    "listAccounts": lambda: [{"number": "+15555550100", "aci": "00000000-0000-4000-8000-000000000001"}],
                    "listContacts": lambda: [],
                    "listGroups": lambda: [],
                    "receive": lambda: items.pop(0),
                }[request["method"]]()
                stream.write(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}).encode() + b"\n")
                stream.flush()
            stream.read()

    threading.Thread(target=session, daemon=True).start()
    return server.getsockname()[1]


def smoke_signal_archive(state, architecture):
    archive_dir = state / "signal-archive"
    archive_dir.mkdir()
    # The image's non-root user creates the database in the mounted volume.
    archive_dir.chmod(0o777)
    token = secrets.token_hex(32)
    token_file = state / "signal-archive-token"
    token_file.write_text(token + "\n")
    token_file.chmod(0o644)
    port = fake_signal_cli((ROOT / "crates/ferret-signal-archive/tests/fixtures/receive.jsonl").read_text())
    container = run(
        "docker", "run", "-d", "--name", f"ferret-signal-archive-smoke-{uuid.uuid4().hex[:10]}",
        "--platform", f"linux/{architecture}", "--read-only", "--cap-drop=ALL",
        "--security-opt=no-new-privileges", "--tmpfs", "/tmp:rw,nosuid,nodev,mode=1777",
        "--add-host=host.docker.internal:host-gateway",
        "--mount", f"type=bind,src={archive_dir},dst=/data",
        "--mount", f"type=bind,src={token_file},dst=/run/secrets/archive-token,readonly",
        "-e", "SIGNAL_ARCHIVE_DB=/data/signal.db",
        "-e", "SIGNAL_ARCHIVE_TOKEN_FILE=/run/secrets/archive-token",
        "-e", f"SIGNAL_CLI_ADDRESS=host.docker.internal:{port}",
        "-p", "127.0.0.1::8080", "ferret-signal-archive:local"
    )
    try:
        base = "http://" + run("docker", "port", container, "8080/tcp")
        eventually(lambda: request(base + "/healthz").read())

        def received():
            archive = json.load(urllib.request.urlopen(urllib.request.Request(
                base + "/v1/archive", headers={"Authorization": "Bearer " + token}
            ), timeout=15))
            assert archive["high"] == 9, archive

        eventually(received, timeout=30)
        export = (ROOT / "crates/ferret-signal-archive/tests/fixtures/export.jsonl").read_bytes()
        subprocess.run(["docker", "exec", "-i", container, "ferret-signal-archive", "import", "/dev/stdin"],
                       input=export, check=True)

        def imported():
            archive = json.load(urllib.request.urlopen(urllib.request.Request(
                base + "/v1/archive", headers={"Authorization": "Bearer " + token}
            ), timeout=15))
            assert archive["high"] == 15, archive

        imported()
        config = json.loads(run("docker", "inspect", container))[0]
        assert config["State"]["Running"], config["State"]
        assert config["Config"]["User"] == "65532:65532"
        assert config["HostConfig"]["ReadonlyRootfs"]
        print(f"PASS {architecture} Signal archive: receive from signal-cli, history import over stdin, authenticated read, non-root/read-only runtime")
    except BaseException:
        subprocess.run(["docker", "logs", container], check=False)
        raise
    finally:
        run("docker", "rm", "--force", container)


def main():
    architecture = run("docker", "info", "--format", "{{.Architecture}}")
    arm = architecture in ("aarch64", "arm64")
    assert arm or architecture in ("x86_64", "amd64"), architecture
    expected = "arm64" if arm else "amd64"
    for image in ("ferret", "ferret-plugins", "ferret-whatsapp-archive", "ferret-signal-archive", "ferret-frontend"):
        actual = run("docker", "image", "inspect", f"{image}:local", "--format", "{{.Architecture}}")
        assert actual == expected, (image, actual, expected)

    with tempfile.TemporaryDirectory(prefix="ferret-smoke-") as state:
        state = Path(state)
        # Docker Desktop must be able to traverse the bind mount as the image's non-root user.
        state.chmod(0o755)
        smoke_whatsapp_archive(state, expected)
        smoke_signal_archive(state, expected)
        repo = state / "repo"
        repo.mkdir()
        run("git", "init", "--quiet", str(repo))
        (repo / "smoke.md").write_text("# Runtime smoke\n\nferretsmokevalidation searches a real Git document.\n")
        run("git", "-C", str(repo), "add", "smoke.md")
        run("git", "-C", str(repo), "-c", "user.name=Ferret Smoke", "-c", "user.email=smoke@example.invalid",
            "commit", "--quiet", "-m", "Runtime fixture")
        overlay = state / "compose.json"
        local = {"pull_policy": "never"}
        overlay.write_text(json.dumps({"services": {
            "server": {**local, "image": "ferret:local", "ports": ["127.0.0.1::8080"]},
            "frontend": {**local, "image": "ferret-frontend:local"},
            "plugins": {**local, "image": "ferret-plugins:local",
                        "volumes": [f"{repo}:/smoke/repo:ro"], "environment": {
                            "FERRET_GIT_PROTOCOLS": "file", "GIT_CONFIG_COUNT": "1",
                            "GIT_CONFIG_KEY_0": "safe.directory", "GIT_CONFIG_VALUE_0": "/smoke/repo"}},
            "proxy": {"ports": ["127.0.0.1::80"]},
        }}))
        # Compose's explicit reset tag prevents the base file's fixed host port from leaking in.
        reset = state / "reset.yaml"
        reset.write_text("services:\n  proxy:\n    ports: !reset []\n")
        password = secrets.token_urlsafe(24)
        os.environ.update({
            "FERRET_DATABASE_PASSWORD": secrets.token_urlsafe(24),
            "FERRET_SESSION_SECRET": secrets.token_hex(32),
            "FERRET_WORKER_SECRET": secrets.token_hex(32),
            "FERRET_CONFIG_KEY": base64.b64encode(secrets.token_bytes(32)).decode(),
            "FERRET_BOOTSTRAP_PASSWORD": password,
        })
        compose = ["docker", "compose", "--project-directory", str(ROOT), "-p", f"ferret-smoke-{uuid.uuid4().hex[:10]}",
                   "-f", str(ROOT / "docker-compose.yml")]
        if arm:
            compose += ["-f", str(ROOT / "docker-compose.arm.yml")]
        compose += ["-f", str(reset), "-f", str(overlay)]
        try:
            run(*compose, "up", "-d", "paradedb", "server", "plugins", "frontend", "proxy")
            server = "http://" + run(*compose, "port", "server", "8080")
            frontend = "http://" + run(*compose, "port", "proxy", "80")
            eventually(lambda: request(server + "/healthz").read())
            login = eventually(lambda: request(frontend + "/auth/login", {
                "username": "admin", "password": password
            }))
            cookie = login.headers["Set-Cookie"].split(";", 1)[0]

            def graphql(query, variables=None):
                result = json.load(request(frontend + "/graphql", {"query": query, "variables": variables or {}}, cookie))
                assert not result.get("errors"), result
                return result["data"]

            def worker_ready():
                types = graphql("{ pluginTypes { name } }")["pluginTypes"]
                assert any(plugin["name"] == "git" for plugin in types), types

            eventually(worker_ready)
            graphql("mutation($input: NewConnection!) { createConnection(input: $input) { id } }", {"input": {
                "name": "Runtime Git smoke", "icon": "git-branch", "plugin": "git", "source": "runtime-smoke",
                "config": json.dumps({"remote": "file:///smoke/repo", "include": ["*.md"],
                                      "url_template": "https://example.invalid/{path}"}), "schedule": "0 * * * *"
            }})

            def git_ingested():
                connection = graphql("{ connections { runs(limit: 1) { status error } } }")["connections"][0]
                assert connection["runs"], connection
                latest = connection["runs"][0]
                if latest["status"] in ("FAILED", "LOST"):
                    raise RuntimeError(latest)
                assert latest["status"] == "SUCCEEDED", latest
                result = graphql('{ search(input: {q: "ferretsmokevalidation", mode: KEYWORD}) { total } }')
                assert result["search"]["total"] == 1, result

            eventually(git_ingested)
            response = request(frontend + "/")
            assert "no-store" in response.headers["Cache-Control"]
            html = response.read().decode()
            assert "<html" in html
            asset = re.search(r'(/_next/static/[^" ]+\.js)', html)
            assert asset, "No static JavaScript asset in frontend export"
            response = request(frontend + asset.group(1))
            assert "immutable" in response.headers["Cache-Control"]
            try:
                request(frontend + "/not-a-ferret-page")
                raise AssertionError("Unknown frontend route did not return 404")
            except urllib.error.HTTPError as error:
                assert error.code == 404, error
            for service in ("server", "plugins", "frontend"):
                container = run(*compose, "ps", "-q", service)
                config = json.loads(run("docker", "inspect", container))[0]
                assert config["HostConfig"]["ReadonlyRootfs"], service
                assert config["Config"]["User"] == "65532:65532", service
                assert config["State"]["Running"], service
            print(f"PASS {expected}: server health, login, Git ingestion/search, frontend/static/404, non-root/read-only runtime")
        except BaseException:
            subprocess.run([*compose, "logs", "--no-color"], check=False)
            raise
        finally:
            subprocess.run([*compose, "down", "--volumes", "--remove-orphans"], check=True)


if __name__ == "__main__":
    main()
