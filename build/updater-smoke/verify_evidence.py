#!/usr/bin/env python3
"""Validate private native proof and publish an allowlisted boolean-only receipt."""
import json
import plistlib
from pathlib import Path
import sys

from smoke_protocol import (AUDIT_CAPTURE, HEALTHY_FLAGS, ProtocolError, failed_flags,
                            healthy_plan, require, verify_audit, verify_tamper_audit,
                            verify_tamper_transfer, verify_transfer)

TAMPER_FLAGS = ('native_app', 'tamper_rejected', 'old_version_retained', 'app_usable')


def load_result(root, mode):
    result = json.loads((root / f'{mode}-result.json').read_text())
    require(isinstance(result, dict), f'invalid {mode} native result')
    return result


def true_flags(result, keys):
    failed = failed_flags(result, keys)
    require(not failed, 'missing or false evidence: ' + ', '.join(failed))
    return {key: True for key in keys}


def validate(root):
    healthy = load_result(root, 'healthy')
    tampered = load_result(root, 'tampered')
    plan = healthy_plan(root)
    derived = {**verify_transfer(root, plan), **verify_audit(root / AUDIT_CAPTURE, plan)}
    healthy_public = true_flags(healthy, (*HEALTHY_FLAGS, *derived))
    tampered_public = true_flags(tampered, TAMPER_FLAGS)

    identity = healthy.get('restart_identity')
    require(isinstance(identity, dict), 'missing restart identity')
    before, after = identity.get('before_pid'), identity.get('after_pid')
    require(type(before) is int and type(after) is int and before > 0 and after > 0 and before != after,
            'restart identity does not show a fresh PID')
    expected = identity.get('expected_executable')
    require(isinstance(expected, str) and Path(expected).is_absolute()
            and identity.get('actual_executable') == expected,
            'restart identity does not match the installed executable')

    status = tampered.get('tamper_status')
    require(isinstance(status, dict) and status.get('state') == 'failed'
            and status.get('reason') == 'signature_verification_failed', 'wrong tamper failure reason')
    tampered_public.update(verify_tamper_transfer(root, plan))
    tampered_public.update(verify_tamper_audit(root, plan))
    return {'healthy': healthy_public, 'tampered': tampered_public}


def main(root, stage=None):
    try:
        evidence = validate(root)
    except ProtocolError as error:
        raise SystemExit(f'FAIL: invalid updater smoke evidence: {error}') from None
    except (OSError, ValueError, TypeError, RecursionError, plistlib.InvalidFileException):
        raise SystemExit('FAIL: unreadable or malformed updater smoke evidence') from None
    try:
        public = stage if stage is not None else root / 'public'
        if stage is None:
            public.mkdir(mode=0o700)
        for name, result in (('healthy-result', evidence['healthy']),
                             ('tampered-result', evidence['tampered']), ('evidence', evidence)):
            with (public / f'{name}.json').open('x') as out:
                out.write(json.dumps(result, sort_keys=True) + '\n')
    except OSError:
        raise SystemExit('FAIL: could not write private updater smoke receipt') from None


if __name__ == '__main__':
    main(*(Path(arg) for arg in sys.argv[1:]))
