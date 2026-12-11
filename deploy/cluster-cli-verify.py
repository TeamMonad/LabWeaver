#!/usr/bin/env -S python3 -I
"""Exercise the deployed V0 using the real lw CLI: sandbox CSV/execution/artifacts,
env/secretEnv, queued tasks and (with --vm-image) VM SSH. Evidence holds only object
IDs, file hashes and booleans; the generated secret value never leaves this process."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import ssl
import struct
import subprocess
import tempfile
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
import zipfile
import zlib

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--output', type=Path, required=True)
parser.add_argument('--lw', default='lw')
parser.add_argument('--stage', choices=('dev', 'test'), default='dev', help='non-production stage whose portal LABWEAVER_BASE_URL must equal')
parser.add_argument('--project', type=uuid.UUID, help='project of the task/VM resources; default: the project the consumer credential is mapped to (the sandbox projectId)')
parser.add_argument('--vm-image', type=uuid.UUID, help='ready vm_disk catalog image (cloud-init Ubuntu, login user ubuntu); without it VM coverage is skipped and the run is not passed')
parser.add_argument('--resources-only', action='store_true', help='run the task and VM scenarios only, with an explicit --project and --vm-image')
args = parser.parse_args()
if args.resources_only and not (args.project and args.vm_image):
    parser.error('--resources-only requires --project and --vm-image')
sys.path.insert(0, str(Path(__file__).resolve().parent))
from cluster_site import load_file

if os.environ.get('LABWEAVER_BASE_URL') != load_file(os.environ['LABWEAVER_BOOTSTRAP_VARS']).portal_url(args.stage):
    raise SystemExit(f'LABWEAVER_BASE_URL must be the authorized {args.stage} portal')
if not os.environ.get('LABWEAVER_CREDENTIALS_FILE'):
    raise SystemExit('set a protected real verification consumer credential file')
if args.output.exists():
    raise SystemExit('refusing to replace existing verification evidence')
if not args.output.is_absolute() or args.output.parent.is_symlink() or args.output.parent.stat().st_mode & 0o077:
    raise SystemExit('evidence must use an absolute path in an existing protected 0700 directory')

TASK_TERMINAL = ('succeeded', 'failed', 'cancelled')


def scan(words, stdout, stderr, secret_output=False):
    """V0-1: the secret may only appear in the stdout of the execution that echoes it."""
    if secret in stderr or (not secret_output and secret in stdout):
        secret_exposures.append(' '.join(words[:2]))


def cli(*words, secret_output=False):
    completed = subprocess.run([args.lw, *words], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    scan(words, completed.stdout, completed.stderr, secret_output)
    if completed.returncode:
        # CLI errors do not contain OAuth secrets; preserve exact response for the failure report.
        raise RuntimeError(completed.stderr)
    return json.loads(completed.stdout)


def cli_text(*words):
    completed = subprocess.run([args.lw, *words], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    scan(words, completed.stdout, completed.stderr)
    if completed.returncode:
        raise RuntimeError(completed.stderr)
    return completed.stdout


tls = ssl.create_default_context()
if os.environ.get('NODE_EXTRA_CA_CERTS'):
    tls.load_verify_locations(os.environ['NODE_EXTRA_CA_CERTS'])
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), urllib.request.HTTPSHandler(context=tls))


def fetch(url, form=None, headers=None, method=None):
    if not url.startswith('https://'):
        raise ValueError('only HTTPS endpoints are used')
    request = urllib.request.Request(
        url, method=method, data=None if form is None else urllib.parse.urlencode(form).encode(),
        headers={**(headers or {}), **({} if form is None else {'Content-Type': 'application/x-www-form-urlencoded'})})
    try:
        with opener.open(request, timeout=30) as response:
            if method == 'DELETE':
                return response.status
            return json.load(response)
    except urllib.error.HTTPError as error:
        # Never echo the body of a token response.
        raise RuntimeError(f'HTTP {error.code} from {urllib.parse.urlsplit(url).path}') from None


def rest(path, method='GET'):
    """Call a public route lw has no command for, with the same client-credentials grant lw uses."""
    credential_path = Path(os.environ['LABWEAVER_CREDENTIALS_FILE'])
    if credential_path.stat().st_mode & 0o077:
        raise RuntimeError('credential file must have mode 0600')
    credentials = json.loads(credential_path.read_text())
    discovery = fetch(credentials['issuer'].rstrip('/') + '/.well-known/openid-configuration')
    if discovery['issuer'] != credentials['issuer']:
        raise RuntimeError('OIDC issuer mismatch')
    token = fetch(discovery['token_endpoint'], {'grant_type': 'client_credentials', 'client_id': credentials['clientId'], 'client_secret': credentials['clientSecret'], 'audience': 'labweaver-api'})['access_token']
    headers = {'Authorization': 'Bearer ' + token}
    if method == 'DELETE':
        headers['Idempotency-Key'] = str(uuid.uuid4())
    return fetch(os.environ['LABWEAVER_BASE_URL'] + path, method=method, headers=headers)


def poll(read, done, seconds, what):
    end = time.monotonic() + seconds
    while True:
        value = read()
        if done(value):
            return value
        if time.monotonic() >= end:
            raise TimeoutError(what)
        time.sleep(5)


def phase(resource):
    return (resource.get('observation') or {}).get('phase')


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


def scenario(name, body):
    """Run one scenario with its own pass flag; its body cleans up in its own finally."""
    record = result.setdefault(name, {})
    record['passed'] = False
    try:
        body(record)
        record['passed'] = True
    except Exception as error:
        record.setdefault('failure', str(error) or type(error).__name__)


def project_id():
    if not state['project']:
        raise RuntimeError('no project: the sandbox scenario reported no projectId and --project was not given')
    return state['project']


def delete_resources(record, resources):
    """Delete every created task/VM and read back `deleted`; raise after trying all."""
    record['cleanup'] = []
    failures = []
    for kind, resource in resources:
        try:
            # lw has no `task delete`; `vm delete` issues the generic DELETE /api/v1/resources/{id}.
            deleted = cli('vm', 'delete', resource, '--wait', '--wait-timeout', '1200')
            after = cli(kind, 'get', resource)
            record['cleanup'].append({'resourceId': resource, 'deleteOperation': deleted['operationId'], 'deleteStatus': deleted['status'], 'afterStatus': after['status']})
            assert deleted['status'] == 'succeeded' and after['status'] == 'deleted', record['cleanup'][-1]
        except Exception as error:
            failures.append({'resourceId': resource, 'failure': str(error)})
    if failures:
        record['cleanupFailures'] = failures
        raise RuntimeError('resource cleanup failed')


def sandbox_scenario(record):
    sandbox = None
    try:
        placement = ['--project', state['project']] if state['project'] else []
        created = cli('sandbox', 'create', '--external-session', 'manual-csv:' + str(uuid.uuid4()), '--profile', 'ubuntu-24.04', *placement,
                      '--env', 'A=1', '--secret-env', 'TOKEN=@' + str(secret_file), '--wait')
        sandbox = created['sandboxId']
        state['sandbox'] = sandbox
        if not state['project']:
            state['project'] = created['projectId']
            result['project'] = {'projectId': created['projectId'], 'source': 'consumer-mapped'}
        record['created'] = created
        record['createOmitsSecret'] = secret not in json.dumps(created)
        if created['status'] != 'ready' and created.get('resourceId'):
            capture = subprocess.run([
                sys.executable, '-I', str(Path(__file__).with_name('cluster-resource-diagnostics.py')),
                '--resource', created['resourceId'], '--project', created['projectId'],
                '--since', created['createdAt'], '--output-dir', str(args.output.parent),
            ], check=False)
            record['createDiagnostics'] = {
                'exitCode': capture.returncode,
                'evidence': str(args.output.parent / ('resource-diagnostics-' + created['resourceId'] + '.json')),
            }
        assert created['status'] == 'ready', {'status': created['status']}
        assert record['createOmitsSecret'], 'sandbox create response contained the secret value'
        scenario('env', lambda r: env_scenario(r, sandbox))
        scenario('csv', lambda r: csv_scenario(r, sandbox))
    except Exception as error:
        record['failure'] = str(error)
        raise
    finally:
        if sandbox:
            try:
                record['delete'] = cli('sandbox', 'delete', sandbox, '--wait')
                record['afterDelete'] = cli('sandbox', 'get', sandbox)
                assert record['afterDelete']['status'] == 'deleted', record['afterDelete']
            except Exception as error:
                record['cleanupFailure'] = str(error)
                raise


def env_scenario(record, sandbox):
    run = cli('exec', '--sandbox', sandbox, '--wait', '--', 'bash', '-lc', 'echo "$A $TOKEN"', secret_output=True)
    record['execution'] = {'executionId': run['executionId'], 'state': run['state'], 'exitCode': run['exitCode']}
    # Only the comparison result is kept; the execution output holds the secret.
    record['stdoutMatches'] = run['stdout']['text'].rstrip('\n') == '1 ' + secret and not run['stdout']['truncated']
    del run
    # The execution record re-read: apart from the echoed stdout, no field (argv, shell, stderr, diagnostics) may hold the value.
    stored = cli('exec', 'get', record['execution']['executionId'], '--sandbox', sandbox, secret_output=True)
    stdout_holds_secret = secret in stored['stdout']['text']
    stored['stdout'] = None
    record['executionRecordOmitsSecret'] = secret not in json.dumps(stored)
    del stored
    read = cli('sandbox', 'get', sandbox)
    record['getOmitsSecret'] = secret not in json.dumps(read)
    record['secretEnvNames'] = read.get('secretEnvNames')
    record['env'] = read.get('env')
    checks = {
        'succeeded': record['execution']['state'] == 'succeeded' and record['execution']['exitCode'] == 0,
        'stdoutMatches': record['stdoutMatches'],
        'storedStdoutMatches': stdout_holds_secret,
        'executionRecordOmitsSecret': record['executionRecordOmitsSecret'],
        'getOmitsSecret': record['getOmitsSecret'],
        'tokenNameListed': 'TOKEN' in (record['secretEnvNames'] or []),
        'plainEnvReturned': record['env'] == {'A': '1'},
        'cliOutputOmitsSecret': not secret_exposures,
    }
    record['checks'] = checks
    assert all(checks.values()), 'env/secretEnv checks failed: ' + json.dumps(checks)


def csv_scenario(record, sandbox):
    work = Path(tempfile.mkdtemp(prefix='csv-', dir=private))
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
    record['round1'] = first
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
    record['round2'] = second
    assert second['state'] == 'succeeded' and second['exitCode'] == 0, second
    paths = ['summary.csv', 'chart.png', 'report.md', 'monthly.csv', 'monthly-report.md', 'archive.zip']
    files = {'input.csv': csv}
    for path in paths:
        target = Path(tempfile.mkdtemp(prefix='download-', dir=work)) / path
        cli('files', 'get', sandbox, path, '--output', str(target))
        files[path] = target
    record['workspaceFileSha256'] = {path: hashlib.sha256(files[path].read_bytes()).hexdigest() for path in paths}
    assert files['summary.csv'].read_text().splitlines() == ['category,value', 'A,6.0', 'B,3.0']
    assert files['monthly.csv'].read_text().splitlines() == ['month,value', '2026-01,2.0', '2026-02,7.0']
    record['png'] = valid_png(files['chart.png'].read_bytes())
    assert 'A=6, B=3' in files['report.md'].read_text()
    with zipfile.ZipFile(files['archive.zip']) as archive:
        for name in archive.namelist():
            assert archive.read(name) == files[name].read_bytes()
    record['archiveMembersMatchSourceHashes'] = True
    exit7 = cli('exec', '--sandbox', sandbox, '--wait', '--', 'bash', '-lc', 'exit 7')
    record['exit7'] = exit7
    assert exit7['state'] == 'failed' and exit7['exitCode'] == 7, exit7
    timeout = cli('exec', '--sandbox', sandbox, '--timeout', '2', '--wait', '--', 'sleep', '20')
    record['timeout'] = timeout
    assert timeout['state'] == 'timed_out', timeout
    running = cli('exec', '--sandbox', sandbox, '--', 'bash', '-lc', "trap '' TERM; while true; do printf x >> /workspace/cancel-output; sleep 0.2; done")
    deadline = time.monotonic() + 30
    while running['state'] == 'queued' and time.monotonic() < deadline:
        time.sleep(1)
        running = cli('exec', 'get', running['executionId'], '--sandbox', sandbox)
    assert running['state'] == 'running', running
    cli('exec', 'cancel', running['executionId'], '--sandbox', sandbox)
    record['cancel'] = await_terminal(sandbox, running['executionId'], 'cancelled')
    before = cli('files', 'read', sandbox, 'cancel-output')['sha256']
    time.sleep(2)
    assert cli('files', 'read', sandbox, 'cancel-output')['sha256'] == before
    record['cancelOutputStopped'] = True
    record['executionLifecyclePassed'] = True
    published = cli('artifacts', 'publish', sandbox, *paths)
    record['artifacts'] = [{'artifactId': item['artifactId'], 'name': item['name'], 'sha256': item['sha256']} for item in published['items']]
    for artifact in published['items']:
        assert record['workspaceFileSha256'][artifact['name']] == artifact['sha256'], artifact
        target = Path(tempfile.mkdtemp(prefix='download-', dir=work)) / artifact['name']
        cli('artifacts', 'download', artifact['artifactId'], '--output', str(target))
        assert hashlib.sha256(target.read_bytes()).hexdigest() == artifact['sha256'], artifact
    record['artifactDownloadsVerified'] = True


def task_summary(resource):
    observation = resource.get('observation') or {}
    return {'status': resource.get('status'), 'phase': observation.get('phase'), 'reason': observation.get('reason'), 'message': observation.get('message')}


def task_scenario(record):
    project = project_id()
    record['projectId'] = project
    images = cli('images', 'list', '--kind', 'container', '--project', project)['items']
    builtin = [image for image in images if ((image.get('source') or {}).get('builtin') or {}).get('name') == 'ubuntu-24.04']
    assert len(builtin) == 1, 'expected one ready builtin ubuntu-24.04 container image, saw %d' % len(builtin)
    image = builtin[0]['imageId']
    record['imageId'] = image
    created = []
    try:
        # Output paths are relative to the task's /workspace; each names one regular file.
        accepted = cli('task', 'create', '--project', project, '--image', image, '--cpu', '1', '--memory', '1Gi', '--timeout', '300',
                       '--output-path', 'out/result.txt', '--wait', '--',
                       'sh', '-c', 'mkdir -p /workspace/out && echo task-ok | tee /workspace/out/result.txt')
        task = accepted.get('resourceId')
        if task:
            created.append(('task', task))
        record['create'] = {'operationId': accepted['operationId'], 'status': accepted['status'], 'resourceId': task}
        assert accepted['status'] == 'succeeded' and task, record['create']
        done = poll(lambda: cli('task', 'get', task), lambda r: phase(r) in TASK_TERMINAL, 900, 'task did not reach a terminal phase within 900 s')
        record['terminal'] = task_summary(done)
        assert phase(done) == 'succeeded', record['terminal']
        logs = cli_text('task', 'logs', task, '--tail', '50')
        record['logsContainTaskOk'] = 'task-ok' in logs
        assert record['logsContainTaskOk'], 'task logs lack task-ok'
        # lw has no resource-artifact list command; this is the documented Resource route.
        items = poll(lambda: rest('/api/v1/resources/' + task + '/artifacts')['items'], bool, 180, 'task output artifact was not published within 180 s')
        record['artifacts'] = [{'artifactId': item['artifactId'], 'name': item['name'], 'sha256': item['sha256']} for item in items]
        assert [item['name'] for item in items] == ['out/result.txt'], record['artifacts']
        target = Path(tempfile.mkdtemp(prefix='task-artifact-', dir=private)) / 'result.txt'
        cli('artifacts', 'download', items[0]['artifactId'], '--output', str(target))
        data = target.read_bytes()
        assert data.strip() == b'task-ok' and hashlib.sha256(data).hexdigest() == items[0]['sha256'], 'task artifact content or hash differs'
        record['artifactContentVerified'] = True

        accepted = cli('task', 'create', '--project', project, '--image', image, '--cpu', '1', '--memory', '1Gi', '--timeout', '900', '--wait', '--', 'sleep', '600')
        sleeper = accepted.get('resourceId')
        if sleeper:
            created.append(('task', sleeper))
        record['cancelCreate'] = {'operationId': accepted['operationId'], 'status': accepted['status'], 'resourceId': sleeper}
        assert accepted['status'] == 'succeeded' and sleeper, record['cancelCreate']
        try:
            before = poll(lambda: cli('task', 'get', sleeper), lambda r: phase(r) in ('running',) + TASK_TERMINAL, 180, 'not running')
        except TimeoutError:
            before = cli('task', 'get', sleeper)
        record['beforeCancel'] = task_summary(before)
        assert phase(before) not in TASK_TERMINAL, record['beforeCancel']
        cancelled = cli('task', 'cancel', sleeper, '--wait')
        record['cancel'] = {'operationId': cancelled['operationId'], 'status': cancelled['status'], 'result': cancelled.get('result')}
        assert cancelled['status'] == 'succeeded', record['cancel']
        after = poll(lambda: cli('task', 'get', sleeper), lambda r: phase(r) in TASK_TERMINAL, 180, 'cancelled task did not reach a terminal phase')
        record['afterCancel'] = task_summary(after)
        assert phase(after) == 'cancelled', record['afterCancel']
    except Exception as error:
        record['failure'] = str(error)
        raise
    finally:
        try:
            # Published artifacts have their own retention, independent of the task.
            for artifact in record.get('artifacts', []):
                artifact['deleteStatus'] = rest('/api/v1/artifacts/' + artifact['artifactId'], 'DELETE')
                if artifact['deleteStatus'] != 204:
                    raise RuntimeError('task artifact cleanup failed')
        finally:
            delete_resources(record, created)


def vm_scenario(record):
    project = project_id()
    record['projectId'] = project
    record['imageId'] = str(args.vm_image)
    # The checked-in lw launcher runs `node` from PATH; lw vm ssh reuses it as ProxyCommand.
    node = subprocess.run(['node', '--version'], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, check=True).stdout.strip()
    record['nodeVersion'] = node
    assert tuple(int(part) for part in node.lstrip('v').split('.')[:2]) >= (22, 19), 'lw vm ssh needs Node.js >= 22.19 first on PATH'
    keys = private / 'vm-ssh'
    keys.mkdir(mode=0o700)
    key = keys / 'id_ed25519'
    subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-C', 'lw-cli-verify', '-f', str(key)], stdin=subprocess.DEVNULL, check=True)
    created = []
    try:
        accepted = cli('vm', 'create', '--project', project, '--image', str(args.vm_image), '--cpu', '2', '--memory', '4Gi', '--disk', '20',
                       '--ssh-key-file', str(key) + '.pub', '--start', '--wait', '--wait-timeout', '1200')
        vm = accepted.get('resourceId')
        if vm:
            created.append(('vm', vm))
        record['create'] = {'operationId': accepted['operationId'], 'status': accepted['status'], 'resourceId': vm}
        assert accepted['status'] == 'succeeded' and vm, record['create']
        ready = poll(lambda: cli('vm', 'get', vm), lambda r: r['status'] in ('ready', 'failed'), 1200, 'VM did not become ready within 1200 s')
        record['ready'] = task_summary(ready) | {'nodeName': (ready.get('observation') or {}).get('nodeName')}
        assert ready['status'] == 'ready', record['ready']
        probe = '''uname -a && python3 -c '
import json, os, subprocess
print(json.dumps({
    "sumOfSquares": sum(i*i for i in range(1, 101)),
    "serverAddress": os.environ["SSH_CONNECTION"].split()[2],
    "guestAgentInstalled": subprocess.run(["dpkg-query", "-W", "-f=${db:Status-Status}", "qemu-guest-agent"], capture_output=True).stdout == b"installed",
    "guestAgentRunning": subprocess.run(["systemctl", "is-active", "--quiet", "qemu-guest-agent"]).returncode == 0,
}))' '''
        # Neither the operator's ssh config nor an agent may supply another
        # identity, reuse a connection, forward credentials or run a local hook.
        command = [args.lw, 'vm', 'ssh', vm, '--', '-F', '/dev/null', '-i', str(key), '-o', 'IdentitiesOnly=yes',
                   '-o', 'IdentityAgent=none', '-o', 'PreferredAuthentications=publickey', '-o', 'BatchMode=yes',
                   '-o', 'StrictHostKeyChecking=accept-new', '-o', 'UserKnownHostsFile=' + str(keys / 'known_hosts'),
                   '-o', 'ConnectTimeout=20', '-l', 'ubuntu', probe]
        deadline = time.monotonic() + 300
        attempts = 0
        while True:
            attempts += 1
            # Own session: a timed-out attempt also takes down ssh's ProxyCommand tunnel.
            process = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True)
            try:
                stdout, stderr = process.communicate(timeout=90)
                last = {'exitCode': process.returncode, 'stderrTail': stderr[-400:]}
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGTERM)
                stdout, stderr = process.communicate()
                last = {'timedOut': True, 'stderrTail': stderr[-400:]}
            try:
                os.killpg(process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            scan(('vm', 'ssh'), stdout, stderr)
            if last.get('exitCode') == 0:
                lines = stdout.splitlines()
                if len(lines) != 2 or not lines[0].startswith('Linux '):
                    raise RuntimeError('unexpected uname or Python output over SSH')
                guest = json.loads(lines[1])
                if guest['sumOfSquares'] != 338350:
                    raise RuntimeError('unexpected Python sum of squares over SSH')
                record['ssh'] = {'attempts': attempts, 'exitCode': 0, 'unameContainsLinux': True,
                                 'uname': lines[0], 'sumOfSquares': guest['sumOfSquares'],
                                 'serverAddress': guest['serverAddress'], 'guestAgentInstalled': guest['guestAgentInstalled'],
                                 'guestAgentRunning': guest['guestAgentRunning']}
                break
            if last.get('exitCode') not in (None, 255):
                record['sshLastAttempt'] = last
                raise RuntimeError('lw vm ssh remote command failed')
            if time.monotonic() >= deadline:
                record['sshLastAttempt'] = last
                raise TimeoutError('lw vm ssh could not run uname and Python within 5 minutes after %d attempts' % attempts)
            time.sleep(10)
        stopped = cli('vm', 'stop', vm, '--wait', '--wait-timeout', '900')
        record['stop'] = {'operationId': stopped['operationId'], 'status': stopped['status']}
        assert stopped['status'] == 'succeeded', record['stop']
        after = poll(lambda: cli('vm', 'get', vm), lambda r: r['status'] in ('stopped', 'failed'), 600, 'VM did not report stopped within 600 s')
        record['afterStop'] = task_summary(after)
        assert after['status'] == 'stopped', record['afterStop']
    except Exception as error:
        record['failure'] = str(error)
        raise
    finally:
        delete_resources(record, created)


scenarios = ('task', 'vm') if args.resources_only else ('sandbox', 'env', 'csv', 'task', 'vm')
result = {'baseUrl': os.environ['LABWEAVER_BASE_URL'], 'scenario': 'cli-task-vm' if args.resources_only else 'v0-cli-sandbox-env-task-vm'}
state = {'sandbox': None, 'project': str(args.project) if args.project else None}
if args.project:
    result['project'] = {'projectId': str(args.project), 'source': 'argument'}
secret = secrets.token_urlsafe(16)
# Commands whose stdout (other than the echoing execution) or stderr held the secret; names only.
secret_exposures = []
private = Path(tempfile.mkdtemp(prefix='lw-cli-verification-'))
try:
    if not args.resources_only:
        secret_file = private / 'token'
        descriptor = os.open(secret_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(descriptor, 'w') as stream:
            stream.write(secret)
        scenario('sandbox', sandbox_scenario)
    scenario('task', task_scenario)
    if args.vm_image:
        scenario('vm', vm_scenario)
    else:
        result['vm'] = {'skipped': True}
        result['vmCoverage'] = 'skipped'
finally:
    shutil.rmtree(private, ignore_errors=True)
    result['cliOutputOmitsSecret'] = not secret_exposures
    if secret_exposures:
        result['secretExposedBy'] = sorted(set(secret_exposures))
    result['passed'] = result['cliOutputOmitsSecret'] and all(result.get(name, {}).get('passed') is True for name in scenarios)
    serialized = json.dumps(result, indent=2)
    if secret in serialized:
        result = {'baseUrl': result['baseUrl'], 'scenario': result['scenario'], 'passed': False,
                  'failure': 'the secret value reached the collected evidence; evidence withheld'}
        serialized = json.dumps(result, indent=2)
    descriptor = os.open(args.output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, 'w') as output:
        output.write(serialized)
    print(json.dumps({'evidence': str(args.output), 'sandboxId': state['sandbox'], 'passed': result['passed'],
                      'scenarios': {name: result.get(name, {}).get('passed', 'skipped' if name == 'vm' and result.get('vmCoverage') else False) for name in scenarios}}))
if result.get('vmCoverage') == 'skipped':
    sys.exit('VM coverage was skipped: pass --vm-image VM_IMAGE_UUID for a complete V0 CLI run')
if not result['passed']:
    sys.exit(1)
