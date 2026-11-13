#!/usr/bin/env -S python3 -I
"""Exercise the deployed V0 using the real lw CLI; emit only object IDs and file hashes."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import sys
import time
import uuid
import zipfile
import zlib

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--output', type=Path, required=True)
parser.add_argument('--lw', default='lw')
args = parser.parse_args()
if os.environ.get('LABWEAVER_BASE_URL') != 'https://dev.labweaver.2018wzh.top':
    raise SystemExit('this manual verification is restricted to the authorized dev portal')
if not os.environ.get('LABWEAVER_CREDENTIALS_FILE'):
    raise SystemExit('set a protected real verification consumer credential file')
if args.output.exists():
    raise SystemExit('refusing to replace existing verification evidence')
if not args.output.is_absolute() or args.output.parent.is_symlink() or args.output.parent.stat().st_mode & 0o077:
    raise SystemExit('evidence must use an absolute path in an existing protected 0700 directory')


def cli(*words):
    completed = subprocess.run([args.lw, *words], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    if completed.returncode:
        # CLI errors do not contain OAuth secrets; preserve exact response for the failure report.
        raise RuntimeError(completed.stderr)
    return json.loads(completed.stdout)


def valid_png(data):
    assert data[:8] == b'\x89PNG\r\n\x1a\n'
    offset = 8
    compressed = bytearray()
    chunks = []
    while offset < len(data):
        size = struct.unpack('>I', data[offset:offset + 4])[0]
        kind = data[offset + 4:offset + 8]
        body = data[offset + 8:offset + 8 + size]
        crc = struct.unpack('>I', data[offset + 8 + size:offset + 12 + size])[0]
        assert zlib.crc32(kind + body) & 0xffffffff == crc
        chunks.append(kind)
        if kind == b'IHDR':
            width, height = struct.unpack('>II', body[:8])
            assert width > 0 and height > 0
        if kind == b'IDAT':
            compressed.extend(body)
        offset += size + 12
    assert chunks[0] == b'IHDR' and chunks[-1] == b'IEND' and zlib.decompress(compressed)
    return {'width': width, 'height': height, 'chunkCrcsValid': True}


def await_terminal(sandbox, execution, expected):
    end = time.monotonic() + 60
    while time.monotonic() < end:
        result = cli('exec', 'get', execution, '--sandbox', sandbox)
        if result['state'] not in ('queued', 'running'):
            assert result['state'] == expected, result
            return result
        time.sleep(1)
    raise TimeoutError('execution did not reach its expected real terminal state')


result = {'baseUrl': os.environ['LABWEAVER_BASE_URL'], 'scenario': 'two-round-csv-and-execution-lifecycle', 'artifacts': []}
sandbox = None
try:
    created = cli('sandbox', 'create', '--external-session', 'manual-csv:' + str(uuid.uuid4()), '--profile', 'ubuntu-24.04', '--wait')
    sandbox = created['sandboxId']
    result['sandbox'] = created
    if created['status'] != 'ready' and created.get('resourceId'):
        capture = subprocess.run([
            sys.executable, '-I', str(Path(__file__).with_name('cluster-resource-diagnostics.py')),
            '--resource', created['resourceId'], '--project', created['projectId'],
            '--since', created['createdAt'], '--output-dir', str(args.output.parent),
        ], check=False)
        result['createDiagnostics'] = {
            'exitCode': capture.returncode,
            'evidence': str(args.output.parent / ('resource-diagnostics-' + created['resourceId'] + '.json')),
        }
    assert created['status'] == 'ready', created
    with tempfile.TemporaryDirectory(prefix='lw-cli-verification-') as directory:
        work = Path(directory)
        csv = work / 'input.csv'
        csv.write_text('date,category,value\n2026-01-01,A,2\n2026-01-02,A,\n2026-02-01,B,3\n2026-02-02,A,4\n')
        cli('files', 'put', sandbox, 'input.csv', '--file', str(csv))
        program = '''import pandas as pd
import matplotlib
matplotlib.use('Agg')
import matplotlib.pyplot as plt
from pathlib import Path
frame = pd.read_csv('/workspace/input.csv').dropna(subset=['value'])
summary = frame.groupby('category')['value'].sum()
assert summary.to_dict() == {'A': 6, 'B': 3}
summary.to_csv('/workspace/summary.csv')
summary.plot.bar()
plt.tight_layout()
plt.savefig('/workspace/chart.png')
Path('/workspace/report.md').write_text('# Category report\\n\\nA=6, B=3\\n\\n![Chart](chart.png)\\n')
print(summary.to_json())'''
        first = cli('exec', '--sandbox', sandbox, '--wait', '--', 'python', '-c', program)
        result['round1'] = first
        assert first['state'] == 'succeeded' and first['exitCode'] == 0, first
        program = '''import pandas as pd
from pathlib import Path
from zipfile import ZipFile
frame = pd.read_csv('/workspace/input.csv').dropna(subset=['value'])
frame['month'] = pd.to_datetime(frame['date']).dt.strftime('%Y-%m')
monthly = frame.groupby('month')['value'].sum()
assert monthly.to_dict() == {'2026-01': 2, '2026-02': 7}
monthly.to_csv('/workspace/monthly.csv')
Path('/workspace/monthly-report.md').write_text('# Month report\\n\\nJan=2, Feb=7\\n')
paths = ['input.csv', 'summary.csv', 'chart.png', 'report.md', 'monthly.csv', 'monthly-report.md']
with ZipFile('/workspace/archive.zip', 'w') as archive:
    for path in paths:
        archive.write('/workspace/' + path, path)
print(monthly.to_json())'''
        second = cli('exec', '--sandbox', sandbox, '--wait', '--', 'python', '-c', program)
        result['round2'] = second
        assert second['state'] == 'succeeded' and second['exitCode'] == 0, second
        paths = ['summary.csv', 'chart.png', 'report.md', 'monthly.csv', 'monthly-report.md', 'archive.zip']
        files = {'input.csv': csv}
        for path in paths:
            target = Path(tempfile.mkdtemp(prefix='download-', dir=work)) / path
            cli('files', 'get', sandbox, path, '--output', str(target))
            files[path] = target
        result['workspaceFileSha256'] = {path: hashlib.sha256(files[path].read_bytes()).hexdigest() for path in paths}
        assert files['summary.csv'].read_text().splitlines() == ['category,value', 'A,6.0', 'B,3.0']
        assert files['monthly.csv'].read_text().splitlines() == ['month,value', '2026-01,2.0', '2026-02,7.0']
        result['png'] = valid_png(files['chart.png'].read_bytes())
        assert 'A=6, B=3' in files['report.md'].read_text()
        with zipfile.ZipFile(files['archive.zip']) as archive:
            for name in archive.namelist():
                assert archive.read(name) == files[name].read_bytes()
        result['archiveMembersMatchSourceHashes'] = True
        exit7 = cli('exec', '--sandbox', sandbox, '--wait', '--', 'bash', '-lc', 'exit 7')
        result['exit7'] = exit7
        assert exit7['state'] == 'failed' and exit7['exitCode'] == 7, exit7
        timeout = cli('exec', '--sandbox', sandbox, '--timeout', '2', '--wait', '--', 'sleep', '20')
        result['timeout'] = timeout
        assert timeout['state'] == 'timed_out', timeout
        running = cli('exec', '--sandbox', sandbox, '--', 'bash', '-lc', "trap '' TERM; while true; do printf x >> /workspace/cancel-output; sleep 0.2; done")
        deadline = time.monotonic() + 30
        while running['state'] == 'queued' and time.monotonic() < deadline:
            time.sleep(1)
            running = cli('exec', 'get', running['executionId'], '--sandbox', sandbox)
        assert running['state'] == 'running', running
        cli('exec', 'cancel', running['executionId'], '--sandbox', sandbox)
        result['cancel'] = await_terminal(sandbox, running['executionId'], 'cancelled')
        before = cli('files', 'read', sandbox, 'cancel-output')['sha256']
        time.sleep(2)
        assert cli('files', 'read', sandbox, 'cancel-output')['sha256'] == before
        result['cancelOutputStopped'] = True
        result['executionLifecyclePassed'] = True
        published = cli('artifacts', 'publish', sandbox, *paths)
        result['artifacts'] = [{'artifactId': item['artifactId'], 'name': item['name'], 'sha256': item['sha256']} for item in published['items']]
        for artifact in published['items']:
            assert result['workspaceFileSha256'][artifact['name']] == artifact['sha256'], artifact
            target = Path(tempfile.mkdtemp(prefix='download-', dir=work)) / artifact['name']
            cli('artifacts', 'download', artifact['artifactId'], '--output', str(target))
            assert hashlib.sha256(target.read_bytes()).hexdigest() == artifact['sha256'], artifact
    result['passed'] = True
except BaseException as error:
    result['passed'] = False
    result['failure'] = str(error)
    raise
finally:
    cleanup_error = None
    try:
        if sandbox:
            result['delete'] = cli('sandbox', 'delete', sandbox, '--wait')
            result['afterDelete'] = cli('sandbox', 'get', sandbox)
            assert result['afterDelete']['status'] == 'deleted', result['afterDelete']
    except BaseException as error:
        cleanup_error = error
        result['passed'] = False
        result['cleanupFailure'] = str(error)
    finally:
        descriptor = os.open(args.output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(descriptor, 'w') as output:
            json.dump(result, output, indent=2)
        print(json.dumps({'evidence': str(args.output), 'sandboxId': sandbox, 'passed': result.get('passed', False)}))
    if cleanup_error:
        raise cleanup_error
