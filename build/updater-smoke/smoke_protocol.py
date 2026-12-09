"""Private transport/audit proof used to derive the boolean smoke evidence."""
import json
from itertools import zip_longest
from pathlib import Path
from subprocess import TimeoutExpired
from time import monotonic, sleep

from throttle_server import ARCHIVE, TRANSFER_PROOF, TRANSFER_REASONS, TransferPlan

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
    try:
        return json.loads((root / TRANSFER_PROOF).read_text())
    except (OSError, ValueError):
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


def app_logs(home, bundle_id):
    require(isinstance(bundle_id, str) and bundle_id not in ('', '.', '..')
            and Path(bundle_id).name == bundle_id, 'invalid app bundle identifier')
    # Native setup uses Tauri app_data_dir; Core writes app_data_dir/logs/muninn.jsonl.
    return home / 'Library' / 'Application Support' / bundle_id / 'logs'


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
