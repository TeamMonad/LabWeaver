"""Two-generation, test-only Headscale restore using native clients and no public routes.

A restricted fetcher selects the snapshot of the last successful test CronJob.
Only its restic-encrypted transfer repository crosses the namespace boundary via
Kubernetes exec. The lab has no service accounts mounted, no live client state,
no persistent disks, no external DNS/DERP, and no ingress from other namespaces.
"""
import datetime as dt
import io
import ipaddress
import json
import re
import secrets
import subprocess
import tarfile
import time

from cluster_backup import HASH_FILE, HEADSCALE_SQLITE_SCRIPT
from cluster_site import BACKUP_STORE

VPN = 'lw-test-vpn'
SOURCE = 'lw-test'
LABEL = 'labweaver.io/restore-drill'
STATE_FILES = ('db.sqlite', 'noise_private.key', 'derp_server_private.key')


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def diagnostic(data):
    # Never emit unfiltered stderr from a client, server, or backup tool.
    text = data.lower()
    return ', '.join(s for s in (
        'access denied', 'accessdenied', 'forbidden', 'certificate', 'deadline exceeded', 'timed out',
        'no such file', 'no matching', 'not found', 'read-only file system', 'permission denied',
        'connection refused', 'connection reset', 'unknown flag', 'unknown command', 'invalid argument',
        'no space left', 'unsupported', 'not allowed', 'failed to connect', 'failed to parse',
        'invalid policy', 'migration failed', 'unauthorized', 'not logged in', 'invalid configuration',
        'sts http 400', 'sts http 403', 'sts http 500', 'missing required recovery state',
        'recovery manifest mismatch', 'invalid headscale database', 'invalid auth key', 'no route to host',
        'configuration error', 'error loading', 'error starting', 'unable to', 'socket', 'grpc', 'failed to load',
        'derp map', 'invalid acl', 'no such host', 'cannot use', 'invalid dns', 'registered', 'no valid',
        'address already', 'invalid user', 'out of range', 'http error', 'unknown shorthand', 'panic:',
        'timed out waiting', 'connection closed', 'lookup', 'sqlite', 'tls', 'config file', 'database',
        'validation failed', 'unauthenticated', 'authkey', 'auth key', 'has expired', 'access to',
        'x509', 'unknown authority', 'invalid signature', 'handshake', 'control key', 'noise', 'resolve',
        'context canceled', 'i/o timeout', 'netmap', 'login-interactive', 'registerreq', 'registerres',
        'machineauthorized', 'no state', 'needslogin', 'error 400', 'status 400', 'timeout awaiting',
        'no response', 'no backend', 'permission', 'no matching peer', 'expired', 'bind:', 'no udp',
        'invalid identity', 'authentication failed', 'not authorized', 'no derp', 'no route', 'disconnected',
        'direct.trylogin', 'starting auth', 'control:', 'register', 'dial tcp', 'dial udp', 'netcheck',
        'getmachinekey', 'logtail', 'check failed', 'cannot', 'proxy', 'rejected', 'failed to get',
        'login', 'health', 'dialing', 'wgengine', 'panic', 'unhealthy', 'retry', 'portmap', 'netstack',
        'unsupported protocol', 'startlogininteractive', 'trying', 'bad gateway', 'dns:', 'dnsfallback',
        'netmon', 'derphttp', 'localhost', 'logged in', 'request failed', 'stopped', 'running',
    ) if s.encode() in text) or 'inspect protected diagnostics'


def private_tls(host):
    # A fresh per-run trust anchor. The private key travels solely over
    # Kubernetes exec stdin to the two consecutive, isolated server Pods.
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import rsa
    from cryptography.x509.oid import NameOID
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, host)])
    now = dt.datetime.now(dt.timezone.utc)
    cert = (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
            .serial_number(x509.random_serial_number()).not_valid_before(now - dt.timedelta(minutes=2))
            .not_valid_after(now + dt.timedelta(hours=1))
            .add_extension(x509.SubjectAlternativeName([x509.DNSName(host)]), critical=False)
            .add_extension(x509.BasicConstraints(ca=True, path_length=0), critical=True)
            .sign(key, hashes.SHA256()))
    return cert.public_bytes(serialization.Encoding.PEM), key.private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption())


