#!/usr/bin/env python3
"""Minimal TLS HTTP and WebSocket client for the isolated server rehearsal.

Uses only the Python standard library so the Linux rehearsal needs no extra
packages. It talks to cv.test through the loopback Nginx fixture by connecting
to 127.0.0.1 while validating the test CA and SNI against cv.test.
"""

from __future__ import annotations

import base64
import hashlib
import os
import socket
import ssl
import struct
import time
import urllib.parse
from dataclasses import dataclass
from typing import Optional


@dataclass
class HttpResponse:
    status: int
    headers: list[tuple[str, str]]
    body: bytes = b""

    def header(self, name: str) -> str:
        for key, value in self.headers:
            if key.lower() == name.lower():
                return value
        return ""

    def headers_named(self, name: str) -> list[str]:
        return [value for key, value in self.headers if key.lower() == name.lower()]

    def json(self):
        import json

        return json.loads(self.body.decode("utf-8"))

    @property
    def text(self) -> str:
        return self.body.decode("utf-8", "replace")


class HttpError(RuntimeError):
    pass


class HttpClient:
    def __init__(
        self,
        *,
        host: str = "cv.test",
        port: int = 443,
        tls: bool = True,
        cafile: Optional[str] = None,
        connect_host: str = "127.0.0.1",
    ) -> None:
        self.host = host
        self.port = port
        self.tls = tls
        self.cafile = cafile
        self.connect_host = connect_host
        self.cookies: dict[str, str] = {}

    def clone(self) -> "HttpClient":
        copy = HttpClient(
            host=self.host,
            port=self.port,
            tls=self.tls,
            cafile=self.cafile,
            connect_host=self.connect_host,
        )
        copy.cookies = dict(self.cookies)
        return copy

    def _connect(self) -> socket.socket:
        raw = socket.create_connection((self.connect_host, self.port), timeout=30)
        raw.settimeout(30)
        if not self.tls:
            return raw
        context = ssl.create_default_context(cafile=self.cafile)
        context.check_hostname = True
        context.verify_mode = ssl.CERT_REQUIRED
        return context.wrap_socket(raw, server_hostname=self.host)

    def _cookie_header(self) -> str:
        return "; ".join(f"{key}={value}" for key, value in self.cookies.items())

    def _store_cookies(self, headers: list[tuple[str, str]]) -> None:
        for name, value in headers:
            if name.lower() != "set-cookie":
                continue
            pair = value.split(";", 1)[0]
            if "=" not in pair:
                continue
            key, cookie_value = pair.split("=", 1)
            key = key.strip()
            if cookie_value == "":
                self.cookies.pop(key, None)
            else:
                self.cookies[key] = cookie_value.strip()

    def request(
        self,
        method: str,
        path: str,
        *,
        headers: Optional[dict[str, str]] = None,
        body: Optional[bytes] = None,
        use_cookies: bool = True,
        extra_headers: Optional[list[tuple[str, str]]] = None,
        drop_response: bool = False,
    ) -> Optional[HttpResponse]:
        request_headers: list[tuple[str, str]] = [
            ("Host", self.host),
            ("Connection", "close"),
            ("User-Agent", "cv-server-rehearsal/1"),
        ]
        if use_cookies and self.cookies:
            request_headers.append(("Cookie", self._cookie_header()))
        if headers:
            request_headers.extend(headers.items())
        if extra_headers:
            request_headers.extend(extra_headers)
        if body is not None:
            request_headers.append(("Content-Length", str(len(body))))
        raw_request = f"{method} {path} HTTP/1.1\r\n".encode("ascii")
        raw_request += b"".join(
            f"{key}: {value}\r\n".encode("latin-1") for key, value in request_headers
        )
        raw_request += b"\r\n"
        if body is not None:
            raw_request += body

        sock = self._connect()
        try:
            sock.sendall(raw_request)
            if drop_response:
                return None
            data = bytearray()
            while True:
                chunk = sock.recv(65536)
                if not chunk:
                    break
                data.extend(chunk)
                # The fixture always sends Connection: close, but stop as soon
                # as a complete Content-Length body is available as well.
                if b"\r\n\r\n" in data:
                    header_end = data.index(b"\r\n\r\n") + 4
                    header_text = bytes(data[:header_end]).decode("latin-1")
                    length = None
                    for line in header_text.split("\r\n"):
                        if line.lower().startswith("content-length:"):
                            length = int(line.split(":", 1)[1].strip())
                    if length is not None and len(data) >= header_end + length:
                        break
        finally:
            sock.close()

        header_end = data.index(b"\r\n\r\n")
        head = bytes(data[:header_end]).decode("latin-1")
        body = bytes(data[header_end + 4 :])
        lines = head.split("\r\n")
        parts = lines[0].split(" ", 2)
        if len(parts) < 2:
            raise HttpError(f"malformed HTTP response: {head!r}")
        status = int(parts[1])
        response_headers: list[tuple[str, str]] = []
        for line in lines[1:]:
            if ":" in line:
                key, value = line.split(":", 1)
                response_headers.append((key.strip(), value.strip()))
        response = HttpResponse(status=status, headers=response_headers, body=body)
        self._store_cookies(response.headers)
        return response

    def download(self, path: str, destination: str, *, headers: Optional[dict[str, str]] = None) -> HttpResponse:
        request_headers: list[tuple[str, str]] = [
            ("Host", self.host),
            ("Connection", "close"),
            ("User-Agent", "cv-server-rehearsal/1"),
        ]
        if self.cookies:
            request_headers.append(("Cookie", self._cookie_header()))
        if headers:
            request_headers.extend(headers.items())
        raw_request = f"GET {path} HTTP/1.1\r\n".encode("ascii")
        raw_request += b"".join(
            f"{key}: {value}\r\n".encode("latin-1") for key, value in request_headers
        )
        raw_request += b"\r\n"
        sock = self._connect()
        try:
            sock.sendall(raw_request)
            buffer = bytearray()
            while b"\r\n\r\n" not in buffer:
                chunk = sock.recv(65536)
                if not chunk:
                    break
                buffer.extend(chunk)
            header_end = buffer.index(b"\r\n\r\n")
            head = bytes(buffer[:header_end]).decode("latin-1")
            remainder = bytes(buffer[header_end + 4 :])
            lines = head.split("\r\n")
            status = int(lines[0].split(" ", 2)[1])
            response_headers: list[tuple[str, str]] = []
            length = None
            for line in lines[1:]:
                if ":" in line:
                    key, value = line.split(":", 1)
                    response_headers.append((key.strip(), value.strip()))
                    if key.strip().lower() == "content-length":
                        length = int(value.strip())
            with open(destination, "wb") as output:
                if remainder:
                    output.write(remainder)
                total = len(remainder)
                while True:
                    chunk = sock.recv(1024 * 1024)
                    if not chunk:
                        break
                    output.write(chunk)
                    total += len(chunk)
                    if length is not None and total >= length:
                        break
            response = HttpResponse(status=status, headers=response_headers)
            self._store_cookies(response.headers)
            return response
        finally:
            sock.close()

    def xsrf_header(self) -> dict[str, str]:
        raw = self.cookies.get("XSRF-TOKEN", "")
        token = urllib.parse.unquote(raw)
        return {"X-XSRF-TOKEN": token} if token else {}

    def post_form(self, path: str, fields: dict[str, str], *, headers: Optional[dict[str, str]] = None, **kwargs) -> HttpResponse:
        encoded = urllib.parse.urlencode(fields).encode("utf-8")
        merged = {
            "Content-Type": "application/x-www-form-urlencoded",
            "Accept": "text/html,application/xhtml+xml",
            "Origin": f"https://{self.host}",
        }
        if headers:
            merged.update(headers)
        response = self.request("POST", path, headers=merged, body=encoded, **kwargs)
        assert response is not None
        return response

    def post_json(self, path: str, payload, *, headers: Optional[dict[str, str]] = None, **kwargs) -> HttpResponse:
        import json

        body = json.dumps(payload).encode("utf-8")
        merged = {
            "Content-Type": "application/json",
            "Accept": "application/json",
            "Origin": f"https://{self.host}",
        }
        merged.update(self.xsrf_header())
        if headers:
            merged.update(headers)
        response = self.request("POST", path, headers=merged, body=body, **kwargs)
        assert response is not None
        return response

    def post_multipart(
        self,
        path: str,
        fields: dict[str, str],
        file_field: str,
        filename: str,
        file_bytes: bytes,
        *,
        headers: Optional[dict[str, str]] = None,
        drop_response: bool = False,
    ) -> Optional[HttpResponse]:
        boundary = "----cvrehearsal" + hashlib.sha256(os.urandom(12)).hexdigest()[:24]
        parts: list[bytes] = []
        for key, value in fields.items():
            parts.append(
                f"--{boundary}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n".encode(
                    "utf-8"
                )
            )
        parts.append(
            (
                f"--{boundary}\r\n"
                f"Content-Disposition: form-data; name=\"{file_field}\"; filename=\"{filename}\"\r\n"
                f"Content-Type: application/octet-stream\r\n\r\n"
            ).encode("utf-8")
        )
        parts.append(file_bytes)
        parts.append(f"\r\n--{boundary}--\r\n".encode("utf-8"))
        body = b"".join(parts)
        merged = {
            "Content-Type": f"multipart/form-data; boundary={boundary}",
            "Accept": "application/json",
            "Origin": f"https://{self.host}",
        }
        merged.update(self.xsrf_header())
        if headers:
            merged.update(headers)
        return self.request(
            "POST",
            path,
            headers=merged,
            body=body,
            drop_response=drop_response,
        )


