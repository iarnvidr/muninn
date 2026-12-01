"""Private client transport for the existing Muninn CONNECT capture proxy.

Run --stdio only inside the server container through an authenticated SSH
docker-exec session. Run --listen on the owner's device. Neither side exposes
a public proxy, remote browser, credential-export API, or TLS trust bypass.
"""
import argparse
import contextlib
import http.server
import os
import re
import socket
import socketserver
import subprocess
import threading
import tempfile

CORE_PORT = 47874
PROVIDERS = ("youtube.com", "ytimg.com", "googlevideo.com", "tiktok.com", "tiktokv.com", "byteoversea.com")


def pac(port):
    if not isinstance(port, int) or not 1 <= port <= 65535:
        raise ValueError("Invalid local proxy port")
    domains = ", ".join(repr(d) for d in PROVIDERS)
    return (
        "function FindProxyForURL(url, host) {\n"
        "  host = host.toLowerCase().replace(/\\.$/, '');\n"
        "  if (host === 'accounts.youtube.com' || dnsDomainIs(host, '.accounts.youtube.com')) return 'DIRECT';\n"
        f"  var domains = [{domains}];\n"
        "  for (var i = 0; i < domains.length; i++) {\n"
        f"    if (host === domains[i] || dnsDomainIs(host, '.' + domains[i])) return 'PROXY 127.0.0.1:{port}';\n"
        "  }\n  return 'DIRECT';\n}\n"
    )


def write_all(fd, data):
    while data:
        written = os.write(fd, data)
        data = data[written:]


def stdio_to_proxy():
    # The SSH caller authenticates to the host independently of the PWA.
    # This command has a fixed target: no caller-supplied host or port.
    with socket.create_connection(("127.0.0.1", CORE_PORT), timeout=5) as conn:
        conn.settimeout(None)

        def upload():
            try:
                while data := os.read(0, 65536):
                    conn.sendall(data)
            except OSError:
                pass
            finally:
                with contextlib.suppress(OSError):
                    conn.shutdown(socket.SHUT_WR)

        threading.Thread(target=upload, daemon=True).start()
        try:
            while data := conn.recv(65536):
                write_all(1, data)
        except OSError:
            pass


class ProxyServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True
    request_queue_size = 64

    def __init__(self, address, command):
        self.command = command
        self.slots = threading.BoundedSemaphore(32)
        super().__init__(address, RelayHandler)


class RelayHandler(socketserver.BaseRequestHandler):
    def handle(self):
        if not self.server.slots.acquire(blocking=False):
            return
        proc = None
        try:
            # No shell interpolation, no remote destination chosen by the browser.
            proc = subprocess.Popen(self.server.command, stdin=subprocess.PIPE, stdout=subprocess.PIPE)

            def upload():
                try:
                    while data := self.request.recv(65536):
                        write_all(proc.stdin.fileno(), data)
                except (OSError, ValueError):
                    pass
                finally:
                    with contextlib.suppress(OSError):
                        proc.stdin.close()

            sender = threading.Thread(target=upload, daemon=True)
            sender.start()
            while data := os.read(proc.stdout.fileno(), 65536):
                self.request.sendall(data)
        except OSError:
            pass
        finally:
            with contextlib.suppress(OSError):
                self.request.shutdown(socket.SHUT_RDWR)
            if proc:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()
                with contextlib.suppress(OSError):
                    proc.stdin.close()
                proc.stdout.close()
            self.server.slots.release()


class PACHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        # Do not accept requests through an arbitrary rebinding hostname.
        authority = f"127.0.0.1:{self.server.server_port}"
        if self.path != "/proxy.pac" or self.headers.get("Host") != authority:
            self.send_error(404)
            return
        body = pac(self.server.proxy_port).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/x-ns-proxy-autoconfig")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


def ssh_command(host, control_path):
    if not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.@-]{0,253}", host):
        raise ValueError("Use a configured SSH host alias or user@host")
    return [
        "ssh", "-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
        "-o", "ConnectTimeout=10", "-o", "ControlMaster=auto",
        "-o", "ControlPersist=60", "-o", f"ControlPath={control_path}",
        host, "docker", "exec", "-i", "muninn-preview", "python3",
        "/opt/muninn-preview/client_proxy.py", "--stdio",
    ]


def listen(host, port, pac_port):
    if port == pac_port or not all(1024 <= p <= 65535 for p in (port, pac_port)):
        raise ValueError("Choose distinct unprivileged ports")
    with tempfile.TemporaryDirectory(prefix="muninn-ssh-") as directory:
        command = ssh_command(host, os.path.join(directory, "s"))
        with ProxyServer(("127.0.0.1", port), command) as relay:
            with http.server.ThreadingHTTPServer(("127.0.0.1", pac_port), PACHandler) as server:
                server.proxy_port = port
                thread = threading.Thread(target=server.serve_forever, daemon=True)
                thread.start()
                print(f"Capture proxy: 127.0.0.1:{port}", flush=True)
                print(f"Provider-only PAC: http://127.0.0.1:{pac_port}/proxy.pac", flush=True)
                try:
                    relay.serve_forever()
                except KeyboardInterrupt:
                    pass
                finally:
                    server.shutdown()
                    thread.join()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group(required=True)
    modes.add_argument("--stdio", action="store_true", help="Server-side fixed loopback relay")
    modes.add_argument("--listen", metavar="SSH_HOST", help="Owner's local browser proxy")
    parser.add_argument("--port", type=int, default=47874)
    parser.add_argument("--pac-port", type=int, default=47875)
    args = parser.parse_args()
    if args.stdio:
        stdio_to_proxy()
    else:
        listen(args.listen, args.port, args.pac_port)


if __name__ == "__main__":
    main()
