#!/usr/bin/env python3
"""Headless Linux server-mode rehearsal.

This fixture runs the real built artifact under real supervisord and Nginx with
isolated XDG account directories and local test TLS. It exercises the public CV,
admin authentication/CSRF/cookies, private WSS subscription/revocation, a
scheduled source with no admin session, a >100 MB workspace transfer with a
dropped response, a real staged update to a second build, a candidate that
cannot run before migration (offline CLI recovery), and an interrupted
post-migration update (automatic rollback refuses; offline CLI restores the
verified snapshot while preserving the failed database).
"""

from __future__ import annotations

import argparse
import hashlib
import hmac
import html
import json
import os
import pty
import re
import select
import shutil
import socket
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
import urllib.parse
import zipfile
from pathlib import Path
from typing import Optional

sys.path.insert(0, str(Path(__file__).resolve().parent))
from http_ws import HttpClient, HttpResponse, WebSocket  # noqa: E402

HOST = "cv.test"
ORIGIN = f"https://{HOST}"
BROWSER_HOST = "browser.test"
PASSWORD = "rehearsal owner password 2026"
FIXTURE_HTML = "Rehearsal public summary 2026"
FIXTURE_NAME = "Rehearsal Applicant"


def check(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError(message)


def section(message: str) -> None:
    print(f"[rehearsal] {message}", flush=True)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def write_private(path: Path, data: bytes, mode: int = 0o600) -> None:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    temp = path.with_name(f".{path.name}.tmp-{os.getpid()}-{time.time_ns()}")
    with temp.open("wb") as handle:
        handle.write(data)
        handle.flush()
        os.fsync(handle.fileno())
    os.chmod(temp, mode)
    os.replace(temp, path)


def run(
    args: list[str],
    *,
    env: Optional[dict[str, str]] = None,
    timeout: int = 60,
    cwd: Optional[Path] = None,
) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(
        args,
        env=env,
        cwd=str(cwd) if cwd else None,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
        check=False,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"command failed ({result.returncode}): {' '.join(args[:4])}...\n"
            f"stdout: {result.stdout[-2000:]}\nstderr: {result.stderr[-2000:]}"
        )
    return result


def wait_until(predicate, timeout: float, message: str, interval: float = 0.1):
    deadline = time.monotonic() + timeout
    last_error: Optional[Exception] = None
    while time.monotonic() < deadline:
        try:
            value = predicate()
            if value:
                return value
        except Exception as exc:  # noqa: BLE001 - diagnostic retry loop
            last_error = exc
        time.sleep(interval)
    suffix = f" (last error: {last_error})" if last_error else ""
    raise RuntimeError(f"timed out after {timeout}s: {message}{suffix}")


class Rehearsal:
    def __init__(
        self,
        *,
        fixture_dir: Path,
        artifact: Path,
        next_artifact: Path,
        next_version: str,
        slug: str,
    ) -> None:
        self.fixture_dir = fixture_dir
        self.artifact = artifact
        self.next_artifact = next_artifact
        self.next_version = next_version
        self.slug = slug
        self.arch = os.uname().machine
        if self.arch == "x86_64":
            self.asset_name = "cv-linux-x64"
        elif self.arch in ("aarch64", "arm64"):
            self.asset_name = "cv-linux-arm64"
        else:
            raise RuntimeError(f"unsupported rehearsal architecture: {self.arch}")
        self.root = Path(tempfile.mkdtemp(prefix="cv-server-rehearsal."))
        os.chmod(self.root, 0o700)
        self.home = self.root / "home"
        self.xdg_config = self.root / "xdg-config"
        self.xdg_data = self.root / "xdg-data"
        self.xdg_cache = self.root / "xdg-cache"
        self.xdg_state = self.root / "xdg-state"
        self.config = self.xdg_config / "cv"
        self.data = self.xdg_data / "cv"
        self.cache = self.xdg_cache / "cv"
        self.logs = self.xdg_state / "cv" / "logs"
        self.tmp = self.root / "tmp"
        self.app_dir = self.root / "app"
        self.exe = self.app_dir / "cv"
        self.next_copy = self.root / "next-artifact"
        self.first_copy = self.root / "first-artifact"
        self.ca_cert = self.root / "certs/ca.crt"
        self.server_cert = self.root / "certs/server.crt"
        self.server_key = self.root / "certs/server.key"
        self.nginx_conf = self.root / "nginx.conf"
        self.supervisord_conf = self.root / "supervisord.conf"
        self.nginx_proc: Optional[subprocess.Popen] = None
        self.fake_proc: Optional[subprocess.Popen] = None
        self.supervisord_proc: Optional[subprocess.Popen] = None
        self.client: Optional[HttpClient] = None
        self.first_version: Optional[str] = None
        self.next_version_confirmed: Optional[str] = None
        self.workspace_zip = self.root / "workspace-export.zip"
        self.success = False

    # ---- environment / process helpers ---------------------------------

    def cli_env(self) -> dict[str, str]:
        return {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(self.home),
            "XDG_CONFIG_HOME": str(self.xdg_config),
            "XDG_DATA_HOME": str(self.xdg_data),
            "XDG_CACHE_HOME": str(self.xdg_cache),
            "XDG_STATE_HOME": str(self.xdg_state),
            "TMPDIR": str(self.tmp),
            "LANG": "C.UTF-8",
            "LC_ALL": "C.UTF-8",
        }

    def dirs(self) -> None:
        for path in (
            self.home,
            self.xdg_config,
            self.xdg_data,
            self.xdg_cache,
            self.xdg_state,
            self.config,
            self.data,
            self.cache,
            self.logs,
            self.tmp,
            self.app_dir,
            self.root / "certs",
            self.root / "logs",
            self.root / "nginx",
            self.root / "nginx/client_body",
            self.root / "nginx/proxy",
            self.root / "nginx/fastcgi",
            self.root / "nginx/uwsgi",
            self.root / "nginx/scgi",
        ):
            path.mkdir(parents=True, exist_ok=True)
            os.chmod(path, 0o700)

    def supervisorctl(self, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
        result = subprocess.run(
            ["supervisorctl", "-c", str(self.supervisord_conf), *args],
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=30,
            check=False,
        )
        if check and result.returncode != 0:
            raise RuntimeError(f"supervisorctl {' '.join(args)} failed: {result.stdout} {result.stderr}")
        return result

    def cv_pid(self) -> Optional[int]:
        result = self.supervisorctl("pid", "cv-server", check=False)
        text = result.stdout.strip()
        if result.returncode == 0 and text.isdigit():
            return int(text)
        return None

    def supervisord_pid(self) -> Optional[int]:
        pid_file = self.root / "supervisord.pid"
        for _ in range(50):
            try:
                text = pid_file.read_text().strip()
                if text.isdigit():
                    return int(text)
            except OSError:
                pass
            time.sleep(0.05)
        return None

    def stop_process(self, proc: Optional[subprocess.Popen]) -> None:
        if proc is None:
            return
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)

    def stop_supervisord(self) -> None:
        if self.supervisord_proc is not None and self.supervisord_proc.poll() is None:
            self.supervisorctl("shutdown", check=False)
            try:
                self.supervisord_proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                self.supervisord_proc.kill()
                self.supervisord_proc.wait(timeout=5)
        self.supervisord_proc = None

    def start_nginx(self) -> None:
        sec = 1024
        # CA
        run(
            [
                "openssl",
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "2",
                "-subj",
                "/CN=CV Server Rehearsal Test CA",
                "-addext",
                "basicConstraints=critical,CA:TRUE",
                "-addext",
                "keyUsage=critical,keyCertSign,cRLSign",
                "-addext",
                "subjectKeyIdentifier=hash",
                "-keyout",
                str(self.root / "certs/ca.key"),
                "-out",
                str(self.ca_cert),
            ]
        )
        os.chmod(self.root / "certs/ca.key", 0o600)
        run(
            [
                "openssl",
                "req",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-subj",
                f"/CN={HOST}",
                "-keyout",
                str(self.server_key),
                "-out",
                str(self.root / "certs/server.csr"),
            ]
        )
        os.chmod(self.server_key, 0o600)
        ext = self.root / "certs/server.ext"
        ext.write_text(
            f"subjectAltName=DNS:{HOST},DNS:{BROWSER_HOST}\n"
            "basicConstraints=CA:FALSE\n"
            "keyUsage=digitalSignature,keyEncipherment\n"
            "extendedKeyUsage=serverAuth\n"
            "authorityKeyIdentifier=keyid,issuer\n"
            "subjectKeyIdentifier=hash\n"
        )
        run(
            [
                "openssl",
                "x509",
                "-req",
                "-in",
                str(self.root / "certs/server.csr"),
                "-CA",
                str(self.ca_cert),
                "-CAkey",
                str(self.root / "certs/ca.key"),
                "-CAcreateserial",
                "-out",
                str(self.server_cert),
                "-days",
                "2",
                "-extfile",
                str(ext),
            ]
        )
        os.chmod(self.server_cert, 0o644)
        template = (self.fixture_dir / "nginx.conf.in").read_text()
        conf = (
            template.replace("@ROOT@", str(self.root))
            .replace("@CERT@", str(self.server_cert))
            .replace("@KEY@", str(self.server_key))
        )
        self.nginx_conf.write_text(conf)
        run(["nginx", "-t", "-c", str(self.nginx_conf), "-p", str(self.root)])
        stdout = open(self.root / "logs/nginx.out.log", "ab")
        self.nginx_proc = subprocess.Popen(
            ["nginx", "-c", str(self.nginx_conf), "-p", str(self.root), "-g", "daemon off;"],
            stdout=stdout,
            stderr=subprocess.STDOUT,
            stdin=subprocess.DEVNULL,
        )
        wait_until(lambda: self.port_open(443), 15, "Nginx listening on loopback 443")

    def port_open(self, port: int) -> bool:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.5):
                return True
        except OSError:
            return False

    def start_fake_site(self) -> None:
        log = open(self.root / "logs/fake-site.log", "ab")
        self.fake_proc = subprocess.Popen(
            [
                "python3",
                "-m",
                "http.server",
                "18080",
                "--bind",
                "127.0.0.1",
                "--directory",
                str(self.fixture_dir / "fake-site"),
            ],
            stdout=log,
            stderr=subprocess.STDOUT,
            stdin=subprocess.DEVNULL,
        )
        wait_until(lambda: self.port_open(18080), 10, "fake site fixture listening")

    def render_supervisord(self) -> None:
        template = (self.fixture_dir / "supervisord.conf.in").read_text()
        conf = (
            template.replace("@ROOT@", str(self.root))
            .replace("@HOME@", str(self.home))
            .replace("@XDG_CONFIG_HOME@", str(self.xdg_config))
            .replace("@XDG_DATA_HOME@", str(self.xdg_data))
            .replace("@XDG_CACHE_HOME@", str(self.xdg_cache))
            .replace("@XDG_STATE_HOME@", str(self.xdg_state))
            .replace("@BINARY@", str(self.exe))
            .replace("@PATH@", os.environ.get("PATH", "/usr/bin:/bin"))
        )
        self.supervisord_conf.write_text(conf)
        os.chmod(self.supervisord_conf, 0o600)

    def start_supervisord(self) -> None:
        log = open(self.root / "logs/supervisord.out.log", "ab")
        env = self.cli_env()
        self.supervisord_proc = subprocess.Popen(
            ["supervisord", "-n", "-c", str(self.supervisord_conf)],
            stdout=log,
            stderr=subprocess.STDOUT,
            stdin=subprocess.DEVNULL,
            env=env,
        )
        wait_until(lambda: self.supervisord_proc and self.supervisord_proc.poll() is None, 10, "supervisord started")
        wait_until(lambda: self.cv_pid() is not None, 20, "cv-server pid visible to supervisorctl")

    # ---- bootstrap / state ---------------------------------------------

    def install_artifacts(self) -> None:
        shutil.copy2(self.artifact, self.first_copy)
        os.chmod(self.first_copy, 0o700)
        shutil.copy2(self.artifact, self.exe)
        os.chmod(self.exe, 0o700)
        shutil.copy2(self.next_artifact, self.next_copy)
        os.chmod(self.next_copy, 0o700)
        check(sha256_file(self.exe) == sha256_file(self.first_copy), "installed artifact matches first copy")
        check(sha256_file(self.next_copy) != sha256_file(self.first_copy), "second artifact differs from first")

    def set_password_pty(self) -> None:
        master, slave = pty.openpty()
        proc = subprocess.Popen(
            [str(self.exe), "--server", "--set-password"],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env=self.cli_env(),
            close_fds=True,
        )
        os.close(slave)
        buffer = ""
        sent = 0
        deadline = time.monotonic() + 45
        try:
            while proc.poll() is None:
                if time.monotonic() > deadline:
                    proc.kill()
                    raise RuntimeError("enrollment prompt timed out")
                ready, _, _ = select.select([master], [], [], 0.1)
                if not ready:
                    continue
                try:
                    data = os.read(master, 4096)
                except OSError:
                    break
                if not data:
                    break
                buffer += data.decode("utf-8", "replace")
                if sent == 0 and "Server owner password:" in buffer:
                    os.write(master, (PASSWORD + "\n").encode())
                    sent = 1
                    buffer = ""
                elif sent == 1 and "Confirm server owner password:" in buffer:
                    os.write(master, (PASSWORD + "\n").encode())
                    sent = 2
                    buffer = ""
            status = proc.wait(timeout=10)
            if status != 0:
                raise RuntimeError(f"offline enrollment failed with exit {status}: {buffer[-1000:]}")
            if sent != 2:
                raise RuntimeError("offline enrollment prompts were not observed")
        finally:
            os.close(master)

    def seed_database_and_files(self) -> None:
        conn = sqlite3.connect(str(self.data / "database.sqlite"), timeout=30)
        try:
            owner = conn.execute("SELECT user_id FROM local_workspaces WHERE id = 1").fetchone()
            check(owner is not None, "offline enrollment created local owner workspace")
            owner_id = int(owner[0])
            enabled, sessions = conn.execute(
                "SELECT password_enabled, (SELECT COUNT(*) FROM sessions WHERE user_id IS NOT NULL) "
                "FROM local_workspaces WHERE id = 1"
            ).fetchone()
            check(enabled == 1, "offline enrollment enabled server password protection")
            check(sessions == 0, "offline enrollment created no owner session")
            existing = conn.execute("SELECT COUNT(*) FROM cvs WHERE status = 1").fetchone()[0]
            if existing == 0:
                conn.execute(
                    """INSERT INTO cvs
                    (cv_type, profile_name, full_name, role, location, linkedin_url, github_url, summary,
                     work_history, skills, projects, education, certificates, status, pipeline_id, created_at, updated_at)
                    VALUES ('full_stack_developer', 'Rehearsal profile', ?, 'Rust Engineer', 'Remote', '', '',
                            ?, '[]', '[]', '[]', '[]', '[]', 1, NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00')""",
                    (FIXTURE_NAME, FIXTURE_HTML),
                )
            conn.commit()
        finally:
            conn.close()
        media = self.data / "intro_media"
        media.mkdir(mode=0o700, parents=True, exist_ok=True)
        os.chmod(media, 0o700)
        media_file = media / "intro.mp4"
        chunk = os.urandom(1024 * 1024)
        with media_file.open("wb") as handle:
            for index in range(105):
                handle.write(chunk if index % 2 == 0 else chunk[::-1])
        os.chmod(media_file, 0o600)
        profile = self.data / "browser-profile"
        profile.mkdir(mode=0o700, parents=True, exist_ok=True)
        os.chmod(profile, 0o700)
        write_private(profile / "keep.marker", b"rehearsal-profile-preserved\n", 0o600)

    def client_for_nginx(self) -> HttpClient:
        return HttpClient(host=HOST, port=443, tls=True, cafile=str(self.ca_cert))

    def wait_ready(self, client: Optional[HttpClient] = None, timeout: float = 60) -> None:
        http = client or self.client_for_nginx()

        def ready() -> bool:
            if not self.port_open(49737) or not self.port_open(49738):
                return False
            try:
                from http_ws import HttpClient as LocalClient

                local = LocalClient(host=HOST, port=443, tls=True, cafile=str(self.ca_cert))
                response = local.request("GET", "/")
                if response is None or response.status != 200:
                    return False
                text = response.text
                if FIXTURE_NAME not in text and FIXTURE_HTML not in text:
                    return False
            except Exception:  # noqa: BLE001
                return False
            active = self.config / "active-generation"
            if not active.is_file():
                return False
            generation = active.read_text().strip()
            status = self.config / "generations" / generation / "status.json"
            if not status.is_file():
                return False
            try:
                status = json.loads(status.read_text())
            except (OSError, ValueError):
                return False
            running = {
                service.get("name")
                for service in status.get("services", [])
                if service.get("running") is True
            }
            return running == {"reverb", "http", "queue", "scheduler"}

        wait_until(ready, timeout, "server ready with running services and public CV")

    def curl(self, *args: str, expect_status: int = 200) -> str:
        return run(
            [
                "curl",
                "--silent",
                "--show-error",
                "--cacert",
                str(self.ca_cert),
                "--resolve",
                f"{HOST}:443:127.0.0.1",
                "--resolve",
                f"{BROWSER_HOST}:443:127.0.0.1",
                *args,
            ],
            timeout=30,
        ).stdout

    # ---- assertions -----------------------------------------------------

    def check_public_and_host_boundary(self) -> None:
        section("public CV/PDF/media and ingress boundary")
        html_body = self.curl(f"{ORIGIN}/")
        check(FIXTURE_NAME in html_body and FIXTURE_HTML in html_body, "public CV renders seeded profile")
        headers = self.curl("-D", "-", "-o", "/dev/null", f"{ORIGIN}/")
        check("200" in headers.splitlines()[0], "public CV returns HTTP 200")
        check("set-cookie:" not in headers.lower(), "public CV is cookie-free")

        pdf_headers = self.curl("-D", "-", "-o", str(self.root / "public.pdf"), f"{ORIGIN}/cv.pdf")
        check("200" in pdf_headers.splitlines()[0], "public PDF returns 200")
        check("cache-control:" in pdf_headers.lower() and "no-store" in pdf_headers.lower(), "public PDF is no-store")
        check((self.root / "public.pdf").read_bytes().startswith(b"%PDF"), "public PDF bytes are a PDF")

        range_headers = self.curl(
            "-r",
            "0-31",
            "-D",
            "-",
            "-o",
            str(self.root / "media-range.bin"),
            f"{ORIGIN}/intro.mp4",
        )
        check(
            "206" in range_headers.splitlines()[0] or "200" in range_headers.splitlines()[0],
            "public intro media is served",
        )
        check((self.root / "media-range.bin").stat().st_size == 32, "public intro media range bytes match")

        # Unauthenticated admin redirects to login; internal/non-public paths are not exposed.
        unauth = self.curl("-D", "-", "-o", "/dev/null", f"{ORIGIN}/admin")
        check("302" in unauth.splitlines()[0] and "/admin/login" in unauth, "admin requires login")
        login_page = self.curl(f"{ORIGIN}/admin/login")
        check("Inertia" in login_page or "admin/Login" in login_page or "data-page" in login_page, "login page renders")
        for path in ("/local/boot-proof", "/local/launch", "/api/version", "/up"):
            response = self.curl("-D", "-", "-o", "/dev/null", f"{ORIGIN}{path}")
            check(
                response.splitlines()[0].split()[1] == "404"
                or response.splitlines()[0].split()[1] == "302",
                f"{path} is not exposed",
            )

        # Nginx strips hostile forwarding headers and uses the canonical Host.
        stripped = self.curl(
            "-H",
            "X-Forwarded-For: 8.8.8.8",
            "-H",
            "X-Forwarded-Proto: http",
            "-H",
            "X-Forwarded-Host: evil.test",
            "-H",
            "Forwarded: for=8.8.8.8",
            "-H",
            "CF-Connecting-IP: 198.51.100.77",
            "-D",
            "-",
            "-o",
            "/dev/null",
            f"{ORIGIN}/admin",
        )
        check("302" in stripped.splitlines()[0] and "/admin/login" in stripped, "Nginx canonicalizes forwarding headers")
        evil = run(
            [
                "curl",
                "--silent",
                "--insecure",
                "--resolve",
                "evil.test:443:127.0.0.1",
                "-D",
                "-",
                "-o",
                "/dev/null",
                "https://evil.test/",
            ],
            timeout=20,
        ).stdout
        check("421" in evil.splitlines()[0], "wrong Host is rejected")

        # Direct-origin ingress rejects wrong Host and lacks forwarding headers.
        raw = HttpClient(host="cv.test", port=49737, tls=False)
        bad_host = raw.request(
            "GET",
            "/",
            headers={"Host": "evil.test", "X-Forwarded-Proto": "https", "X-Forwarded-For": "127.0.0.1"},
            use_cookies=False,
        )
        check(bad_host is not None and bad_host.status in (400, 403), "direct origin rejects wrong Host")
        missing = raw.request("GET", "/", headers={"Host": "cv.test"}, use_cookies=False)
        check(missing is not None and missing.status in (400, 403, 503), "direct origin rejects missing ingress")

        # Forged CF-Connecting-IP must not change the direct-origin limiter key.
        direct = HttpClient(host="cv.test", port=49737, tls=False)
        direct_page = direct.request(
            "GET",
            "/admin/login",
            headers={"X-Forwarded-Proto": "https", "X-Forwarded-For": "203.0.113.10"},
        )
        check(direct_page is not None and direct_page.status == 200, "direct origin login reachable")
        for index in range(6):
            response = direct.request(
                "POST",
                "/admin/login",
                headers={
                    "X-Forwarded-Proto": "https",
                    "X-Forwarded-For": "203.0.113.10",
                    "CF-Connecting-IP": f"198.51.100.{index + 1}",
                    "Origin": ORIGIN,
                    "Referer": f"{ORIGIN}/admin/login",
                    "Content-Type": "application/x-www-form-urlencoded",
                    "Accept": "application/json",
                    **direct.xsrf_header(),
                },
                body=urllib.parse.urlencode({"password": "wrong-password-rehearsal"}).encode(),
            )
            check(response is not None, "direct login response")
            if index < 5:
                check(response.status in (302, 422), f"wrong password attempt {index + 1} denied generically: {response.status}")
            else:
                check(response.status == 429, "forged CF-Connecting-IP cannot bypass limiter key")
        section("direct-origin forged CF-Connecting-IP limiter check passed")

    def login(self, client: HttpClient) -> str:
        page = client.request("GET", "/admin/login")
        check(page is not None and page.status == 200, "login page loads")
        cookie_headers = page.headers_named("set-cookie")
        check(any("__Host-cv_" in value for value in cookie_headers), "session cookie uses __Host- prefix")
        session_cookie = next(value for value in cookie_headers if "__Host-cv_" in value)
        check("Secure" in session_cookie, "session cookie Secure")
        check("HttpOnly" in session_cookie, "session cookie HttpOnly")
        check("SameSite=Strict" in session_cookie, "session cookie SameSite=Strict")
        check("Path=/" in session_cookie, "session cookie Path=/")
        check("XSRF-TOKEN=" in client.cookies.get("XSRF-TOKEN", "") or "XSRF-TOKEN" in client.cookies, "CSRF cookie set")
        check(client.cookies.get("XSRF-TOKEN"), "CSRF token present")

        # Cross-origin mutation is rejected before authentication.
        cross = client.clone()
        cross_page = cross.request("GET", "/admin/login")
        check(cross_page is not None and cross_page.status == 200, "cross-origin fixture loads")
        blocked = cross.post_form(
            "/admin/login",
            {"password": PASSWORD},
            headers={"Origin": "https://evil.test", **cross.xsrf_header()},
        )
        check(blocked.status == 403, "cross-origin login mutation rejected")

        response = client.post_form(
            "/admin/login",
            {"password": PASSWORD},
            headers={**client.xsrf_header(), "Referer": f"{ORIGIN}/admin/login"},
        )
        check(response.status in (302, 303), f"password login accepted (got {response.status})")
        check("/admin" in response.header("location") and "login" not in response.header("location"), "login redirects to admin")
        check(PASSWORD not in response.text, "password is not echoed")
        admin = client.request("GET", "/admin", headers={"Accept": "text/html"})
        check(admin is not None and admin.status == 200, "authenticated admin loads")
        page_html = html.unescape(admin.text)
        match = re.search(r'"realtime_audience"\s*:\s*"([0-9a-f]{32})"', page_html)
        check(match is not None, "authenticated admin exposes opaque realtime audience")
        audience = match.group(1)
        check("serverMode" in page_html, "serverMode shared prop present")
        check("browser.test" in page_html, "validated remote browser URL prop present")
        self.audience = audience
        self.admin_client = client
        return audience

    def check_workspace_transfer(self) -> None:
        section("workspace transfer >100 MB with dropped response")
        client = self.admin_client
        begin = client.post_json(
            "/admin/workspace-transfers",
            {"kind": "export", "current_password": PASSWORD},
            headers={"Referer": f"{ORIGIN}/admin/settings"},
        )
        check(begin.status == 202, f"export begin accepted (got {begin.status}: {begin.text})")
        export_id = begin.json()["id"]

        def export_ready():
            response = client.request(
                "GET",
                f"/admin/workspace-transfers/{export_id}",
                headers={"Accept": "application/json"},
            )
            check(response is not None and response.status == 200, "export status readable")
            view = response.json()
            if view.get("state") == "ready":
                return view
            check(view.get("state") in ("preparing", "uploading"), f"export state progressing: {view}")
            return None

        view = wait_until(export_ready, 90, "workspace export helper reaches ready")
        check(view["size"] > 100 * 1024 * 1024, "workspace archive is larger than 100 MB")
        export_headers = {
            "Accept": "application/zip",
        }
        headers_probe = client.request("GET", f"/admin/workspace-transfers/{export_id}", headers={"Accept": "application/json"})
        check(headers_probe is not None and "workspace-transfer" not in headers_probe.text, "transfer view has no paths")
        download = client.download(f"/admin/workspace-transfers/{export_id}/download", str(self.workspace_zip))
        check(download.status == 200, f"workspace download succeeds (got {download.status})")
        check("private" in download.header("cache-control") and "no-store" in download.header("cache-control"), "download no-store")
        check("attachment" in download.header("content-disposition"), "download is attachment")
        check(
            re.search(r"cv-workspace-\d{4}-\d{2}-\d{2}\.zip", download.header("content-disposition")) is not None,
            "download canonical filename",
        )
        check(self.workspace_zip.stat().st_size == view["size"], "download byte count matches ready view")
        with zipfile.ZipFile(self.workspace_zip) as archive:
            names = set(archive.namelist())
            check("files/intro_media/intro.mp4" in names, "workspace archive contains seeded media")
            check(not any("browser-profile" in name or "secrets" in name for name in names), "archive excludes secrets/profile")
            check(archive.testzip() is None, "workspace archive passes zip CRC check")
        delete_export = client.request(
            "DELETE",
            f"/admin/workspace-transfers/{export_id}",
            headers={
                "Accept": "application/json",
                "Origin": ORIGIN,
                **client.xsrf_header(),
            },
        )
        check(delete_export is not None and delete_export.status == 204, "ready export delete succeeds")

        # Import the same >100 MB archive, dropping one response mid-upload.
        size = self.workspace_zip.stat().st_size
        begin_import = client.post_json(
            "/admin/workspace-transfers",
            {"kind": "import", "size": size},
            headers={"Referer": f"{ORIGIN}/admin/settings"},
        )
        check(begin_import.status == 202, f"import begin accepted (got {begin_import.status})")
        import_id = begin_import.json()["id"]
        chunk_size = 8 * 1024 * 1024
        offset = 0
        dropped = False
        upload_data = self.workspace_zip.read_bytes()
        while offset < size:
            chunk = upload_data[offset : offset + chunk_size]
            drop_this = not dropped
            response = client.post_multipart(
                f"/admin/workspace-transfers/{import_id}/chunks",
                {"offset": str(offset)},
                "chunk",
                "workspace.zip",
                chunk,
                headers={"Referer": f"{ORIGIN}/admin/settings"},
                drop_response=drop_this,
            )
            if drop_this:
                dropped = True
                time.sleep(1.0)
                probe = client.request(
                    "GET",
                    f"/admin/workspace-transfers/{import_id}",
                    headers={"Accept": "application/json"},
                )
                check(probe is not None and probe.status == 200, "status readable after dropped response")
                view = probe.json()
                check(view["state"] in ("uploading", "inspecting"), f"upload state after drop: {view}")
                offset = int(view["offset"])
                if view["state"] == "inspecting":
                    break
                continue
            check(response is not None, "chunk response")
            if response.status not in (200, 202):
                raise RuntimeError(f"chunk upload at {offset} failed: {response.status} {response.text}")
            view = response.json()
            check(int(view["offset"]) == min(offset + len(chunk), size), "chunk offset advanced exactly")
            offset = int(view["offset"])
            if view.get("state") == "inspecting":
                break

        def import_ready():
            response = client.request(
                "GET",
                f"/admin/workspace-transfers/{import_id}",
                headers={"Accept": "application/json"},
            )
            check(response is not None and response.status == 200, "import status readable")
            view = response.json()
            if view.get("state") == "ready":
                return view
            check(view.get("state") in ("inspecting", "uploading"), f"import state progressing: {view}")
            return None

        import_view = wait_until(import_ready, 120, "import inspection reaches ready")
        check(import_view["size"] == size, "import ready size matches source archive")
        preview = client.request(
            "GET",
            "/admin/service-actions/restore-preview",
            headers={"Accept": "application/json"},
        )
        check(preview is not None and preview.status == 200, f"restore preview available: {preview.text if preview else ''}")
        preview_json = preview.json()
        check(preview_json.get("id") and preview_json.get("digest"), "restore preview has safe id/digest")
        check(str(self.root) not in preview.text, "restore preview contains no path")
        # Clean up the ready import slot.
        delete = client.request(
            "DELETE",
            f"/admin/workspace-transfers/{import_id}",
            headers={
                "Accept": "application/json",
                "Origin": ORIGIN,
                **client.xsrf_header(),
            },
        )
        check(delete is not None and delete.status == 204, f"ready import delete succeeds: {delete.status if delete else None}")

    def check_realtime(self) -> None:
        section("private WSS subscription, reconnect and revocation")
        client = self.admin_client
        secrets = json.loads((self.config / "secrets.json").read_text())
        key = secrets["reverb_app_key"]
        secret = secrets["reverb_app_secret"]
        channel = f"private-server.scan-runs.{self.audience}"
        check(re.fullmatch(r"[A-Za-z0-9_-]+", key) is not None, "reverb app key is URL-safe")
        ws_url_path = f"/app/{key}?protocol=7&client=js&version=8.4.0"

        def open_socket():
            ws = WebSocket(client, ws_url_path)
            first_text = ws.recv_text(5.0)
            check(first_text is not None, "websocket connection established frame")
            first = json.loads(first_text)
            check(first.get("event") == "pusher:connection_established", f"connection event: {first}")
            data = json.loads(first["data"])
            return ws, data["socket_id"]

        def authorize(session_client: HttpClient, socket_id: str, channel_name: str) -> HttpResponse:
            return session_client.post_json(
                "/broadcasting/auth",
                {"socket_id": socket_id, "channel_name": channel_name},
                headers={"Referer": f"{ORIGIN}/admin", "Sec-Fetch-Site": "same-origin"},
            )

        ws_a, socket_a = open_socket()
        auth_a = authorize(client, socket_a, channel)
        check(auth_a.status == 200, f"broadcasting auth succeeds: {auth_a.status} {auth_a.text}")
        auth_payload = auth_a.json()
        expected_sig = hmac.new(
            secret.encode(), f"{socket_a}:{channel}".encode(), hashlib.sha256
        ).hexdigest()
        check(auth_payload["auth"] == f"{key}:{expected_sig}", "broadcasting auth signature matches")
        ws_a.send_text(json.dumps({"event": "pusher:subscribe", "data": {"auth": auth_payload["auth"], "channel": channel}}))
        subscribed = None
        for _ in range(10):
            text = ws_a.recv_text(5.0)
            check(text is not None, "subscription response")
            message = json.loads(text)
            if message.get("event") == "pusher_internal:subscription_succeeded":
                subscribed = message
                break
        check(subscribed is not None and subscribed.get("channel") == channel, "private channel subscription succeeds")

        # Bad channel/auth is denied.
        guessed = authorize(client, socket_a, "private-server.scan-runs." + "0" * 32)
        check(guessed.status == 403, "guessed audience is denied")
        no_csrf = client.post_json(
            "/broadcasting/auth",
            {"socket_id": socket_a, "channel_name": channel},
            headers={"Referer": f"{ORIGIN}/admin", "X-XSRF-TOKEN": "wrong"},
        )
        check(no_csrf.status in (403, 419), "wrong CSRF token is denied")

        # Reconnect with a fresh socket and the same live session.
        ws_b, socket_b = open_socket()
        auth_b = authorize(client, socket_b, channel)
        check(auth_b.status == 200, "reconnect auth succeeds")
        ws_b.send_text(
            json.dumps(
                {"event": "pusher:subscribe", "data": {"auth": auth_b.json()["auth"], "channel": channel}}
            )
        )
        reconnect_subscribed = None
        for _ in range(10):
            text = ws_b.recv_text(5.0)
            check(text is not None, "reconnect subscription response")
            message = json.loads(text)
            if message.get("event") == "pusher_internal:subscription_succeeded":
                reconnect_subscribed = message
                break
        check(reconnect_subscribed is not None, "reconnected socket subscribes")
        ws_a.close()

        old_client = client.clone()
        logout = client.post_form(
            "/admin/logout",
            {},
            headers={**client.xsrf_header(), "Referer": f"{ORIGIN}/admin"},
        )
        check(logout.status in (302, 303), f"logout redirects: {logout.status}")
        check("/admin/login" in logout.header("location"), "logout returns to login")
        old_admin = old_client.request("GET", "/admin", headers={"Accept": "text/html"})
        check(old_admin is not None and old_admin.status in (302, 303), "old session is revoked")
        denied = authorize(old_client, socket_b, channel)
        check(denied.status in (401, 403), f"old session broadcasting auth denied: {denied.status}")
        # The live socket might receive the non-sensitive LocalLock; no further subscription is granted.
        lock_frame = ws_b.recv_text(2.0)
        if lock_frame is not None:
            message = json.loads(lock_frame)
            check(message.get("event") == "LocalLock", f"unexpected frame after revocation: {message}")
        ws_b.close()

    def check_scheduled_source_without_session(self) -> None:
        section("scheduled source with no admin session")
        conn = sqlite3.connect(str(self.data / "database.sqlite"), timeout=30)
        try:
            sessions = conn.execute("SELECT COUNT(*) FROM sessions WHERE user_id IS NOT NULL").fetchone()[0]
            check(sessions == 0, "logout left no admin sessions")
            owner = conn.execute("SELECT user_id FROM local_workspaces WHERE id = 1").fetchone()[0]
            conn.execute("DELETE FROM scan_sources")
            conn.execute(
                """INSERT INTO scan_sources
                (user_id, url, enabled, kind, needs_browser, scan_interval_seconds, next_fetch_at, created_at, updated_at)
                VALUES (?, ?, 1, 'html', 0, 300, NULL, '2026-01-01 00:00:00', '2026-01-01 00:00:00')""",
                (owner, "http://127.0.0.1:18080/"),
            )
            conn.commit()
            source_id = conn.execute("SELECT id FROM scan_sources").fetchone()[0]
        finally:
            conn.close()

        deadline = time.monotonic() + 80
        observed = None
        while time.monotonic() < deadline:
            conn = sqlite3.connect(str(self.data / "database.sqlite"), timeout=30)
            try:
                row = conn.execute(
                    "SELECT last_fetched_at, last_error, fetching_since FROM scan_sources WHERE id = ?",
                    (source_id,),
                ).fetchone()
                if row and row[0] is not None:
                    observed = row
                    break
            finally:
                conn.close()
            time.sleep(0.5)
        check(observed is not None, "scheduler/queue processed the due source with no admin session")
        conn = sqlite3.connect(str(self.data / "database.sqlite"), timeout=30)
        try:
            sessions = conn.execute("SELECT COUNT(*) FROM sessions WHERE user_id IS NOT NULL").fetchone()[0]
            check(sessions == 0, "scheduled work ran with no admin session")
            conn.execute("DELETE FROM scan_sources")
            conn.commit()
        finally:
            conn.close()

    def login_again(self) -> None:
        client = self.client_for_nginx()
        self.login(client)

    def write_ready_update(self, stage_id: str, version: str, asset_bytes: bytes) -> str:
        check(len(stage_id) == 32 and all(c in "0123456789abcdef" for c in stage_id), "stage id shape")
        stage_dir = self.app_dir / f".cv-update-{stage_id}"
        stage_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        os.chmod(stage_dir, 0o700)
        asset = stage_dir / "asset"
        asset.write_bytes(asset_bytes)
        os.chmod(asset, 0o755)
        digest = hashlib.sha256(asset_bytes).digest()
        notice = {
            "version": version,
            "notes_url": f"https://github.com/{self.slug}/releases/tag/v{version}",
            "download_url": f"https://github.com/{self.slug}/releases/download/v{version}/{self.asset_name}",
        }
        state = {
            "version": 1,
            "last_attempt": int(time.time()),
            "notice": notice,
            "phase": {
                "ready": {
                    "id": stage_id,
                    "version": version,
                    "asset": self.asset_name,
                    "sha256": list(digest),
                }
            },
        }
        write_private(self.config / "updates.json", json.dumps(state).encode() + b"\n", 0o600)
        return sha256_bytes(asset_bytes)

    def install_via_http(self, version: str) -> HttpResponse:
        response = self.admin_client.post_json(
            "/admin/service-actions",
            {
                "action": "install-update",
                "update_version": version,
                "current_password": PASSWORD,
            },
            headers={"Referer": f"{ORIGIN}/admin/settings"},
        )
        check(response.status == 200, f"install action accepted (got {response.status}: {response.text})")
        return response

    def get_update(self, client: Optional[HttpClient] = None) -> dict:
        target = client or self.admin_client
        response = target.request("GET", "/admin/update", headers={"Accept": "application/json"})
        check(response is not None, "update status response")
        if response.status == 302:
            self.login_again()
            response = self.admin_client.request("GET", "/admin/update", headers={"Accept": "application/json"})
        check(
            response is not None and response.status == 200,
            f"update status readable: {response.status if response else None} "
            f"pid={self.cv_pid()} headers={response.headers[:6] if response else []} "
            f"body={response.text[:300] if response else ''}",
        )
        return response.json()

    def check_successful_update(self) -> None:
        section("successful update to second real binary under same supervisor PID")
        before = self.get_update()
        self.first_version = before["installed_version"]
        check(self.first_version != self.next_version, "next version must differ from installed version")
        cv_pid_before = self.cv_pid()
        supervisord_pid_before = self.supervisord_pid()
        check(cv_pid_before is not None and supervisord_pid_before is not None, "captured supervisor PIDs")

        next_bytes = self.next_copy.read_bytes()
        stage_id = hashlib.sha256(b"success-" + os.urandom(16)).hexdigest()[:32]
        self.write_ready_update(stage_id, self.next_version, next_bytes)
        self.install_via_http(self.next_version)

        def updated():
            view = self.get_update()
            if view.get("installed_version") == self.next_version:
                return view
            return None

        updated_view = wait_until(
            updated,
            float(os.environ.get("CV_REHEARSAL_UPDATE_TIMEOUT", "90")),
            "updated binary reports next version",
        )
        self.next_version_confirmed = self.next_version
        self.wait_ready()
        check(self.cv_pid() == cv_pid_before, "CV server supervisor PID unchanged across exec")
        check(self.supervisord_pid() == supervisord_pid_before, "external supervisord PID unchanged")
        public = self.curl(f"{ORIGIN}/")
        check(FIXTURE_NAME in public and FIXTURE_HTML in public, "seeded CV data survives update")
        check((self.data / "browser-profile/keep.marker").is_file(), "browser profile preserved across update")
        settings = json.loads((self.config / "settings.json").read_text())
        check(settings.get("scheduled_scans") is True, "scheduled scans setting preserved across update")
        wait_until(
            lambda: not (self.config / "server-update.json").exists(),
            20,
            "server update journal cleared after cleanup",
        )
        check(not (self.config / "server-update-resume.json").exists(), "save resume sidecar cleared")
        # Cleanup removes the update stage/recovery after confirmed startup.
        wait_until(
            lambda: not (self.app_dir / f".cv-update-{stage_id}").exists(),
            20,
            "successful update cleanup removes stage directory",
        )
        outcome = self.config / "server-maintenance.json"
        if outcome.is_file():
            text = outcome.read_text()
            check("update_installed" in text or "installed" in text, "sanitized update outcome recorded")
            check(str(self.root) not in text and PASSWORD not in text, "update outcome has no paths/secrets")

    def check_failed_candidate_recovery(self) -> None:
        section("crash-before-run candidate and offline recovery before migration")
        candidate_version = "9.9.9"
        script = b"#!/bin/sh\nexit 1\n"
        stage_id = hashlib.sha256(b"crash-" + os.urandom(16)).hexdigest()[:32]
        script_digest = self.write_ready_update(stage_id, candidate_version, script)
        self.install_via_http(candidate_version)

        # supervisord's bounded startretries must usher the exiting candidate to FATAL.
        def status_text() -> str:
            return self.supervisorctl("status", "cv-server", check=False).stdout

        wait_until(lambda: "FATAL" in status_text(), 35, "external Supervisor exhausts bounded retries")
        journal_path = self.config / "server-update.json"
        check(journal_path.is_file(), "journal survives pre-guard candidate death")
        journal = json.loads(journal_path.read_text())
        check(journal.get("step") == "replaced", f"candidate stopped before guard at Replaced: {journal.get('step')}")
        journal_before = journal_path.read_bytes()
        check(sha256_file(self.exe) == script_digest, "installed candidate is the exiting fixture")
        check((self.app_dir / f".cv-update-{stage_id}/previous").is_file(), "previous binary preserved")
        conn = sqlite3.connect(str(self.data / "database.sqlite"), timeout=30)
        try:
            row = conn.execute("SELECT full_name, summary FROM cvs WHERE status = 1").fetchone()
            check(row == (FIXTURE_NAME, FIXTURE_HTML), "failed candidate did not replace data")
        finally:
            conn.close()
        # Verify Supervisor did not destroy or rewrite the journal.
        check(journal_path.read_bytes() == journal_before, "journal untouched after bounded retries")

        self.stop_supervisord()
        previous = self.app_dir / f".cv-update-{stage_id}/previous"
        preview = run(
            [str(previous), "--server", "--recover-update"],
            env=self.cli_env(),
            timeout=60,
        )
        check("Step: replaced" in preview.stdout, f"preview reports Replaced: {preview.stdout}")
        check("Migration recorded: no" in preview.stdout, "preview reports no migration")
        check(sha256_file(self.exe) == script_digest, "preview never mutates installed binary")
        check(journal_path.read_bytes() == journal_before, "preview never mutates journal")
        recovered = run(
            [str(previous), "--server", "--recover-update", "--restore-data"],
            env=self.cli_env(),
            timeout=120,
        )
        check("recovered" in recovered.stdout.lower(), f"recovery reports success: {recovered.stdout}")
        check(sha256_file(self.exe) == sha256_file(self.next_copy), "previous real binary restored")
        check(not journal_path.exists(), "pre-guard recovery clears journal")
        check(not (self.config / "server-update-resume.json").exists(), "resume sidecar cleared by recovery")
        evidence = self.data / "backups/update" / stage_id / "recovery"
        candidates = list(evidence.glob("*/candidate"))
        check(any(sha256_file(path) == script_digest for path in candidates), "failed candidate preserved privately")
        self.start_supervisord()
        self.wait_ready()
        public = self.curl(f"{ORIGIN}/")
        check(FIXTURE_NAME in public and FIXTURE_HTML in public, "recovered server serves original data")
        view = self.get_update()
        check(view.get("installed_version") == self.next_version, "recovery restored the second real build")

    def check_migrating_recovery(self) -> None:
        section("post-migration interruption: automatic rollback refuses, offline CLI restores snapshot")
        self.stop_supervisord()
        # Current installed build (second real version) is the candidate; the
        # first real build is the preserved previous executable.
        candidate_bytes = self.exe.read_bytes()
        candidate_digest = sha256_bytes(candidate_bytes)
        previous_bytes = self.first_copy.read_bytes()
        previous_digest = sha256_bytes(previous_bytes)
        stage_id = hashlib.sha256(b"migrating-" + os.urandom(32)).hexdigest()[:32]
        attempt = hashlib.sha256(b"attempt-" + os.urandom(32)).hexdigest()[:32]
        recovery_dir = self.data / "backups/update" / stage_id
        recovery_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        os.chmod(recovery_dir, 0o700)
        snapshot = recovery_dir / "database.sqlite"
        src_conn = sqlite3.connect(str(self.data / "database.sqlite"), timeout=30)
        dst_conn = sqlite3.connect(str(snapshot))
        try:
            src_conn.backup(dst_conn)
        finally:
            dst_conn.close()
            src_conn.close()
        os.chmod(snapshot, 0o600)
        # Mutate the live DB after the snapshot so recovery evidence differs.
        conn = sqlite3.connect(str(self.data / "database.sqlite"), timeout=30)
        try:
            conn.execute("UPDATE cvs SET full_name = 'Failed Migration Applicant' WHERE status = 1")
            conn.commit()
        finally:
            conn.close()
        stage_dir = self.app_dir / f".cv-update-{stage_id}"
        stage_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        os.chmod(stage_dir, 0o700)
        previous = stage_dir / "previous"
        previous.write_bytes(previous_bytes)
        os.chmod(previous, 0o700)
        installation = json.loads((self.config / "installation.json").read_text())
        journal = {
            "version": 1,
            "install": {
                "stage": {
                    "id": stage_id,
                    "version": self.next_version,
                    "asset": self.asset_name,
                    "sha256": list(bytes.fromhex(candidate_digest)),
                },
                "executable": str(self.exe),
                "installation_id": installation["installation_id"],
                "database": str(self.data / "database.sqlite"),
                "backups": str(self.data / "backups"),
                "owner_pid": 4000000000,
                "owner_started": 1,
            },
            "previous_digest": previous_digest,
            "candidate_digest": candidate_digest,
            "step": "migrating",
            "attempt": attempt,
        }
        write_private(self.config / "server-update.json", json.dumps(journal).encode() + b"\n", 0o600)

        # A normal start of the installed candidate must refuse after migration,
        # not automatically roll back to the previous binary.
        result = subprocess.run(
            [str(self.exe), "--server"],
            env=self.cli_env(),
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=20,
            check=False,
        )
        check(result.returncode != 0, "post-migration automatic rollback refuses to start")
        check(sha256_file(self.exe) == candidate_digest, "automatic refusal did not replace candidate")
        conn = sqlite3.connect(str(self.data / "database.sqlite"), timeout=30)
        try:
            contact = conn.execute("SELECT full_name FROM cvs WHERE status = 1").fetchone()[0]
            check(contact == "Failed Migration Applicant", "refusal preserved failed database")
        finally:
            conn.close()

        preview = run(
            [str(previous), "--server", "--recover-update"],
            env=self.cli_env(),
            timeout=60,
        )
        check("Migration recorded: yes" in preview.stdout, "preview reports recorded migration")
        check("Admission may have occurred: no" in preview.stdout, "preview reports admission not possible")
        check(sha256_file(self.exe) == candidate_digest, "post-migration preview never mutates image")
        recovered = run(
            [str(previous), "--server", "--recover-update", "--restore-data"],
            env=self.cli_env(),
            timeout=120,
        )
        check("recovered" in recovered.stdout.lower(), "post-migration CLI recovery succeeds")
        check(sha256_file(self.exe) == previous_digest, "offline recovery restored previous real binary")
        check(not (self.config / "server-update.json").exists(), "recovery clears server update journal")
        conn = sqlite3.connect(str(self.data / "database.sqlite"), timeout=30)
        try:
            contact = conn.execute("SELECT full_name FROM cvs WHERE status = 1").fetchone()[0]
            check(contact == FIXTURE_NAME, "recovery restored verified snapshot data")
        finally:
            conn.close()
        evidence = recovery_dir / "recovery"
        failed_dbs = list(evidence.glob("*/database.sqlite"))
        check(len(failed_dbs) == 1, "failed database preserved under owner-private recovery evidence")
        conn = sqlite3.connect(str(failed_dbs[0]))
        try:
            failed_name = conn.execute("SELECT full_name FROM cvs WHERE status = 1").fetchone()[0]
            check(failed_name == "Failed Migration Applicant", "preserved failed DB is the failed copy")
        finally:
            conn.close()
        candidates = list(evidence.glob("*/candidate"))
        check(any(sha256_file(path) == candidate_digest for path in candidates), "failed candidate preserved in evidence")

        self.start_supervisord()
        self.wait_ready()
        public = self.curl(f"{ORIGIN}/")
        check(FIXTURE_NAME in public and FIXTURE_HTML in public, "post-migration restored server serves snapshot data")
        view = self.get_update()
        check(view.get("installed_version") == self.first_version, "post-migration restore returns old real version")

    def check_permissions(self) -> None:
        section("storage and log permissions")
        for directory in (self.config, self.data, self.cache, self.logs, self.data / "backups"):
            if directory.exists():
                mode = stat.S_IMODE(directory.stat().st_mode)
                check(mode & 0o077 == 0, f"private directory permissions: {directory.name} mode {oct(mode)}")
        for name in ("secrets.json", "server-owner.json", "installation.json", "settings.json"):
            path = self.config / name
            if path.exists():
                mode = stat.S_IMODE(path.stat().st_mode)
                check(mode & 0o077 == 0, f"private file permissions: {name} mode {oct(mode)}")
        for path in self.logs.iterdir():
            if path.is_file():
                mode = stat.S_IMODE(path.stat().st_mode)
                check(mode & 0o077 == 0, f"private log permissions: {path.name} mode {oct(mode)}")
        db_mode = stat.S_IMODE((self.data / "database.sqlite").stat().st_mode)
        check(db_mode & 0o077 == 0, f"private database permissions mode {oct(db_mode)}")

    def cleanup(self) -> None:
        self.stop_process(self.nginx_proc)
        self.stop_process(self.fake_proc)
        if self.supervisord_proc is not None and self.supervisord_proc.poll() is None:
            self.supervisorctl("shutdown", check=False)
            try:
                self.supervisord_proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                self.supervisord_proc.kill()
                self.supervisord_proc.wait(timeout=5)
        if self.success and os.environ.get("CV_REHEARSAL_KEEP") != "1":
            shutil.rmtree(self.root, ignore_errors=True)
        else:
            print(f"[rehearsal] kept logs and temp state at {self.root}", flush=True)

    def show_failure_logs(self) -> None:
        for name in (
            str(self.root / "logs/supervisord.log"),
            str(self.root / "logs/cv-server.err.log"),
            str(self.root / "logs/nginx-error.log"),
            str(self.logs / "supervisor.log"),
        ):
            path = Path(name)
            if path.is_file():
                try:
                    text = path.read_text(errors="replace")
                except OSError:
                    continue
                lines = text.splitlines()[-80:]
                print(f"--- {path.name} ---", flush=True)
                print("\n".join(lines), flush=True)
        for name in ("server-update.json", "updates.json", "server-maintenance.json"):
            path = self.config / name
            if path.is_file():
                print(f"--- {name} (sanitized check) ---", flush=True)
                print(path.read_text(errors="replace")[:2000], flush=True)
        try:
            active = (self.config / "active-generation").read_text().strip()
            print(f"--- active-generation: {active} ---", flush=True)
            gen_dir = self.config / "generations" / active
            for attempt_file in sorted(gen_dir.glob("attempts/*")):
                print(f"attempt dir: {attempt_file.name}", flush=True)
            active_attempt = gen_dir / "active-attempt"
            attempt_bytes = active_attempt.read_bytes() if active_attempt.exists() else None
            print(
                f"active-attempt present={active_attempt.exists()} bytes={attempt_bytes!r}",
                flush=True,
            )
            for child_file in sorted(gen_dir.glob("attempts/*/web-child.json")) + sorted(gen_dir.glob("attempts/*/child.json")):
                try:
                    payload = json.loads(child_file.read_text())
                    wanted = {k: v for k, v in payload.get("overrides", []) if k in ("STANDALONE_GENERATION", "STANDALONE_ATTEMPT", "STANDALONE_SERVER_ORIGIN", "STANDALONE_SERVER", "STANDALONE_CONFIG_DIR")}
                    print(f"{child_file.name} {child_file.parent.name}: {wanted}", flush=True)
                except Exception as exc:  # noqa: BLE001
                    print(f"{child_file}: unreadable {exc}", flush=True)
            status_file = gen_dir / "status.json"
            if status_file.is_file():
                print(status_file.read_text(errors="replace")[:2000], flush=True)
            print(f"ports open: 49737={self.port_open(49737)} 49738={self.port_open(49738)}", flush=True)
        except Exception as exc:  # noqa: BLE001
            print(f"diagnostic state unavailable: {exc}", flush=True)

    def run(self) -> None:
        try:
            self.dirs()
            self.install_artifacts()
            section("offline password enrollment and isolated state")
            self.set_password_pty()
            self.seed_database_and_files()
            self.start_nginx()
            self.start_fake_site()
            self.render_supervisord()
            self.start_supervisord()
            self.wait_ready()
            self.check_public_and_host_boundary()
            section("password login, CSRF token, cookie attributes and admin props")
            self.client = self.client_for_nginx()
            self.login(self.client)
            self.check_workspace_transfer()
            self.check_realtime()
            self.check_scheduled_source_without_session()
            self.login_again()
            self.check_successful_update()
            self.check_failed_candidate_recovery()
            self.check_migrating_recovery()
            self.check_permissions()
            self.success = True
            print("[rehearsal] PASS: Linux server mode lifecycle verified", flush=True)
        except Exception:
            self.show_failure_logs()
            raise
        finally:
            self.cleanup()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--fixture-dir", required=True)
    parser.add_argument("--artifact", required=True)
    parser.add_argument("--next-artifact", required=True)
    parser.add_argument("--next-version", required=True)
    parser.add_argument("--slug", default="owner/cv")
    args = parser.parse_args()
    rehearsal = Rehearsal(
        fixture_dir=Path(args.fixture_dir).resolve(),
        artifact=Path(args.artifact).resolve(),
        next_artifact=Path(args.next_artifact).resolve(),
        next_version=args.next_version,
        slug=args.slug,
    )
    rehearsal.run()
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as error:  # noqa: BLE001
        print(f"rehearsal failed: {error}", file=sys.stderr, flush=True)
        sys.exit(1)
