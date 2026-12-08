"""LAN TCP/UDP-like network tester: PC dashboard + phone worker.

Run: python app.py [--port 8000]
Open http://<pc-lan-ip>:8000 on the PC, scan the QR with the phone.
"""

from __future__ import annotations

import argparse
import asyncio
import base64
import hashlib
import html
import io
import json
import queue
import secrets
import socket
import struct
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

import qrcode
from aiortc import RTCConfiguration, RTCIceServer, RTCPeerConnection, RTCSessionDescription
from qrcode.image.svg import SvgPathImage

HERE = Path(__file__).resolve().parent
WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
STUN_MAGIC = 0x2112A442


def lan_ip() -> str:
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("223.5.5.5", 80))  # no packet is sent for UDP connect
        return s.getsockname()[0]
    except OSError:
        return "127.0.0.1"
    finally:
        s.close()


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


def serve_stun(sock: socket.socket) -> None:
    while True:
        try:
            data, addr = sock.recvfrom(2048)
        except OSError:
            return
        try:
            response = stun_response(data, addr)
            if response:
                sock.sendto(response, addr)
        except OSError:
            pass


class Session:
    def __init__(self) -> None:
        self.token = secrets.token_urlsafe(6)
        self.phone_online = False
        self.dscp = 0
        self.subscribers: dict[str, set[queue.Queue]] = {"pc": set(), "phone": set()}
        self.lock = threading.Lock()
        self.pc: RTCPeerConnection | None = None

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
    def __init__(self, port: int, stun_port: int) -> None:
        self.port = port
        self.ip = lan_ip()
        self.stun_port = stun_port
        self.stun_url = f"stun:{self.ip}:{stun_port}"
        self.sessions: dict[str, Session] = {}
        self.lock = threading.Lock()
        self.dscp = 0
        self.loop = asyncio.new_event_loop()
        self._patch_udp_dscp()
        threading.Thread(target=self._run_loop, daemon=True).start()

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

    def session(self, token: str) -> Session:
        with self.lock:
            return self.sessions.setdefault(token, Session())

    def phone_url(self, token: str) -> str:
        return f"http://{self.ip}:{self.port}/p?t={token}"

    async def _answer(self, token: str, sdp: str) -> str:
        session = self.session(token)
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
        size = int(self.headers.get("Content-Length", "0"))
        try:
            return json.loads(self.rfile.read(size) or b"{}")
        except (ValueError, UnicodeDecodeError):
            return {}

    def do_GET(self) -> None:
        parsed = urlparse(self.path)
        path = parsed.path
        query = parse_qs(parsed.query)

        if path == "/":
            token = secrets.token_urlsafe(6)
            self.app.session(token)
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
            if not token:
                self._send(400, b"missing token", "text/plain")
                return
            page = (HERE / "phone.html").read_text(encoding="utf-8")
            page = (
                page.replace("__TOKEN__", html.escape(token))
                .replace("__STUN_URL__", html.escape(self.app.stun_url))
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
            session = self.app.session(token)
            q = session.subscribe(role)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "keep-alive")
            self.end_headers()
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
            except (BrokenPipeError, ConnectionResetError, OSError):
                pass
            finally:
                session.unsubscribe(role, q)
            return

        self._send(404, b"not found", "text/plain")

    def do_POST(self) -> None:
        path = urlparse(self.path).path
        body = self._body()
        token = body.get("token", "")

        if path == "/api/register":
            session = self.app.session(token)
            session.phone_online = True
            session.publish("pc", {"type": "status", "phone": True})
            self._json({"ok": True})
            return

        if path == "/api/command":
            session = self.app.session(token)
            try:
                dscp = int(body.get("config", {}).get("dscp", 0))
            except (TypeError, ValueError):
                dscp = 0
            session.dscp = self.app.dscp = dscp
            session.publish(
                "phone",
                {
                    "type": "command",
                    "command": body.get("command"),
                    "config": body.get("config", {}),
                },
            )
            self._json({"ok": True})
            return

        if path == "/api/metrics":
            session = self.app.session(token)
            session.publish("pc", {"type": "metrics", "metrics": body.get("metrics", {})})
            self._json({"ok": True})
            return

        if path == "/api/rtc/offer":
            try:
                sdp = self.app.answer(token, body.get("sdp", ""))
                self._json({"sdp": sdp})
            except Exception as exc:
                self._json({"error": str(exc)}, 500)
            return

        self._send(404, b"not found", "text/plain")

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
            self._send(400, b"expected websocket upgrade", "text/plain")
            return
        token = query.get("t", [""])[0]
        if token not in self.app.sessions:
            self._send(403, b"unknown session", "text/plain")
            return
        set_dscp(self.connection, self.app.session(token).dscp)
        accept = base64.b64encode(hashlib.sha1((key + WS_GUID).encode()).digest()).decode()
        self.send_response(101)
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", accept)
        self.end_headers()
        self.connection.settimeout(None)
        try:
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
            try:
                self.connection.close()
            except OSError:
                pass


class Server(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address, app: Tester) -> None:
        self.app = app
        super().__init__(address, Handler)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8000)
    args = parser.parse_args()

    stun_sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    stun_port = 3478
    for candidate in (3478, 53478):
        try:
            stun_sock.bind(("0.0.0.0", candidate))
            stun_port = candidate
            break
        except OSError:
            continue
    else:
        raise SystemExit("No free STUN port (3478 / 53478)")
    threading.Thread(target=serve_stun, args=(stun_sock,), daemon=True).start()

    app = Tester(args.port, stun_port)
    server = Server(("0.0.0.0", args.port), app)
    print(f"PC open: http://{app.ip}:{args.port}")
    print(f"STUN:    {app.stun_url}")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        stun_sock.close()


if __name__ == "__main__":
    main()