class WebSocket:
    """Minimal RFC 6455 text client (enough for Pusher/Reverb assertions)."""

    def __init__(self, client: HttpClient, path: str) -> None:
        self.sock = client._connect()
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        headers = [
            ("Host", client.host),
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade"),
            ("Sec-WebSocket-Key", key),
            ("Sec-WebSocket-Version", "13"),
            ("Origin", f"https://{client.host}"),
        ]
        request = f"GET {path} HTTP/1.1\r\n".encode("ascii")
        request += b"".join(
            f"{name}: {value}\r\n".encode("latin-1") for name, value in headers
        )
        request += b"\r\n"
        self.sock.sendall(request)
        response = bytearray()
        while b"\r\n\r\n" not in response:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise HttpError("websocket handshake closed")
            response.extend(chunk)
        header_end = response.index(b"\r\n\r\n")
        head = bytes(response[:header_end]).decode("latin-1")
        if " 101 " not in head.split("\r\n", 1)[0]:
            raise HttpError(f"websocket handshake failed: {head}")
        self._pending = bytes(response[header_end + 4 :])

    def _read_exact(self, count: int, timeout: float) -> bytes:
        self.sock.settimeout(timeout)
        data = bytearray()
        if self._pending:
            take = min(count, len(self._pending))
            data.extend(self._pending[:take])
            self._pending = self._pending[take:]
        while len(data) < count:
            chunk = self.sock.recv(count - len(data))
            if not chunk:
                raise HttpError("websocket closed while reading")
            data.extend(chunk)
        return bytes(data)

    def send_text(self, text: str) -> None:
        payload = text.encode("utf-8")
        mask = os.urandom(4)
        header = bytearray([0x81])
        length = len(payload)
        if length < 126:
            header.append(0x80 | length)
        elif length < 65536:
            header.append(0x80 | 126)
            header.extend(struct.pack("!H", length))
        else:
            header.append(0x80 | 127)
            header.extend(struct.pack("!Q", length))
        header.extend(mask)
        masked = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
        self.sock.sendall(bytes(header) + masked)

    def send_pong(self, payload: bytes) -> None:
        mask = os.urandom(4)
        header = bytearray([0x8A])
        header.append(0x80 | len(payload))
        header.extend(mask)
        masked = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
        self.sock.sendall(bytes(header) + masked)

    def recv_text(self, timeout: float = 5.0) -> Optional[str]:
        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return None
            try:
                first = self._read_exact(2, remaining)
            except (TimeoutError, socket.timeout):
                return None
            opcode = first[0] & 0x0F
            masked = bool(first[1] & 0x80)
            length = first[1] & 0x7F
            if length == 126:
                length = struct.unpack("!H", self._read_exact(2, remaining))[0]
            elif length == 127:
                length = struct.unpack("!Q", self._read_exact(8, remaining))[0]
            mask = self._read_exact(4, remaining) if masked else None
            payload = self._read_exact(length, remaining)
            if mask:
                payload = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
            if opcode == 0x9:
                self.send_pong(payload)
                continue
            if opcode == 0x8:
                return None
            if opcode == 0x1:
                return payload.decode("utf-8", "replace")
            if opcode == 0x2:
                return payload.decode("utf-8", "replace")

    def close(self) -> None:
        try:
            mask = os.urandom(4)
            self.sock.sendall(bytes([0x88, 0x80]) + mask)
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass
