import re
import socket
import struct
import threading
import unittest
import urllib.request

from app import STUN_MAGIC, Server, Tester, set_dscp, stun_response


class AppTest(unittest.TestCase):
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

    def test_pages_and_qr(self):
        app = Tester(8000, 3478)
        server = Server(("127.0.0.1", 0), app)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            base = f"http://127.0.0.1:{server.server_address[1]}"
            with urllib.request.urlopen(base, timeout=5) as response:
                page = response.read().decode()
            self.assertIn("局域网时延", page)
            token = re.search(r'const TOKEN = "([^"]+)"', page)
            self.assertIsNotNone(token)
            with urllib.request.urlopen(f"{base}/p?t={token.group(1)}", timeout=5) as response:
                self.assertIn("手机端", response.read().decode())
            with urllib.request.urlopen(f"{base}/qr?t={token.group(1)}", timeout=5) as response:
                self.assertEqual(response.headers["Content-Type"], "image/svg+xml")
                svg = response.read()
                self.assertIn(b"<svg", svg)
                self.assertIn(b'fill="#fff"', svg)
                self.assertIn(b'fill="#000000"', svg)
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)


if __name__ == "__main__":
    unittest.main()
