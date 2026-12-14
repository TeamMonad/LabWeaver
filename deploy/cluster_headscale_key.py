"""One authoritative Headscale key per VPN namespace.

Only first installation mints a key. Existing installations migrate a verified
key before the service configuration is replaced. Once initialized, only the
Resource leader can rotate the key; bootstrap never applies the Secret.
"""
import base64
from contextlib import contextmanager
from datetime import datetime, timezone
import fcntl
import http.client
import json
import os
import re
import selectors
import socket
import ssl
import subprocess
import time

import yaml

from cluster_site import HOSTNAME, STAGES

NAME = 'lw-headscale-api-key'
KEY = 'headscale-api-key'
PREVIOUS = 'previous-api-key'
STAGE = 'labweaver.io/stage'
MANAGED = 'labweaver.io/managed-by'
RESOURCES = ('resource-service', 'resource-worker')


def require(condition, reason):
    if not condition:
        raise ValueError('Headscale: ' + reason)


def namespace(stage):
    require(stage in STAGES, 'invalid stage')
    return 'lw-' + stage + '-vpn'


def access(site, stage):
    ns = namespace(stage)
    return {
        'network': site.access_network(stage), 'headscaleApi': 'https://' + site.vpn(stage) + '/api/v1/',
        'apiKeySecretNamespace': ns, 'apiKeySecretName': NAME, 'apiKeySecretKey': KEY, 'apiKeyRotationDays': 60,
        'vpnNamespace': ns, 'routerSecret': 'lw-tailnet-router-key', 'routerSecretKey': 'authkey',
        'baseDomain': 'labweaver.internal' if stage == 'prod' else stage + '.labweaver.internal',
        'internalBase': 'https://resource-service.lw-' + stage + '.svc:8443/',
    }


def configure_external(settings, site, stage, features):
    """Never trust a custom URL for a token fetched with the stage identity."""
    require(isinstance(settings, dict) and settings.get('stage') == stage, 'wrong Resource configuration stage')
    previous = settings.get('access')
    if features == 'full':
        expected = access(site, stage)
        if previous is not None:
            require(isinstance(previous, dict) and previous.get('headscaleApi') == expected['headscaleApi']
                    and previous.get('vpnNamespace') == expected['vpnNamespace']
                    and previous.get('network') == expected['network'], 'wrong custom Resource VPN scope')
        settings['access'] = expected
    else:
        require(previous is None, 'access configuration requires the full release')
    return settings


def authority(stage):
    meta = {'name': NAME, 'namespace': namespace(stage), 'labels': {STAGE: stage},
            'annotations': {MANAGED: 'v3-bootstrap'}}
    group = 'rbac.authorization.k8s.io'
    role = {'apiVersion': group + '/v1', 'kind': 'Role', 'metadata': meta,
            'rules': [{'apiGroups': [''], 'resources': ['secrets'], 'resourceNames': [NAME], 'verbs': ['get', 'patch']}]}
    binding = {'apiVersion': group + '/v1', 'kind': 'RoleBinding', 'metadata': meta,
               'roleRef': {'apiGroup': group, 'kind': 'Role', 'name': NAME},
               'subjects': [{'kind': 'ServiceAccount', 'namespace': 'lw-' + stage, 'name': 'resource-worker'}]}
    return role, binding


def validate_role(obj, expected):
    meta = obj['metadata']
    require(not meta.get('deletionTimestamp') and meta['name'] == NAME
            and meta['namespace'] == expected['metadata']['namespace']
            and meta.get('labels', {}).get(STAGE) == expected['metadata']['labels'][STAGE]
            and meta.get('annotations', {}).get(MANAGED) == 'v3-bootstrap'
            and all(obj.get(k) == v for k, v in expected.items() if k != 'metadata'),
            'dedicated key RBAC is unmanaged or exceeds the authorized scope')


def prefix(value):
    require(isinstance(value, str), 'invalid API key')
    # Headscale 0.29 uses URL-safe characters, including '-' inside both
    # components. Splitting at a dash can identify an unrelated credential.
    match = re.fullmatch(r'(hskey-api-[A-Za-z0-9_-]{12}-)[A-Za-z0-9_-]{64}', value)
    if not match:
        match = re.fullmatch(r'([A-Za-z0-9_-]{7})\.[A-Za-z0-9_-]{8,256}', value)
    require(match, 'unsupported API key format')
    return match[1] + '***'


def key_material(obj, stage):
    meta = obj['metadata']
    require(meta['namespace'] == namespace(stage) and meta['name'] == NAME and not meta.get('deletionTimestamp')
            and meta.get('labels', {}).get(STAGE) == stage and meta.get('annotations', {}).get(MANAGED) == 'v3-bootstrap'
            and obj.get('type') == 'Opaque' and not obj.get('immutable') and KEY in obj.get('data', {})
            and obj['data'].keys() <= {KEY, PREVIOUS}, 'dedicated Secret identity or shape differs')
    value = base64.b64decode(obj['data'][KEY], validate=True).decode('ascii')
    prefix(value)
    return value


def listed(value, payload, now):
    marker = prefix(value)
    entries = [r for r in payload['apiKeys'] if r['prefix'] == marker]
    require(len(entries) == 1 and entries[0].get('id'), 'authenticated key has no unique server identity')
    expiry = entries[0].get('expiration')
    if expiry:
        # Protobuf timestamps can contain nanoseconds (Python 3.10 accepts six).
        expiry = re.sub(r'(\.\d{6})\d+(?=Z$)', r'\1', expiry)
        return datetime.fromisoformat(expiry.replace('Z', '+00:00')) > now
    return True


def empty_keyring(raw):
    # Headscale 0.29.7 emits JSON null for a nil slice on the first install.
    entries = json.loads(raw)
    return entries is None or entries == []


def mirror_names(stage):
    return RESOURCES if stage == 'prod' else (*RESOURCES, 'verification')


def select_key(existing, stage, candidates, verify, issue):
    if existing is not None:
        current = key_material(existing, stage)
        require(verify(current), 'dedicated key rejected; repair explicitly, never reseed it')
        return None
    attempted = set()
    for candidate in candidates:
        if candidate in attempted:
            continue
        attempted.add(candidate)
        prefix(candidate)
        if verify(candidate):
            return candidate
    require(not attempted, 'no usable legacy key; explicit recovery required')
    require(issue is not None, 'run VPN bootstrap before the first full apply')
    value = issue()
    prefix(value)
    require(verify(value), 'new key not accepted by its stage')
    return value


def object_for(stage, value):
    prefix(value)
    return {'apiVersion': 'v1', 'kind': 'Secret', 'type': 'Opaque',
            'metadata': {'name': NAME, 'namespace': namespace(stage), 'labels': {STAGE: stage},
                         'annotations': {MANAGED: 'v3-bootstrap'}},
            'data': {KEY: base64.b64encode(value.encode('ascii')).decode('ascii')}}


def remove_copy_patch(obj, site, stage):
    changes = []
    if KEY in obj['data']:
        changes.extend([{'op': 'test', 'path': '/data/' + KEY, 'value': obj['data'][KEY]},
                        {'op': 'remove', 'path': '/data/' + KEY}])
    # With custom serviceConfigFiles the verification bundle is not re-rendered.
    # Retire its old file reference too, without changing other test settings.
    if obj['metadata']['name'] == 'verification-configuration' and 'config.yaml' in obj['data']:
        old = obj['data']['config.yaml']
        config = yaml.safe_load(base64.b64decode(old, validate=True))
        if 'headscaleApiKeySecretRef' in (config.get('access') or {}):
            configure_external(config, site, stage, 'full')
            data = base64.b64encode(yaml.safe_dump(config, sort_keys=False).encode()).decode('ascii')
            changes.extend([{'op': 'test', 'path': '/data/config.yaml', 'value': old},
                            {'op': 'replace', 'path': '/data/config.yaml', 'value': data}])
    if not changes:
        return []
    return [{'op': 'test', 'path': '/metadata/' + key, 'value': obj['metadata'][key]}
            for key in ('uid', 'resourceVersion')] + changes


def checked_pod(stage, site, image, deployment, service, replicas, pods):
    ns = namespace(stage)
    require(HOSTNAME.fullmatch(site.vpn(stage)) and all(site.vpn(s) != site.vpn(stage) for s in STAGES if s != stage),
            'invalid or shared VPN hostname')
    for obj in (deployment, service):
        meta = obj['metadata']
        require(meta['namespace'] == ns and meta['name'] == 'headscale' and meta['labels'][STAGE] == stage
                and not meta.get('deletionTimestamp'), 'wrong deployment or TLS service')
    require(service['spec']['selector'] == {'app': 'headscale'} and any(
        p['port'] == p['targetPort'] == 8443 and p.get('protocol', 'TCP') == 'TCP' for p in service['spec']['ports']),
        'unexpected Headscale TLS service target')
    def owned(obj, uid):
        return any(r.get('controller') and r['uid'] == uid for r in obj['metadata'].get('ownerReferences', []))
    rs = {r['metadata']['uid'] for r in replicas if owned(r, deployment['metadata']['uid'])}
    live = [p for p in pods if not p['metadata'].get('deletionTimestamp') and p['status'].get('phase') == 'Running'
            and any(r.get('controller') and r['uid'] in rs for r in p['metadata'].get('ownerReferences', []))]
    require(len(live) == 1, 'expected exactly one managed Headscale Pod')
    pod = live[0]
    require(pod['metadata']['namespace'] == ns and pod['metadata']['labels']['app'] == 'headscale'
            and pod['metadata']['labels'][STAGE] == stage
            and [c['image'] for c in pod['spec']['containers'] if c['name'] == 'headscale'] == [image]
            and any(v['name'] == 'tls' and v.get('secret', {}).get('secretName') == 'headscale-public-tls'
                    for v in pod['spec']['volumes']), 'wrong stage, image or certificate on Headscale Pod')
    return pod['metadata']['name']


class Bootstrap:
    def __init__(self, stage, site, image, private, kubeconfig, get, private_file, adoptable):
        self.stage, self.site, self.image = stage, site, image
        self.ns, self.vpn = 'lw-' + stage, namespace(stage)
        self.private, self.private_file = private, private_file
        self.get, self.adoptable = get, adoptable
        self.kube = ['kubectl', '--kubeconfig', str(kubeconfig)]

    def sensitive(self, *argv, data=None):
        # Do not send any response, kubectl diagnostic, patch or CLI output
        # through the generic subprocess failure recorder.
        result = subprocess.run([*self.kube, *argv], input=data, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, timeout=60)
        require(result.returncode == 0, 'private Kubernetes operation failed')
        return result.stdout

    def read(self, ns, name):
        raw = self.sensitive('-n', ns, 'get', 'secret', name, '--ignore-not-found', '-o', 'json')
        if not raw.strip():
            return None
        obj = json.loads(raw)
        require(obj['metadata']['namespace'] == ns and obj['metadata']['name'] == name,
                'unexpected Secret identity')
        self.adoptable(obj, obj)
        return obj

    def has_mirrors(self):
        for service in mirror_names(self.stage):
            obj = self.read(self.ns, service + '-configuration')
            if obj and KEY in obj.get('data', {}):
                return True
        return False

    def legacy(self):
        # The old worker patched the service source, not the worker copy or
        # operator file. Prefer that value when it really is still authorized.
        originals = []
        for service in RESOURCES:
            old = self.read(self.ns, service + '-configuration')
            if not old:
                continue
            data = old.get('data', {})
            if 'config.yaml' in data:
                settings = yaml.safe_load(base64.b64decode(data['config.yaml'], validate=True))
                require((settings.get('access') or {}).get('apiKeySecretName') != NAME,
                        'the previously configured authoritative key is missing')
            if KEY in data:
                originals.append(base64.b64decode(data[KEY], validate=True).decode('ascii'))
        yield from originals
        path = self.private / (KEY + '-' + self.stage + '.json')
        if path.exists() or path.is_symlink():
            yield json.loads(self.private_file(path).read_bytes())['key']

    def retire_copies(self):
        try:
            for service in mirror_names(self.stage):
                name = service + '-configuration'
                obj = self.read(self.ns, name)
                patch = remove_copy_patch(obj, self.site, self.stage) if obj else []
                if not patch:
                    continue
                key_material(self.read(self.vpn, NAME), self.stage)
                # SSA can leave a data entry owned by the legacy rotation worker.
                self.sensitive('-n', self.ns, 'patch', 'secret', name, '--type=json', '--patch-file=/dev/stdin',
                               '--field-manager=lw-v3-bootstrap', '-o', 'name', data=json.dumps(patch).encode())
                require(not remove_copy_patch(self.read(self.ns, name), self.site, self.stage),
                        'legacy startup copy was not removed')
        except (KeyError, TypeError, ValueError, OSError, yaml.YAMLError) as error:
            raise RuntimeError('Headscale legacy mirror removal failed: ' + type(error).__name__) from None

    @contextmanager
    def tunnel(self, pod):
        # The public TLSRoute is installed by Helm *after* first bootstrap.
        # Pin a verified Pod instead of sending a key via a public redirect.
        process = subprocess.Popen([*self.kube, '-n', self.vpn, 'port-forward', '--address=127.0.0.1',
                                    'pod/' + pod, ':8443'], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        try:
            with selectors.DefaultSelector() as selector:
                selector.register(process.stdout, selectors.EVENT_READ)
                require(selector.select(30), 'private API tunnel timed out')
                match = re.fullmatch(rb'Forwarding from 127\.0\.0\.1:([0-9]+) -> 8443\s*', process.stdout.readline(128))
                require(match, 'unexpected port-forward address')
                yield int(match[1])
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
            process.stdout.close()

    def verify(self, port, value):
        host = self.site.vpn(self.stage)
        context = ssl.create_default_context(cafile='/etc/ssl/certs/ca-certificates.crt')
        for resource in ('apikey', 'user'):
            connection = http.client.HTTPSConnection(host, timeout=15, context=context)
            connection.auto_open = False
            try:
                with socket.create_connection(('127.0.0.1', port), timeout=15) as raw:
                    connection.sock = context.wrap_socket(raw, server_hostname=host)
                    headers = {'Authorization': 'Bearer ' + value} if value is not None else {}
                    connection.request('GET', '/api/v1/' + resource, headers=headers)
                    response = connection.getresponse()
                    if value is None:
                        require(response.status in (401, 403), 'expected an authenticated API before initial issuance')
                        return True
                    if response.status == 401 and resource == 'apikey':
                        return False
                    require(response.status == 200 and response.headers.get_content_type() == 'application/json',
                            'Headscale authorization probe failed')
                    if resource == 'apikey':
                        body = response.read(1024 * 1024 + 1)
                        require(len(body) <= 1024 * 1024, 'unexpected key inventory size')
                        if not listed(value, json.loads(body), datetime.now(timezone.utc)):
                            return False
                    # No need to fetch or log any user records.
            finally:
                connection.close()
        return True

    def issue(self, pod, port):
        # The Deployment has no application readiness probe. Do not mint
        # anything before its real TLS endpoint serves authenticated requests.
        deadline = time.monotonic() + 45
        while True:
            try:
                self.verify(port, None)
                break
            except (ConnectionResetError, ConnectionRefusedError, ssl.SSLEOFError, http.client.RemoteDisconnected):
                require(time.monotonic() < deadline, 'initial API readiness timed out')
                time.sleep(1)
        cli = ('-n', self.vpn, 'exec', pod, '-c', 'headscale', '--', 'headscale', 'apikeys')
        require(empty_keyring(self.sensitive(*cli, 'list', '--output', 'json')),
                'server already has API keys; recover the original instead of creating another')
        return json.loads(self.sensitive(*cli, 'create', '--expiration', '2160h', '--output', 'json'))

    def ensure(self, *, new_install):
        # Both bootstrap and apply run on the control host. Serialize the
        # initial mint there; Kubernetes create (not apply) is the final fence.
        fd = os.open(self.private, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX)
            self._ensure(new_install)
        except (KeyError, TypeError, ValueError, OSError, yaml.YAMLError, http.client.HTTPException, subprocess.TimeoutExpired) as error:
            # Even malformed output or an invalid header must never become a
            # diagnostic containing credentials, raw API data or a user list.
            reason = str(error) if type(error) is ValueError and str(error).startswith('Headscale: ') else type(error).__name__
            raise RuntimeError('Headscale key reconciliation failed: ' + reason) from None
        finally:
            os.close(fd)

    def _ensure(self, new_install):
        existing = self.read(self.vpn, NAME)
        rules = authority(self.stage)
        present = [self.get(o['kind'], NAME, self.vpn) for o in rules]
        for obj, expected in zip(present, rules):
            if obj:
                validate_role(obj, expected)
        require(existing or not any(present), 'dedicated key went missing; refusing legacy fallback')
        deployment = self.get('deployment', 'headscale', self.vpn)
        service = self.get('service', 'headscale', self.vpn)
        require(deployment and service, 'VPN bootstrap must precede the full release')
        for obj in (deployment, service):
            self.adoptable(obj, obj)
        def selected(kind):
            return json.loads(self.sensitive('-n', self.vpn, 'get', kind, '-l', 'app=headscale', '-o', 'json'))['items']
        pod = checked_pod(self.stage, self.site, self.image, deployment, service, selected('replicasets'), selected('pods'))
        with self.tunnel(pod) as port:
            value = select_key(existing, self.stage, self.legacy(), lambda key: self.verify(port, key),
                               (lambda: self.issue(pod, port)) if new_install else None)
            if value is not None:
                self.sensitive('-n', self.vpn, 'create', '-f', '-', '-o', 'name',
                               data=json.dumps(object_for(self.stage, value)).encode())
                current = self.read(self.vpn, NAME)
                require(current and key_material(current, self.stage) == value, 'initial key publication not confirmed')
        for obj, expected in zip(present, rules):
            if not obj:
                self.sensitive('-n', self.vpn, 'create', '-f', '-', '-o', 'name', data=json.dumps(expected).encode())
                validate_role(self.get(expected['kind'], NAME, self.vpn), expected)
