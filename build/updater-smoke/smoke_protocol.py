"""Private transport/audit proof used to derive the boolean smoke evidence."""
import hashlib
import json
import os
import plistlib
import stat
from contextlib import ExitStack, contextmanager
from itertools import zip_longest
from pathlib import Path
from subprocess import TimeoutExpired
from time import monotonic, sleep

from throttle_server import (ARCHIVE, RESUME_HEADERS_MONOTONIC, RESUME_MIDPOINT, TAMPER_PROOF,
                             TRANSFER_PROOF, TRANSFER_REASONS, TransferPlan)

AUDIT_CAPTURE = 'healthy-updater.jsonl'
DOWNLOAD_STAGES = (
    'download_started', 'download_attempt', 'download_response',
    'download_attempt_failed', 'download_retrying', 'download_attempt',
    'download_response', 'download_completed', 'verification_succeeded',
    'ready_to_install',
)
INSTALL_STAGES = ('install_started', 'verification_succeeded', 'install_completed')
FAILURE_STAGES = ('verification_failed', 'download_failed', 'install_failed', 'cancelled')
HEALTHY_FLAGS = (
    'download_over_two_minutes', 'replacement_installed', 'restart_observed',
    'restart_process_exited', 'settings_persisted', 'tabs_persisted',
)


class ProtocolError(ValueError):
    """Smoke failure with a diagnostic safe to print in CI."""


def require(condition, message):
    if not condition:
        raise ProtocolError(message)


def failed_flags(result, keys):
    return [key for key in keys if result.get(key) is not True]


def wait_install_exit(proc, probe_rejection):
    # Spend the existing exit budget, not an additional bridge timeout.
    deadline = monotonic() + 120
    while proc.poll() is None:
        now = monotonic()
        require(now < deadline, 'updater install did not restart/exit within 120 seconds')
        try:
            rejected = probe_rejection(min(now + 1, deadline))
        except (RuntimeError, OSError, ValueError):
            rejected = None  # The bridge/webview can disappear on a normal restart.
        if proc.poll() is not None:
            break
        require(rejected is not True, 'scheduled_install_rejected')
        remaining = deadline - monotonic()
        if remaining > 0:
            try:
                proc.wait(timeout=min(1, remaining))
            except TimeoutExpired:
                continue
            break
    # Exit alone is not success; the driver still performs native identity checks.


def healthy_plan(root):
    return TransferPlan((root / 'new' / ARCHIVE).stat().st_size)


def require_no_transfer_rejection(proof):
    if isinstance(proof, dict) and proof.get('rejected') is True:
        reason = proof.get('rejection_reason')
        if reason not in TRANSFER_REASONS:
            reason = 'unknown_rejection'
        raise ProtocolError(f'transfer_rejected: {reason}') from None


def read_transfer(root):
    def proof_object(pairs):
        proof = dict(pairs)
        if len(proof) != len(pairs):
            # Do not use optional timing evidence from an ambiguous proof.
            proof.pop(RESUME_HEADERS_MONOTONIC, None)
            proof.pop(RESUME_MIDPOINT, None)
        return proof

    try:
        return json.loads((root / TRANSFER_PROOF).read_text(), object_pairs_hook=proof_object)
    except (OSError, ValueError, RecursionError):
        raise ProtocolError('transfer_proof_unreadable') from None


def diagnose_transfer_failure(root):
    """Read once, raising for a recorded rejection or returning the snapshot if readable."""
    try:
        proof = read_transfer(root)
    except ProtocolError:
        return
    require_no_transfer_rejection(proof)
    return proof


def verify_transfer(root, plan, settle_seconds=0):
    deadline = monotonic() + settle_seconds
    while True:
        proof = read_transfer(root)
        require(isinstance(proof, dict), 'invalid healthy server proof')
        require_no_transfer_rejection(proof)
        require(proof.get('rejected') is False, 'invalid healthy server rejection flag')
        for key, expected in (('size', plan.size), ('cut', plan.cut),
                              ('initial_requests', 1), ('resume_requests', 1)):
            value = proof.get(key)
            require(type(value) is int and value == expected, f'invalid healthy server {key}')
        if proof.get('completed') is True:
            return {'strict_resume_completed': True}
        # The client can finish reading before the server publishes its last write result.
        remaining = deadline - monotonic()
        require(proof.get('completed') is False and remaining > 0,
                'healthy server did not complete the resumed response')
        sleep(min(.05, remaining))


