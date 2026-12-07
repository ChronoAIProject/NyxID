#!/usr/bin/env python3
"""Run the core browser journey against a newly started NyxID and MongoDB.

The runner accepts only a local backend executable, allocates its own ports
and credentials, and never reads the normal development .env file.
"""

import argparse
import contextlib
import http.server
import os
from pathlib import Path
import secrets
import signal
import socket
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid


FRONTEND = Path(__file__).resolve().parents[1]
ROOT = FRONTEND.parent


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def wait_http(url, process, timeout=180):
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"Server exited ({process.returncode}) before {url} became ready")
        try:
            with opener.open(url, timeout=2) as response:
                if response.status == 200 and process.poll() is None:
                    return
        except (OSError, urllib.error.URLError):
            pass
        time.sleep(1)
    raise RuntimeError(f"Timed out waiting for {url}")


def stop(process):
    # npm and Vite run in one private process group; clean up their children
    # too, including when Playwright or readiness fails.
    with contextlib.suppress(ProcessLookupError):
        os.killpg(process.pid, signal.SIGTERM)
    try:
        process.wait(timeout=30)
    except subprocess.TimeoutExpired:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGKILL)
        process.wait()


def start(stack, argv, cwd, env, log):
    stream = stack.enter_context(log.open("w"))
    process = subprocess.Popen(
        argv, cwd=cwd, env=env, stdout=stream, stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    stack.callback(stop, process)
    return process


class LocalService(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b'{"service":"core-e2e"}')

    def log_message(self, *_args):
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--backend", type=Path, default=ROOT / "target/debug/nyxid-server")
    args = parser.parse_args()
    backend = args.backend.resolve()
    if not backend.is_file():
        parser.error("Build the backend with cargo build --locked -p nyxid --bin nyxid-server first")
    # Vite loads these automatically. Require a clean worktree so an unrelated
    # local preview cannot supply a hosted API or template origin.
    for name in (".env", ".env.local", ".env.core-e2e", ".env.core-e2e.local"):
        if (FRONTEND / name).exists():
            parser.error(f"Use a clean frontend worktree without {name}")

    env = {key: os.environ[key] for key in (
        "PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "CI", "PLAYWRIGHT_BROWSERS_PATH",
        "RUST_MIN_STACK",
    ) if key in os.environ}
    run_id = uuid.uuid4().hex
    results = FRONTEND / "test-results" / "core-backend" / run_id
    results.mkdir(parents=True)
    container = f"nyxid-core-e2e-{run_id}"
    # Do not use a remotely configured Docker daemon.
    docker_host = subprocess.check_output(
        ["docker", "context", "inspect", "--format", "{{.Endpoints.docker.Host}}"],
        text=True, env=env,
    ).strip()
    if not docker_host.startswith("unix://"):
        parser.error("Core E2E requires a local Docker daemon")
    print(f"Core E2E diagnostics: {results}", flush=True)

    def docker(*argv, **kwargs):
        return subprocess.run(["docker", *argv], env=env, check=True, **kwargs)

    with tempfile.TemporaryDirectory(prefix="nyxid-core-e2e-") as temporary:
        work = Path(temporary)
        with contextlib.ExitStack() as stack:
            docker(
                "run", "--rm", "-d", "--name", container,
                "-p", "127.0.0.1::27017",
                "--tmpfs", "/data/db", "--tmpfs", "/data/configdb",
                "mongo:8.0", "--replSet", "rs0", "--bind_ip_all",
                stdout=subprocess.DEVNULL,
            )

            def remove_mongo():
                with (results / "mongo.log").open("w") as log:
                    subprocess.run(["docker", "logs", container], env=env, stdout=log, stderr=subprocess.STDOUT)
                docker("rm", "-f", container, stdout=subprocess.DEVNULL)

            stack.callback(remove_mongo)
            for _ in range(90):
                ping = subprocess.run(
                    ["docker", "exec", container, "mongosh", "--quiet", "--eval", "db.adminCommand('ping').ok"],
                    env=env, capture_output=True,
                )
                if ping.returncode == 0 and ping.stdout.strip() == b"1":
                    break
                time.sleep(1)
            else:
                raise RuntimeError("MongoDB did not start")
            docker(
                "exec", container, "mongosh", "--quiet", "--eval",
                "rs.initiate({_id:'rs0',members:[{_id:0,host:'localhost:27017'}]})",
                stdout=subprocess.DEVNULL,
            )
            for _ in range(90):
                primary = subprocess.run(
                    ["docker", "exec", container, "mongosh", "--quiet", "--eval", "db.hello().isWritablePrimary"],
                    env=env, capture_output=True,
                )
                if primary.returncode == 0 and primary.stdout.strip() == b"true":
                    break
                time.sleep(1)
            else:
                raise RuntimeError("MongoDB did not become a writable replica-set primary")
            port_output = docker("port", container, "27017/tcp", capture_output=True, text=True).stdout.strip()
            db_port = int(port_output.rsplit(":", 1)[1])

            provider = stack.enter_context(http.server.ThreadingHTTPServer(("127.0.0.1", 0), LocalService))
            thread = threading.Thread(target=provider.serve_forever, daemon=True)
            thread.start()
            stack.callback(provider.shutdown)
            backend_port, internal_port, frontend_port = free_port(), free_port(), free_port()
            if len({backend_port, internal_port, frontend_port}) != 3:
                raise RuntimeError("Port allocation collided; rerun the harness")
            backend_origin = f"http://127.0.0.1:{backend_port}"
            frontend_origin = f"http://127.0.0.1:{frontend_port}"
            setup_secret = secrets.token_hex(32)
            subprocess.run(
                ["openssl", "genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:3072",
                 "-out", str(work / "private.pem")],
                check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            )
            subprocess.run(
                ["openssl", "pkey", "-in", str(work / "private.pem"), "-pubout", "-out", str(work / "public.pem")],
                check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            )
            backend_env = {
                **env,
                "DATABASE_URL": f"mongodb://127.0.0.1:{db_port}/nyxid_core_e2e?replicaSet=rs0&directConnection=true",
                "ENVIRONMENT": "development",
                "PORT": str(backend_port),
                "INTERNAL_BIND_ADDR": f"127.0.0.1:{internal_port}",
                "BASE_URL": backend_origin,
                "FRONTEND_URL": frontend_origin,
                "JWT_PRIVATE_KEY_PATH": str(work / "private.pem"),
                "JWT_PUBLIC_KEY_PATH": str(work / "public.pem"),
                "ENCRYPTION_KEY": secrets.token_hex(32),
                "NYXID_ADMIN_SETUP_SECRET": setup_secret,
                "EMAIL_AUTH_ENABLED": "true",
                "NYXID_PROXY_ALLOW_DEV_LOOPBACK": "true",
                "BILLING_ENABLED": "false",
                # Keep the real backend's tokio worker stack aligned with the
                # existing backend-test and browser-Sso CI harnesses. A caller
                # supplied value remains authoritative for local diagnostics.
                "RUST_MIN_STACK": env.get("RUST_MIN_STACK", "8388608"),
                "RUST_LOG": "info",
            }
            server = start(stack, [str(backend)], work, backend_env, results / "backend.log")
            wait_http(backend_origin + "/ready", server)
            web_env = {
                **env,
                "BACKEND_URL": backend_origin,
                "FRONTEND_URL": frontend_origin,
                "NYXID_PUBLIC_ORIGIN": frontend_origin,
            }
            vite = start(
                stack,
                ["npm", "run", "dev", "--", "--mode", "core-e2e", "--host", "127.0.0.1",
                 "--port", str(frontend_port), "--strictPort"],
                FRONTEND, web_env, results / "vite.log",
            )
            wait_http(frontend_origin, vite)
            test_env = {
                **web_env,
                "NYXID_CORE_E2E_ORIGIN": frontend_origin,
                "NYXID_CORE_E2E_SETUP_SECRET": setup_secret,
                "NYXID_CORE_E2E_ENDPOINT": f"http://127.0.0.1:{provider.server_port}",
                "NYXID_CORE_E2E_RESULTS": str(results / "playwright"),
            }
            browser = subprocess.Popen(
                ["npm", "run", "test:e2e", "--", "--config", "e2e-local/playwright.config.ts"],
                cwd=FRONTEND, env=test_env, start_new_session=True,
            )
            stack.callback(stop, browser)
            return browser.wait()


if __name__ == "__main__":
    def interrupted(_signal, _frame):
        raise SystemExit(130)

    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    raise SystemExit(main())
