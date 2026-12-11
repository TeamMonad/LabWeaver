"""Stage-only bootstrap: read shared prerequisites and run canonical DB migrations."""
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import time
import uuid

import yaml

from cluster_site import Site


def check_shared(kubectl, get, run, save, private, lock, config, stage, compare=False):
    cilium = yaml.safe_load(run(['helm', 'get', 'values', 'cilium', '-n', 'kube-system', '-o', 'yaml'])) or {}
    config_data = get('configmap', 'cilium-config', 'kube-system')['data']
    if cilium.get('policyCIDRMatchMode') != ['nodes'] or config_data.get('policy-cidr-match-mode') != 'nodes' or config_data.get('cni-exclusive') != 'false':
        raise ValueError('STOP: stage bootstrap would require a Cilium value change')
    runtime = get('runtimeclass', 'labweaver-task')
    if runtime.get('handler') != 'labweaver-task' or runtime.get('scheduling', {}).get('nodeSelector') != {'labweaver.io/runsc-verified': 'true'}:
        raise ValueError('STOP: shared RuntimeClass is not already prepared')
    namespaces = ('lw-registry', 'lw-identity', 'lw-monitoring', 'cnpg-system')
    shared = {'namespaces': {}, 'ciliumValuesSha256': hashlib.sha256(json.dumps(cilium, sort_keys=True).encode()).hexdigest(), 'runtimeClassUid': runtime['metadata']['uid'], 'cri': []}
    for name in namespaces:
        obj = get('namespace', name)
        if obj is None:
            raise ValueError('STOP: shared namespace prerequisite is absent: ' + name)
        shared['namespaces'][name] = obj['metadata']['uid']
    for ns, name in (('cnpg-system', 'cnpg-cloudnative-pg'), ('lw-monitoring', 'monitoring-kube-prometheus-operator'), ('lw-identity', 'keycloak')):
        deployment = get('deployment', name, ns)
        if not deployment or deployment.get('status', {}).get('availableReplicas', 0) < 1:
            raise ValueError('STOP: shared controller is not available: ' + name)
        shared[name] = {'uid': deployment['metadata']['uid'], 'images': [c['image'] for c in deployment['spec']['template']['spec']['containers']]}
    if stage == 'test':
        import cluster_barman
        cluster_barman.require_plugin(lock, get)
        shared['barmanUid'] = get('deployment', 'plugin-barman-cloud', 'cnpg-system')['metadata']['uid']
    robot = json.loads((private / 'v3-registry-robot.json').read_text())
    auth = base64.b64encode((robot['username'] + ':' + robot['password']).encode()).decode()
    ca_sha = hashlib.sha256((private / 'harbor-ca.crt').read_bytes()).hexdigest()
    # Trusted repository code is sent over stdin, never put in a download directory.
    program = r'''
import hashlib, json, subprocess
from pathlib import Path
import toml
service = expected['service']
host = expected['registry']
mirrors = expected['registryMirrors']
marker = '# Managed by LabWeaver v3 registry mirrors\n'
pid = subprocess.check_output(['systemctl','show',service,'--property=MainPID','--value'], text=True).strip()
env = dict(row.split('=', 1) for row in Path('/proc/'+pid+'/environ').read_text().split('\0') if '=' in row)
if not all(host in env.get(key, '').split(',') for key in ('NO_PROXY','no_proxy')):
    raise SystemExit('STOP: CRI would need a proxy environment change/restart')
if service == 'containerd':
    cfg = toml.loads(subprocess.check_output(['containerd','config','dump'], text=True))
    runtime = cfg['plugins']['io.containerd.cri.v1.runtime']['containerd']
    if runtime['runtimes']['labweaver-task']['runtime_type'] != 'io.containerd.runsc.v1' or cfg['plugins']['io.containerd.cri.v1.images']['registry']['config_path'] != '/etc/containerd/certs.d':
        raise SystemExit('STOP: containerd would need a runtime configuration change')
    version = subprocess.check_output(['/usr/local/bin/runsc','--version'], text=True)
    if expected['runscVersion'] not in version:
        raise SystemExit('STOP: runsc release differs from the version lock')
    directory = Path('/etc/containerd/certs.d') / host
    hosts = toml.loads((directory/'hosts.toml').read_text())
    if hosts['host']['https://'+host]['header']['authorization'] != ['Basic '+expected['auth']]:
        raise SystemExit('STOP: containerd registry credentials differ')
    files = ['/etc/containerd/config.toml','/etc/containerd/labweaver-v3.toml', str(directory/'hosts.toml'), str(directory/'ca.crt')]
    ca = directory/'ca.crt'
    for upstream, urls in mirrors.items():
        path = Path('/etc/containerd/certs.d') / upstream / 'hosts.toml'
        server = 'registry-1.docker.io' if upstream == 'docker.io' else upstream
        if not path.is_file():
            raise SystemExit('STOP: containerd public mirror config missing for ' + upstream)
        text = path.read_text()
        parsed = toml.loads(text)
        if (not text.startswith(marker) or parsed.get('server') != 'https://' + server
                or list(parsed.get('host', {})) != urls
                or any(parsed['host'][url] != {'capabilities': ['pull', 'resolve']} for url in urls)):
            raise SystemExit('STOP: containerd public mirror config differs for ' + upstream)
        files.append(str(path))
    if any(path.parent.name not in mirrors and path.read_text().startswith(marker)
           for path in Path('/etc/containerd/certs.d').glob('*/hosts.toml')):
        raise SystemExit('STOP: stale managed containerd public mirror config')
else:
    cfg = toml.loads(subprocess.check_output(['crio','config'], text=True))
    authfile = cfg['crio']['image']['global_auth_file']
    if json.loads(Path(authfile).read_text())['auths'][host]['auth'] != expected['auth']:
        raise SystemExit('STOP: CRI-O registry credentials differ')
    ca = Path('/etc/containers/certs.d') / host / 'ca.crt'
    files = [authfile, str(ca), '/etc/containers/registries.conf.d/99-labweaver-v3.conf','/etc/crio/crio.conf.d/99-labweaver-v3-registry.conf']
    path = Path('/etc/containers/registries.conf.d/99-labweaver-v3-mirrors.conf')
    if mirrors:
        desired = [{'location': upstream, 'mirror': [{'location': url.removeprefix('https://')} for url in urls]}
                   for upstream, urls in sorted(mirrors.items())]
        if not path.is_file():
            raise SystemExit('STOP: CRI-O public mirror config missing')
        text = path.read_text()
        if not text.startswith(marker) or toml.loads(text) != {'registry': desired}:
            raise SystemExit('STOP: CRI-O public mirror config differs')
        files.append(str(path))
    elif path.is_file() and path.read_text().startswith(marker):
        raise SystemExit('STOP: stale managed CRI-O public mirror config')
if hashlib.sha256(ca.read_bytes()).hexdigest() != expected['caSha256']:
    raise SystemExit('STOP: registry CA distribution would change')
files += ['/etc/systemd/system/'+service+'.service.d/zz-labweaver-v3-registry-proxy.conf', '/etc/labweaver/'+service+'-registry-proxy.env']
print(json.dumps({'service':service,'pid':pid,'harborBypassEffective':True,'fileSha256':{name:hashlib.sha256(Path(name).read_bytes()).hexdigest() for name in files}}))
'''
    site = Site(config)
    for node in config['nodes']:
        service = Site.cri_service(node)
        expected = {'service': service, 'registry': site.registry, 'auth': auth, 'caSha256': ca_sha, 'runscVersion': lock['gvisor']['version'].removeprefix('release-')}
        expected['registryMirrors'] = site.registry_mirrors
        source = ('expected = ' + repr(expected) + '\n' + program).encode()
        argv = ['sudo', '-n', 'python3', '-I', '-']
        if not Site.is_local(node):
            argv = ['ssh', '-o', 'BatchMode=yes', node['user'] + '@' + node['address'], shlex.join(argv)]
        observed = json.loads(run(argv, source))
        observed['address'] = node['address']
        shared['cri'].append(observed)
    gateway = get('gateway', 'labweaver-public', 'lw-ingress')
    shared['gatewayUid'] = gateway['metadata']['uid']
    path = private / ('shared-prerequisites-' + stage + '.json')
    if compare:
        before = json.loads(path.read_text())['before']
        if before != shared:
            raise ValueError('STOP: shared prerequisites changed during stage-only bootstrap')
        save(path, {'before': before, 'after': shared, 'unchanged': True})
    else:
        save(path, {'before': shared})


