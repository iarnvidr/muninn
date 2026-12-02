import socket
import sys
import threading
import unittest
from pathlib import Path

from client_proxy import ProxyServer, pac, ssh_command
from gateway import child_environment


class ClientProxyTests(unittest.TestCase):
    def test_child_environment_drops_browser_cookie_files_in_client_proxy_mode(self):
        inherited = {
            "MUNINN_BROWSER_COOKIE_FILE": "/secret/youtube.json",
            "MUNINN_BROWSER_TIKTOK_COOKIE_FILE": "/secret/tiktok.json",
        }
        env = child_environment(True, inherited, Path("/tmp/browser"))
        self.assertNotIn("MUNINN_BROWSER_COOKIE_FILE", env)
        self.assertNotIn("MUNINN_BROWSER_TIKTOK_COOKIE_FILE", env)
        self.assertEqual(env["MUNINN_CLIENT_CAPTURE_PROXY"], "1")

    def test_pac_scope_and_no_direct_fallback(self):
        text = pac(47874)
        self.assertIn("accounts.youtube.com", text)
        self.assertIn("googlevideo.com", text)
        self.assertIn("tiktok.com", text)
        self.assertIn("PROXY 127.0.0.1:47874", text)
        self.assertNotIn("PROXY 127.0.0.1:47874; DIRECT", text)
        self.assertIn("host === domains[i]", text)
        self.assertIn("dnsDomainIs(host, '.' + domains[i])", text)

    def test_ssh_is_fixed_and_requires_host_verification(self):
        cmd = ssh_command("user@optiplex", "/tmp/fixture")
        self.assertIn("StrictHostKeyChecking=yes", cmd)
        self.assertEqual(cmd[-7:], ["docker", "exec", "-i", "muninn-preview", "python3",
                                     "/opt/muninn-preview/client_proxy.py", "--stdio"])
        for bad in ("-oProxyCommand=evil", "host;evil", "host\ncommand"):
            with self.assertRaises(ValueError):
                ssh_command(bad, "/tmp/fixture")

    def test_local_relay_passes_bytes_in_both_directions(self):
        # Substitute a local echo subprocess for SSH. No remote browser, no
        # credentials, and no external network needed to exercise the transport.
        command = [sys.executable, "-u", "-c",
                   "import os; b=os.read(0, 65536); os.write(1,b);"]
        with ProxyServer(("127.0.0.1", 0), command) as server:
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                with socket.create_connection(server.server_address, timeout=5) as client:
                    client.sendall(b"CONNECT www.youtube.com:443 HTTP/1.1\r\n\r\n")
                    client.shutdown(socket.SHUT_WR)
                    reply = b""
                    while data := client.recv(4096):
                        reply += data
                    self.assertEqual(reply, b"CONNECT www.youtube.com:443 HTTP/1.1\r\n\r\n")
            finally:
                server.shutdown()
                thread.join()


if __name__ == "__main__":
    unittest.main()
