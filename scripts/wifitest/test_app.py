import contextlib
import errno
import io
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import app as app_mod
from app import (
    MAX_BODY_BYTES,
    REJECT_WORKERS,
    STUN_MAGIC,
    Server,
    Tester,
    disable_udp_connreset,
    is_usable_lan_ip,
    js_literal,
    pick_lan_ip,
    resolve_addresses,
    serve_stun,
    set_dscp,
    stun_response,
)


def recv_to_eof(sock, timeout=5.0):
    sock.settimeout(timeout)
    data = b""
    while True:
        try:
            chunk = sock.recv(4096)
        except (ConnectionAbortedError, ConnectionResetError) as exc:
            raise AssertionError(f"server reset connection instead of graceful close: {exc}")
        if not chunk:
            return data
        data += chunk


def raw_exchange(port, payload, timeout=5.0):
    with socket.create_connection(("127.0.0.1", port), timeout=timeout) as s:
        s.sendall(payload)
        return recv_to_eof(s, timeout)


def read_response(stream):
    status_line = stream.readline()
    if not status_line:
        raise AssertionError("connection closed before response")
    status = int(status_line.split(b" ", 2)[1])
    headers = {}
    while True:
        line = stream.readline()
        if line in (b"\r\n", b"\n", b""):
            break
        name, _, value = line.decode("latin-1").partition(":")
        headers[name.strip().lower()] = value.strip()
    body = stream.read(int(headers.get("content-length", "0")))
    return status, headers, body


def raw_http(port, payload, host="127.0.0.1", timeout=5.0):
    with socket.create_connection((host, port), timeout=timeout) as s:
        s.sendall(payload)
        s.settimeout(timeout)
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = s.recv(4096)
            if not chunk:
                break
            buf += chunk
        if b"\r\n\r\n" not in buf:
            raise AssertionError(f"incomplete response: {buf!r}")
        head, _, rest = buf.partition(b"\r\n\r\n")
        status = int(head.split(b"\r\n", 1)[0].split(b" ", 2)[1])
        length = 0
        for line in head.split(b"\r\n")[1:]:
            if line.lower().startswith(b"content-length:"):
                length = int(line.split(b":", 1)[1].strip())
        while len(rest) < length:
            chunk = s.recv(4096)
            if not chunk:
                break
            rest += chunk
        return status, rest


class FakeSock:
    def __init__(self, events):
        self.events = list(events)
        self.bufs = []
        self.sent = []
        self.ioctl_calls = []

    def recvfrom(self, size):
        self.bufs.append(size)
        if not self.events:
            raise OSError(errno.EBADF, "closed")
        ev = self.events.pop(0)
        if isinstance(ev, BaseException):
            raise ev
        return ev

    def sendto(self, data, addr):
        self.sent.append((data, addr))

    def ioctl(self, code, flag):
        self.ioctl_calls.append((code, flag))