def migrate_template(kubectl, get, apply, save, private, root, receipt, stage, config_file):
    if stage == 'prod':
        raise ValueError('test database template is forbidden in prod')
    namespace = 'lw-' + stage
    helper = [sys.executable, '-I', str(root / 'deploy/cluster-bootstrap.py')]
    subprocess.run([*helper, 'template-open', '--stage', stage, '--config', str(config_file)], check=True)
    jobs = json.loads(kubectl('-n', 'lw-dev', 'get', 'jobs', '-o', 'json'))['items']
    candidates = [job for job in jobs if job['metadata']['name'].startswith('lw-dev-migration-')]
    if not candidates:
        raise ValueError('a real built dev migration runner digest is required')
    source = max(candidates, key=lambda job: job['metadata']['creationTimestamp'])
    image = source['spec']['template']['spec']['containers'][0]['image']
    registry = Site(yaml.safe_load(Path(config_file).read_text())).registry
    if not re.fullmatch(re.escape(registry) + r'/labweaver/migration@sha256:[0-9a-f]{64}', image):
        raise ValueError('migration runner must use the observed immutable Harbor digest')
    catalog = yaml.safe_load((root / 'migrations/catalog.yaml').read_text())
    entries = [catalog['bootstrap']] + [entry for domain in catalog['domains'] for entry in domain['migrations']]
    data = {'catalog.yaml': (root / 'migrations/catalog.yaml').read_text()}
    items = [{'key': 'catalog.yaml', 'path': 'catalog.yaml'}]
    for entry in entries:
        path = root / 'migrations' / entry['file']
        if hashlib.sha256(path.read_bytes()).hexdigest() != entry['sha256']:
            raise ValueError('canonical migration checksum mismatch')
        key = entry['file'].replace('/', '__')
        data[key] = path.read_text()
        items.append({'key': key, 'path': entry['file']})
    data['materialize.py'] = (root / 'deploy/cluster-migration-materialize.py').read_text()
    data['files.json'] = json.dumps([item['path'] for item in items])
    items.extend([{'key': 'materialize.py', 'path': 'materialize.py'}, {'key': 'files.json', 'path': 'files.json'}])
    apply({'apiVersion': 'v1', 'kind': 'ConfigMap', 'metadata': {'name': 'bootstrap-migrations', 'namespace': namespace}, 'data': data})
    name = namespace + '-bootstrap-migration-' + uuid.uuid4().hex[:12]
    commit = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip()
    values = {'LABWEAVER_STAGE': stage, 'LABWEAVER_CLUSTER_UID': receipt['clusterUid'], 'LABWEAVER_RELEASE_ID': str(uuid.uuid4()), 'LABWEAVER_GIT_COMMIT': commit, 'LABWEAVER_BUILD_DIGEST': image.split('@')[1], 'LABWEAVER_JOB_ID': name, 'LABWEAVER_ATTEMPT_ID': str(uuid.uuid4()), 'LABWEAVER_MIGRATIONS_ROOT': '/workspace/migrations'}
    env = [{'name': key, 'value': value} for key, value in values.items()]
    definition = {'apiVersion': 'batch/v1', 'kind': 'Job', 'metadata': {'name': name, 'namespace': namespace, 'labels': {'labweaver.io/stage': stage}}, 'spec': {'backoffLimit': 0, 'activeDeadlineSeconds': 600, 'template': {'metadata': {'labels': {'labweaver.io/stage': stage}}, 'spec': {'restartPolicy': 'Never', 'serviceAccountName': 'migration', 'automountServiceAccountToken': False, 'imagePullSecrets': [{'name': 'harbor-pull'}], 'securityContext': {'runAsNonRoot': True, 'runAsUser': 1000, 'fsGroup': 1000, 'seccompProfile': {'type': 'RuntimeDefault'}}, 'containers': [{'name': 'migration', 'image': image, 'command': ['python3', '-I', '/workspace/containers/cluster-migrate.py'], 'env': env, 'envFrom': [{'secretRef': {'name': 'lw-migration-database'}}], 'securityContext': {'allowPrivilegeEscalation': False, 'capabilities': {'drop': ['ALL']}}, 'resources': {'requests': {'cpu': '100m', 'memory': '128Mi'}, 'limits': {'cpu': '1', 'memory': '1Gi'}}, 'volumeMounts': [{'name': 'migrations', 'mountPath': '/workspace/migrations', 'readOnly': True}, {'name': 'database-ca', 'mountPath': '/run/database', 'readOnly': True}, {'name': 'tmp', 'mountPath': '/tmp'}]}], 'volumes': [{'name': 'migrations', 'configMap': {'name': 'bootstrap-migrations', 'items': items}}, {'name': 'database-ca', 'secret': {'secretName': 'lw-database-ca'}}, {'name': 'tmp', 'emptyDir': {}}]}}}}
    # ConfigMap projections contain timestamped ..data directories. Copy only
    # registered files into a real directory; keep strict catalog validation.
    pod_spec = definition['spec']['template']['spec']
    pod_spec['volumes'][0] = {'name': 'migrations', 'emptyDir': {}}
    pod_spec['volumes'].append({'name': 'migration-source', 'configMap': {'name': 'bootstrap-migrations', 'items': items}})
    pod_spec['initContainers'] = [{'name': 'canonical-inputs', 'image': image, 'command': ['python3', '-I', '/run/migration-source/materialize.py', '/run/migration-source', '/workspace/migrations', '/run/migration-source/files.json'], 'securityContext': {'allowPrivilegeEscalation': False, 'capabilities': {'drop': ['ALL']}}, 'resources': {'requests': {'cpu': '20m', 'memory': '32Mi'}, 'limits': {'cpu': '100m', 'memory': '64Mi'}}, 'volumeMounts': [{'name': 'migration-source', 'mountPath': '/run/migration-source', 'readOnly': True}, {'name': 'migrations', 'mountPath': '/workspace/migrations'}]}]
    apply(definition)
    until = time.monotonic() + 630
    while True:
        job = get('job', name, namespace)
        if job.get('status', {}).get('succeeded', 0):
            break
        if job.get('status', {}).get('failed', 0) or time.monotonic() >= until:
            raise ValueError('canonical stage migration failed; inspect Job ' + namespace + '/' + name)
        time.sleep(2)
    subprocess.run([*helper, 'template-seal', '--stage', stage, '--config', str(config_file)], check=True)
    cluster = get('cluster.postgresql.cnpg.io', 'business-db', namespace)
    result = kubectl('-n', namespace, 'exec', cluster['status']['currentPrimary'], '--', 'psql', '--no-psqlrc', '-d', 'postgres', '-tAc', "SELECT datistemplate AND NOT datallowconn FROM pg_database WHERE datname='lw_test_template';").decode().strip()
    if result != 't':
        raise ValueError('test template was not sealed')
    save(private / ('template-' + stage + '.json'), {'namespace': namespace, 'job': name, 'jobUid': job['metadata']['uid'], 'image': image, 'sourceJobUid': source['metadata']['uid'], 'canonicalCatalogSha256': hashlib.sha256(data['catalog.yaml'].encode()).hexdigest(), 'template': 'lw_test_template', 'isTemplate': True, 'allowConnections': False, 'succeeded': True})
