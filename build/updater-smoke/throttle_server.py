#!/usr/bin/env python3
"""Loopback feed with a strict cut/resume fixture and a fault-free tamper route."""
import hashlib
import http.server
import json
import pathlib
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
TAMPER_PROOF = 'tampered-transfer.json'
RESUME_HEADERS_MONOTONIC = 'resume_headers_monotonic'
RESUME_MIDPOINT = 'resume_midpoint'
TRANSFER_REASONS = (
    'unexpected_method', 'extra_request', 'missing_resume_range',
    'wrong_resume_offset', 'wrong_resume_validator', 'unexpected_initial_headers',
    'archive_read_failed', 'socket_write_failed',
)


class ArchiveReadError(OSError):
    pass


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


def shared_monotonic_clock():
    # Python guarantees a system-wide monotonic clock on macOS as of 3.10.
    return sys.platform == 'darwin' and sys.version_info >= (3, 10)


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
        self.rejection_reason = None
        self.tamper_requests = 0
        self.tamper_body = None
        super().__init__(address, Handler)
        self.record()

    @property
    def rejected(self):
        return self.rejection_reason is not None

    def invalidate(self, reason):
        # A later fallback must not overwrite the failure that triggered it.
        if not self.rejected:
            self.rejection_reason = reason
        self.record()

    def record(self, *, resume_checkpoint=None, headers_at=None, midpoint=None):
        proof = {
            'size': self.plan.size,
            'cut': self.plan.cut,
            'initial_requests': self.initial_requests,
            'resume_requests': self.resume_requests,
            'completed': self.phase == 'complete',
            'rejected': self.rejected,
            'rejection_reason': self.rejection_reason,
        }
        if resume_checkpoint is not None:
            proof['resume_checkpoint'] = resume_checkpoint
        if resume_checkpoint == 'headers' and headers_at is not None:
            proof[RESUME_HEADERS_MONOTONIC] = headers_at
            if midpoint is not None:
                proof[RESUME_MIDPOINT] = midpoint
        atomic_json(self.root / TRANSFER_PROOF, proof)

    def record_resume_checkpoint(self, stage, *, headers_at=None, midpoint=None):
        if stage == 'headers' and midpoint is None and shared_monotonic_clock():
            # This checkpoint runs just after end_headers(), before the body.
            try:
                headers_at = time.monotonic()
            except (OSError, RuntimeError):
                pass
        try:
            self.record(resume_checkpoint=stage, headers_at=headers_at, midpoint=midpoint)
        except OSError:
            return None  # The previous proof remains; this is not transport I/O.
        return headers_at