def _app_logs_relative(bundle_id):
    require(isinstance(bundle_id, str) and bundle_id not in ('', '.', '..')
            and Path(bundle_id).name == bundle_id, 'invalid app bundle identifier')
    # Native setup uses Tauri app_data_dir; Core writes app_data_dir/logs/muninn.jsonl.
    return Path('Library') / 'Application Support' / bundle_id / 'logs'


def app_logs(home, bundle_id):
    return home / _app_logs_relative(bundle_id)


_AUDIT_LINE_LIMIT = 64 * 1024
# Core rotates at 2 MiB before a write; allow one last line past that mark.
_AUDIT_FILE_LIMIT = 2 * 1024 * 1024 + _AUDIT_LINE_LIMIT
_AUDIT_FILES = ('muninn.previous.jsonl', 'muninn.jsonl')


@contextmanager
def _open_deadline_log_dir(home, bundle_id):
    parts = _app_logs_relative(bundle_id).parts
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    with ExitStack() as stack:
        directory = None
        # Open each component relative to the pinned parent; O_NOFOLLOW on
        # a whole path would only protect its last component.
        for part in (home, *parts):
            # Refuse a link or replacement before descending into the child.
            live = os.stat(part, dir_fd=directory, follow_symlinks=False)
            if not stat.S_ISDIR(live.st_mode):
                raise ValueError
            child = os.open(part, flags, dir_fd=directory)
            stack.callback(os.close, child)
            if not os.path.samestat(os.fstat(child), live):
                raise ValueError
            directory = child
        yield directory


def _deadline_log_snapshot(home, bundle_id, *, allow_inflight=True):
    with _open_deadline_log_dir(home, bundle_id) as directory:
        def open_log(name, flags):
            return os.open(name, flags | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)

        with ExitStack() as stack:
            snapshots = {}
            for name in _AUDIT_FILES:
                try:
                    source = stack.enter_context(open(name, 'rb', buffering=0, opener=open_log))
                except FileNotFoundError:
                    if name == 'muninn.jsonl':
                        raise
                    snapshots[name] = None, b''
                    continue
                info = os.fstat(source.fileno())
                if not stat.S_ISREG(info.st_mode) or info.st_size > _AUDIT_FILE_LIMIT:
                    raise ValueError
                blob = source.read(info.st_size)
                if len(blob) != info.st_size:
                    raise ValueError
                snapshots[name] = info, blob

            # Keep both inodes pinned until checked. Do not mix files across a
            # rotation, or seek past a limit and risk hiding another generation.
            for name, (info, _) in snapshots.items():
                try:
                    live = os.stat(name, dir_fd=directory, follow_symlinks=False)
                except FileNotFoundError:
                    if info is not None:
                        raise
                else:
                    if (info is None or not os.path.samestat(info, live)
                            or live.st_size < info.st_size
                            or (not allow_inflight and live.st_size != info.st_size)):
                        raise ValueError
            return snapshots


def _unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError
    return obj


def _deadline_audit_entries(home, bundle_id, *, allow_inflight=True):
    def invalid_constant(_):
        raise ValueError

    for name, (_, blob) in _deadline_log_snapshot(home, bundle_id, allow_inflight=allow_inflight).items():
        start = 0
        while (end := blob.find(b'\n', start)) != -1:
            if end - start >= _AUDIT_LINE_LIMIT:
                raise ValueError
            yield json.loads(blob[start:end].decode('utf-8'), object_pairs_hook=_unique_object,
                             parse_constant=invalid_constant)
            start = end + 1
        # Only the current file can have an in-flight write at the snapshot end.
        if start != len(blob) and (not allow_inflight or name != 'muninn.jsonl'
                                   or len(blob) - start >= _AUDIT_LINE_LIMIT):
            raise ValueError


def diagnose_client_resume(home, bundle_id, plan):
    """Read under the verified healthy HOME; return a fixed observation or None."""
    try:
        return _match_client_resume(_deadline_audit_entries(home, bundle_id), plan)
    except (OSError, ValueError, RecursionError):
        return None


def _match_client_resume(entries, plan):
    def fields(**expected):
        return all(key in data and type(data[key]) is type(value) and data[key] == value
                   for key, value in expected.items())

    cut, size = plan.cut, plan.size
    manifest = ('listing_started', 'listing_completed',
                'manifest_check_started', 'manifest_check_completed')
    # Optional ordering markers, not required slots. The exact resumed
    # response, not a reconstruction of the first attempt, is the anchor.
    prelude = (('download_attempt', 1), ('download_response', 1),
               ('download_attempt_failed', 1), ('download_retrying', 1),
               ('download_attempt', 2))
    fresh_response = prelude.index(('download_response', 1))
    marker = -1
    generation = observation = tail = failed = None
    last_check = downloaded = 0
    for entry in entries:
        if not isinstance(entry, dict) or not isinstance(name := entry.get('event'), str):
            return None
        if not name.startswith('updater.'):
            continue
        stage, data = name.removeprefix('updater.'), entry.get('data')
        if not isinstance(data, dict):
            return None
        g, operation = data.get('generation'), data.get('operation')
        if type(g) is not int or not 0 < g < 2**64:
            return None
        if operation == 'check' and generation is None and (
                stage in manifest or stage in ('check_started', 'check_finished', 'cancelled')):
            if g < last_check:
                return None
            last_check = g
            continue
        if operation != 'download':
            return None
        if stage == 'download_started':
            if generation is not None or g <= last_check:
                return None
            generation = g
            continue
        if g != generation:
            return None
        if (stage in ('download_attempt_failed', 'download_retrying', 'download_failed', 'verification_failed')
                and not isinstance(data.get('reason'), str)):
            return None

        if stage == 'download_progress':
            # Progress has no attempt number. Only samples in the body interval
            # opened by the exact resumed response can refine the label.
            value = data.get('downloaded')
            if (tail is not None or not fields(content_length=size) or type(value) is not int
                    or (observation is None and marker > fresh_response)
                    or not downloaded <= value <= (cut if observation is None else size)):
                return None
            downloaded = value
            if observation is not None and value > cut:
                observation = 'progress'
            continue

        if observation is None:
            if stage == 'download_response' and fields(attempt=2, mode='resumed',
                                                       downloaded=cut, content_length=size):
                # Native emits this only after validating the actual HTTP 206.
                downloaded, observation = cut, 'resumed'
                continue
            if stage in manifest and marker < 0 and downloaded == 0:
                continue
            attempt = data.get('attempt')
            key = (stage, attempt)
            if type(attempt) is not int or key not in prelude:
                return None
            next_marker = prelude.index(key)
            if next_marker <= marker or (downloaded > 0 and next_marker <= fresh_response):
                return None
            marker = next_marker
            # Optional markers cannot prove a resume, but a conflicting
            # byte count or transfer mode would make attribution ambiguous.
            initial = next_marker <= fresh_response
            expected_size = None if key == ('download_attempt', 1) else size
            if (('downloaded' in data and not fields(downloaded=0 if initial else cut))
                    or ('content_length' in data and not fields(content_length=expected_size))):
                return None
            if stage == 'download_response' and not fields(mode='fresh'):
                return None
            if stage == 'download_attempt' and not fields(range_requested=(attempt == 2)):
                return None
            if stage == 'download_retrying' and not fields(retain_partial=True):
                return None
            continue

        # Any new attempt or response makes later samples/completion ambiguous.
        if stage == 'download_attempt_failed' and tail is None and fields(attempt=2, content_length=size):
            value = data.get('downloaded')
            if type(value) is not int or not downloaded <= value <= size:
                return None
            # An unsampled failed-attempt byte count is not a progress sample.
            failed = data
        elif stage == 'download_retrying' and tail == 'download_attempt_failed':
            # Native labels the backoff with the failed attempt, not the next
            # attempt. It logs the same pre-reset progress even when discarding
            # the partial. Only body failures can follow a validated 206, which
            # also establishes the strong validator used for retention.
            reason, value = failed['reason'], failed['downloaded']
            if (reason not in ('network_error', 'no_bytes_timeout', 'invalid_content_range', 'incomplete_body')
                    or (reason == 'incomplete_body' and value == size)
                    or 'http_status' not in failed or failed['http_status'] is not None
                    or not fields(attempt=2, reason=reason, downloaded=value, content_length=size,
                                  max_attempts=4, delay_ms=4000,
                                  retain_partial=(reason != 'invalid_content_range' and value < size))):
                return None
        elif stage == 'download_completed' and tail is None and fields(downloaded=size):
            observation = 'complete'
        elif (stage in ('verification_succeeded', 'verification_failed')
              and tail in (None, 'download_completed')):
            pass  # Verification alone is not a classification.
        elif stage == 'ready_to_install' and tail in (None, 'download_completed', 'verification_succeeded'):
            observation = 'complete'
        elif stage == 'download_failed' and tail in (
                None, 'download_attempt_failed', 'download_completed', 'verification_succeeded', 'verification_failed'):
            pass  # A later terminal failure does not erase the positive observation.
        else:
            return None
        tail = stage
    if tail == 'download_retrying':
        # A matched failure/retry pair does not prove backoff is still active.
        return 'backoff'
    if observation == 'progress':
        # Use the last actual progress sample, not the failed attempt byte count.
        return 'progress_late' if 2 * (downloaded - cut) >= size - cut else 'progress_early'
    return observation


