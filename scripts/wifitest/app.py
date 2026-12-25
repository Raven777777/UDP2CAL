"""LAN TCP/UDP-like network tester: PC dashboard + phone worker.

Run: python app.py [--port 8000] [--host 0.0.0.0] [--ip <pc-lan-ip>] [--stun-host <host>]
Open http://<pc-lan-ip>:8000 on the PC, scan the QR with the phone.
"""

from __future__ import annotations

import argparse
import asyncio
import base64
import collections
import errno
import hashlib
import html
import io
import ipaddress
import json
import os
import queue
import re
import secrets
import socket
import struct
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

import qrcode
from aiortc import RTCConfiguration, RTCIceServer, RTCPeerConnection, RTCSessionDescription
from qrcode.image.svg import SvgPathImage

HERE = Path(__file__).resolve().parent
WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
STUN_MAGIC = 0x2112A442

MAX_BODY_BYTES = 1 << 20
MAX_SESSIONS = 64
MAX_CONNECTIONS = 64
MAX_WS_PER_SESSION = 32
SOCKET_TIMEOUT_S = 30.0
# Idle WebSocket connections hold a connection slot; close them so stale tabs do not exhaust MAX_CONNECTIONS.
WS_IDLE_TIMEOUT_S = 30.0
# Short drain before closing an error/overload response so Windows sends FIN instead of RST.
# Size budget covers a full request body; the time budget still bounds slow clients.
DRAIN_TIMEOUT_S = 0.075
DRAIN_MAX_BYTES = MAX_BODY_BYTES
# Fixed rejection workers + bounded queue: connection storms cannot create unbounded threads.
REJECT_WORKERS = 4
REJECT_QUEUE_SIZE = 64
REJECT_FAST_TIMEOUT_S = 0.01
TOKEN_RE = re.compile(r"^[A-Za-z0-9_-]{6,128}$")

# Ranges commonly assigned to TUN/VPN virtual adapters; never advertise them as the LAN address.
_EXCLUDED_NETWORKS = (
    ipaddress.ip_network("198.18.0.0/15"),
    ipaddress.ip_network("100.64.0.0/10"),
)
_RECV_FATAL_ERRNOS = {
    errno.EBADF,
    errno.EINVAL,
    getattr(errno, "ENOTSOCK", 88),
    10004,  # WSAEINTR (socket closed while blocked)
    10038,  # WSAENOTSOCK
}


def drain_socket(
    sock: socket.socket,
    timeout: float = DRAIN_TIMEOUT_S,
    max_bytes: int = DRAIN_MAX_BYTES,
) -> None:
    """Read and discard already-arrived request bytes before closing.

    On Windows, close() with unread data in the receive buffer emits RST, so a
    client that sent a request sees WSAECONNRESET instead of our 503/400 reply.
    A short bounded drain lets close() send a normal FIN. Never blocks longer
    than ``timeout``.
    """
    deadline = time.monotonic() + timeout
    total = 0
    try:
        sock.settimeout(timeout)
    except OSError:
        return
    while total < max_bytes:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        try:
            sock.settimeout(remaining)
            chunk = sock.recv(min(65536, max_bytes - total))
        except (OSError, ValueError):
            break
        if not chunk:
            break
        total += len(chunk)


class BadRequest(Exception):
    pass


class _ClosedStream:
    """Placeholder for rfile/wfile once a WebSocket closes its socket.

    BaseHTTPRequestHandler.handle_one_request() flushes self.wfile after the
    handler returns; closing the real stream first would make that raise
    ValueError, so swap in a no-op closed stream.
    """

    closed = True

    def flush(self) -> None:
        pass

    def close(self) -> None:
        pass


def js_literal(value: str) -> str:
    """Encode a string as a JS literal that is safe inside an inline <script>."""
    return (
        json.dumps(value)
        .replace("<", "\\u003c")
        .replace(">", "\\u003e")
        .replace("&", "\\u0026")
    )


def is_usable_lan_ip(addr: str) -> bool:
    try:
        ip = ipaddress.IPv4Address(addr)
    except ValueError:
        return False
    if ip.is_loopback or ip.is_link_local or ip.is_unspecified or ip.is_multicast:
        return False
    if not ip.is_private:
        return False
    if any(ip in net for net in _EXCLUDED_NETWORKS):
        return False
    return True