# Only this short-lived init container can access the existing stage backup
# credentials. Exchange them for a 15-minute, prefix-scoped read-only session.
# No client credentials are written to an API object, argument or log.
READ_SESSION = r'''
import datetime, hashlib, hmac, http.client, json, os, pathlib, shlex, ssl, sys, urllib.parse, xml.etree.ElementTree as ET
sys.excepthook = lambda *args: print('read-only STS exchange failed', file=sys.stderr)
os.umask(0o077)
host = 'minio.lw-test.svc'
bucket = 'arn:aws:s3:::' + os.environ['BUCKET']
policy = {'Version':'2012-10-17','Statement':[
 {'Effect':'Allow','Action':['s3:GetBucketLocation'],'Resource':[bucket]},
 {'Effect':'Allow','Action':['s3:ListBucket'],'Resource':[bucket], 'Condition':{'StringLike':{'s3:prefix':['headscale/test/*']}}},
 {'Effect':'Allow','Action':['s3:GetObject'],'Resource':[bucket + '/headscale/test/*']}]}
body = urllib.parse.urlencode({'Action':'AssumeRole','Version':'2011-06-15','DurationSeconds':'900','Policy':json.dumps(policy)}).encode()
now = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%SZ')
scope = now[:8] + '/us-east-1/sts/aws4_request'
digest = hashlib.sha256(body).hexdigest()
headers = {'content-type':'application/x-www-form-urlencoded','host':host+':9000','x-amz-content-sha256':digest,'x-amz-date':now}
signed = ';'.join(headers)
canonical = 'POST\n/\n\n' + ''.join(k+':'+v+'\n' for k,v in headers.items()) + '\n' + signed + '\n' + digest
key = ('AWS4'+os.environ['SECRET']).encode()
for part in scope.split('/'):
    key = hmac.digest(key, part.encode(), 'sha256')
signature = hmac.digest(key, ('AWS4-HMAC-SHA256\n' + now+'\n'+scope+'\n'+hashlib.sha256(canonical.encode()).hexdigest()).encode(), 'sha256').hex()
headers['authorization'] = 'AWS4-HMAC-SHA256 Credential='+os.environ['ACCESS']+'/'+scope+', SignedHeaders='+signed+', Signature='+signature
conn = http.client.HTTPSConnection(host,9000,timeout=15,context=ssl.create_default_context(cafile='/ca/ca.crt'))
conn.request('POST','/',body,headers)
response = conn.getresponse()
if response.status!=200:
    raise SystemExit('STS HTTP '+str(response.status))
result = ET.fromstring(response.read(65536))
with open('/session/env','x') as stream:
    for var,field in [('AWS_ACCESS_KEY_ID','AccessKeyId'),('AWS_SECRET_ACCESS_KEY','SecretAccessKey'),('AWS_SESSION_TOKEN','SessionToken')]:
        value = result.findtext('.//{*}'+field)
        if not value: raise SystemExit('missing read session attribute')
        stream.write('export '+var+'='+shlex.quote(value)+'\n')
'''

# Pack the selected state into a separate password-protected repository in
# memory. Never run forget, prune, backup or init against the live repository.
PACK = '''set -eu
umask 077
cat > /tmp/pass
unset AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY AWS_SESSION_TOKEN RESTIC_REPOSITORY RESTIC_PASSWORD
export RESTIC_REPOSITORY=local:/tmp/transfer RESTIC_PASSWORD_FILE=/tmp/pass RESTIC_CACHE_DIR=/tmp/cache
restic init --quiet >/dev/null
restic backup --quiet /backup --tag isolated-handoff --host lw-isolated >/dev/null
restic check --read-data --quiet >/dev/null
tar cf - -C /tmp/transfer .
'''

HYDRATE = '''set -eu
umask 077
mkfifo /tmp/ready
read -r approval < /tmp/ready
test "$approval" = restore
mkdir /tmp/repo
tar xf /tmp/incoming -C /tmp/repo
export RESTIC_REPOSITORY=local:/tmp/repo RESTIC_PASSWORD_FILE=/tmp/pass RESTIC_CACHE_DIR=/tmp/cache
restic restore latest --tag isolated-handoff --path /backup --target /state --verify --quiet >/dev/null
'''

# Legacy real snapshots predate the manifest. They are verified by restic
# against the authenticated file tree; a manifest is mandatory in generation B.
VERIFY = HASH_FILE + '''
import json, pathlib, sqlite3, sys
root = pathlib.Path('/state/backup')
for name in ('db.sqlite', 'noise_private.key', 'derp_server_private.key'):
    path = root / name
    if path.is_symlink() or not path.is_file() or not path.stat().st_size:
        raise SystemExit('missing required recovery state')
manifest = root/'manifest.json'
if manifest.is_file():
    expected = json.loads(manifest.read_text())
    for name in ('db.sqlite', 'noise_private.key', 'derp_server_private.key'):
        if file_digest(root/name).hexdigest() != expected[name]:
            raise SystemExit('recovery manifest mismatch')
elif sys.argv[1] == 'required':
    raise SystemExit('missing recovery manifest')
db = sqlite3.connect('file:/state/backup/db.sqlite?mode=ro&immutable=1',uri=True)
tables = {r[0] for r in db.execute("select name from sqlite_master where type='table'")}
if not {'nodes','users'}.issubset(tables) or db.execute('pragma integrity_check').fetchall()!=[('ok',)]:
    raise SystemExit('invalid Headscale database')
print(json.dumps({'manifest':manifest.is_file(),'sha256':file_digest(root/'db.sqlite').hexdigest(), 'integrity':'ok'}))
'''

CLIENT = '''set -eu
umask 077
export SSL_CERT_FILE=/tmp/ca.crt
mkfifo /tmp/command
exec 3<>/tmp/command
while read -r cmd <&3; do
  test "$cmd" = start
  tailscaled --no-logs-no-support --tun=userspace-networking --state=/tmp/tailscaled.state --port=41641 --socket=/tmp/ts.sock --socks5-server=127.0.0.1:1055 >/tmp/daemon.log 2>&1 &
  pid=$!
  read -r cmd <&3
  test "$cmd" = stop
  kill -TERM "$pid"
  wait "$pid" || test "$?" = 143
  touch /tmp/stopped
done
'''

CHALLENGE = '''
import http.server, re
class Probe(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if not re.fullmatch('/[0-9a-f]{32}', self.path):
            self.send_error(400)
            return
        self.send_response(200)
        self.end_headers()
        self.wfile.write(('lw-response:' + self.path[1:]).encode())
    def log_message(self, *args):
        pass
http.server.HTTPServer(('127.0.0.1', 9090), Probe).serve_forever()
'''


# Use a complete request/response on tailscaled's local SOCKS transport.
# `tailscale nc` can close the remote socket immediately on stdin EOF.
PROBE = r'''
import http.client, socket, struct, sys
with socket.create_connection(('127.0.0.1',1055), timeout=12) as stream:
    def receive(size):
        data = stream.recv(size, socket.MSG_WAITALL)
        if len(data) != size:
            raise SystemExit('short SOCKS reply')
        return data
    stream.sendall(b'\x05\x01\x00')
    if receive(2) != b'\x05\x00':
        raise SystemExit('SOCKS negotiation failed')
    stream.sendall(b'\x05\x01\x00\x01' + socket.inet_aton(sys.argv[1]) + struct.pack('!H',9090))
    reply = receive(4)
    if reply[:3] != b'\x05\x00\x00':
        raise SystemExit('SOCKS connection refused')
    receive({1:4,4:16}[reply[3]] + 2)
    stream.sendall(sys.stdin.buffer.read())
    response = http.client.HTTPResponse(stream)
    response.begin()
    if response.status == 200:
        sys.stdout.buffer.write(response.read(128))
'''


def transfer(files):
    output = io.BytesIO()
    with tarfile.open(fileobj=output, mode='w') as archive:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            info.mode = 0o600
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
    return output.getvalue()


def container(name, image, mounts, command=None):
    result = {'name': name, 'image': image,
              'securityContext': {'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True,
                                  'capabilities': {'drop': ['ALL']}},
              'resources': {'requests': {'cpu': '50m', 'memory': '96Mi'}, 'limits': {'cpu': '1', 'memory': '768Mi'}},
              'volumeMounts': [{'name': key, 'mountPath': path, 'readOnly': ro} for key, path, ro in mounts]}
    if command:
        result['command'] = command
    return result


class HeadscaleDrill:
    def __init__(self, drill, cron):
        self.d = drill
        self.cron = cron
        self.ns = 'lw-test-hs-' + drill.id
        self.host = 'hs-' + drill.id + '.invalid'
        self.reader = 'lw-hs-fetch-' + drill.id
        self.images = drill.lock['platform_container_images']
        self.resources = {}
        self.labels = {LABEL: drill.id, 'labweaver.io/stage': 'test'}
        self.timeout = min(drill.args.timeout, 900)

    def create(self, kind, name, spec, ns=None, labels=None):
        ns = ns or self.ns
        require(ns == self.ns or (ns == VPN and name == self.reader and kind in ('Pod', 'NetworkPolicy')),
                'refusing to create an object outside test drill scope')
        obj = {'apiVersion': 'networking.k8s.io/v1' if kind == 'NetworkPolicy' else 'v1', 'kind': kind,
               'metadata': {'name': name, 'labels': {**self.labels, **(labels or {})}}}
        if kind != 'Namespace':
            obj['metadata']['namespace'] = ns
            obj['spec'] = spec
        result = json.loads(self.d.kubectl('create', '-f', '-', '-o', 'json', data=json.dumps(obj).encode()))
        uid = result['metadata']['uid']
        self.resources[(ns, kind, name)] = uid
        print(f'created {kind} {ns}/{name} uid={uid}', flush=True)
        return result

    def observed(self, ns, kind, name):
        obj = self.d.get(kind, name, None if kind == 'Namespace' else ns)
        if obj:
            meta = obj['metadata']
            require(meta['uid'] == self.resources[(ns, kind, name)] and meta['labels'].get(LABEL) == self.d.id,
                    'drill identity changed; refusing access: ' + name)
        return obj

    def remove(self, ns, kind, name):
        key = (ns, kind, name)
        if key not in self.resources:
            return
        if self.observed(*key):
            base = '/api/v1/namespaces/' + ns
            if kind == 'NetworkPolicy':
                base = '/apis/networking.k8s.io/v1/namespaces/' + ns + '/networkpolicies/' + name
            elif kind != 'Namespace':
                base += '/' + kind.lower() + 's/' + name
            body = {'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': self.resources[key]},
                    'propagationPolicy': 'Foreground'}
            self.d.kubectl('delete', '--raw=' + base, '-f', '-', data=json.dumps(body).encode())
            deadline = time.monotonic() + 90
            while self.observed(*key):
                require(time.monotonic() < deadline, 'timeout removing ' + name)
                time.sleep(1)
        del self.resources[key]

    def run(self):
        try:
            self.preflight()
            self.create('Namespace', self.ns, None, labels={'pod-security.kubernetes.io/enforce': 'baseline'})
            self.network()
            certificate, key = private_tls(self.host)
            snapshot = self.fetch()
            self.server('first', snapshot, certificate, key)
            del snapshot
            user = self.register()
            baseline = self.connect(user, certificate)
            identities = self.prove('first', baseline)
            self.disconnect()
            self.execute('first', 'sqlite', 'sh', '-ec', HEADSCALE_SQLITE_SCRIPT)
            protected = self.pack('first', 'pack')
            self.remove(self.ns, 'Pod', 'first')
            self.server('second', protected, certificate, key)
            del protected, key
            recovered = self.connect(None, certificate)
            require(recovered == baseline, 'restored client identity or address changed')
            require(self.prove('second', recovered) == identities, 'server-side machine identity changed after restore')
            print('Headscale verified: two native clients reconnected without auth keys; identities unchanged; '
                  'bidirectional encrypted HTTP challenges passed before and after isolated restore.')
        finally:
            # All temporary workloads must be gone before removing either fence.
            for resource in reversed(list(self.resources)):
                self.remove(*resource)

    def preflight(self):
        for ns in (SOURCE, VPN):
            meta = self.d.required('namespace', ns, None)['metadata']
            require(meta['labels'].get('labweaver.io/stage') == 'test' and
                    meta['annotations'].get('labweaver.io/managed-by') == 'v3-bootstrap', 'unexpected test namespace owner')
        job = self.cron['spec']['jobTemplate']['spec']['template']['spec']
        require(self.cron['metadata']['annotations'].get('labweaver.io/managed-by') == 'v3-bootstrap'
                and self.cron.get('status', {}).get('lastSuccessfulTime') and not self.cron['status'].get('active')
                and job['containers'][0]['image'] == self.images['restic'], 'no idle, successful managed Headscale backup')
        self.repository = 's3:https://minio.lw-test.svc:9000/' + BACKUP_STORE['bucket'] + '/headscale/test'
        require(any(item.get('name') == 'RESTIC_REPOSITORY' and item.get('value') == self.repository
                    for item in job['containers'][0]['env']), 'test backup repository mismatch')
        get_items = lambda kind: json.loads(self.d.kubectl('get', kind, '-n', VPN, '-o', 'json'))['items']
        matches = [item for item in get_items('jobs') if item.get('status', {}).get('completionTime') == self.cron['status']['lastSuccessfulTime']
                   and any(ref['uid'] == self.cron['metadata']['uid'] for ref in item['metadata'].get('ownerReferences', []))]
        require(len(matches) == 1, 'successful Headscale Job ownership cannot be established')
        self.job = matches[0]
        pods = [item for item in get_items('pods') if item['status']['phase'] == 'Succeeded'
                and any(ref['uid'] == self.job['metadata']['uid'] for ref in item['metadata'].get('ownerReferences', []))]
        require(len(pods) == 1, 'successful Headscale backup Pod identity cannot be established')
        self.backup_host = pods[0]['metadata']['name']
        self.manifest = 'manifest.json' in self.job['spec']['template']['spec']['initContainers'][0]['command'][-1]
        self.minio = self.d.required('service', 'minio')['spec']['clusterIP']
        require(self.d.required('deployment', 'headscale', VPN)['spec']['template']['spec']['containers'][0]['image']
                == self.images['headscale'], 'Headscale release does not match the lock')

    def network(self):
        port = lambda number, protocol='TCP': {'port': number, 'protocol': protocol}
        peer = lambda role: {'podSelector': {'matchLabels': {LABEL: self.d.id, 'role': role}}}
        control = [port(8443), port(3478, 'UDP')]
        wire = [port(41641, 'UDP')]
        for name, selector, ingress, egress in [
            ('deny', {}, [], []),
            ('server', peer('server')['podSelector'], [{'from': [peer('client')], 'ports': control}], []),
            ('client', peer('client')['podSelector'], [{'from': [peer('client')], 'ports': wire}],
             [{'to': [peer('server')], 'ports': control}, {'to': [peer('client')], 'ports': wire}]),
        ]:
            self.create('NetworkPolicy', name, {'podSelector': selector, 'policyTypes': ['Ingress', 'Egress'],
                                                'ingress': ingress, 'egress': egress})
        service = self.create('Service', 'control', {'selector': {LABEL: self.d.id, 'role': 'server'},
                              'ports': [{'name': 'https', 'port': 443, 'targetPort': 8443},
                                        {'name': 'stun', 'port': 3478, 'protocol': 'UDP', 'targetPort': 3478}]})
        self.address = service['spec']['clusterIP']

    def pod(self, name, role, containers, volumes, init=None, reader=False):
        host, address = ('minio.lw-test.svc', self.minio) if reader else (self.host, self.address)
        spec = {'automountServiceAccountToken': False, 'enableServiceLinks': False, 'restartPolicy': 'Never',
                'activeDeadlineSeconds': self.timeout, 'terminationGracePeriodSeconds': 5,
                'securityContext': {'runAsUser': 0, 'runAsGroup': 0, 'seccompProfile': {'type': 'RuntimeDefault'}},
                'nodeSelector': {'labweaver.io/worker': 'true'}, 'hostAliases': [{'ip': address, 'hostnames': [host]}],
                'containers': containers, 'initContainers': init or [],
                'volumes': [{'name': v, 'emptyDir': {'medium': 'Memory', 'sizeLimit': '128Mi'}} for v in volumes]}
        labels = {'role': role}
        if reader:
            spec['volumes'].append({'name': 'ca', 'secret': {'secretName': 'lw-headscale-backup',
                                    'items': [{'key': 'ca.crt', 'path': 'ca.crt'}]}})
            labels['labweaver.io/backup'] = 'true'
        self.create('Pod', name, spec, ns=VPN if reader else self.ns, labels=labels)

    def wait_container(self, name, container_name):
        deadline = time.monotonic() + min(180, self.timeout)
        ns = VPN if name == self.reader else self.ns
        while True:
            obj = self.observed(ns, 'Pod', name)
            require(obj, 'drill Pod disappeared: ' + name)
            status = obj.get('status', {})
            for item in status.get('initContainerStatuses', []) + status.get('containerStatuses', []):
                state = item['state']
                if item['name'] == container_name and 'running' in state:
                    return
                if state.get('terminated', {}).get('exitCode', 0) or 'BackOff' in state.get('waiting', {}).get('reason', ''):
                    detail = state.get('waiting', {}).get('reason')
                    if not detail:
                        detail = diagnostic(self.d.kubectl('logs', name, '-c', item['name'], '-n', ns, '--tail=10'))
                    raise RuntimeError('failed drill container: ' + name + '/' + item['name'] + ': ' + detail)
            require(time.monotonic() < deadline, 'timed out starting ' + name + '/' + container_name)
            time.sleep(1)

    def execute(self, name, container_name, *argv, data=None):
        ns = VPN if name == self.reader else self.ns
        require(self.observed(ns, 'Pod', name), 'missing drill Pod ' + name)
        cmd = [*self.d.kube, 'exec', '-n', ns, name, '-c', container_name, *(['-i'] if data else []), '--', *argv]
        result = subprocess.run(cmd, input=data, capture_output=True)
        if result.returncode:
            detail = diagnostic(result.stderr)
            if container_name == 'vpn':
                logs = subprocess.run([*self.d.kube, 'exec', '-n', ns, name, '-c', 'vpn', '--',
                                       'tail', '-n', '60', '/tmp/daemon.log'], capture_output=True)
                detail += '; daemon (' + str(logs.returncode) + ', ' + str(len(logs.stdout)) + ' bytes): ' + diagnostic(logs.stdout)
                observed = self.observed(ns, 'Pod', name)
                if observed:
                    status = observed['status']
                    detail += '; phase=' + status['phase']
                    for item in status.get('containerStatuses', []):
                        terminated = item['state'].get('terminated', {})
                        detail += '; ' + item['name'] + '=' + terminated.get('reason', 'running')
                if logs.returncode:
                    detail += '; ' + diagnostic(logs.stderr)
            elif container_name == 'headscale':
                detail += '; ' + diagnostic(self.d.kubectl('logs', name, '-c', container_name, '-n', ns, '--tail=20'))
            operation = argv[1:3] if container_name == 'headscale' else argv[4:5] if argv[0] == 'timeout' else argv[:1]
            raise RuntimeError('drill operation failed: ' + name + '/' + container_name + ' ' + ' '.join(operation)
                               + ' exit ' + str(result.returncode) + ': ' + detail)
        return result.stdout

    def pack(self, pod, sidecar):
        password = secrets.token_urlsafe(48).encode()
        data = self.execute(pod, sidecar, 'sh', '-ec', PACK, data=password)
        require(0 < len(data) < 64 * 1024**2, 'unexpected encrypted transfer size')
        return data, password

    def fetch(self):
        self.create('NetworkPolicy', self.reader, {
            'podSelector': {'matchLabels': {LABEL: self.d.id}}, 'policyTypes': ['Ingress', 'Egress'], 'ingress': [],
            'egress': [{'to': [{'namespaceSelector': {'matchLabels': {'kubernetes.io/metadata.name': SOURCE}},
                                'podSelector': {'matchLabels': {'app': 'minio'}}}], 'ports': [{'port': 9000}]}],
        }, ns=VPN)
        ref = lambda key: {'secretKeyRef': {'name': 'lw-headscale-backup', 'key': key}}
        session = container('read-session', self.d.python_image, [('ca', '/ca', True), ('session', '/session', False)],
                            ['python3', '-I', '-c', READ_SESSION])
        session['env'] = [{'name': 'BUCKET', 'value': BACKUP_STORE['bucket']},
                          {'name': 'ACCESS', 'valueFrom': ref('access-key')}, {'name': 'SECRET', 'valueFrom': ref('secret-key')}]
        reader = container('fetch', self.images['restic'], [('ca', '/ca', True), ('session', '/session', True),
                           ('tmp', '/tmp', False), ('backup', '/backup', False)], ['sh', '-ec', 'sleep 900'])
        reader['env'] = [{'name': 'RESTIC_PASSWORD', 'valueFrom': ref('password')},
                         {'name': 'RESTIC_REPOSITORY', 'value': self.repository}, {'name': 'AWS_DEFAULT_REGION', 'value': 'us-east-1'},
                         {'name': 'SSL_CERT_FILE', 'value': '/ca/ca.crt'}, {'name': 'RESTIC_CACHE_DIR', 'value': '/tmp/cache'}]
        self.pod(self.reader, 'fetch', [reader], ['session', 'tmp', 'backup'], [session], reader=True)
        self.wait_container(self.reader, 'fetch')
        command = '. /session/env; exec restic --no-lock "$@"'
        def restic(*args):
            return self.execute(self.reader, 'fetch', 'sh', '-ec', command, 'restic', *args)
        snapshots = json.loads(restic('snapshots', '--path', '/backup', '--tag', 'scope=headscale', '--json'))
        instant = lambda s: dt.datetime.fromisoformat(re.sub(r'(\.\d{6})\d+', r'\1', s).replace('Z', '+00:00'))
        started = instant(self.job['status']['startTime'])
        finished = instant(self.job['status']['completionTime'])
        matches = [s for s in snapshots if s['hostname'] in (self.backup_host, 'headscale') and s['paths'] == ['/backup']
                   and started <= instant(s['time']) <= finished]
        require(len(matches) == 1 and re.fullmatch('[0-9a-f]{64}', matches[0]['id']), 'cannot pin a unique successful test snapshot')
        snapshot = matches[0]['id']
        print('Headscale source backup Job UID=' + self.job['metadata']['uid'] + ' snapshot=' + snapshot, flush=True)
        included = [arg for filename in (*STATE_FILES, 'manifest.json') for arg in ('--include', '/backup/' + filename)]
        restic('restore', snapshot, '--verify', '--quiet', '--target', '/', *included)
        result = self.pack(self.reader, 'fetch')
        self.remove(VPN, 'Pod', self.reader)
        self.remove(VPN, 'NetworkPolicy', self.reader)
        return result

    def server(self, name, repository, certificate, key):
        config = {'server_url': 'https://' + self.host, 'listen_addr': '0.0.0.0:8443',
                  'noise': {'private_key_path': '/state/backup/noise_private.key'}, 'prefixes': {'v4': '100.64.0.0/10'},
                  'derp': {'urls': [], 'paths': [], 'auto_update_enabled': False,
                           'server': {'enabled': True, 'region_id': 999, 'region_code': 'drill', 'region_name': 'Private',
                                      'stun_listen_addr': '0.0.0.0:3478', 'ipv4': self.address,
                                      'private_key_path': '/state/backup/derp_server_private.key'}},
                  'database': {'type': 'sqlite', 'sqlite': {'path': '/state/backup/db.sqlite', 'write_ahead_log': True}},
                  'policy': {'mode': 'file', 'path': '/etc/headscale/policy.json'},
                  'disable_check_updates': True, 'logtail': {'enabled': False},
                  'dns': {'magic_dns': False, 'override_local_dns': False}, 'log': {'level': 'error'},
                  'tls_cert_path': '/etc/headscale/tls.crt', 'tls_key_path': '/etc/headscale/tls.key',
                  'unix_socket': '/state/headscale.sock'}
        policy = {'acls': [{'action': 'accept', 'src': ['autogroup:member'], 'dst': ['autogroup:self:*']}]}
        hydrate = container('hydrate', self.images['restic'], [('state', '/state', False), ('config', '/config', False),
                            ('tmp', '/tmp', False)], ['sh', '-ec', HYDRATE])
        verify = container('verify', self.d.python_image, [('state', '/state', True)],
                           ['python3', '-I', '-c', VERIFY, 'required' if name == 'second' or self.manifest else 'legacy'])
        headscale = container('headscale', self.images['headscale'], [('state', '/state', False),
                              ('config', '/etc/headscale', True), ('scratch', '/tmp', False)])
        headscale['args'] = ['serve']
        headscale['readinessProbe'] = {'httpGet': {'path': '/health', 'port': 8443, 'scheme': 'HTTPS'},
                                       'periodSeconds': 2, 'timeoutSeconds': 2}
        volumes = ['config', 'state', 'tmp', 'scratch']
        containers = [headscale]
        if name == 'first':
            volumes.extend(['copy', 'out'])
            sqlite = container('sqlite', self.d.python_image, [('state', '/hs', True), ('copy', '/backup', False)], ['sleep', '900'])
            sqlite['volumeMounts'][0]['subPath'] = 'backup'
            containers += [sqlite, container('pack', self.images['restic'], [('copy', '/backup', True), ('out', '/tmp', False)], ['sleep', '900'])]
        self.pod(name, 'server', containers, volumes, [hydrate, verify])
        self.wait_container(name, 'hydrate')
        files = {'incoming': repository[0], 'pass': repository[1], 'tls.crt': certificate, 'tls.key': key,
                 'config.yaml': json.dumps(config).encode(), 'policy.json': json.dumps(policy).encode()}
        self.execute(name, 'hydrate', 'sh', '-ec', 'umask 077; tar xf - -C /tmp; mv /tmp/tls.* /tmp/config.yaml /tmp/policy.json /config/; echo restore > /tmp/ready', data=transfer(files))
        self.wait_container(name, 'headscale')
        deadline = time.monotonic() + 45
        while True:
            pod = self.observed(self.ns, 'Pod', name)
            state = next(c for c in pod['status']['containerStatuses'] if c['name'] == 'headscale')
            if state['ready']:
                break
            if time.monotonic() >= deadline or 'terminated' in state['state']:
                raise RuntimeError('isolated Headscale not ready: ' + diagnostic(
                    self.d.kubectl('logs', name, '-n', self.ns, '-c', 'headscale', '--tail=12')))
            time.sleep(2)
        verified = json.loads(self.d.kubectl('logs', name, '-n', self.ns, '-c', 'verify'))
        require(verified['integrity'] == 'ok' and re.fullmatch('[0-9a-f]{64}', verified['sha256']), 'invalid SQLite evidence')
        print(f"{name} SQLite: integrity=ok manifest={verified['manifest']} sha256={verified['sha256']}", flush=True)

    def register(self):
        name = 'probe-' + self.d.id
        result = json.loads(self.execute('first', 'headscale', 'headscale', 'users', 'create', name, '-o', 'json'))
        require(result['name'] == name, 'failed to create private drill identity')
        return str(int(result['id']))

    def client(self, name, *args):
        return self.execute(name, 'vpn', 'timeout', '65', 'tailscale', '--socket=/tmp/ts.sock', *args)

    def connect(self, user, certificate):
        clients = {}
        for name in ('probe-a', 'probe-b'):
            if user:
                vpn = container('vpn', self.images['tailscale'], [('state', '/tmp', False)], ['sh', '-ec', CLIENT])
                echo = container('http', self.d.python_image, [], ['python3', '-I', '-c', CHALLENGE])
                self.pod(name, 'client', [vpn, echo], ['state'])
                self.wait_container(name, 'vpn')
                self.execute(name, 'vpn', 'sh', '-ec', 'umask 077; cat >/tmp/ca.crt', data=certificate)
                self.execute(name, 'http', 'python3', '-I', '-c',
                             'import http.client,ssl,sys; c=http.client.HTTPSConnection(sys.argv[1],timeout=5,'
                             'context=ssl.create_default_context(cadata=sys.stdin.read())); '
                             'c.request("GET","/health"); assert c.getresponse().status == 200', self.host, data=certificate)
                issued = json.loads(self.execute('first', 'headscale', 'headscale', 'preauthkeys', 'create', '--user', user, '-o', 'json'))
                self.execute(name, 'vpn', 'sh', '-ec', 'umask 077; cat >/tmp/key', data=issued['key'].encode())
                del issued
            self.execute(name, 'vpn', 'sh', '-ec', 'echo start >/tmp/command; timeout 10 sh -c "until test -S /tmp/ts.sock; do sleep 1; done"')
            self.client(name, 'up', '--timeout=60s', '--login-server=https://' + self.host, '--accept-dns=false', '--accept-routes=false',
                        '--hostname=' + name, *(['--auth-key=file:/tmp/key'] if user else []))
            if user:
                self.execute(name, 'vpn', 'rm', '/tmp/key')
            result = json.loads(self.client(name, 'status', '--json'))
            device = result['Self']
            address = next(str(ipaddress.IPv4Address(ip)) for ip in device['TailscaleIPs'] if ':' not in ip)
            require(result['BackendState'] == 'Running' and device['ID'] and device['PublicKey'], 'client not connected')
            clients[name] = (device['ID'], device['PublicKey'], address)
        require(len(set(clients.values())) == 2, 'client identities are not distinct')
        return clients

    def prove(self, server, clients):
        # A cached network map alone cannot prove that the new controller
        # recognized both peers. Only inspect the freshly created lab user.
        deadline = time.monotonic() + 30
        while True:
            nodes = json.loads(self.execute(server, 'headscale', 'headscale', 'nodes', 'list',
                                           '--user', 'probe-' + self.d.id, '-o', 'json'))
            require(len(nodes) == 2 and {n['name'] for n in nodes} == clients.keys(),
                    'missing or duplicate private Headscale registrations')
            if all(n.get('online') for n in nodes):
                break
            require(time.monotonic() < deadline, 'controller did not observe both clients online')
            time.sleep(1)
        identities = {}
        for node in nodes:
            identity, public_key, address = clients[node['name']]
            require(str(node['id']) == identity and node['node_key'] == public_key and address in node['ip_addresses']
                    and node['machine_key'], 'Headscale and native client identity disagree')
            identities[node['name']] = node['machine_key']
        require(len(set(identities.values())) == 2, 'clients share a machine identity')
        for a, b in [('probe-a', 'probe-b'), ('probe-b', 'probe-a')]:
            deadline = time.monotonic() + 30
            while True:
                status = json.loads(self.client(a, 'status', '--json'))
                peers = status.get('Peer') or {}
                require(set(peers) <= {clients[b][1]}, 'unexpected peer in isolated network map')
                if peers.get(clients[b][1], {}).get('Online'):
                    break
                require(time.monotonic() < deadline, 'isolated peer not online')
                time.sleep(1)
            self.client(a, 'ping', '--tsmp', '--c=1', '--timeout=8s', clients[b][2])
            nonce = secrets.token_hex(16)
            request = f'GET /{nonce} HTTP/1.0\r\nHost: probe.invalid\r\n\r\n'.encode()
            response = self.execute(a, 'http', 'python3', '-I', '-c', PROBE, clients[b][2], data=request)
            require(response == ('lw-response:' + nonce).encode(), 'encrypted HTTP challenge mismatch')
        print(f'Headscale {server}: controller online=2; TSMP and HTTP challenges passed both directions', flush=True)
        return identities

    def disconnect(self):
        for name in ('probe-a', 'probe-b'):
            self.client(name, 'down')
            self.execute(name, 'vpn', 'sh', '-ec', 'echo stop >/tmp/command; timeout 10 sh -c "until test -f /tmp/stopped; do sleep 1; done"; test ! -e /tmp/key; test -s /tmp/tailscaled.state')
