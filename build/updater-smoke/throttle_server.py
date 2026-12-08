#!/usr/bin/env python3
"""Loopback feed with a strict cut/resume fixture and a fault-free tamper route."""
import http.server
import json
import pathlib
import shutil
import sys
import time
from dataclasses import dataclass

ARCHIVE = 'Muninn.app.tar.gz'
ETAG = '"smoke-signed-archive"'
TARGET_SECONDS = 130
MAX_RATE = 300_000
# Match the native transport cap, which also bounds the scaled driver deadline.
MAX_ARCHIVE_BYTES = 256 * 1024 * 1024
DOWNLOAD_HEADROOM = 60
TRANSFER_PROOF = 'healthy-transfer.json'


@dataclass(frozen=True)
class TransferPlan:
    size: int

    def __post_init__(self):
        if not 2 <= self.size <= MAX_ARCHIVE_BYTES:
            raise ValueError(f'archive size {self.size} is outside the cut/resume fixture range '
                             f'(2 to {MAX_ARCHIVE_BYTES} bytes, the native transport cap)')

    @property
    def cut(self):
        return self.size // 2

    @property
    def rate(self):
        return min(MAX_RATE, self.size / TARGET_SECONDS)

    @property
    def deadline_seconds(self):
        return self.size / self.rate + DOWNLOAD_HEADROOM


def atomic_json(path, value):
    tmp = path.with_suffix('.tmp')
    tmp.write_text(json.dumps(value) + '\n')
    tmp.replace(path)


class SmokeServer(http.server.HTTPServer):
    def __init__(self, address, root):
        self.root = root
        self.archive = root / 'new' / ARCHIVE
        self.tampered = root / 'feed' / ARCHIVE
        self.plan = TransferPlan(self.archive.stat().st_size)
        self.phase = 'initial'
        self.initial_requests = 0
        self.resume_requests = 0
        self.rejected = False
        super().__init__(address, Handler)
        self.record()

    def record(self):
        atomic_json(self.root / TRANSFER_PROOF, {
            'size': self.plan.size,
            'cut': self.plan.cut,
            'initial_requests': self.initial_requests,
            'resume_requests': self.resume_requests,
            'completed': self.phase == 'complete',
            'rejected': self.rejected,
        })


class Handler(http.server.BaseHTTPRequestHandler):
    timeout = 10

    def parse_request(self):
        if not super().parse_request():
            return False
        if self.path == f'/{ARCHIVE}' and self.command != 'GET':
            self.reject(405)
            return False
        return True

    def do_GET(self):
        if self.path == '/manifest':
            self.send_response(302)
            self.send_header('Location', '/latest.json')
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        if self.path in ('/latest.json', '/tampered/latest.json'):
            meta = json.loads((self.server.root / 'new.json').read_text())
            prefix = '/tampered' if self.path.startswith('/tampered/') else ''
            body = json.dumps({
                'version': meta['version'], 'notes': 'synthetic test', 'pub_date': None,
                'platforms': {'darwin-aarch64': {
                    'url': f'http://127.0.0.1:{self.server.server_port}{prefix}/{ARCHIVE}',
                    'signature': meta['signature'],
                }},
            }).encode()
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        elif self.path == f'/tampered/{ARCHIVE}':
            # Same signed metadata, distinct bytes. No pacing, disconnect or range fixture.
            with self.server.tampered.open('rb') as archive:
                self.send_response(200)
                self.send_header('Content-Length', str(self.server.tampered.stat().st_size))
                self.end_headers()
                shutil.copyfileobj(archive, self.wfile)
        elif self.path == f'/{ARCHIVE}':
            self.serve_healthy()
        else:
            self.send_error(404)

    def reject(self, status):
        self.server.rejected = True
        self.server.record()
        self.send_error(status)

    def serve_healthy(self):
        # HTTPServer handles these serially, so a client cannot race the request
        # budget, the intentional close, or the completion record.
        server = self.server
        plan = server.plan
        ranges = self.headers.get_all('Range', [])
        validators = self.headers.get_all('If-Range', [])
        resumed = server.phase == 'resume'
        if server.rejected or server.phase not in ('initial', 'resume'):
            self.reject(409)
            return
        if resumed:
            if ranges != [f'bytes={plan.cut}-']:
                self.reject(416 if ranges else 409)
                return
            if validators != [ETAG]:
                self.reject(412)
                return
            server.resume_requests += 1
            start, stop = plan.cut, plan.size
        else:
            if ranges or validators:
                self.reject(400)
                return
            server.initial_requests += 1
            start, stop = 0, plan.cut

        server.record()
        self.close_connection = True
        try:
            with server.archive.open('rb') as archive:
                archive.seek(start)
                self.send_response(206 if resumed else 200)
                if resumed:
                    self.send_header('Content-Range', f'bytes {start}-{stop - 1}/{plan.size}')
                self.send_header('Accept-Ranges', 'bytes')
                self.send_header('ETag', ETAG)
                # The initial 200 promises the whole archive but closes at the cut.
                self.send_header('Content-Length', str(plan.size - start))
                self.end_headers()
                send_paced(archive, self.wfile, stop - start, plan.rate)
        except OSError:
            # A failed write/read is not the intentional cut or a completed resume.
            server.rejected = True
            server.record()
            return
        server.phase = 'complete' if resumed else 'resume'
        server.record()

    def log_message(self, *args):
        pass


def send_paced(archive, output, remaining, rate):
    chunk_size = max(1, int(rate / 4))
    while remaining:
        chunk = archive.read(min(remaining, chunk_size))
        if not chunk:
            raise OSError('signed fixture shortened while serving')
        # Wait before each write, including the final (possibly short) chunk.
        time.sleep(len(chunk) / rate)
        if output.write(chunk) != len(chunk):
            raise OSError('short archive socket write')
        output.flush()
        remaining -= len(chunk)


def main(root, port):
    with SmokeServer(('127.0.0.1', port), root) as server:
        # Publish the bound port atomically for the runner's readiness probe.
        atomic_json(root / 'feed-port.json', server.server_port)
        server.serve_forever()


if __name__ == '__main__':
    main(pathlib.Path(sys.argv[1]), int(sys.argv[2]))