def capture_audit(logs, capture):
    found = False
    with capture.open('w') as destination:
        for name in ('muninn.previous.jsonl', 'muninn.jsonl'):
            try:
                source = (logs / name).open('rb')
            except FileNotFoundError:
                continue
            found = True
            with source:
                for line in source:
                    if not line.endswith(b'\n'):
                        break  # Relaunched app may be appending its last line.
                    entry = audit_entry(line)
                    name = entry.get('event') if isinstance(entry, dict) else None
                    if isinstance(name, str) and name.startswith('updater.'):
                        destination.write(json.dumps(entry) + '\n')
    require(found, 'no Core JSONL found in the isolated healthy app log directory')


def audit_entry(line):
    try:
        return json.loads(line)
    except ValueError:
        raise ProtocolError('audit_invalid_json') from None


def verify_audit(capture, plan):
    events = {'download': [], 'install': []}
    stage_names = set(DOWNLOAD_STAGES + INSTALL_STAGES)
    observed = []
    with capture.open('rb') as source:
        for line in source:
            entry = audit_entry(line)
            require(isinstance(entry, dict) and isinstance(entry.get('data'), dict),
                    'malformed updater audit event')
            data = entry['data']
            name = entry.get('event')
            require(isinstance(name, str) and name.startswith('updater.'), 'invalid updater audit event')
            stage = name.removeprefix('updater.')
            operation = data.get('operation')
            if operation not in ('download', 'install'):
                continue
            require(stage not in FAILURE_STAGES, f'audit_failure_stage: {operation}.{stage}')
            if stage in stage_names:
                observed.append((operation, stage))
                events[operation].append(data)

    expected = ([('download', stage) for stage in DOWNLOAD_STAGES]
                + [('install', stage) for stage in INSTALL_STAGES])
    # Compare only the recognized stage labels, never raw event data. Include
    # the slot so the two download_attempt/download_response pairs are distinct.
    for slot, (want, got) in enumerate(zip_longest(expected, observed), 1):
        if got is None:
            raise ProtocolError(f'audit_stage_missing: slot {slot} expected {".".join(want)}')
        if want is None:
            raise ProtocolError(f'audit_stage_extra: slot {slot} observed {".".join(got)}')
        if want != got:
            raise ProtocolError(f'audit_stage_mismatch: slot {slot} expected {".".join(want)}, '
                                f'observed {".".join(got)}')

    def stages(operation):
        records = events[operation]
        generation = records[0].get('generation')
        require(type(generation) is int and generation > 0 and all(
            type(data.get('generation')) is int and data['generation'] == generation
            for data in records
        ), f'inconsistent healthy {operation} audit generation')
        return generation, records

    download_gen, (_, first, fresh, failure, retry, second, resumed, complete, _, _) = stages('download')
    install_gen, (_, _, installed) = stages('install')
    require(install_gen == download_gen + 1, 'audit_install_not_download_successor')
    require(installed.get('restart_requested') is True, 'audit_install_restart_not_requested')

    def fields(data, **expected):
        return all(type(data.get(key)) is type(value) and data.get(key) == value
                   for key, value in expected.items())

    require(fields(first, attempt=1, range_requested=False, downloaded=0)
            and fields(fresh, attempt=1, mode='fresh', downloaded=0, content_length=plan.size),
            'healthy audit did not record the initial 200 response')
    reason = failure.get('reason')
    require(reason in ('network_error', 'incomplete_body')
            and fields(failure, attempt=1, downloaded=plan.cut, content_length=plan.size)
            and fields(retry, attempt=1, retain_partial=True, reason=reason,
                       downloaded=plan.cut, content_length=plan.size),
            'healthy audit did not record a retry retaining the intentional cut')
    # The transport emits mode=resumed only after validating an actual HTTP 206.
    require(fields(second, attempt=2, range_requested=True, downloaded=plan.cut, content_length=plan.size)
            and fields(resumed, attempt=2, mode='resumed', downloaded=plan.cut, content_length=plan.size)
            and fields(complete, downloaded=plan.size),
            'healthy audit did not record completed 206 resumption')
    return {
        'retry_observed': True, 'resume_206_observed': True,
        'signature_accepted': True, 'ready_to_install_observed': True,
        'install_started': True, 'install_signature_verified': True,
        'install_completed': True, 'restart_requested': True,
    }


