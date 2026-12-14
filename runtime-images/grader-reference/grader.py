#!/usr/bin/env python3
"""Trusted deterministic rubric. Student programs only execute through lw-runtime as UID1000."""
import decimal
import json
import os
from pathlib import Path
import secrets
import socket
import sys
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


def execute(argv, timeout):
    eid = uuid7()
    request({'op': 'start', 'executionId': eid, 'argv': argv, 'cwd': '/workspace',
             'timeoutSeconds': timeout})
    while True:
        status = request({'op': 'status', 'executionId': eid})
        if status['state'] not in ('queued', 'running'):
            if status.get('diagnosticCode') == 'execution_start_failed':
                raise RuntimeError('grader could not start execution')
            return status
        time.sleep(.05)


def cases(source):
    private = Path('/grader/private/cases.json')
    if private.exists():
        return json.loads(private.read_text())['tests']
    if source is None:
        return json.loads(Path('/opt/default-cases.json').read_text())['tests']
    return [
        {'name': f'case-{i}', 'weight': '25', 'stdin': f'{a} {b}\n',
         'expectedStdout': str(a + b)}
        for i, (a, b) in enumerate([(1, 2), (-9, 4), (0, 0), (177, 512)], 1)
    ]


def compile_argv(source, binary):
    compiler, standard = {'main.cpp': ('/usr/bin/g++', 'c++17'),
                          'main.c': ('/usr/bin/gcc', 'c17')}[source]
    return [compiler, '-std=' + standard, '-O2', '-o', binary, source]


def run_argv(binary, stdin):
    # Runtime starts commands with /dev/null stdin. Pass only this case's input
    # as data, never shell source or expected output. Bound student address space
    # separately from the Job limit to keep the grader alive on allocation errors.
    return ['/bin/bash', '-c',
            'ulimit -c 0 && ulimit -v 262144 && printf "%s" "$1" | "$2"',
            'run', stdin, binary]


def grade(source, tests, run):
    if not tests or len(tests) > 10000:
        raise ValueError('rubric must contain 1..10000 tests')
    weights = [decimal.Decimal(str(case['weight'])) for case in tests]
    if any(not w.is_finite() or w <= 0 or w.as_tuple().exponent < -6 for w in weights):
        raise ValueError('invalid deterministic test weight')
    maximum = sum(weights)
    earned = decimal.Decimal(0)
    results = []
    failure = None
    if source is not None:
        binary = './.lw-program-' + secrets.token_hex(12)
        compiled = run(compile_argv(source, binary), 20)
        if compiled['state'] != 'succeeded':
            failure = 'compile_timeout' if compiled['state'] == 'timed_out' else 'compile_error'
    for case, weight in zip(tests, weights):
        if failure:
            results.append({'name': case['name'], 'status': 'skipped', 'feedback': failure})
            continue
        argv = case['argv'] if source is None else run_argv(binary, case['stdin'])
        status = run(argv, case.get('timeoutSeconds', 2 if source else 30))
        if status['state'] != 'succeeded':
            failure = status['state']
        preview = status['stdout']
        passed = not failure and not preview['truncated'] and preview['text'].strip() == case['expectedStdout'].strip()
        if passed:
            earned += weight
        results.append({'name': case['name'], 'status': 'passed' if passed else 'failed',
                        'feedback': None if passed else failure or 'Output differs'})
    verdict = ('runtime_error' if failure else 'accepted' if earned == maximum else
               'wrong_answer' if earned == 0 else 'partial')
    return {'version': '1', 'verdict': verdict,
            'score': {'earned': format(earned, 'f'), 'max': format(maximum, 'f')},
            'tests': results, 'artifacts': [], 'feedback': failure or 'Deterministic reference grader'}


def main():
    source = sys.argv[1] if len(sys.argv) == 2 else None
    if len(sys.argv) > 2 or source not in (None, 'main.c', 'main.cpp'):
        raise ValueError('expected main.c or main.cpp')
    write_result(grade(source, cases(source), execute))


def write_result(result):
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