def pick_lan_ip(route_addrs: list[str], interface_addrs: list[str]) -> str | None:
    """Pick an advertised LAN IPv4: prefer the default-route source, then enumerated interfaces."""
    for addr in route_addrs:
        if is_usable_lan_ip(addr):
            return addr
    for addr in interface_addrs:
        if is_usable_lan_ip(addr):
            return addr
    return None


def route_ip(probe_ip: str = "223.5.5.5") -> str | None:
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect((probe_ip, 80))  # no packet is sent for UDP connect
        return s.getsockname()[0]
    except OSError:
        return None
    finally:
        s.close()


def list_interface_ipv4() -> list[str]:
    addrs: list[str] = []
    try:
        infos = socket.getaddrinfo(socket.gethostname(), None, socket.AF_INET)
    except OSError:
        return addrs
    for info in infos:
        addr = info[4][0]
        if addr not in addrs:
            addrs.append(addr)
    return addrs


def lan_ip() -> str | None:
    route = route_ip()
    return pick_lan_ip([route] if route else [], list_interface_ipv4())


def resolve_addresses(
    host: str,
    ip_override: str | None,
    stun_host_override: str | None,
    route: str | None = None,
    interfaces: list[str] | None = None,
) -> tuple[str, str] | None:
    """Resolve the advertised IP and STUN host; return None if no usable LAN address exists."""
    ip: str | None = None
    if ip_override is not None:
        ip = ip_override
    elif host and host not in ("0.0.0.0", "::", "") and _looks_like_ipv4(host):
        ip = host
    if ip is None:
        if interfaces is None:
            interfaces = list_interface_ipv4()
        ip = pick_lan_ip([route] if route else [], interfaces)
    if ip is None:
        return None
    stun_host = stun_host_override if stun_host_override is not None else ip
    return ip, stun_host


def _looks_like_ipv4(value: str) -> bool:
    try:
        ipaddress.IPv4Address(value)
        return True
    except ValueError:
        return False


def disable_udp_connreset(sock: socket.socket) -> None:
    """On Windows, stop ICMP port-unreachable from surfacing as WSAECONNRESET on UDP recv."""
    if sys.platform != "win32":
        return
    code = getattr(socket, "SIO_UDP_CONNRESET", 0x9800000C)
    try:
        sock.ioctl(code, False)
    except (OSError, ValueError, AttributeError):
        pass


def stun_response(data: bytes, addr: tuple[str, int]) -> bytes | None:
    if len(data) < 20 or struct.unpack_from("!H", data)[0] != 0x0001:
        return None
    if data[4:8] != struct.pack("!I", STUN_MAGIC):
        return None
    tid = data[8:20]
    port = addr[1] ^ (STUN_MAGIC >> 16)
    ip = bytes(a ^ b for a, b in zip(socket.inet_aton(addr[0]), data[4:8]))
    attr = struct.pack("!HHBBH", 0x0020, 8, 0, 1, port) + ip
    return struct.pack("!HH", 0x0101, len(attr)) + data[4:20] + attr


def set_dscp(sock: socket.socket, dscp: int) -> None:
    if dscp:
        try:
            sock.setsockopt(socket.IPPROTO_IP, socket.IP_TOS, dscp << 2)
        except OSError:
            pass  # OS or driver may ignore DSCP; the packet is still marked where possible


def serve_stun(sock: socket.socket, stop: threading.Event | None = None) -> None:
    stop = stop or threading.Event()
    failures = 0
    while not stop.is_set():
        try:
            data, addr = sock.recvfrom(65535)
            failures = 0
        except OSError as exc:
            if stop.is_set():
                return
            if exc.errno in _RECV_FATAL_ERRNOS or getattr(exc, "winerror", None) in _RECV_FATAL_ERRNOS:
                return
            # Transient errors (oversized datagram, ICMP-induced reset, etc.) must not end the STUN thread.
            failures += 1
            if failures <= 3:
                print(f"STUN recv transient error: {exc}")
            stop.wait(min(0.05, 0.005 * failures))
            continue
        try:
            response = stun_response(data, addr)
            if response:
                sock.sendto(response, addr)
        except OSError:
            pass


