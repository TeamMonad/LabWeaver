#!/usr/bin/env python3
"""Trusted-grader Docker cases, invoked by the runtime suite; no Kubernetes mutation."""
import json
import socket
import sys
import time
import uuid
from pathlib import Path


def request(body):
    with socket.socket(socket.AF_UNIX) as s:
        s.connect('/run/labweaver/control.sock')
        s.sendall(json.dumps(body).encode() + b'\n')
        s.shutdown(socket.SHUT_WR)
        with s.makefile('rb') as f:
            data = json.loads(f.readline())
    assert data['ok'], data
    return data['result']


mode = sys.argv[1]
if mode == 'failure':
    sys.exit(7)
Path('/grader/private/hidden.txt').write_text('hidden expected answer')
Path('/grader/results/result.json').write_text('protected')
# Student code must not read the rubric or overwrite a trusted result.
eid = str(uuid.uuid4())
code = """from pathlib import Path
for path, mode in [('/grader/private/hidden.txt','r'),('/grader/results/result.json','w')]:
    try:
        open(path,mode)
    except PermissionError:
        continue
    raise SystemExit('student accessed protected grader path')
print('protected')
"""
request({'op':'start','executionId':eid,'argv':['python3','-c',code], 'timeoutSeconds':10})
for _ in range(200):
    result = request({'op':'status','executionId':eid})
    if result['state'] not in ('queued','running'):
        assert result['state'] == 'succeeded', result
        assert result['stdout']['text'].strip() == 'protected', result
        break
    time.sleep(.05)
else:
    raise RuntimeError('student did not finish')
assert Path('/grader/results/result.json').read_text() == 'protected'
if mode == 'outlives':
    eid = str(uuid.uuid4())
    request({'op':'start','executionId':eid,'argv':['python3','-c',
        "import signal,time;from pathlib import Path;signal.signal(signal.SIGTERM,signal.SIG_IGN)\nwhile True:\n Path('/workspace/heartbeat').write_text(str(time.time_ns()));time.sleep(.01)"], 'timeoutSeconds':60})
    for _ in range(100):
        if Path('/workspace/heartbeat').exists():
            break
        time.sleep(.02)
    assert Path('/workspace/heartbeat').exists()
print('trusted grader ' + mode + ' passed', flush=True)
