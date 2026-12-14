"""Stage-local artifact backup/restore worker. Only the backup Job has network credentials.

Restore requests are protected JSON files with exactly projectId, key, version
and sha256. A restore writes a new isolated file, never a live object or DB row.
"""
import hashlib
import hmac
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import ssl
import subprocess
import sys
import time
import urllib.parse
import uuid
from datetime import datetime, timezone

CLIENT = 'labweaver-artifact-backup'
INDEX = '/internal/v1/artifact-backup/artifacts'
RESTIC = '/tools/restic'
REPO = Path('/repo')
SOURCE = Path('/run/source')
CLIENT_FILES = Path('/run/client')
PENDING = Path('/tmp/pending.json')
KEY_FIELDS = ('projectId', 'key', 'version', 'sha256')
GIB = 1 << 30


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def canonical_id(value):
    require(isinstance(value, str) and str(uuid.UUID(value)) == value, 'noncanonical UUID')
    return value


def validate_request(request, prefix):
    require(set(request) == set(KEY_FIELDS), 'expected projectId, key, version and sha256')
    canonical_id(request['projectId'])
    canonical_id(request['version'])  # MinIO version IDs; never "null" or latest.
    require(re.fullmatch('[0-9a-f]{64}', request['sha256']), 'invalid SHA-256')
    key = request['key']
    require(prefix == 'resources/' and key.startswith(prefix), 'wrong artifact prefix')
    suffix = key[len(prefix):]
    if not re.fullmatch(r'tasks/[0-9a-f]{32}/(?:[0-9]|1[0-5])', suffix):
        canonical_id(suffix)
    return request


def identity(row):
    return {key: row[key] for key in KEY_FIELDS}


def validate_item(row, settings, *, live):
    require(set(row) == {*KEY_FIELDS, 'artifactId', 'size', 'expiresAt'}, 'unexpected artifact metadata fields')
    request = validate_request(identity(row), settings['prefix'])
    artifact = canonical_id(row['artifactId'])
    if not request['key'].startswith(settings['prefix'] + 'tasks/'):
        require(request['key'] == settings['prefix'] + artifact, 'artifact identity mismatch')
    require(type(row['size']) is int and 0 <= row['size'] <= settings['maxBytes'], 'invalid artifact size')
    expires = datetime.fromisoformat(row['expiresAt'].replace('Z', '+00:00'))
    require(expires.tzinfo and (not live or expires > datetime.now(timezone.utc)), 'expired artifact')
    return {**request, 'artifactId': artifact, 'size': row['size'], 'expiresAt': row['expiresAt']}


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':'), allow_nan=False).encode()


def tag(stage, row):
    # The key alone is *not* a tenant boundary. Both the encrypted manifest
    # and the lookup key bind the exact stage, project, key, version and hash.
    return 'artifact-' + hashlib.sha256(encode([stage, identity(row)])).hexdigest()


def internal_host(stage, service):
    require(stage in ('dev', 'test', 'prod') and service in ('resource-service', 'minio'), 'invalid stage service')
    return f'{service}.lw-{stage}.svc'


def stage_tls():
    return ssl.create_default_context(cafile=str(SOURCE / 'ca.crt'))


def json_request(host, port, path, *, context, bearer=None, data=None):
    # HTTPSConnection does not honor ambient proxies or forward auth on redirect.
    headers = {'Authorization': 'Bearer ' + bearer} if bearer else {'Content-Type': 'application/x-www-form-urlencoded'}
    conn = http.client.HTTPSConnection(host, port, context=context, timeout=45)
    try:
        conn.request('GET' if data is None else 'POST', path, data, headers)
        response = conn.getresponse()
        require(response.status == 200, 'unexpected service status')
        body = response.read(1 + 2**20)
        require(len(body) <= 2**20, 'oversized service response')
        return json.loads(body)
    finally:
        conn.close()


def oidc_host(host):
    # The only external host comes from the protected deployment site. Neither
    # metadata nor a caller-supplied discovery document can choose an endpoint.
    require(re.fullmatch(r'(?=.{1,253}$)(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z][a-z0-9-]*', host),
            'invalid site identity hostname')
    return host