_TAMPER_REASON = 'signature_verification_failed'
_TAMPER_STAGES = ('download_started', 'download_completed', 'verification_failed', 'download_failed')
_MANIFEST_STAGES = ('listing_started', 'listing_completed',
                    'manifest_check_started', 'manifest_check_completed')


def verify_tamper_transfer(root, plan):
    with (root / TAMPER_PROOF).open() as source:
        proof = json.load(source, object_pairs_hook=_unique_object)
    require(isinstance(proof, dict) and proof.get('completed') is True
            and type(proof.get('requests')) is int and proof['requests'] == 1
            and type(proof.get('bytes_sent')) is int and proof['bytes_sent'] == plan.size,
            'tamper body not fully served')

    def sha256(path):
        digest = hashlib.sha256()
        size = 0
        with path.open('rb') as body:
            while chunk := body.read(64 * 1024):
                size += len(chunk)
                require(size <= plan.size, 'unexpected tamper fixture size')
                digest.update(chunk)
        require(size == plan.size, 'unexpected tamper fixture size')
        return digest.hexdigest()

    signed = sha256(root / 'new' / ARCHIVE)
    altered = sha256(root / 'feed' / ARCHIVE)
    require(signed != altered and proof.get('sha256') == altered,
            'served tamper digest does not match the distinct altered fixture')
    return {'tamper_full_altered_body_served': True}


def verify_tamper_audit(root, plan):
    # The driver launches with a pristine, separate HOME. Read its native log
    # pair after the process has been reaped; never fall back to healthy HOME.
    with (root / 'tampered' / 'Muninn.app' / 'Contents' / 'Info.plist').open('rb') as plist:
        info = plistlib.load(plist)
    require(isinstance(info, dict), 'malformed tamper bundle plist')
    bundle_id = info.get('CFBundleIdentifier')
    entries = _deadline_audit_entries(root.resolve() / 'tamper-home', bundle_id, allow_inflight=False)
    generation = None
    step = 0
    for entry in entries:
        require(isinstance(entry, dict) and isinstance(entry.get('event'), str),
                'malformed tamper audit event')
        event = entry['event']
        if not event.startswith('updater.'):
            continue
        stage, data = event.removeprefix('updater.'), entry.get('data')
        require(isinstance(data, dict), 'malformed tamper updater audit data')
        g, operation = data.get('generation'), data.get('operation')
        require(type(g) is int and 0 < g < 2**64, 'invalid tamper audit generation')
        if (generation is None and operation == 'check'
                and stage in (*_MANIFEST_STAGES, 'check_started', 'check_finished', 'cancelled')):
            continue
        require(operation == 'download', 'unexpected tamper audit operation')
        if generation is None and stage == 'download_started':
            generation = g
        require(g == generation, 'inconsistent tamper download audit generation')
        if step == 1 and stage in (*_MANIFEST_STAGES, 'download_attempt', 'download_response', 'download_progress'):
            continue
        require(step < len(_TAMPER_STAGES) and stage == _TAMPER_STAGES[step],
                'unexpected tamper download audit sequence')
        if stage == 'download_completed':
            require(type(data.get('downloaded')) is int and data['downloaded'] == plan.size,
                    'incomplete tamper native download')
        elif stage in ('verification_failed', 'download_failed'):
            require(data.get('reason') == _TAMPER_REASON, 'wrong tamper audit failure reason')
        step += 1
    require(step == len(_TAMPER_STAGES), 'incomplete tamper rejection audit')
    return {'tamper_native_full_download': True, 'tamper_signature_failure_audited': True,
            'tamper_terminal_failure_without_ready_or_install': True}