class Handler(http.server.BaseHTTPRequestHandler):
    timeout = 10

    def parse_request(self):
        if not super().parse_request():
            return False
        if self.path == f'/tampered/{ARCHIVE}' and self.command != 'GET':
            self.begin_tamper()
            self.send_error(405)
            return False
        if self.path == f'/{ARCHIVE}' and self.command != 'GET':
            self.reject(405, 'unexpected_method')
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
        elif self.path == '/tampered/finalize':
            # Called only by the runner after the tamper app has exited. The
            # serial request loop fences the archive handler before publishing.
            server = self.server
            proof = {'requests': server.tamper_requests, 'completed': server.tamper_body is not None}
            if server.tamper_body is not None:
                proof.update(server.tamper_body)
            atomic_json(server.root / TAMPER_PROOF, proof)
            self.send_response(204)
            self.end_headers()
        elif self.path == f'/tampered/{ARCHIVE}':
            self.serve_tampered()
        elif self.path == f'/{ARCHIVE}':
            self.serve_healthy()
        else:
            self.send_error(404)

    def begin_tamper(self):
        self.server.tamper_requests += 1
        self.server.tamper_body = None

    def serve_tampered(self):
        # Same signed metadata, distinct bytes. No pacing, disconnect or resume.
        server = self.server
        self.begin_tamper()
        if server.tamper_requests != 1 or 'Range' in self.headers or 'If-Range' in self.headers:
            self.send_error(409)
            return
        self.close_connection = True
        size = server.plan.size
        sent = 0
        digest = hashlib.sha256()
        try:
            with server.tampered.open('rb') as archive:
                self.send_response(200)
                self.send_header('Content-Length', str(size))
                self.end_headers()
                while sent < size:
                    chunk = archive.read(min(64 * 1024, size - sent))
                    if not chunk or self.wfile.write(chunk) != len(chunk):
                        return
                    sent += len(chunk)
                    digest.update(chunk)
                if archive.read(1):
                    return
                self.wfile.flush()
        except OSError:
            return  # Leave the proof incomplete on read/write/flush failure.
        server.tamper_body = {'bytes_sent': sent, 'sha256': digest.hexdigest()}

    def reject(self, status, reason):
        self.server.invalidate(reason)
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
            self.reject(409, 'extra_request')
            return
        if resumed:
            if ranges != [f'bytes={plan.cut}-']:
                if ranges:
                    self.reject(416, 'wrong_resume_offset')
                else:
                    self.reject(409, 'missing_resume_range')
                return
            if validators != [ETAG]:
                self.reject(412, 'wrong_resume_validator')
                return
            server.resume_requests += 1
            start, stop = plan.cut, plan.size
        else:
            if ranges or validators:
                self.reject(400, 'unexpected_initial_headers')
                return
            server.initial_requests += 1
            start, stop = 0, plan.cut

        # Reuse the existing required request-counter write for acceptance.
        server.record(resume_checkpoint='accepted' if resumed else None)
        self.close_connection = True
        io_reason = 'archive_read_failed'
        try:
            with server.archive.open('rb') as archive:
                archive.seek(start)
                io_reason = 'socket_write_failed'
                self.send_response(206 if resumed else 200)
                if resumed:
                    self.send_header('Content-Range', f'bytes {start}-{stop - 1}/{plan.size}')
                self.send_header('Accept-Ranges', 'bytes')
                self.send_header('ETag', ETAG)
                # The initial 200 promises the whole archive but closes at the cut.
                self.send_header('Content-Length', str(plan.size - start))
                self.end_headers()
                on_midpoint = None
                if resumed:
                    headers_at = server.record_resume_checkpoint('headers')
                    if headers_at is not None:
                        def on_midpoint(released, sent):
                            server.record_resume_checkpoint('headers', headers_at=headers_at,
                                                            midpoint=(released, start + sent))
                send_paced(archive, self.wfile, stop - start, plan.rate, on_midpoint=on_midpoint)
                if resumed:
                    server.record_resume_checkpoint('flushed')
                io_reason = 'archive_read_failed'  # Closing the input file.
        except OSError as error:
            # A failed write/read is not the intentional cut or a completed resume.
            server.invalidate('archive_read_failed' if isinstance(error, ArchiveReadError) else io_reason)
            return
        server.phase = 'complete' if resumed else 'resume'
        server.record()

    def log_message(self, *args):
        pass


def paced_chunk_size(rate):
    # At the cap, wakeup delays can't be recovered. Halve the number of
    # full-chunk wakeups without changing the byte rate or the release floor.
    quantum = 0.5 if rate == MAX_RATE else 0.25
    return max(1, int(rate * quantum))


def send_paced(archive, output, remaining, rate, *, on_midpoint=None):
    chunk_size = paced_chunk_size(rate)
    body_size = remaining
    # Start a fresh schedule for each response; retry time earns no credit.
    due = released = time.monotonic()
    while remaining:
        try:
            chunk = archive.read(min(remaining, chunk_size))
        except OSError as error:
            raise ArchiveReadError from error
        if not chunk:
            raise ArchiveReadError
        # Charge service time and wakeup delays against the nominal schedule,
        # but don't catch up faster than the cap, even for a short tail.
        due += len(chunk) / rate
        not_before = max(due, released + len(chunk) / MAX_RATE)
        while (delay := not_before - time.monotonic()) > 0:
            time.sleep(delay)
        if output.write(chunk) != len(chunk):
            raise OSError('short archive socket write')
        output.flush()
        # A blocked write or flush may release bytes only at the end.
        released = time.monotonic()
        remaining -= len(chunk)
        if on_midpoint is not None and 0 < remaining <= body_size // 2:
            on_midpoint(released, body_size - remaining)
            on_midpoint = None  # One attempt, including on proof write failure.


def main(root, port):
    with SmokeServer(('127.0.0.1', port), root) as server:
        # Publish the bound port atomically for the runner's readiness probe.
        atomic_json(root / 'feed-port.json', server.server_port)
        server.serve_forever()


if __name__ == '__main__':
    main(pathlib.Path(sys.argv[1]), int(sys.argv[2]))