def inventory(settings):
    host = internal_host(settings['stage'], 'resource-service')
    auth_host = oidc_host((CLIENT_FILES / 'host').read_text())
    realm = '/realms/lw-' + settings['stage'] + '/protocol/openid-connect/token'
    context = stage_tls()
    cursor = None
    refresh = 0
    seen = set()
    while True:
        if time.monotonic() >= refresh:
            data = urllib.parse.urlencode({'grant_type': 'client_credentials', 'client_id': CLIENT,
                                           'client_secret': (CLIENT_FILES / 'secret').read_text()})
            token = json_request(auth_host, 443, realm, context=ssl.create_default_context(), data=data)
            require(token['token_type'].lower() == 'bearer' and token['access_token'] and token['expires_in'] > 15,
                    'invalid service token')
            refresh = time.monotonic() + token['expires_in'] - 15
        query = {'limit': 200}
        if cursor:
            query['cursor'] = cursor
        page = json_request(host, 8443, INDEX + '?' + urllib.parse.urlencode(query), context=context,
                            bearer=token['access_token'])
        rows = page['items']
        require(isinstance(rows, list) and len(rows) <= 200, 'invalid artifact page')
        for row in rows:
            yield validate_item(row, settings, live=True)
        cursor = page['nextCursor']
        if cursor is None:
            return
        require(rows and isinstance(cursor, str) and 0 < len(cursor) <= 4096 and cursor not in seen,
                'invalid artifact cursor')
        seen.add(cursor)


def signed_get(host, path, query, access, secret, now):
    date = now.strftime('%Y%m%d')
    stamp = now.strftime('%Y%m%dT%H%M%SZ')
    scope = date + '/us-east-1/s3/aws4_request'
    empty = hashlib.sha256(b'').hexdigest()
    signed = 'host;x-amz-content-sha256;x-amz-date'
    headers = f'host:{host}:9000\nx-amz-content-sha256:{empty}\nx-amz-date:{stamp}\n'
    canonical = '\n'.join(('GET', path, query, headers, signed, empty))
    text = '\n'.join(('AWS4-HMAC-SHA256', stamp, scope, hashlib.sha256(canonical.encode()).hexdigest()))
    key = ('AWS4' + secret).encode()
    for component in scope.split('/'):
        key = hmac.digest(key, component.encode(), 'sha256')
    signature = hmac.digest(key, text.encode(), 'sha256').hex()
    return {'x-amz-date': stamp, 'x-amz-content-sha256': empty,
            'Authorization': f'AWS4-HMAC-SHA256 Credential={access}/{scope}, SignedHeaders={signed}, Signature={signature}'}


def verified_copy(source, target, item):
    digest = hashlib.sha256()
    remaining = item['size']
    buffer = memoryview(bytearray(256 * 1024))
    while remaining:
        size = source.readinto(buffer[:remaining])
        require(size, 'truncated artifact')
        chunk = buffer[:size]
        digest.update(chunk)
        target.write(chunk)
        remaining -= size
    require(not source.read(1) and hmac.compare_digest(digest.hexdigest(), item['sha256']), 'artifact integrity failure')


def stream(settings):
    item = validate_item(json.loads(PENDING.read_bytes()), settings, live=True)
    host = internal_host(settings['stage'], 'minio')
    require(settings['bucket'] == 'artifacts', 'unexpected artifact bucket')
    path = '/' + settings['bucket'] + '/' + item['key']
    query = urllib.parse.urlencode({'versionId': item['version']})
    headers = signed_get(host, path, query, (SOURCE / 'access-key').read_text(),
                         (SOURCE / 'secret-key').read_text(), datetime.now(timezone.utc))
    conn = http.client.HTTPSConnection(host, 9000, context=stage_tls(), timeout=90)
    try:
        conn.request('GET', path + '?' + query, headers=headers)
        response = conn.getresponse()
        require(response.status == 200 and response.getheader('x-amz-version-id') == item['version']
                and response.getheader('Content-Length') == str(item['size']), 'object version or size mismatch')
        output = sys.stdout.buffer
        output.write(encode({'stage': settings['stage'], 'item': item}) + b'\n')
        verified_copy(response, output, item)
        output.flush()
    finally:
        conn.close()


