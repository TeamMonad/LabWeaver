#!/usr/bin/env python3
"""Trusted deterministic rubric. Student programs only execute through lw-runtime as UID1000."""
import decimal
import json
import os
from pathlib import Path
import secrets
import socket
import time
import uuid


def uuid7():
    return str(uuid.UUID(int=((time.time_ns() // 1_000_000) << 80) | (7 << 76) |
                         (secrets.randbits(12) << 64) | (2 << 62) | secrets.randbits(62)))


def request(body):
    with socket.socket(socket.AF_UNIX) as s:
        s.connect('/run/labweaver/control.sock')
        s.sendall(json.dumps(body).encode() + b'\n')
        s.shutdown(socket.SHUT_WR)
        with s.makefile('rb') as f:
            reply = json.loads(f.readline(2 * 1024 * 1024))
    if not reply.get('ok'):
        raise RuntimeError('runtime request failed: ' + str(reply.get('error', {}).get('diagnosticCode')))
    return reply['result']


def main():
    # This file/expected answers are mounted only in the trusted grader, root0700.
    rubric = json.loads(Path('/grader/private/cases.json').read_text())
    tests = rubric['tests']
    if not tests or len(tests) > 10000:
        raise ValueError('rubric must contain 1..10000 tests')
    earned = decimal.Decimal(0)
    maximum = decimal.Decimal(0)
    results = []
    runtime_error = False
    for case in tests:
        weight = decimal.Decimal(str(case['weight']))
        if not weight.is_finite() or weight < 0 or weight.as_tuple().exponent < -6:
            raise ValueError('invalid deterministic test weight')
        maximum += weight
        eid = uuid7()
        request({'op': 'start', 'executionId': eid, 'argv': case['argv'], 'cwd': '/workspace',
                 'timeoutSeconds': case.get('timeoutSeconds', 30)})
        while True:
            status = request({'op': 'status', 'executionId': eid})
            if status['state'] not in ('queued', 'running'):
                break
            time.sleep(.05)
        ran = status['state'] == 'succeeded'
        if not ran:
            runtime_error = True
        preview = status['stdout']
        passed = ran and not preview['truncated'] and preview['text'].strip() == case['expectedStdout'].strip()
        if passed:
            earned += weight
        results.append({'name': case['name'], 'status': 'passed' if passed else 'failed',
                        'feedback': None if passed else ('Output differs' if ran else status['state'])})
    verdict = ('runtime_error' if runtime_error else 'accepted' if earned == maximum else
               'wrong_answer' if earned == 0 else 'partial')
    result = {'version': '1', 'verdict': verdict, 'score': {'earned': str(earned), 'max': str(maximum)},
              'tests': results, 'artifacts': [], 'feedback': 'Deterministic reference grader'}
    relative = os.environ.get('LW_GRADER_RESULT_PATH', 'result.json')
    path = Path(relative)
    if path.is_absolute() or not path.parts or any(p in ('..', '.') for p in path.parts):
        raise ValueError('invalid result path')
    target = Path('/grader/results') / path
    target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    temporary = target.with_name(target.name + '.' + secrets.token_hex(8))
    with temporary.open('x') as f:
        json.dump(result, f, allow_nan=False)
        f.flush()
        os.fsync(f.fileno())
    temporary.replace(target)
    fd = os.open(target.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


if __name__ == '__main__':
    main()