class AppTest(unittest.TestCase):
    def setUp(self):
        self._servers = []

    def tearDown(self):
        for server, thread in self._servers:
            try:
                server.shutdown()
            except Exception:
                pass
            server.server_close()
            thread.join(timeout=5)

    def start_server(self, **kwargs):
        app_kwargs = {}
        for key in ("ip", "stun_host", "max_sessions"):
            if key in kwargs:
                app_kwargs[key] = kwargs.pop(key)
        app_kwargs.setdefault("ip", "127.0.0.1")
        tester = Tester(8000, 3478, **app_kwargs)
        server = Server(("127.0.0.1", 0), tester, **kwargs)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self._servers.append((server, thread))
        return server, tester, f"http://127.0.0.1:{server.server_address[1]}"

    def get_token(self, base):
        with urllib.request.urlopen(base + "/", timeout=5) as response:
            page = response.read().decode()
        match = re.search(r'const TOKEN = "([^"]+)"', page)
        self.assertIsNotNone(match)
        return match.group(1), page

    def test_set_dscp(self):
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            set_dscp(sock, 46)
            self.assertEqual(sock.getsockopt(socket.IPPROTO_IP, socket.IP_TOS), 46 << 2)
        finally:
            sock.close()

    def test_stun_binding_response(self):
        request = struct.pack("!HHI", 0x0001, 0, STUN_MAGIC) + b"0123456789ab"
        response = stun_response(request, ("192.168.1.20", 4567))
        self.assertIsNotNone(response)
        self.assertEqual(struct.unpack_from("!H", response)[0], 0x0101)
        self.assertEqual(response[8:20], b"0123456789ab")
        attr_type, attr_len = struct.unpack_from("!HH", response, 20)
        self.assertEqual((attr_type, attr_len), (0x0020, 8))
        family = response[25]
        port = struct.unpack_from("!H", response, 26)[0]
        self.assertEqual(family, 1)
        self.assertEqual(port, 4567 ^ (STUN_MAGIC >> 16))
        masked_ip = response[28:32]
        self.assertEqual(
            bytes(a ^ b for a, b in zip(masked_ip, struct.pack("!I", STUN_MAGIC))),
            socket.inet_aton("192.168.1.20"),
        )
        self.assertIsNone(stun_response(b"bad", ("1.2.3.4", 1)))

    def test_js_literal_escaping(self):
        payload = 'a"b\\c\n</script>&\u2028'
        literal = js_literal(payload)
        self.assertEqual(json.loads(literal), payload)
        self.assertNotIn("<", literal)
        self.assertNotIn("&", literal)
        self.assertNotIn("\n", literal)

    def test_pages_and_qr(self):
        server, tester, base = self.start_server()
        token, page = self.get_token(base)
        self.assertIn("局域网时延", page)
        self.assertIn(f"http://127.0.0.1:8000/p?t={token}", page)
        with urllib.request.urlopen(f"{base}/p?t={token}", timeout=5) as response:
            phone = response.read().decode()
        self.assertIn("手机端", phone)
        match = re.search(r'const TOKEN = (".*?");', phone)
        self.assertIsNotNone(match)
        self.assertEqual(json.loads(match.group(1)), token)
        match = re.search(r'const STUN_URL = (".*?");', phone)
        self.assertIsNotNone(match)
        self.assertEqual(json.loads(match.group(1)), "stun:127.0.0.1:3478")
        with urllib.request.urlopen(f"{base}/qr?t={token}", timeout=5) as response:
            self.assertEqual(response.headers["Content-Type"], "image/svg+xml")
            svg = response.read()
        self.assertIn(b"<svg", svg)
        self.assertIn(b'fill="#fff"', svg)
        self.assertIn(b'fill="#000000"', svg)

        for bad_url in (
            f"{base}/p?t=UnknownToken123",
            f"{base}/p?t=%22%3B%3C%2Fscript%3E",
            f"{base}/qr?t=UnknownToken123",
        ):
            with self.assertRaises(urllib.error.HTTPError) as cm:
                urllib.request.urlopen(bad_url, timeout=5)
            self.assertEqual(cm.exception.code, 403, bad_url)
            cm.exception.close()
        with self.assertRaises(urllib.error.HTTPError) as cm:
            urllib.request.urlopen(f"{base}/p", timeout=5)
        self.assertEqual(cm.exception.code, 400)
        cm.exception.close()

    def test_pages_use_advertised_overrides(self):
        server, tester, base = self.start_server(ip="10.20.30.40", stun_host="stun.example.lan")
        token, page = self.get_token(base)
        self.assertIn("http://10.20.30.40:8000/p?t=", page)
        self.assertEqual(tester.phone_url(token), f"http://10.20.30.40:8000/p?t={token}")
        self.assertEqual(tester.stun_url, "stun:stun.example.lan:3478")
        with urllib.request.urlopen(f"{base}/p?t={token}", timeout=5) as response:
            phone = response.read().decode()
        match = re.search(r'const STUN_URL = (".*?");', phone)
        self.assertIsNotNone(match)
        self.assertEqual(json.loads(match.group(1)), "stun:stun.example.lan:3478")

    def test_lan_ip_selection(self):
        for good in ("192.168.1.10", "10.0.0.5", "172.16.3.4"):
            self.assertTrue(is_usable_lan_ip(good), good)
        for bad in (
            "127.0.0.1",
            "169.254.10.20",
            "198.18.0.1",
            "198.19.255.1",
            "100.64.0.1",
            "0.0.0.0",
            "8.8.8.8",
            "224.0.0.1",
            "not-an-ip",
            "",
        ):
            self.assertFalse(is_usable_lan_ip(bad), bad)
        self.assertEqual(
            pick_lan_ip(["198.18.1.1"], ["198.18.1.1", "127.0.0.1", "192.168.7.8"]),
            "192.168.7.8",
        )
        self.assertEqual(pick_lan_ip(["10.1.2.3"], ["192.168.7.8"]), "10.1.2.3")
        self.assertIsNone(pick_lan_ip([], ["127.0.0.1", "169.254.1.1", "198.18.1.1"]))

    def test_resolve_addresses(self):
        self.assertEqual(
            resolve_addresses(
                "0.0.0.0", None, None,
                route="198.18.10.1",
                interfaces=["127.0.0.1", "198.18.10.1", "192.168.5.6"],
            ),
            ("192.168.5.6", "192.168.5.6"),
        )
        self.assertIsNone(
            resolve_addresses(
                "0.0.0.0", None, None,
                route="198.18.10.1",
                interfaces=["127.0.0.1", "169.254.1.2", "198.18.10.1"],
            )
        )
        self.assertEqual(
            resolve_addresses(
                "0.0.0.0", "10.1.2.3", "stun.lan",
                route="192.168.1.3", interfaces=["192.168.1.3"],
            ),
            ("10.1.2.3", "stun.lan"),
        )
        self.assertEqual(
            resolve_addresses("192.168.1.9", None, None, interfaces=["192.168.1.9"]),
            ("192.168.1.9", "192.168.1.9"),
        )

    def test_disable_udp_connreset(self):
        fake = FakeSock([])
        original = app_mod.sys.platform
        try:
            app_mod.sys.platform = "win32"
            disable_udp_connreset(fake)
        finally:
            app_mod.sys.platform = original
        self.assertEqual(len(fake.ioctl_calls), 1)
        self.assertFalse(fake.ioctl_calls[0][1])

        class BoomSock:
            def ioctl(self, code, flag):
                raise OSError("unsupported")

        try:
            app_mod.sys.platform = "win32"
            disable_udp_connreset(BoomSock())  # must not raise
        finally:
            app_mod.sys.platform = original

    def test_stun_survives_transient_errors(self):
        request = struct.pack("!HHI", 0x0001, 0, STUN_MAGIC) + b"0123456789ab"
        sock = FakeSock([
            OSError(getattr(errno, "EMSGSIZE", 10040), "message too long"),
            OSError(getattr(errno, "ECONNRESET", 10054), "connection reset"),
            (request, ("192.168.1.7", 4567)),
            OSError("transient"),
        ])
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            serve_stun(sock)
        self.assertEqual(len(sock.sent), 1)
        response, addr = sock.sent[0]
        self.assertEqual(addr, ("192.168.1.7", 4567))
        self.assertEqual(struct.unpack_from("!H", response)[0], 0x0101)
        self.assertTrue(sock.bufs)
        self.assertTrue(all(n == 65535 for n in sock.bufs))
        self.assertIn("transient", out.getvalue())

        closing = FakeSock([])
        serve_stun(closing)
        self.assertEqual(closing.sent, [])

        stop = threading.Event()
        stop.set()
        skipped = FakeSock([])
        serve_stun(skipped, stop)
        self.assertEqual(skipped.bufs, [])

    def test_token_auth_and_no_session_creation(self):
        server, tester, base = self.start_server()
        self.assertEqual(len(tester.sessions), 0)

        def post(path, payload):
            data = json.dumps(payload).encode()
            req = urllib.request.Request(
                base + path, data=data,
                headers={"Content-Type": "application/json"}, method="POST",
            )
            try:
                with urllib.request.urlopen(req, timeout=5) as resp:
                    return resp.status, json.loads(resp.read())
            except urllib.error.HTTPError as exc:
                code = exc.code
                exc.close()
                return code, None

        self.assertEqual(post("/api/register", {"token": "UnknownToken123"})[0], 403)
        self.assertEqual(post("/api/command", {"token": "short", "command": "start"})[0], 403)
        self.assertEqual(post("/api/metrics", {})[0], 400)
        self.assertEqual(post("/api/rtc/offer", {"token": "UnknownToken123", "sdp": "v=0"})[0], 403)
        with self.assertRaises(urllib.error.HTTPError) as cm:
            urllib.request.urlopen(f"{base}/api/events?t=UnknownToken123&role=pc", timeout=5)
        self.assertEqual(cm.exception.code, 403)
        cm.exception.close()
        status, _ = raw_http(
            server.server_address[1],
            b"GET /ws?t=UnknownToken123 HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\n"
            b"Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
            b"Sec-WebSocket-Version: 13\r\n\r\n",
        )
        self.assertEqual(status, 403)
        self.assertEqual(len(tester.sessions), 0)

        token, _ = self.get_token(base)
        self.assertEqual(len(tester.sessions), 1)
        status, payload = post("/api/register", {"token": token})
        self.assertEqual(status, 200)
        self.assertTrue(payload["ok"])
        self.assertTrue(tester.sessions[token].phone_online)
        self.assertEqual(
            post("/api/command", {"token": token, "command": "start", "config": {"dscp": 46}})[0],
            200,
        )
        self.assertEqual(tester.sessions[token].dscp, 46)
        self.assertEqual(post("/api/metrics", {"token": token, "metrics": {"a": 1}})[0], 200)
        self.assertEqual(post("/api/rtc/offer", {"token": token, "sdp": ""})[0], 400)
        self.assertEqual(post("/api/rtc/offer", {"token": token, "sdp": 123})[0], 400)

    def test_rejects_bad_content_length(self):
        server, tester, base = self.start_server()
        port = server.server_address[1]
        for request in (
            b"POST /api/register HTTP/1.1\r\nHost: x\r\nContent-Length: -1\r\n\r\n",
            b"POST /api/register HTTP/1.1\r\nHost: x\r\nContent-Length: %d\r\n\r\n"
            % (MAX_BODY_BYTES + 1),
            b"POST /api/register HTTP/1.1\r\nHost: x\r\nContent-Length: abc\r\n\r\n",
            b"POST /api/register HTTP/1.1\r\nHost: x\r\nContent-Length: +21\r\n\r\n",
            b"POST /api/register HTTP/1.1\r\nHost: x\r\nContent-Length: 2_1\r\n\r\n",
        ):
            status, _ = raw_http(port, request)
            self.assertEqual(status, 400, request)
        self.assertEqual(len(tester.sessions), 0)

        token, _ = self.get_token(base)
        body = json.dumps({"token": token}).encode()
        request = (
            b"POST /api/register HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\n"
            b"Content-Length: %d\r\nConnection: close\r\n\r\n" % len(body)
        ) + body
        status, _ = raw_http(port, request)
        self.assertEqual(status, 200)

    def test_rejects_duplicate_and_conflicting_content_length(self):
        server, tester, base = self.start_server()
        port = server.server_address[1]
        for request in (
            b"POST /api/register HTTP/1.1\r\nHost: x\r\n"
            b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
            b"POST /api/register HTTP/1.1\r\nHost: x\r\n"
            b"Content-Length: 2\r\nContent-Length: 3\r\n\r\n{}",
        ):
            raw = raw_exchange(port, request)
            head, _, rest = raw.partition(b"\r\n\r\n")
            self.assertTrue(head.startswith(b"HTTP/1.1 400"), raw[:120])
            self.assertIn(b"connection: close", head.lower())
            self.assertEqual(rest.count(b"HTTP/1.1 "), 0)
        self.assertEqual(len(tester.sessions), 0)

    def test_rejects_chunked_body_and_closes(self):
        server, tester, base = self.start_server()
        port = server.server_address[1]
        payload = (
            b"POST /api/register HTTP/1.1\r\nHost: x\r\n"
            b"Transfer-Encoding: chunked\r\n\r\n"
            b"5\r\nhello\r\n0\r\n\r\n"
        )
        raw = raw_exchange(port, payload)
        head, _, rest = raw.partition(b"\r\n\r\n")
        self.assertTrue(head.startswith(b"HTTP/1.1 400"), raw[:120])
        self.assertIn(b"connection: close", head.lower())
        # The trailing chunk framing must not be parsed as a second request.
        self.assertEqual(rest.count(b"HTTP/1.1 "), 0)
        self.assertEqual(len(tester.sessions), 0)

    def test_keep_alive_serves_multiple_posts(self):
        server, tester, base = self.start_server()
        token, _ = self.get_token(base)
        port = server.server_address[1]
        body1 = json.dumps({"token": token}).encode()
        body2 = json.dumps({"token": token, "metrics": {"ok": 1}}).encode()
        with socket.create_connection(("127.0.0.1", port), timeout=5) as s:
            stream = s.makefile("rb")
            try:
                s.sendall(
                    b"POST /api/register HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\n"
                    b"Content-Length: %d\r\n\r\n" % len(body1) + body1
                )
                status, _, _ = read_response(stream)
                self.assertEqual(status, 200)
                s.sendall(
                    b"POST /api/metrics HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\n"
                    b"Content-Length: %d\r\nConnection: close\r\n\r\n" % len(body2) + body2
                )
                status, _, _ = read_response(stream)
                self.assertEqual(status, 200)
            finally:
                stream.close()

    def test_bounded_connections(self):
        server, tester, base = self.start_server(max_connections=1)
        port = server.server_address[1]
        self.assertTrue(server._conn_sem.acquire(blocking=False))
        try:
            status, _ = raw_http(port, b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        finally:
            server._conn_sem.release()
        self.assertEqual(status, 503)
        status, body = raw_http(port, b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        self.assertEqual(status, 200)
        self.assertIn("局域网时延".encode(), body)

    def test_drain_socket_consumes_buffered_data_and_is_bounded(self):
        left, right = socket.socketpair()
        try:
            left.sendall(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
            start = time.monotonic()
            app_mod.drain_socket(right, timeout=0.05)
            self.assertLess(time.monotonic() - start, 1.0)
            right.settimeout(0.2)
            with self.assertRaises(TimeoutError):
                right.recv(1)
        finally:
            left.close()
            right.close()

    def test_bounded_connection_with_body_gets_503_and_graceful_close(self):
        server, tester, base = self.start_server(max_connections=1)
        port = server.server_address[1]
        self.assertTrue(server._conn_sem.acquire(blocking=False))
        body = b"x" * (128 * 1024)
        payload = (
            b"POST /api/register HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\n"
            b"Content-Length: %d\r\nConnection: close\r\n\r\n" % len(body)
        ) + body
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=5) as s:
                s.sendall(payload)
                s.settimeout(5)
                buf = b""
                while b"\r\n\r\n" not in buf:
                    chunk = s.recv(4096)
                    if not chunk:
                        break
                    buf += chunk
                self.assertIn(b"503 Service Unavailable", buf)
                s.settimeout(2)
                while True:
                    try:
                        chunk = s.recv(4096)
                    except (ConnectionAbortedError, ConnectionResetError) as exc:
                        self.fail(f"server reset connection instead of graceful close: {exc}")
                    if not chunk:
                        break
        finally:
            server._conn_sem.release()

    def test_bad_content_length_with_body_returns_400_without_reset(self):
        server, tester, base = self.start_server()
        port = server.server_address[1]
        body = b"x" * 8192
        payload = (
            b"POST /api/register HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\n"
            b"Content-Length: %d\r\nConnection: close\r\n\r\n" % (MAX_BODY_BYTES + 1)
        ) + body
        with socket.create_connection(("127.0.0.1", port), timeout=5) as s:
            s.sendall(payload)
            s.settimeout(5)
            buf = b""
            while b"\r\n\r\n" not in buf:
                chunk = s.recv(4096)
                if not chunk:
                    break
                buf += chunk
            self.assertIn(b"400 Bad Request", buf)
            s.settimeout(2)
            while True:
                try:
                    chunk = s.recv(4096)
                except (ConnectionAbortedError, ConnectionResetError) as exc:
                    self.fail(f"server reset connection instead of graceful close: {exc}")
                if not chunk:
                    break

    def test_large_rejected_body_over_drain_legacy_limit_gets_400_without_reset(self):
        server, tester, base = self.start_server()
        port = server.server_address[1]
        body = b"x" * (128 * 1024)
        self.assertGreater(len(body), 1 << 16)
        payload = (
            b"POST /api/register HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\n"
            b"Content-Length: %d\r\nConnection: close\r\n\r\n" % (MAX_BODY_BYTES + 1)
        ) + body
        raw = raw_exchange(port, payload, timeout=10)
        self.assertTrue(raw.startswith(b"HTTP/1.1 400"), raw[:120])

    def test_connection_overload_uses_bounded_reject_workers(self):
        server, tester, base = self.start_server(max_connections=1)
        port = server.server_address[1]
        self.assertEqual(
            len([t for t in threading.enumerate() if t.name.startswith("wifitest-reject-")]),
            REJECT_WORKERS,
        )
        self.assertTrue(server._conn_sem.acquire(blocking=False))
        clients = []
        try:
            peak = [0]
            stop = threading.Event()

            def sample():
                while not stop.is_set():
                    count = threading.active_count()
                    if count > peak[0]:
                        peak[0] = count
                    stop.wait(0.005)

            sampler = threading.Thread(target=sample, daemon=True)
            sampler.start()
            baseline = threading.active_count()
            payload = b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"
            count = 200
            try:
                for _ in range(count):
                    s = socket.create_connection(("127.0.0.1", port), timeout=10)
                    s.sendall(payload)
                    clients.append(s)
            finally:
                stop.set()
                sampler.join(timeout=2)

            statuses = []
            for s in clients:
                s.settimeout(5)
                buf = b""
                while b"\r\n\r\n" not in buf:
                    try:
                        chunk = s.recv(4096)
                    except (ConnectionAbortedError, ConnectionResetError, socket.timeout, OSError):
                        break
                    if not chunk:
                        break
                    buf += chunk
                if buf.startswith(b"HTTP/1.1 "):
                    statuses.append(int(buf.split(b" ", 2)[1]))
                else:
                    statuses.append(None)

            self.assertLessEqual(peak[0] - baseline, REJECT_WORKERS + 2)
            self.assertTrue(all(status in (503, None) for status in statuses), statuses)
            self.assertGreaterEqual(statuses.count(503), count // 2)
            self.assertEqual(
                len([t for t in threading.enumerate() if t.name.startswith("wifitest-reject-")]),
                REJECT_WORKERS,
            )
        finally:
            for s in clients:
                s.close()
            server._conn_sem.release()

    def _ws_handshake(self, port, token, key="dGhlIHNhbXBsZSBub25jZQ=="):
        s = socket.create_connection(("127.0.0.1", port), timeout=5)
        s.sendall((
            f"GET /ws?t={token}&s=0 HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\n"
            f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
            f"Sec-WebSocket-Version: 13\r\n\r\n"
        ).encode())
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = s.recv(4096)
            if not chunk:
                break
            buf += chunk
        return s, buf

    def test_idle_websocket_times_out_and_releases_connection_slot(self):
        with patch.object(app_mod, "WS_IDLE_TIMEOUT_S", 0.25):
            server, tester, base = self.start_server(max_connections=1)
            token, _ = self.get_token(base)
            port = server.server_address[1]
            ws, buf = self._ws_handshake(port, token)
            try:
                self.assertIn(b"101 Switching Protocols", buf)
                session = tester.sessions[token]
                self.assertEqual(session.ws_count, 1)
                status, _ = raw_http(
                    port, b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
                )
                self.assertEqual(status, 503)
                deadline = time.monotonic() + 3.0
                while time.monotonic() < deadline:
                    if session.ws_count == 0 and server._conn_sem._value >= 1:
                        break
                    time.sleep(0.02)
                self.assertEqual(session.ws_count, 0)
                self.assertGreaterEqual(server._conn_sem._value, 1)
                ws.settimeout(2)
                try:
                    rest = ws.recv(4096)
                except (ConnectionAbortedError, ConnectionResetError):
                    rest = b""
                self.assertEqual(rest, b"")
                status, _ = raw_http(
                    port, b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
                )
                self.assertEqual(status, 200)
            finally:
                ws.close()

    def test_idle_websocket_releases_slot_and_fin_within_one_timeout(self):
        timeout = 0.5
        with patch.object(app_mod, "WS_IDLE_TIMEOUT_S", timeout):
            server, tester, base = self.start_server(max_connections=1)
            token, _ = self.get_token(base)
            port = server.server_address[1]
            ws, buf = self._ws_handshake(port, token)
            try:
                self.assertIn(b"101 Switching Protocols", buf)
                session = tester.sessions[token]
                started = time.monotonic()
                deadline = started + timeout * 3
                while time.monotonic() < deadline:
                    if session.ws_count == 0 and server._conn_sem._value >= 1:
                        break
                    time.sleep(0.01)
                elapsed = time.monotonic() - started
                self.assertEqual(session.ws_count, 0)
                self.assertGreaterEqual(server._conn_sem._value, 1)
                # Old deferred close waited for a second idle timeout (~2x).
                self.assertLess(elapsed, timeout * 1.6 + 0.1)
                self.assertGreaterEqual(elapsed, timeout * 0.7)
                ws.settimeout(2)
                try:
                    rest = ws.recv(4096)
                except (ConnectionAbortedError, ConnectionResetError):
                    rest = b""
                self.assertEqual(rest, b"")
            finally:
                ws.close()

    def test_websocket_client_close_gets_immediate_fin(self):
        with patch.object(app_mod, "WS_IDLE_TIMEOUT_S", 5.0):
            server, tester, base = self.start_server(max_connections=1)
            token, _ = self.get_token(base)
            port = server.server_address[1]
            ws, buf = self._ws_handshake(port, token)
            try:
                self.assertIn(b"101 Switching Protocols", buf)
                session = tester.sessions[token]
                started = time.monotonic()
                # Fin + mask bit, empty masked Close frame from the client.
                ws.sendall(b"\x88\x80\x00\x00\x00\x00")
                ws.settimeout(1.0)
                data = b""
                while True:
                    try:
                        chunk = ws.recv(4096)
                    except socket.timeout:
                        self.fail("server did not close websocket promptly after client Close")
                    except (ConnectionAbortedError, ConnectionResetError):
                        chunk = b""
                    if not chunk:
                        break
                    data += chunk
                elapsed = time.monotonic() - started
                self.assertEqual(data[:2], b"\x88\x00")
                self.assertLess(elapsed, 1.0)
                deadline = time.monotonic() + 1.0
                while time.monotonic() < deadline:
                    if session.ws_count == 0 and server._conn_sem._value >= 1:
                        break
                    time.sleep(0.01)
                self.assertEqual(session.ws_count, 0)
                self.assertGreaterEqual(server._conn_sem._value, 1)
            finally:
                ws.close()

    def test_per_session_websocket_cap_returns_503(self):
        with patch.object(app_mod, "MAX_WS_PER_SESSION", 1):
            server, tester, base = self.start_server()
            token, _ = self.get_token(base)
            port = server.server_address[1]
            ws, buf = self._ws_handshake(port, token)
            try:
                self.assertIn(b"101 Switching Protocols", buf)
                session = tester.sessions[token]
                deadline = time.monotonic() + 2.0
                while time.monotonic() < deadline and session.ws_count < 1:
                    time.sleep(0.01)
                self.assertEqual(session.ws_count, 1)
                status, _ = raw_http(
                    port,
                    (
                        f"GET /ws?t={token}&s=1 HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\n"
                        f"Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
                        f"Sec-WebSocket-Version: 13\r\n\r\n"
                    ).encode(),
                )
                self.assertEqual(status, 503)
                self.assertEqual(session.ws_count, 1)
            finally:
                ws.close()

    def test_session_cap_evicts_oldest(self):
        server, tester, base = self.start_server(max_sessions=2)
        tokens = [self.get_token(base)[0] for _ in range(3)]
        self.assertEqual(len(tester.sessions), 2)
        self.assertNotIn(tokens[0], tester.sessions)
        self.assertIn(tokens[2], tester.sessions)
        with self.assertRaises(urllib.error.HTTPError) as cm:
            urllib.request.urlopen(f"{base}/p?t={tokens[0]}", timeout=5)
        self.assertEqual(cm.exception.code, 403)
        cm.exception.close()
        with urllib.request.urlopen(f"{base}/p?t={tokens[2]}", timeout=5) as response:
            self.assertEqual(response.status, 200)

    def test_server_bind_conflict(self):
        self.assertEqual(Server.allow_reuse_address, os.name != "nt")
        tester = Tester(8000, 3478, ip="127.0.0.1")
        first = Server(("127.0.0.1", 0), tester)
        try:
            with self.assertRaises(OSError):
                second = Server(first.server_address, tester)
                second.server_close()
        finally:
            first.server_close()

    @unittest.skipUnless(shutil.which("node"), "node 不可用，跳过浏览器端脚本逻辑测试")
    def test_phone_open_tcp_closes_all_sockets_when_any_handshake_fails(self):
        html = (HERE / "phone.html").read_text(encoding="utf-8")
        match = re.search(r"<script>(.*?)</script>", html, re.S)
        self.assertIsNotNone(match)
        script = match.group(1)
        script = script.replace("__TOKEN__", '"testtoken"').replace("__STUN_URL__", '"stun:x:3478"')
        harness = r"""
const vm = require('vm');
const script = __SCRIPT_JSON__;
const els = {};
const document = { getElementById: id => (els[id] ||= { textContent: '', onclick: null }) };
class FakeEventSource { constructor(url) { this.url = url; this.onmessage = null; } }
let wsMode = 'fail';
class FakeWebSocket {
  constructor(url) {
    this.url = url; this.readyState = 0; this.listeners = {}; this.closeCalls = 0;
    FakeWebSocket.instances.push(this);
    const m = url.match(/[?&]s=(\d+)/); const idx = m ? Number(m[1]) : 0;
    if (wsMode === 'fail' && idx === 1) {
      setTimeout(() => { this.readyState = 3; this.emit('close'); }, 25);
    } else {
      setTimeout(() => { this.readyState = 1; this.emit('open'); }, 5);
    }
  }
  addEventListener(type, cb) { (this.listeners[type] = this.listeners[type] || []).push(cb); }
  removeEventListener(type, cb) { this.listeners[type] = (this.listeners[type] || []).filter(x => x !== cb); }
  emit(type) { for (const cb of [...(this.listeners[type] || [])]) cb({ type }); }
  close() {
    this.closeCalls++;
    if (this.readyState === 0 || this.readyState === 1) {
      this.readyState = 3;
      setTimeout(() => this.emit('close'), 0);
    }
  }
  send(data) {}
}
FakeWebSocket.instances = [];
const sandbox = {
  document, location: { protocol: 'http:', host: '127.0.0.1:8000' },
  fetch: () => Promise.resolve({ ok: true, json: async () => ({}) }),
  EventSource: FakeEventSource, WebSocket: FakeWebSocket, performance, console, process,
  setTimeout, clearTimeout, setInterval, clearInterval,
  __setMode: m => { wsMode = m; FakeWebSocket.instances = []; },
  __instances: () => FakeWebSocket.instances,
};
vm.createContext(sandbox);
vm.runInContext(script + `
;(async () => {
  let failRejected = false, failCreated = 0, failAllClosed = false, failTransports = -1;
  try { await openTCP({ streams: 3, protocol: 'tcp' }); } catch (e) { failRejected = true; }
  const inst = __instances();
  failCreated = inst.length;
  failAllClosed = inst.length === 3 && inst.every(w => w.closeCalls >= 1);
  failTransports = transports.length;
  __setMode('ok');
  let okResolved = false, okTransports = -1, okClosed = -1;
  try { await openTCP({ streams: 2, protocol: 'tcp' }); okResolved = true; } catch (e) {}
  const inst2 = __instances();
  okTransports = transports.length;
  okClosed = inst2.reduce((a, w) => a + w.closeCalls, 0);
  console.log('RESULT:' + JSON.stringify({
    failRejected, failCreated, failAllClosed, failTransports, okResolved, okTransports, okClosed
  }));
  process.exit(0);
})().catch(e => { console.log('ERR:' + (e && e.stack || e)); process.exit(1); });
`, sandbox, { filename: 'phone.html' });
""".replace("__SCRIPT_JSON__", json.dumps(script))
        proc = subprocess.run(
            ["node"], input=harness, capture_output=True, text=True, timeout=20
        )
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        marker = [line for line in proc.stdout.splitlines() if line.startswith("RESULT:")]
        self.assertEqual(len(marker), 1, proc.stdout + proc.stderr)
        result = json.loads(marker[0][len("RESULT:"):])
        self.assertEqual(
            result,
            {
                "failRejected": True,
                "failCreated": 3,
                "failAllClosed": True,
                "failTransports": 0,
                "okResolved": True,
                "okTransports": 2,
                "okClosed": 0,
            },
        )

    def test_websocket_echo(self):
        server, tester, base = self.start_server()
        token, _ = self.get_token(base)
        port = server.server_address[1]
        key = "dGhlIHNhbXBsZSBub25jZQ=="
        with socket.create_connection(("127.0.0.1", port), timeout=5) as s:
            s.sendall((
                f"GET /ws?t={token}&s=0 HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\n"
                f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
                f"Sec-WebSocket-Version: 13\r\n\r\n"
            ).encode())
            buf = b""
            while b"\r\n\r\n" not in buf:
                chunk = s.recv(4096)
                self.assertTrue(chunk)
                buf += chunk
            head, _, rest = buf.partition(b"\r\n\r\n")
            self.assertIn(b"101 Switching Protocols", head)
            s.sendall(b"\x81\x02hi")
            data = rest
            while len(data) < 4:
                chunk = s.recv(4096)
                self.assertTrue(chunk)
                data += chunk
            self.assertEqual(data[:4], b"\x81\x02hi")


if __name__ == "__main__":
    unittest.main()