def restic(*args, data=None, capture=False):
    return subprocess.run([RESTIC, *args], input=data, check=True, stderr=subprocess.DEVNULL,
                          stdout=subprocess.PIPE if capture else subprocess.DEVNULL).stdout


def space(directory, needed):
    usage = shutil.disk_usage(directory)
    require(usage.free - needed >= max(20 * GIB, usage.total * .15), 'insufficient backup node headroom')


def backup(settings):
    host = 'lw-' + settings['stage'] + '-artifacts'
    if not (REPO / 'config').exists():
        require(not any(REPO.iterdir()), 'refusing to initialize a nonempty repository')
        restic('init')
    else:
        restic('cat', 'config')
    count = total = 0
    digest = hashlib.sha256()
    objects = set()
    for item in inventory(settings):
        require(item['key'] not in objects, 'duplicate artifact identity across pages')
        objects.add(item['key'])
        space(REPO, item['size'])
        encoded = encode(item)
        PENDING.write_bytes(encoded)
        # Restic discards the snapshot if the child rejects the bytes, version,
        # hash or TLS identity. No plaintext object is buffered on node disk.
        restic('backup', '--host', host, '--force', '--tag', tag(settings['stage'], item),
               '--stdin-filename', 'payload', '--stdin-from-command', '--',
               sys.executable, '-I', '-B', __file__, 'stream')
        digest.update(encoded + b'\n')
        total += item['size']
        count += 1
    result = {'objects': count, 'bytes': total, 'manifestSha256': digest.hexdigest()}
    # The completion snapshot advances the seven-day horizon even when the
    # source has expired every artifact. Never prune on an incomplete scan.
    restic('backup', '--host', host, '--tag', 'inventory', '--stdin-filename', 'inventory', '--stdin', data=encode(result))
    restic('forget', '--host', host, '--group-by', 'host', '--keep-within', '7d', '--prune')
    print(json.dumps(result))


def extract(source, output, request, settings, directory=None):
    header = source.readline(4096)
    require(header.endswith(b'\n'), 'missing encrypted artifact manifest')
    manifest = json.loads(header)
    item = validate_item(manifest['item'], settings, live=False)
    require(manifest['stage'] == settings['stage'] and identity(item) == request, 'cross-project or version mismatch')
    if directory:
        space(directory, item['size'])
    verified_copy(source, output, item)
    return item


def restore(settings):
    request = validate_request(json.loads(Path('/run/request/request.json').read_bytes()), settings['prefix'])
    selector = tag(settings['stage'], request)
    snapshots = json.loads(restic('snapshots', '--no-lock', '--json', '--tag', selector,
                                  '--host', 'lw-' + settings['stage'] + '-artifacts', capture=True))
    require(snapshots and all(selector in s['tags'] for s in snapshots), 'no matching backup version')
    snapshot = max(snapshots, key=lambda s: s['time'])['id']
    require(re.fullmatch('[a-f0-9]{64}', snapshot), 'invalid snapshot id')
    directory = Path('/restore')
    partial = directory / '.partial'
    with partial.open('xb') as output:
        try:
            with subprocess.Popen([RESTIC, 'dump', '--no-lock', snapshot, '/payload'], stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL) as process:
                with process.stdout as source:
                    item = extract(source, output, request, settings, directory)
                require(process.wait() == 0, 'repository verification failed')
            output.flush()
            os.fsync(output.fileno())
            os.link(partial, directory / 'artifact')  # atomic create, never replace
        finally:
            partial.unlink()
    print(json.dumps({'snapshot': snapshot, 'sha256': item['sha256'], 'bytes': item['size']}))


if __name__ == '__main__':
    os.umask(0o077)
    try:
        settings = json.loads(Path('/worker/settings.json').read_bytes())
        {'backup': backup, 'stream': stream, 'restore': restore}[sys.argv[1]](settings)
    except (OSError, ValueError, TypeError, KeyError, subprocess.CalledProcessError, http.client.HTTPException) as error:
        print('artifact backup operation failed: ' + type(error).__name__, file=sys.stderr)
        sys.exit(1)