class Session:
    def __init__(self) -> None:
        self.phone_online = False
        self.dscp = 0
        self.subscribers: dict[str, set[queue.Queue]] = {"pc": set(), "phone": set()}
        self.lock = threading.Lock()
        self.pc: RTCPeerConnection | None = None
        self.ws_count = 0

    def subscribe(self, role: str) -> queue.Queue:
        q: queue.Queue = queue.Queue()
        with self.lock:
            self.subscribers[role].add(q)
        return q

    def unsubscribe(self, role: str, q: queue.Queue) -> None:
        with self.lock:
            self.subscribers[role].discard(q)

    def publish(self, role: str, event: dict) -> None:
        with self.lock:
            targets = list(self.subscribers[role])
        for q in targets:
            q.put(event)


class Tester:
    def __init__(
        self,
        port: int,
        stun_port: int,
        ip: str | None = None,
        stun_host: str | None = None,
        max_sessions: int = MAX_SESSIONS,
    ) -> None:
        self.port = port
        if ip is None:
            ip = lan_ip()
            if ip is None:
                raise RuntimeError("cannot determine a usable LAN IPv4 address; pass ip=...")
        self.ip = ip
        self.stun_host = stun_host or self.ip
        self.stun_url = f"stun:{self.stun_host}:{stun_port}"
        self.sessions: "collections.OrderedDict[str, Session]" = collections.OrderedDict()
        self.max_sessions = max(1, int(max_sessions))
        self.lock = threading.Lock()
        self.dscp = 0
        self.loop = asyncio.new_event_loop()
        self._patch_udp_dscp()
        self._loop_thread = threading.Thread(target=self._run_loop, daemon=True)
        self._loop_thread.start()

    def _patch_udp_dscp(self) -> None:
        # aioice opens its UDP sockets internally; mark them as they are created.
        create_endpoint = self.loop.create_datagram_endpoint
        tester = self

        def create(*args, **kwargs):
            future = create_endpoint(*args, **kwargs)

            async def wrapped():
                transport, protocol = await future
                sock = transport.get_extra_info("socket")
                if sock is not None:
                    set_dscp(sock, tester.dscp)
                return transport, protocol

            return wrapped()

        self.loop.create_datagram_endpoint = create

    def _run_loop(self) -> None:
        asyncio.set_event_loop(self.loop)
        self.loop.run_forever()

    def _close_pcs(self, pcs: list) -> None:
        for pc in pcs:
            try:
                asyncio.run_coroutine_threadsafe(pc.close(), self.loop)
            except RuntimeError:
                pass

    def new_session(self) -> tuple[str, Session]:
        with self.lock:
            token = secrets.token_urlsafe(6)
            while token in self.sessions:
                token = secrets.token_urlsafe(6)
            evicted = []
            while len(self.sessions) >= self.max_sessions:
                _, old = self.sessions.popitem(last=False)
                if old.pc is not None:
                    evicted.append(old.pc)
                    old.pc = None
            session = Session()
            self.sessions[token] = session
        self._close_pcs(evicted)
        return token, session

    def get_session(self, token: object) -> Session | None:
        if not isinstance(token, str) or not TOKEN_RE.fullmatch(token):
            return None
        with self.lock:
            session = self.sessions.get(token)
            if session is not None:
                self.sessions.move_to_end(token)
            return session

    def phone_url(self, token: str) -> str:
        return f"http://{self.ip}:{self.port}/p?t={token}"

    async def _answer(self, token: str, sdp: str) -> str:
        session = self.get_session(token)
        if session is None:
            raise ValueError("unknown session token")
        if not isinstance(sdp, str) or not sdp.strip():
            raise ValueError("missing sdp")
        if session.pc is not None:
            old = session.pc
            session.pc = None
            await old.close()
        pc = RTCPeerConnection(
            configuration=RTCConfiguration(iceServers=[RTCIceServer(self.stun_url)])
        )
        session.pc = pc

        @pc.on("datachannel")
        def on_datachannel(channel) -> None:
            @channel.on("message")
            def echo(message) -> None:
                payload = message.encode() if isinstance(message, str) else message
                try:
                    channel.send(payload)
                except Exception:
                    pass  # peer closed or send buffer is full

        await pc.setRemoteDescription(RTCSessionDescription(sdp=sdp, type="offer"))
        answer = await pc.createAnswer()
        await pc.setLocalDescription(answer)
        for _ in range(100):
            if pc.iceGatheringState == "complete":
                break
            await asyncio.sleep(0.1)
        return pc.localDescription.sdp

    def answer(self, token: str, sdp: str) -> str:
        future = asyncio.run_coroutine_threadsafe(self._answer(token, sdp), self.loop)
        return future.result(timeout=30)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    @property
    def app(self) -> Tester:
        return self.server.app  # type: ignore[attr-defined]

    def setup(self) -> None:
        super().setup()
        try:
            self.connection.settimeout(SOCKET_TIMEOUT_S)
        except OSError:
            pass

    def log_message(self, fmt: str, *args) -> None:
        print("%s - %s" % (self.address_string(), fmt % args))

    def _send(self, status: int, body: bytes, content_type: str, extra: dict | None = None) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        for key, value in (extra or {}).items():
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(body)

    def _json(self, payload: dict, status: int = 200) -> None:
        self._send(status, json.dumps(payload).encode(), "application/json")

    def _body(self) -> dict:
        if self.headers.get_all("Transfer-Encoding"):
            raise BadRequest("unsupported Transfer-Encoding")
        raw_values = self.headers.get_all("Content-Length")
        if not raw_values:
            return {}
        if len(raw_values) != 1:
            raise BadRequest("duplicate Content-Length")
        text = raw_values[0].strip()
        if not re.fullmatch(r"[0-9]+", text):
            raise BadRequest("invalid Content-Length")
        try:
            size = int(text)
        except ValueError:
            raise BadRequest("invalid Content-Length")
        if size > MAX_BODY_BYTES:
            raise BadRequest("Content-Length out of range")
        if size == 0:
            return {}
        try:
            data = self.rfile.read(size)
        except (TimeoutError, OSError):
            raise BadRequest("request body read failed")
        if len(data) != size:
            raise BadRequest("incomplete request body")
        try:
            parsed = json.loads(data)
        except (ValueError, UnicodeDecodeError):
            return {}
        if not isinstance(parsed, dict):
            return {}
        return parsed

    def _require_session(self, token: object) -> Session | None:
        if not isinstance(token, str) or not token:
            self._send(400, b"missing token", "text/plain")
            return None
        session = self.app.get_session(token)
        if session is None:
            self._send(403, b"unknown session", "text/plain")
            return None
        return session

    def do_GET(self) -> None:
        parsed = urlparse(self.path)
        path = parsed.path
        query = parse_qs(parsed.query)

        if path == "/":
            token, _ = self.app.new_session()
            page = (HERE / "pc.html").read_text(encoding="utf-8")
            page = (
                page.replace("__TOKEN__", html.escape(token))
                .replace("__PHONE_URL__", html.escape(self.app.phone_url(token)))
                .replace("__STUN_URL__", html.escape(self.app.stun_url))
            )
            self._send(200, page.encode(), "text/html; charset=utf-8")
            return

        if path == "/qr":
            token = query.get("t", [""])[0]
            if self._require_session(token) is None:
                return
            out = io.BytesIO()
            qrcode.make(
                self.app.phone_url(token),
                image_factory=SvgPathImage,
                box_size=6,
                border=2,
            ).save(out)
            svg = out.getvalue().decode("utf-8")
            # Transparent QR becomes invisible on a dark page; pin a white quiet zone.
            svg = svg.replace('xmlns="http://www.w3.org/2000/svg">',
                              'xmlns="http://www.w3.org/2000/svg"><rect width="100%" height="100%" fill="#fff"/>', 1)
            self._send(200, svg.encode("utf-8"), "image/svg+xml")
            return

        if path == "/p":
            token = query.get("t", [""])[0]
            if self._require_session(token) is None:
                return
            page = (HERE / "phone.html").read_text(encoding="utf-8")
            page = (
                page.replace("__TOKEN__", js_literal(token))
                .replace("__STUN_URL__", js_literal(self.app.stun_url))
            )
            self._send(200, page.encode(), "text/html; charset=utf-8")
            return

        if path == "/ws":
            self._websocket(query)
            return

        if path == "/api/events":
            token = query.get("t", [""])[0]
            role = query.get("role", ["pc"])[0]
            if role not in ("pc", "phone"):
                self._send(400, b"bad role", "text/plain")
                return
            session = self._require_session(token)
            if session is None:
                return
            q = session.subscribe(role)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "keep-alive")
            self.end_headers()
            self.close_connection = True
            try:
                self.wfile.write(
                    ("data: " + json.dumps({"type": "status", "phone": session.phone_online}) + "\n\n").encode()
                )
                self.wfile.flush()
                while True:
                    try:
                        event = q.get(timeout=15)
                        payload = "data: " + json.dumps(event) + "\n\n"
                    except queue.Empty:
                        payload = ": keepalive\n\n"
                    self.wfile.write(payload.encode())
                    self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError, TimeoutError, OSError):
                pass
            finally:
                session.unsubscribe(role, q)
            return

        self._send(404, b"not found", "text/plain")

    def do_POST(self) -> None:
        path = urlparse(self.path).path
        try:
            body = self._body()
        except BadRequest as exc:
            self.close_connection = True
            self._send(400, str(exc).encode(), "text/plain", {"Connection": "close"})
            drain_socket(self.connection)
            return

        if path not in ("/api/register", "/api/command", "/api/metrics", "/api/rtc/offer"):
            self._send(404, b"not found", "text/plain")
            return

        token = body.get("token", "")
        session = self._require_session(token)
        if session is None:
            return

        if path == "/api/register":
            session.phone_online = True
            session.publish("pc", {"type": "status", "phone": True})
            self._json({"ok": True})
            return

        if path == "/api/command":
            config = body.get("config", {})
            if not isinstance(config, dict):
                config = {}
            try:
                dscp = int(config.get("dscp", 0))
            except (TypeError, ValueError):
                dscp = 0
            session.dscp = self.app.dscp = dscp
            session.publish(
                "phone",
                {
                    "type": "command",
                    "command": body.get("command"),
                    "config": config,
                },
            )
            self._json({"ok": True})
            return

        if path == "/api/metrics":
            session.publish("pc", {"type": "metrics", "metrics": body.get("metrics", {})})
            self._json({"ok": True})
            return

        if path == "/api/rtc/offer":
            sdp = body.get("sdp", "")
            if not isinstance(sdp, str) or not sdp.strip():
                self._json({"error": "missing sdp"}, 400)
                return
            try:
                answer_sdp = self.app.answer(token, sdp)
                self._json({"sdp": answer_sdp})
            except Exception as exc:
                self._json({"error": str(exc)}, 500)
            return

    def _read_exact(self, count: int) -> bytes:
        chunks = []
        remaining = count
        while remaining:
            chunk = self.connection.recv(remaining)
            if not chunk:
                raise ConnectionError("closed")
            chunks.append(chunk)
            remaining -= len(chunk)
        return b"".join(chunks)

    def _read_frame(self) -> tuple[int, bytes]:
        head = self._read_exact(2)
        opcode = head[0] & 0x0F
        masked = bool(head[1] & 0x80)
        length = head[1] & 0x7F
        if length == 126:
            length = struct.unpack("!H", self._read_exact(2))[0]
        elif length == 127:
            length = struct.unpack("!Q", self._read_exact(8))[0]
        if length > 1 << 20:
            raise ValueError("frame too large")
        mask = self._read_exact(4) if masked else b""
        payload = self._read_exact(length)
        if masked:
            payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        return opcode, payload

    def _write_frame(self, opcode: int, payload: bytes) -> None:
        head = bytes([0x80 | opcode])
        if len(payload) < 126:
            head += bytes([len(payload)])
        elif len(payload) < 65536:
            head += bytes([126]) + struct.pack("!H", len(payload))
        else:
            head += bytes([127]) + struct.pack("!Q", len(payload))
        self.connection.sendall(head + payload)

    def _websocket(self, query: dict) -> None:
        key = self.headers.get("Sec-WebSocket-Key")
        if self.headers.get("Upgrade", "").lower() != "websocket" or not key:
            self.close_connection = True
            self._send(400, b"expected websocket upgrade", "text/plain", {"Connection": "close"})
            drain_socket(self.connection)
            return
        token = query.get("t", [""])[0]
        session = self.app.get_session(token)
        if session is None:
            self.close_connection = True
            self._send(403, b"unknown session", "text/plain", {"Connection": "close"})
            drain_socket(self.connection)
            return
        with session.lock:
            over_cap = session.ws_count >= MAX_WS_PER_SESSION
            if not over_cap:
                session.ws_count += 1
        if over_cap:
            self.close_connection = True
            self._send(503, b"too many websockets", "text/plain", {"Connection": "close"})
            drain_socket(self.connection)
            return
        try:
            try:
                set_dscp(self.connection, session.dscp)
                accept = base64.b64encode(hashlib.sha1((key + WS_GUID).encode()).digest()).decode()
                self.send_response(101)
                self.send_header("Upgrade", "websocket")
                self.send_header("Connection", "Upgrade")
                self.send_header("Sec-WebSocket-Accept", accept)
                self.end_headers()
                # 空闲超时回收残留连接，避免浏览器重试时占满全局连接槽位。
                try:
                    self.connection.settimeout(WS_IDLE_TIMEOUT_S)
                except OSError:
                    pass
                while True:
                    opcode, payload = self._read_frame()
                    if opcode == 0x8:
                        self._write_frame(0x8, b"")
                        break
                    if opcode == 0x9:
                        self._write_frame(0xA, payload)
                    elif opcode in (0x1, 0x2):
                        self._write_frame(opcode, payload)
            except (ConnectionError, OSError, ValueError):
                pass
        finally:
            with session.lock:
                session.ws_count = max(0, session.ws_count - 1)
            # Stop BaseHTTPRequestHandler.handle() from waiting for another
            # request, and release rfile/wfile/socket so FIN is immediate.
            self.close_connection = True
            for name in ("wfile", "rfile"):
                stream = getattr(self, name, None)
                if stream is not None:
                    try:
                        stream.close()
                    except (OSError, ValueError):
                        pass
            self.wfile = _ClosedStream()
            self.rfile = _ClosedStream()
            try:
                self.connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                self.connection.close()
            except OSError:
                pass


class Server(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = os.name != "nt"
    request_queue_size = 32

    def __init__(self, address, app: Tester, max_connections: int = MAX_CONNECTIONS) -> None:
        self.app = app
        self._conn_sem = threading.BoundedSemaphore(max(1, int(max_connections)))
        # Initialise rejection-pool state before bind: TCPServer.__init__ calls
        # server_close() when binding fails.
        self._reject_queue: queue.Queue = queue.Queue(maxsize=max(1, int(REJECT_QUEUE_SIZE)))
        self._reject_stop = threading.Event()
        self._reject_threads: list[threading.Thread] = []
        super().__init__(address, Handler)
        for index in range(max(1, int(REJECT_WORKERS))):
            thread = threading.Thread(
                target=self._reject_worker,
                name="wifitest-reject-{}".format(index),
                daemon=True,
            )
            thread.start()
            self._reject_threads.append(thread)

    def server_close(self) -> None:
        super().server_close()
        if not hasattr(self, "_reject_stop"):
            return
        self._reject_stop.set()
        # Close sockets still waiting for a rejection worker; no thread per connection.
        while True:
            try:
                request = self._reject_queue.get_nowait()
            except queue.Empty:
                break
            try:
                self.shutdown_request(request)
            except OSError:
                pass
            finally:
                self._reject_queue.task_done()
        for thread in self._reject_threads:
            thread.join(timeout=0.5)
        self._reject_threads = []

    def _reject_worker(self) -> None:
        while not self._reject_stop.is_set():
            try:
                request = self._reject_queue.get(timeout=0.1)
            except queue.Empty:
                continue
            try:
                self._reject_request(request)
            finally:
                self._reject_queue.task_done()

    def server_bind(self) -> None:
        if os.name == "nt":
            exclusive = getattr(socket, "SO_EXCLUSIVEADDRUSE", -5)
            try:
                self.socket.setsockopt(socket.SOL_SOCKET, exclusive, 1)
            except OSError:
                pass
        super().server_bind()

    def _reject_request(self, request, timeout: float = DRAIN_TIMEOUT_S) -> None:
        try:
            try:
                request.sendall(
                    b"HTTP/1.1 503 Service Unavailable\r\n"
                    b"Content-Length: 0\r\nConnection: close\r\n\r\n"
                )
            except OSError:
                pass
            # Drain so the client can read the 503 and Windows sees FIN instead of RST.
            drain_socket(request, timeout=timeout)
        finally:
            try:
                self.shutdown_request(request)
            except OSError:
                pass

    def _enqueue_reject(self, request) -> None:
        if not self._reject_stop.is_set():
            try:
                self._reject_queue.put_nowait(request)
                return
            except queue.Full:
                pass
        # Queue full (or shutting down): reject inline with a short drain so the
        # accept loop stays bounded and no extra thread is created.
        self._reject_request(request, timeout=REJECT_FAST_TIMEOUT_S)

    def process_request(self, request, client_address) -> None:
        if not self._conn_sem.acquire(blocking=False):
            self._enqueue_reject(request)
            return
        try:
            super().process_request(request, client_address)
        except Exception:
            self._conn_sem.release()
            raise

    def process_request_thread(self, request, client_address) -> None:
        try:
            super().process_request_thread(request, client_address)
        finally:
            self._conn_sem.release()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8000)
    parser.add_argument("--host", default="0.0.0.0", help="HTTP/STUN bind address (default 0.0.0.0)")
    parser.add_argument("--ip", default=None, help="advertised LAN IPv4 for phone URL/QR (default: auto-detect)")
    parser.add_argument("--stun-host", default=None, help="advertised STUN host (default: same as --ip)")
    args = parser.parse_args()

    if not (1 <= args.port <= 65535):
        parser.error("--port must be in 1..65535")
    if args.ip is not None and not _looks_like_ipv4(args.ip):
        parser.error(f"--ip must be an IPv4 address: {args.ip}")
    if args.stun_host is not None and not args.stun_host.strip():
        parser.error("--stun-host must not be empty")

    route = None
    wildcard_host = not args.host or args.host in ("0.0.0.0", "::")
    if args.ip is None and (wildcard_host or not _looks_like_ipv4(args.host)):
        route = route_ip()
    resolved = resolve_addresses(args.host, args.ip, args.stun_host, route=route)
    if resolved is None:
        raise SystemExit(
            "Cannot determine a usable LAN IPv4 address (loopback/link-local/TUN ranges are ignored). "
            "Pass --ip <pc-lan-ip> explicitly."
        )
    ip, stun_host = resolved
    if not is_usable_lan_ip(ip):
        print(f"Warning: advertised IP {ip} is not a typical LAN address; phones may not reach it.", file=sys.stderr)

    bind_host = "0.0.0.0" if args.host in ("", "0.0.0.0", "::") else args.host
    stun_sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    disable_udp_connreset(stun_sock)
    stun_port = 3478
    for candidate in (3478, 53478):
        try:
            stun_sock.bind((bind_host, candidate))
            stun_port = candidate
            break
        except OSError:
            continue
    else:
        stun_sock.close()
        raise SystemExit("No free STUN port (3478 / 53478)")
    stun_stop = threading.Event()
    threading.Thread(target=serve_stun, args=(stun_sock, stun_stop), daemon=True, name="stun").start()

    app = Tester(args.port, stun_port, ip=ip, stun_host=stun_host)
    if bind_host == "0.0.0.0":
        print(
            "Note: HTTP/STUN listen on all interfaces without auth; pass --host 127.0.0.1 to restrict.",
            file=sys.stderr,
        )
    try:
        server = Server((bind_host, args.port), app)
    except OSError as exc:
        stun_stop.set()
        stun_sock.close()
        raise SystemExit(
            f"Cannot bind HTTP {bind_host}:{args.port}: {exc} "
            "(is another instance already running on this port?)"
        )
    print(f"PC open: http://{app.ip}:{args.port}")
    print(f"STUN:    {app.stun_url}")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        stun_stop.set()
        stun_sock.close()


if __name__ == "__main__":
    main()
