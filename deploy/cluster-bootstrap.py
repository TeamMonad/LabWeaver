#!/usr/bin/env python3
"""Concrete v3 bootstrap operations, called only by the allowlisted Ansible playbooks.

Operator configuration and generated credentials live outside Git. Every retained
object adoption is fenced by its observed UID; a cleanup receipt never authorizes a wipe.
"""
import argparse
import base64
import copy
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import secrets
import ssl
import subprocess
import socket
import time
import sys
import traceback
import urllib.error
import tempfile
import urllib.parse
import urllib.request
import uuid

import yaml
# Upstream CRD enums contain plain '=' scalars; PyYAML's YAML 1.1 value resolver
# assigns them a tag without a constructor. They are ordinary strings in YAML 1.2.
yaml.SafeLoader.add_constructor('tag:yaml.org,2002:value', yaml.SafeLoader.construct_scalar)

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'deploy'))
import cluster_entry as entry
import cluster_keycloak_entry as identity_entry
import cluster_keycloak_workload as identity_workload
DOMAINS = ('platform', 'resource', 'sandbox', 'workspace', 'experiment', 'access')
parser = argparse.ArgumentParser(description=__doc__)
from cluster_vpn_upgrade import ACTIONS as VPN_ACTIONS, CommandFailure, Upgrade as VpnUpgrade, parse_admission_denials
ENTRY_ACTIONS = ('entry-inspect', 'entry-prepare', 'entry-check', 'entry-switch', *identity_entry.ACTIONS)
parser.add_argument('action', choices=('prepare', 'prepare-stage', 'stage-template', 'cilium', 'operators', 'barman-operator', 'barman-test', 'barman-supervise', 'ingress', *ENTRY_ACTIONS, 'harbor', 'identity', 'stage', 'verify', 'runtimeclass', 'cri-restart', 'template-open', 'template-seal', 'service-configs', 's3', 's3-cors', 'data-disk', 'rawfile', 'docker-mirror', 'priorityclasses', 'vpn', *VPN_ACTIONS, 'backup', 'artifact-restore'))
parser.add_argument('--vpn-approval', type=Path, help='vpn-upgrade only: protected 0600 copy of vpn-inspect JSON with approved set to true')
parser.add_argument('--artifact-request', type=Path, help='artifact-restore: protected JSON with projectId, key, version and sha256; creates a new isolated output PVC')
parser.add_argument('--entry-revision', help='approved public-entry UID:resourceVersion:sha256 from entry-inspect')
parser.add_argument('--keycloak-revision', help='approved Keycloak VIP revision from entry-keycloak-check')
parser.add_argument('--identity-revision', help='approved Keycloak Deployment revision from entry-keycloak-check')
parser.add_argument('--source-uid', type=uuid.UUID, help='approved current business-db UID')
parser.add_argument('--source-resource-version', help='approved production business-db resourceVersion for barman-supervise')
parser.add_argument('--enable-wal', action='store_true', help='barman-test: after securing a rollback point, roll out WAL and start daily backups')
parser.add_argument('--stage', choices=('dev', 'test', 'prod'), required=True)
parser.add_argument('--config', type=Path, required=True)
parser.add_argument('--features', choices=('sandbox', 'full'), default='sandbox')
parser.add_argument('--node', help='node address from the deployment-site nodes (cri-restart action)')
parser.add_argument('--facts', type=Path, help='protected per-worker runtime probe facts (runtimeclass action)')
args = parser.parse_args()
STAGE = args.stage
NS = 'lw-' + STAGE
STAGE_ONLY = os.environ.get('LABWEAVER_BOOTSTRAP_STAGE_ONLY') == '1'
if (args.entry_revision is not None) != (args.action in ENTRY_ACTIONS[1:]):
    parser.error('--entry-revision is required for public-entry operations other than entry-inspect')
if (args.keycloak_revision is not None) != (args.action in identity_entry.ACTIONS and args.action != 'entry-keycloak-check'):
    parser.error('--keycloak-revision is required only for shared identity changes')
if (args.identity_revision is not None) != (args.action in identity_workload.ACTIONS):
    parser.error('--identity-revision is required only for entry-keycloak-upgrade or entry-keycloak-restore')
if args.action in identity_entry.ACTIONS and (STAGE_ONLY or STAGE != 'prod'):
    parser.error('shared Keycloak entry operations require --stage prod outside stage-only mode')
if args.action == 'barman-supervise':
    if STAGE != 'prod' or STAGE_ONLY or not args.source_uid or not args.source_resource_version or args.enable_wal:
        parser.error('barman-supervise requires prod, --source-uid and --source-resource-version; no stage-only or WAL activation')
elif args.source_resource_version is not None or ((args.source_uid or args.enable_wal) and args.action != 'barman-test'):
    parser.error('invalid Barman approval options for this action')
if args.action == 'barman-test' and (STAGE != 'test' or not args.source_uid or not STAGE_ONLY):
    parser.error('barman-test requires stage-only mode, --stage test and --source-uid')
if (args.artifact_request is not None) != (args.action == 'artifact-restore'):
    parser.error('--artifact-request is required only for artifact-restore')
if (args.vpn_approval is not None) != (args.action == 'vpn-upgrade'):
    parser.error('--vpn-approval is required only for vpn-upgrade')
if STAGE_ONLY and args.action not in ('prepare-stage', 'stage', 'stage-template', 'verify', 's3', 's3-cors', 'template-open', 'template-seal', 'priorityclasses', 'vpn', *VPN_ACTIONS, 'barman-test', 'artifact-restore'):
    raise ValueError('stage-only bootstrap refuses shared reconciliation actions')
# Isolated Python deliberately excludes the script directory; only repository
# helper modules, never a download/cache directory, enter its import path.
sys.path.insert(0, str(ROOT / 'deploy'))

# M9 classroom reservations: contract-fixed PriorityClasses; Resource writes exactly
# these priorityClassName values, and preemptionPolicy is Never everywhere so holds
# and course windows never preempt running environments. Values are part of the
# service contract: the priorityclasses action refuses to rewrite divergent objects.
PRIORITY_CLASSES = {'lw-user': 1000, 'lw-user-nonprod': 900, 'lw-course-window': 1200, 'lw-reservation-hold': 1100}

def private_file(path):
    path = Path(path)
    if not path.is_absolute() or path.is_symlink() or not path.is_file() or path.stat().st_mode & 0o077:
        raise ValueError('private input must be an absolute regular 0600 file')
    if path.resolve().is_relative_to(ROOT):
        raise ValueError('credentials must be outside the repository')
    return path

config = yaml.safe_load(private_file(args.config).read_text())
from cluster_site import ARTIFACT_STORE, HARBOR_PROXY_UPSTREAMS, STAGES as PORTALS, Site
import cluster_backup
import cluster_headscale_key
import cluster_identity
import cluster_barman
import cluster_tailnet
from cluster_identity import bind_default_scopes
from cluster_bootstrap_checks import verify_node_authority, verify_node_fences, wait_forwarded_port

# Every hostname, address and node role below comes from the deployment-site file.
SITE = Site(config)
REGISTRY = SITE.registry
IDENTITY = SITE.identity_url
private = Path(config['privateDir'])
if not private.is_absolute() or private.resolve().is_relative_to(ROOT):
    raise ValueError('privateDir must be absolute and outside the repository')
private.mkdir(mode=0o700, parents=True, exist_ok=True)
if private.is_symlink() or private.stat().st_mode & 0o077:
    raise ValueError('privateDir must be a protected 0700 directory')
lock = yaml.safe_load((ROOT / 'deploy/versions.lock.yml').read_text())
receipt = json.loads(private_file(config['cleanupReceipt']).read_text())
if receipt.get('oldBusinessCleared') is not True or not receipt.get('clusterUid'):
    raise ValueError('bootstrap requires the completed authoritative cleanup receipt')
# Single stage that owns Node label/GPU-mode changes; read from the protected
# bootstrap vars file so bootstrap, apply and service-configs always agree.
NODE_ADMIN_STAGE = config.get('labweaver_node_admin_stage', 'dev')
if NODE_ADMIN_STAGE not in ('dev', 'test', 'prod'):
    raise ValueError('labweaver_node_admin_stage must be dev, test or prod')

def run(argv, data=None, env=None):
    completed = subprocess.run(argv, input=data, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env, cwd=ROOT)
    if completed.returncode:
        # Preserve diagnostics only in the protected operator directory; never echo secrets.
        diagnostic = ('stage-' + STAGE + '-' if STAGE_ONLY else '') + args.action
        program = Path(argv[0]).name
        stderr = completed.stderr.decode(errors='replace')
        failure = {'program': program, 'returncode': completed.returncode}
        if args.action not in ENTRY_ACTIONS:
            failure.update(stdout=completed.stdout.decode(errors='replace'), stderr=stderr)
        save(private / ('failure-' + diagnostic + '.json'), failure)
        if STAGE_ONLY and 'gateway' in argv and 'patch' in argv and (b'Conflict' in completed.stderr or b'resourceVersion' in completed.stderr or b'test failed' in completed.stderr):
            raise SystemExit(75)
        raise CommandFailure(program, completed.returncode, 'failure-' + diagnostic + '.json',
                             admission_denials=parse_admission_denials(stderr) if program == 'kubectl' else ())
    return completed.stdout

def kubectl(*argv, data=None):
    kubeconfig = private_file(os.environ['KUBECONFIG'])
    return run(['kubectl', '--kubeconfig', str(kubeconfig), *argv], data)

def resource(kind):
    # kubectl's discovery refuses the CamelCase kind for this Multus CRD even
    # though it lists it; the plural resource name always resolves.
    return {'NetworkAttachmentDefinition': 'network-attachment-definitions',
            'ObjectStore': cluster_barman.STORE, 'ScheduledBackup': cluster_barman.SCHEDULE}.get(kind, kind)

def get(kind, name, namespace=None):
    argv = ['get', resource(kind), name, '--ignore-not-found', '-o', 'json']
    if namespace:
        argv += ['-n', namespace]
    data = kubectl(*argv)
    return json.loads(data) if data.strip() else None

def save(path, value):
    path = Path(path)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, 'w') as stream:
        json.dump(value, stream, indent=2)
    os.chmod(path, 0o600)

def private_exception(kind, value, tb):
    diagnostic = ('stage-' + STAGE + '-' if STAGE_ONLY else '') + args.action
    if args.action in ENTRY_ACTIONS:
        # Neither kubectl responses nor identity HTTP bodies belong in entry diagnostics.
        frame = traceback.extract_tb(tb)[-1]
        detail = {'type': kind.__name__, 'file': Path(frame.filename).name, 'line': frame.lineno}
    else:
        detail = {'traceback': ''.join(traceback.format_exception(kind, value, tb))}
    save(private / ('exception-' + diagnostic + '.json'), detail)
    print('Bootstrap ' + args.action + ' failed; inspect protected exception-' + diagnostic + '.json', file=sys.stderr)

sys.excepthook = private_exception

def agent_profile():
    """The Agent (pi) ContainerProfile the Workspace service submits.

    Resource resolves the builtin image name to its catalog id at create time,
    so the profile never embeds an id that differs between stages. The file is
    protected and lives with the other stage inputs.
    """
    path = private / ('workspace-pi-profile-' + STAGE + '.json')
    if path.exists():
        return json.loads(private_file(path).read_text())
    profile = {
        'name': 'pi-agent',
        'imageId': '00000000-0000-0000-0000-000000000000',
        'imageName': 'pi',
        'cpu': '2',
        'memory': '4Gi',
        'diskGiB': 20,
        'sudo': False,
        'dockerMode': 'none',
        'gpu': None,
        'nodeGroup': None,
        'egressPolicy': 'workspace-agent',
        'maxTimeoutSeconds': 86400,
    }
    save(path, profile)
    return profile

def credentials(name, factory):
    path = private / (name + '.json')
    if path.exists():
        return json.loads(private_file(path).read_text())
    value = factory()
    save(path, value)
    return value

if STAGE_ONLY and args.action not in ('artifact-restore', *VPN_ACTIONS):
    private_file(private / 'v3-shared.json')
    private_file(private / 'v3-registry-robot.json')
if args.action not in ENTRY_ACTIONS and args.action not in ('artifact-restore', 'barman-supervise', *VPN_ACTIONS):
    shared = credentials('v3-shared', lambda: {'harborAdmin': secrets.token_urlsafe(36), 'keycloakAdmin': secrets.token_urlsafe(36), 'keycloakDatabase': secrets.token_urlsafe(36), 'keycloakPostgresSuperuser': secrets.token_urlsafe(36), 'harborSecretKey': secrets.token_hex(8)})

# Check cluster identity on every invocation, including isolated 82/95 entrypoints.
if get('namespace', 'kube-system')['metadata']['uid'] != receipt['clusterUid']:
    raise ValueError('cleanup receipt belongs to another physical cluster')

def adoptable(existing, desired):
    meta = existing['metadata']
    if meta.get('annotations', {}).get('labweaver.io/managed-by') == 'v3-bootstrap':
        return
    targets = receipt.get('retainedObjects', [])
    if not any(t['kind'] == desired['kind'] and t.get('namespace', '') == meta.get('namespace', '') and t['name'] == meta['name'] and t['uid'] == meta['uid'] for t in targets):
        raise ValueError('existing bootstrap target is not in the retained UID inventory')

def apply(obj):
    obj = copy.deepcopy(obj)
    meta = obj['metadata']
    stage_owned = meta.get('namespace') in (NS, NS + '-images', NS + '-reservations', NS + '-vpn') or (not meta.get('namespace') and (meta['name'] == NS or meta['name'].startswith(NS + '-') or (obj['kind'] == 'PriorityClass' and meta['name'] in PRIORITY_CLASSES)))
    # Shared cluster objects carry the digest of their desired definition, so a
    # stage-only run can prove it would not change them.
    digest = None if stage_owned else hashlib.sha256(json.dumps(obj, sort_keys=True).encode()).hexdigest()
    existing = get(obj['kind'], meta['name'], meta.get('namespace'))
    if args.action == 'vpn':
        transition.guard_apply(existing, obj)
    if STAGE_ONLY and not stage_owned:
        if existing and (existing['metadata'].get('annotations', {}).get('labweaver.io/desired-sha256') == digest or (obj['kind'] == 'ClusterRole' and existing.get('rules') == obj.get('rules'))):
            return
        raise ValueError('stage-only bootstrap refuses to change shared object ' + obj['kind'] + '/' + meta['name'])
    if existing:
        adoptable(existing, obj)
        meta['uid'] = existing['metadata']['uid']
        meta['resourceVersion'] = existing['metadata']['resourceVersion']
        if 'labweaver.io/installation-id' in existing['metadata'].get('annotations', {}):
            patch = [{'op': 'test', 'path': '/metadata/uid', 'value': meta['uid']}, {'op': 'test', 'path': '/metadata/resourceVersion', 'value': meta['resourceVersion']}, {'op': 'remove', 'path': '/metadata/annotations/labweaver.io~1installation-id'}]
            argv = ['patch', resource(obj['kind']), meta['name'], '--type=json', '-p', json.dumps(patch)]
            if meta.get('namespace'):
                argv += ['-n', meta['namespace']]
            kubectl(*argv)
            meta['resourceVersion'] = get(obj['kind'], meta['name'], meta.get('namespace'))['metadata']['resourceVersion']
    meta.setdefault('annotations', {})['labweaver.io/managed-by'] = 'v3-bootstrap'
    if digest:
        meta['annotations']['labweaver.io/desired-sha256'] = digest
    # VPN takes over only reviewed image fields by CAS. Even a full bootstrap
    # must surface conflicts on other VPN objects instead of stealing ownership.
    force = not STAGE_ONLY and args.action not in ('vpn', *VPN_ACTIONS)
    kubectl('apply', '--server-side', *(['--force-conflicts'] if force else []), '--field-manager=lw-v3-bootstrap', '-f', '-', data=json.dumps(obj).encode())

def namespace(name, stage=None, enforce=None, extra_labels=None):
    # Only the shared node exporter (lw-monitoring) and the Rawfile CSI node
    # plugin (openebs) need host namespaces/hostPath/privileged.
    labels = {'app.kubernetes.io/part-of': 'labweaver-infrastructure', 'pod-security.kubernetes.io/enforce': enforce or ('privileged' if name == 'lw-monitoring' else 'baseline')}
    labels.update(extra_labels or {})
    if stage:
        labels['labweaver.io/stage'] = stage
    apply({'apiVersion': 'v1', 'kind': 'Namespace', 'metadata': {'name': name, 'labels': labels}})

def reservations_namespace():
    # M9 classroom reservations: hold Pods live here, labelled so the second
    # project-pods binding reaches them without widening the project selector.
    namespace(NS + '-reservations', STAGE, extra_labels={'labweaver.io/reservations': 'true'})

def secret(name, ns, values, kind='Opaque'):
    apply({'apiVersion': 'v1', 'kind': 'Secret', 'metadata': {'name': name, 'namespace': ns}, 'type': kind, 'stringData': values})

def wait(kind, name, ns, condition='Ready', timeout='10m'):
    kubectl('-n', ns, 'wait', kind + '/' + name, '--for=condition=' + condition, '--timeout=' + timeout)

def download(url, digest, filename):
    pointer = private / (filename + '.locator.json')
    if pointer.exists():
        record = json.loads(private_file(pointer).read_text())
        path = private_file(record['path'])
        if record['url'] == url and record['sha256'] == digest and hashlib.sha256(path.read_bytes()).hexdigest() == digest.removeprefix('sha256:'):
            return path
    # A fresh empty directory per download. No scripts, Python modules, Helm
    # values or credentials are ever written beside the downloaded bytes.
    directory = private / 'downloads'
    directory.mkdir(mode=0o700, exist_ok=True)
    path = Path(tempfile.mkdtemp(prefix=filename + '-', dir=directory)) / filename
    with urllib.request.urlopen(url, timeout=120) as response:
        data = response.read()
    if hashlib.sha256(data).hexdigest() != digest.removeprefix('sha256:'):
        raise ValueError('upstream archive checksum mismatch')
    path.write_bytes(data)
    path.chmod(0o600)
    save(pointer, {'url': url, 'sha256': digest, 'path': str(path)})
    return path

def helm(release, chart, ns, values):
    if values.get('minio', {}).get('enabled'):
        values['minio']['publicProxyImage'] = lock['platform_images']['bases']['web_runtime']
    path = private / (release + '-' + ns + '-values.json')
    save(path, values)
    rendered = run(['helm', 'template', release, str(chart), '--namespace', ns, '--values', str(path), '--include-crds'])
    objects = [obj for obj in yaml.safe_load_all(rendered) if obj]
    crds = {(obj['spec']['group'], obj['spec']['names']['kind']): obj['metadata']['name'] for obj in objects if obj['kind'] == 'CustomResourceDefinition'}
    for obj in objects:
        metadata = obj['metadata']
        group = obj['apiVersion'].split('/')[0] if '/' in obj['apiVersion'] else ''
        if obj['kind'] == 'CustomResourceDefinition' and get('customresourcedefinition', metadata['name']) is None:
            metadata['annotations'] = {**(metadata.get('annotations') or {}), 'meta.helm.sh/release-name': release, 'meta.helm.sh/release-namespace': ns}
            metadata.setdefault('labels', {})['app.kubernetes.io/managed-by'] = 'Helm'
            apply(obj)
            kubectl('wait', 'customresourcedefinition/' + metadata['name'], '--for=condition=Established', '--timeout=2m')
        crd = crds.get((group, obj['kind']))
        if crd and get('customresourcedefinition', crd) is None:
            continue
        resource = obj['kind'] + ('.' + group if group else '')
        existing = get(resource, metadata['name'], metadata.get('namespace', ns) if obj['kind'] not in ('Namespace', 'CustomResourceDefinition', 'ClusterRole', 'ClusterRoleBinding', 'ValidatingWebhookConfiguration', 'MutatingWebhookConfiguration', 'APIService') else None)
        if existing:
            adoptable(existing, obj)
            if existing['metadata'].get('annotations', {}).get('labweaver.io/managed-by') != 'v3-bootstrap':
                meta = existing['metadata']
                patch = [{'op': 'test', 'path': '/metadata/uid', 'value': meta['uid']}, {'op': 'test', 'path': '/metadata/resourceVersion', 'value': meta['resourceVersion']}]
                if 'annotations' not in meta:
                    patch.append({'op': 'add', 'path': '/metadata/annotations', 'value': {}})
                patch.append({'op': 'add', 'path': '/metadata/annotations/labweaver.io~1managed-by', 'value': 'v3-bootstrap'})
                if 'labweaver.io/installation-id' in meta.get('annotations', {}):
                    patch.append({'op': 'remove', 'path': '/metadata/annotations/labweaver.io~1installation-id'})
                argv = ['patch', resource, meta['name'], '--type=json', '-p', json.dumps(patch)]
                if meta.get('namespace'):
                    argv += ['-n', meta['namespace']]
                kubectl(*argv)
    run(['helm', 'upgrade', '--install', release, str(chart), '--namespace', ns, '--values', str(path), '--post-renderer', str(ROOT / 'deploy/helm-post-render.py'), '--skip-crds', '--wait', '--timeout', '15m'])

def http(url, method='GET', body=None, token=None, basic=None, form=False):
    if not url.startswith('https://'):
        raise ValueError('all identity/registry requests must use server-authenticated TLS')
    headers = {}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    if basic:
        headers['Authorization'] = 'Basic ' + base64.b64encode((':'.join(basic)).encode()).decode()
    if body is not None:
        headers['Content-Type'] = 'application/x-www-form-urlencoded' if form else 'application/json'
        body = (urllib.parse.urlencode(body) if form else json.dumps(body)).encode()
    req = urllib.request.Request(url, data=body, method=method, headers=headers)
    handlers = [urllib.request.HTTPSHandler(context=ssl.create_default_context())]
    if urllib.parse.urlsplit(url).hostname in (REGISTRY, urllib.parse.urlsplit(IDENTITY).hostname):
        handlers.append(urllib.request.ProxyHandler({}))
    opener = urllib.request.build_opener(*handlers)
    with opener.open(req, timeout=60) as response:
        data = response.read()
        return json.loads(data) if data else None

def ca(ns):
    apply({'apiVersion': 'cert-manager.io/v1', 'kind': 'Issuer', 'metadata': {'name': 'stage-selfsigned', 'namespace': ns}, 'spec': {'selfSigned': {}}})
    apply({'apiVersion': 'cert-manager.io/v1', 'kind': 'Certificate', 'metadata': {'name': 'stage-ca', 'namespace': ns}, 'spec': {'isCA': True, 'commonName': ns + '-service-ca', 'secretName': 'stage-ca', 'issuerRef': {'name': 'stage-selfsigned'}}})
    wait('certificate', 'stage-ca', ns)
    apply({'apiVersion': 'cert-manager.io/v1', 'kind': 'Issuer', 'metadata': {'name': 'stage-ca', 'namespace': ns}, 'spec': {'ca': {'secretName': 'stage-ca'}}})
    certificate = base64.b64decode(get('secret', 'stage-ca', ns)['data']['tls.crt']).decode()
    apply({'apiVersion': 'v1', 'kind': 'ConfigMap', 'metadata': {'name': 'stage-ca', 'namespace': ns}, 'data': {'ca.crt': certificate}})
    return certificate

def cert(name, ns, dns, issuer='stage-ca'):
    apply({'apiVersion': 'cert-manager.io/v1', 'kind': 'Certificate', 'metadata': {'name': name, 'namespace': ns}, 'spec': {'secretName': name + '-tls', 'dnsNames': dns, 'issuerRef': {'name': issuer}}})
    wait('certificate', name, ns)

def route(name, ns, hostname, backend, port):
    apply({'apiVersion': 'gateway.networking.k8s.io/v1alpha2', 'kind': 'TLSRoute', 'metadata': {'name': name, 'namespace': ns}, 'spec': {'parentRefs': [{'name': 'labweaver-public', 'namespace': 'lw-ingress', 'sectionName': name + '-tls'}], 'hostnames': [hostname], 'rules': [{'backendRefs': [{'name': backend, 'port': port}]}]}})

def public_issuer(ns):
    issuer = get('issuer', 'public-acme', 'lw-ingress')
    token = base64.b64decode(get('secret', 'lw-cloudflare', 'lw-ingress')['data']['api-token']).decode()
    secret('lw-cloudflare', ns, {'api-token': token})
    apply({'apiVersion': issuer['apiVersion'], 'kind': 'Issuer', 'metadata': {'name': 'public-acme', 'namespace': ns, 'annotations': {'labweaver.io/solver-config-sha256': hashlib.sha256(token.encode()).hexdigest()}}, 'spec': issuer['spec']})
    wait('issuer', 'public-acme', ns, timeout='2m')

def public_dns(hostnames):
    token = private_file(config['cloudflareTokenFile']).read_text().strip()
    if '=' in token:
        pairs = dict(line.split('=', 1) for line in token.splitlines() if line and not line.startswith('#') and '=' in line)
        token = pairs['CLOUDFLARE_API_TOKEN'].strip().strip('\"\'')
    if not token or not config.get('acmeEmail'):
        raise ValueError('valid DNS-01 credential and ACME email are required; no TLS downgrade')
    zones = http('https://api.cloudflare.com/client/v4/zones?name=' + urllib.parse.quote(SITE.dns_zone), token=token)
    if not zones.get('success') or len(zones['result']) != 1:
        raise ValueError('exactly one authorized Cloudflare zone is required')
    dns_api = 'https://api.cloudflare.com/client/v4/zones/' + zones['result'][0]['id'] + '/dns_records'
    for hostname in hostnames:
        records = http(dns_api + '?name=' + urllib.parse.quote(hostname), token=token)
        if not records.get('success') or len(records['result']) > 1:
            raise ValueError('ambiguous public DNS record; operator diagnosis required')
        record = {'type': 'A', 'name': hostname, 'content': SITE.public_address, 'ttl': 300, 'proxied': False}
        if records['result']:
            existing = records['result'][0]
            if any(existing.get(k) != v for k, v in record.items()):
                if not http(dns_api + '/' + existing['id'], 'PUT', record, token=token).get('success'):
                    raise ValueError('Cloudflare DNS update failed')
        elif not http(dns_api, 'POST', record, token=token).get('success'):
            raise ValueError('Cloudflare DNS creation failed')
    return token

def public_s3():
    hostname = SITE.s3(STAGE)
    public_dns([hostname])
    public_issuer(NS)
    cert('minio-public', NS, [hostname], 'public-acme')
    gateway = get('gateway', 'labweaver-public', 'lw-ingress')
    if STAGE_ONLY:
        baseline = json.loads((private / ('shared-prerequisites-' + STAGE + '.json')).read_text())['before']
        if gateway['metadata']['uid'] != baseline['gatewayUid']:
            raise ValueError('STOP: shared Gateway identity changed since the read-only preflight')
    listener = {'name': 's3-' + STAGE + '-tls', 'hostname': hostname, 'port': 443, 'protocol': 'TLS', 'tls': {'mode': 'Passthrough'}, 'allowedRoutes': {'namespaces': {'from': 'Selector', 'selector': {'matchLabels': {'kubernetes.io/metadata.name': NS}}}, 'kinds': [{'group': 'gateway.networking.k8s.io', 'kind': 'TLSRoute'}]}}
    previous = next((i for i, item in enumerate(gateway['spec']['listeners']) if item['name'] == listener['name']), None)
    if previous is not None and gateway['spec']['listeners'][previous] != listener:
        raise ValueError('existing stage S3 listener differs; shared listener replacement is forbidden')
    if previous is None:
        patch = [{'op': 'test', 'path': '/metadata/uid', 'value': gateway['metadata']['uid']}, {'op': 'test', 'path': '/metadata/resourceVersion', 'value': gateway['metadata']['resourceVersion']}, {'op': 'add', 'path': '/spec/listeners/-', 'value': listener}]
        kubectl('-n', 'lw-ingress', 'patch', 'gateway', 'labweaver-public', '--type=json', '-p', json.dumps(patch))
    wait('gateway', 'labweaver-public', 'lw-ingress', 'Programmed')
    route('s3-' + STAGE, NS, hostname, 's3-public', 8443)

def directory_client():
    token = http(IDENTITY + '/realms/master/protocol/openid-connect/token', 'POST', {'grant_type': 'password', 'client_id': 'admin-cli', 'username': 'admin', 'password': shared['keycloakAdmin']}, form=True)['access_token']
    admin_url = IDENTITY + '/admin/realms/' + NS
    client_id = 'labweaver-supervisor-directory'
    found = http(admin_url + '/clients?clientId=' + client_id, token=token)
    definition = {'clientId': client_id, 'enabled': True, 'protocol': 'openid-connect', 'publicClient': False, 'serviceAccountsEnabled': True, 'standardFlowEnabled': False, 'directAccessGrantsEnabled': False, 'fullScopeAllowed': False, 'defaultClientScopes': ['basic', 'roles'], 'attributes': {'labweaver-managed-by': 'v3-directory'}, 'protocolMappers': [{'name': 'realm-management-audience', 'protocol': 'openid-connect', 'protocolMapper': 'oidc-audience-mapper', 'config': {'included.client.audience': 'realm-management', 'access.token.claim': 'true'}}]}
    if found:
        if len(found) != 1 or found[0].get('attributes', {}).get('labweaver-managed-by') != 'v3-directory':
            raise ValueError('refusing to adopt an unowned directory client')
        definition['id'] = found[0]['id']
        http(admin_url + '/clients/' + found[0]['id'], 'PUT', definition, token=token)
    else:
        http(admin_url + '/clients', 'POST', definition, token=token)
        found = http(admin_url + '/clients?clientId=' + client_id, token=token)
    identity = found[0]['id']
    available = {scope['name']: scope['id'] for scope in http(admin_url + '/client-scopes', token=token)}
    save(private / ('directory-scopes-' + STAGE + '.json'), bind_default_scopes(http, admin_url, identity, definition['defaultClientScopes'], available, token))
    management = http(admin_url + '/clients?clientId=realm-management', token=token)[0]['id']
    user = http(admin_url + '/clients/' + identity + '/service-account-user', token=token)['id']
    role = http(admin_url + '/clients/' + management + '/roles/view-users', token=token)
    mappings = http(admin_url + '/users/' + user + '/role-mappings/clients/' + management, token=token)
    if any(item['name'] != 'view-users' for item in mappings):
        raise ValueError('directory service account has unexpected management roles')
    http(admin_url + '/users/' + user + '/role-mappings/clients/' + management, 'POST', [role], token=token)
    http(admin_url + '/clients/' + identity + '/scope-mappings/clients/' + management, 'POST', [role], token=token)
    value = {'clientId': client_id, 'id': identity, 'clientSecret': http(admin_url + '/clients/' + identity + '/client-secret', token=token)['value']}
    path = private / ('directory-client-' + STAGE + '.json')
    if path.exists() and json.loads(private_file(path).read_text()) != value:
        raise ValueError('directory identity or credential changed unexpectedly')
    save(path, value)

def stage_authorization():
    # Install the admission fence before granting its corresponding stage identity.
    from jinja2 import Environment, StrictUndefined
    template = (ROOT / 'deploy/ansible/templates/v3-stage-isolation.yaml.j2').read_text()
    # KubeVirt/CDI controllers create virt-launcher/importer Pods in project
    # namespaces; their exact identities are read from the live installation.
    controllers = []
    for ns, deployment in (('kubevirt', 'virt-controller'), ('cdi', 'cdi-deployment')):
        account = get('deployment', deployment, ns)['spec']['template']['spec']['serviceAccountName']
        controllers.append('system:serviceaccount:' + ns + ':' + account)
    workers = [node['name'] for node in SITE.workers if not SITE.is_local(node)]
    if not workers:
        raise ValueError('node administration requires a non-control-plane worker')
    # Only the owner's full bootstrap may install shared node authority. Before
    # that transition, other stages must still verify the original drift fence.
    install_node_ops = STAGE == NODE_ADMIN_STAGE and args.action == 'stage' and not STAGE_ONLY
    node_operations = install_node_ops or get('validatingadmissionpolicy', 'lw-node-admin-evictions') is not None
    if not node_operations and get('validatingadmissionpolicybinding', 'lw-node-admin-evictions'):
        raise ValueError('node eviction admission policy is missing')
    if STAGE == NODE_ADMIN_STAGE:
        for candidate in ('dev', 'test', 'prod'):
            if candidate != STAGE and get('clusterrolebinding', 'lw-' + candidate + '-node-admin'):
                raise ValueError('revoke the previous node-admin binding before transferring authority')
    rendered = Environment(undefined=StrictUndefined).from_string(template).render(
        stage=STAGE, node_admin_stage=NODE_ADMIN_STAGE, managed_workers=workers, node_operations=node_operations,
        project_pod_controllers=controllers)
    # The isolation template carries reservation hold RBAC inside
    # lw-<stage>-reservations. Create it here too: cluster apply runs
    # service-configs, and therefore this function, before the first bootstrap.
    reservations_namespace()
    for obj in yaml.safe_load_all(rendered):
        if not obj:
            continue
        name = obj['metadata']['name']
        if install_node_ops and name == 'lw-node-admin':
            verify_node_fences(kubectl, get, workers[0], NS)
        authority = name in ('lw-node-admin', 'lw-node-admin-labels', 'lw-node-admin-evictions', NS + '-node-admin')
        if install_node_ops or not authority:
            apply(obj)
        if authority or name in ('lw-node-reader', NS + '-node-reader'):
            live = get(obj['kind'], name)
            verify_node_authority(obj, live)
            adoptable(live, obj)
    if STAGE != NODE_ADMIN_STAGE:
        # Only the node-admin stage keeps Node patch rights; others revoke their own binding.
        binding = get('clusterrolebinding', NS + '-node-admin')
        if binding:
            adoptable(binding, binding)
            uri = '/apis/rbac.authorization.k8s.io/v1/clusterrolebindings/' + NS + '-node-admin'
            kubectl('delete', '--raw=' + uri, '-f', '-', data=json.dumps({'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': binding['metadata']['uid']}}).encode())
            kubectl('wait', 'clusterrolebinding/' + NS + '-node-admin', '--for=delete', '--timeout=2m')
    obsolete = get('lease', 'resource-worker', NS)
    if obsolete:
        adoptable(obsolete, obsolete)
        uri = '/apis/coordination.k8s.io/v1/namespaces/' + NS + '/leases/resource-worker'
        kubectl('delete', '--raw=' + uri, '-f', '-', data=json.dumps({'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': obsolete['metadata']['uid']}}).encode())
        kubectl('-n', NS, 'wait', 'lease/resource-worker', '--for=delete', '--timeout=2m')

def headscale_authority():
    return cluster_headscale_key.Bootstrap(
        STAGE, SITE, lock['platform_container_images']['headscale'], private,
        private_file(os.environ['KUBECONFIG']), get, private_file, adoptable)


def remove_bootstrap(kind, name, ns):
    obj = get(kind, name, ns)
    if obj is None:
        return
    adoptable(obj, obj)
    plural = {'HTTPRoute': 'httproutes', 'BackendTLSPolicy': 'backendtlspolicies'}[kind]
    uri = '/apis/gateway.networking.k8s.io/v1/namespaces/' + ns + '/' + plural + '/' + name
    kubectl('delete', '--raw=' + uri, '-f', '-', data=json.dumps({'apiVersion': 'v1', 'kind': 'DeleteOptions', 'preconditions': {'uid': obj['metadata']['uid']}}).encode())
    kubectl('-n', ns, 'wait', kind + '/' + name, '--for=delete', '--timeout=2m')

def alertmanager_trust_bundle():
    """M12 Alertmanager trust: mount the system CA bundle plus every stage
    service CA so the Supervisor receiver can verify the internal TLS endpoint
    (Go reads /etc/ssl/certs/ca-certificates.crt by default). Returns False
    when no stage CA exists yet - on a fresh cluster the operators action runs
    before the stage action creates stage-ca."""
    bundle = Path('/etc/ssl/certs/ca-certificates.crt')
    text = bundle.read_text() if bundle.exists() else ''
    stages = 0
    for stage in ('dev', 'test', 'prod'):
        certificate = get('secret', 'stage-ca', 'lw-' + stage)
        if certificate and certificate.get('data', {}).get('tls.crt'):
            text += base64.b64decode(certificate['data']['tls.crt']).decode()
            stages += 1
    if not stages:
        return False
    secret('lw-alertmanager-trust', 'lw-monitoring', {'ca-bundle.pem': text})
    return True

def alertmanager_configuration():
    """M12 Alertmanager routing (delivery plan 4.2). Every alert fans out to
    the receivers whose deployment inputs exist: webhook URL, SMTP relay and
    one per-stage Supervisor internal-alert receiver authenticated with the
    labweaver-alertmanager Keycloak client. Receivers whose inputs are absent
    are omitted; with no receiver at all the chart default (a single null
    receiver) stays in effect and alerts remain UI-only."""
    receivers, routes = [], []
    webhook = str(config.get('alertmanager_webhook_url') or '').strip()
    if webhook:
        parsed = urllib.parse.urlsplit(webhook)
        if parsed.scheme not in ('http', 'https') or not parsed.hostname:
            raise ValueError('alertmanager_webhook_url must be an http(s) URL')
        receivers.append({'name': 'webhook', 'webhook_configs': [{'url': webhook, 'send_resolved': True}]})
        routes.append({'continue': True, 'receiver': 'webhook'})
    smtp_host = str(config.get('alertmanager_smtp_host') or '').strip()
    if smtp_host:
        recipient = str(config.get('alertmanager_smtp_to') or '').strip()
        sender = str(config.get('alertmanager_smtp_from') or '').strip()
        if not recipient or not sender:
            raise ValueError('alertmanager_smtp_host requires alertmanager_smtp_to and alertmanager_smtp_from')
        port = config.get('alertmanager_smtp_port') or 587
        if not isinstance(port, int) or not 0 < port < 65536:
            raise ValueError('alertmanager_smtp_port must be an integer port')
        email = {'to': recipient, 'from': sender, 'smarthost': smtp_host + ':' + str(port), 'send_resolved': True}
        username = str(config.get('alertmanager_smtp_username') or '').strip()
        password_file = config.get('alertmanager_smtp_password_file')
        password = private_file(password_file).read_text().strip() if password_file else ''
        if username and password and not username.startswith('PLACEHOLDER'):
            email['auth_username'] = username
            email['auth_password'] = password
        receivers.append({'name': 'email', 'email_configs': [email]})
        routes.append({'continue': True, 'receiver': 'email'})
    for stage in ('dev', 'test', 'prod'):
        clients_path = private / ('v3-' + stage + '-clients.json')
        if not clients_path.exists():
            continue
        client_secret = json.loads(private_file(clients_path).read_text()).get('labweaver-alertmanager')
        if not client_secret:
            continue
        receivers.append({'name': 'supervisor-' + stage, 'http_config': {
            'url': 'https://supervisor-service.lw-' + stage + '.svc:8443/internal/v1/alerts',
            'oauth2': {'token_url': IDENTITY + '/realms/lw-' + stage + '/protocol/openid-connect/token',
                       'client_id': 'labweaver-alertmanager', 'client_secret': client_secret}}})
        routes.append({'continue': True, 'receiver': 'supervisor-' + stage})
    if not receivers:
        return {'route': {'group_by': ['alertname'], 'receiver': 'null'}, 'receivers': [{'name': 'null'}]}
    return {'route': {'group_by': ['alertname', 'namespace'], 'group_wait': '30s', 'group_interval': '5m',
                      'repeat_interval': '12h', 'receiver': receivers[0]['name'], 'routes': routes},
            'receivers': receivers}

def entry_target(key):
    if key == 'keycloak':
        return 'lw-identity', 'keycloak', 8443
    return 'lw-' + key, 'access-gateway', 8444

def entry_vips(keys):
    """M12 public-entry VIPs (plan 4.3): the fixed MetalLB addresses the haproxy
    public entry SNI-dispatches portal and Keycloak traffic to. Deployment
    inputs; validated here so a typo fails before any object is written."""
    gateways = config.get('accessGatewayVip')
    keycloak = config.get('keycloakVip')
    if not isinstance(gateways, dict) or keycloak is None:
        raise ValueError('the ingress action requires accessGatewayVip (map of stage to IP) and keycloakVip (IP)')
    vips = {}
    for stage in PORTALS:
        try:
            vips[stage] = str(ipaddress.IPv4Address(str(gateways[stage])))
        except (KeyError, ValueError):
            raise ValueError('accessGatewayVip.' + stage + ' must be an IPv4 address')
    try:
        vips['keycloak'] = str(ipaddress.IPv4Address(str(keycloak)))
    except ValueError:
        raise ValueError('keycloakVip must be an IPv4 address')
    values = list(vips.values())
    if len(set(values)) != len(values) or config['gatewayVip'] in values:
        raise ValueError('entry VIPs must be distinct from each other and from gatewayVip')
    if not keys:
        return vips
    # Include pending MetalLB requests as well as assignments. Only the
    # managed Service for this exact VIP may already own it on a re-run.
    owners = {}
    for key in keys:
        ns, app, _ = entry_target(key)
        owners[ns, app + '-public'] = vips[key]
    for service in json.loads(kubectl('get', 'svc', '-A', '-o', 'json'))['items']:
        meta, spec = service['metadata'], service['spec']
        owner = (meta['namespace'], meta['name'])
        requested = meta.get('annotations', {}).get('metallb.io/loadBalancerIPs', '')
        external = {ip.strip() for ip in requested.split(',') if ip.strip()}
        external.update(spec.get('externalIPs', []))
        if spec.get('loadBalancerIP'):
            external.add(spec['loadBalancerIP'])
        external.update(item['ip'] for item in service.get('status', {}).get('loadBalancer', {}).get('ingress', []) if 'ip' in item)
        if owner in owners:
            adoptable(service, service)
            if spec['type'] != 'LoadBalancer' or external != {owners[owner]}:
                raise ValueError('refusing to repurpose entry Service ' + '/'.join(owner))
        elif external.intersection(owners.values()):
            raise ValueError('service ' + '/'.join(owner) + ' already uses an entry VIP')
    return vips

def entry_service(key, vip, source, prepare):
    ns, app, port = entry_target(key)
    # The retained HAProxy runs in the control-plane host network, not as
    # a Cilium Pod endpoint. Cilium policyCIDRMatchMode=nodes is required.
    cidr = source + '/32'
    selector = {'app': app}
    policy = {'podSelector': {'matchLabels': selector}, 'policyTypes': ['Ingress'],
              'ingress': [{'from': [{'ipBlock': {'cidr': cidr}}], 'ports': [{'port': port, 'protocol': 'TCP'}]}]}
    # Local prevents external SNAT. Cilium still routes connections from
    # the entry node to the workers via the internal Cluster policy.
    name = app + '-public'
    spec = {'type': 'LoadBalancer', 'selector': selector, 'allocateLoadBalancerNodePorts': False,
            'externalTrafficPolicy': 'Local', 'internalTrafficPolicy': 'Cluster',
            'loadBalancerSourceRanges': [cidr],
            'ports': [{'name': 'https', 'port': 443, 'targetPort': port, 'protocol': 'TCP'}]}
    service = get('service', name, ns)
    allowed = get('networkpolicy', 'public-entry-source', ns)
    if service:
        adoptable(service, service)
    if allowed:
        adoptable(allowed, allowed)
        if allowed['spec'] != policy:
            raise ValueError('refusing to replace a divergent entry source policy in ' + ns)
    if prepare:
        if service and (service['spec'].get('selector') != selector or
                        [(p['port'], p['targetPort']) for p in service['spec']['ports']] != [(443, port)]):
            raise ValueError('unexpected public Service selector or port in ' + ns)
        # Setting allocateLoadBalancerNodePorts=false alone does not remove a
        # previously assigned forwarding port. Leave the health port to K8s.
        if not service or any(service['spec'].get(k) != v for k, v in spec.items()):
            apply({'apiVersion': 'v1', 'kind': 'Service',
                   'metadata': {'name': name, 'namespace': ns, 'annotations': {'metallb.io/loadBalancerIPs': vip}},
                   'spec': {**spec, 'ports': [{**spec['ports'][0], 'nodePort': 0}]}})
            kubectl('-n', ns, 'wait', 'service/' + name, '--for=jsonpath={.status.loadBalancer.ingress[0].ip}=' + vip, '--timeout=2m')
            service = get('service', name, ns)
        if not allowed:
            apply({'apiVersion': 'networking.k8s.io/v1', 'kind': 'NetworkPolicy',
                   'metadata': {'name': 'public-entry-source', 'namespace': ns}, 'spec': policy})
            allowed = get('networkpolicy', 'public-entry-source', ns)
    if (not service or any(service['spec'].get(k) != v for k, v in spec.items())
            or service['metadata'].get('annotations', {}).get('metallb.io/loadBalancerIPs') != vip
            or not allowed or allowed['spec'] != policy
            or not any(i.get('ip') == vip for i in service.get('status', {}).get('loadBalancer', {}).get('ingress', []))):
        raise ValueError('entry VIP or source policy not ready: ' + ns + '/' + name)

def entry_handshake(host, vip, source, proxy):
    # The preflight must take the same path as HAProxy. A non-node client
    # distinguishes a gateway trusting the TCP peer from one trusting the
    # unverified address in the preamble. No cookies or identity grants.
    with socket.create_connection(
            (vip, 443), timeout=5,
            source_address=entry.preflight_source(vip, SITE.gateway_vip, source, proxy)) as stream:
        if proxy:
            stream.sendall(b'\r\n\r\n\0\r\nQUIT\n\x21\x11\x00\x0c' + socket.inet_aton('192.0.2.1')
                           + socket.inet_aton(source) + b'\xc0\x00\x01\xbb')
        with ssl.create_default_context().wrap_socket(stream, server_hostname=host) as tls:
            if host != SITE.keycloak:
                tls.sendall(('GET /readyz HTTP/1.1\r\nHost: ' + host + '\r\nConnection: close\r\n\r\n').encode())
                with tls.makefile('rb') as response:
                    if response.readline(256).split()[1:2] != [b'200']:
                        raise ValueError('portal readiness preflight failed: ' + host)

def public_entry():
    keycloak_action = args.action in identity_entry.ACTIONS
    name = entry.ENTRY
    cm = get('configmap', name, name)
    daemon = get('daemonset', name, name)
    for obj in (cm, daemon):
        if not obj:
            raise ValueError('the retained public entry ConfigMap and DaemonSet are required')
        adoptable(obj, obj)
        retained = [t for t in receipt.get('retainedObjects', []) if t['kind'] == obj['kind']
                    and t.get('namespace') == name and t['name'] == name]
        if retained and not any(t['uid'] == obj['metadata']['uid'] for t in retained):
            raise ValueError('retained public entry identity changed')
    if args.action == 'entry-inspect':
        print(entry.revision(cm))
        return
    initial = args.action == 'ingress'
    if initial and cm['metadata'].get('annotations', {}).get('labweaver.io/managed-by') == 'v3-bootstrap':
        # Routine DNS/Gateway reconciliation must never change live SNI routing.
        return
    if initial and get('gateway', 'labweaver-public', 'lw-ingress'):
        raise ValueError('refusing to initialize over an existing public Gateway')
    source = str(ipaddress.IPv4Address(SITE.local_node['address']))
    previous = cm['data']['haproxy.cfg']
    if initial:
        # On first bootstrap the identity and business Deployments do not
        # exist yet. Only the retained listener may be adopted, never created.
        vips = entry_vips((STAGE, 'keycloak'))
        text = entry.template(SITE, vips, source, ())
    elif keycloak_action:
        vips = entry_vips(('keycloak',))
        entry.current(cm, SITE, vips, source, args.entry_revision)
        text = previous
    else:
        requested = config.get('publicEntryProxyStages')
        if 'publicEntryProxyStages' in config and requested is None:
            raise ValueError('publicEntryProxyStages must be a list')
        # Validate the entire SNI table before touching even an inactive VIP.
        vips = entry_vips((STAGE,) if args.action == 'entry-prepare' else ())
        current, selected, text = entry.plan(cm, SITE, vips, source, STAGE, args.action, requested, args.entry_revision)
        if args.action == 'entry-switch' and current == selected and text == previous:
            return
    pod = entry.active_pod(daemon, SITE, kubectl)
    if get('configmap', 'cilium-config', 'kube-system')['data'].get('policy-cidr-match-mode') != 'nodes':
        raise ValueError('public entry requires node CIDR policies')
    exec_entry = ('-n', name, 'exec', '-i', pod['name'], '-c', 'haproxy', '--', 'sh', '-ec')
    kubectl(*exec_entry, r'''
        test "$(cat /proc/1/comm)" = haproxy
        tr '\000' '\n' </proc/1/cmdline | grep -Eq '^-Ws?$'
        cfg=/usr/local/etc/haproxy/haproxy.cfg
        test "$(sha256sum "$cfg" | cut -d' ' -f1)" = "$1"
        haproxy -c -f "$cfg"
        if [ "$1" = "$2" ]; then exit 0; fi
        f=$(mktemp)
        trap 'rm -f "$f"' EXIT
        cat >"$f"
        haproxy -c -f "$f"
    ''', 'check', entry.digest(previous), entry.digest(text), data=text.encode() if text != previous else None)

    def unchanged():
        now = get('daemonset', name, name)
        if (entry.revision(get('configmap', name, name)) != entry.revision(cm)
                or now['metadata']['uid'] != daemon['metadata']['uid']
                or now['metadata']['generation'] != daemon['metadata']['generation']
                or entry.active_pod(now, SITE, kubectl)['uid'] != pod['uid']):
            raise ValueError('entry identity or configuration changed during preflight')

    if keycloak_action:
        identity_entry.reconcile(args.action, args.keycloak_revision, args.identity_revision, SITE, vips['keycloak'],
                                 identity_workload.layouts(SITE, lock, run), get, kubectl, unchanged)
        return
    if initial:
        unchanged()
        for key in (STAGE, 'keycloak'):
            entry_service(key, vips[key], source, True)
        identity_entry.bootstrap_fence(get, kubectl, source)
    elif len(selected) < len(current):
        # Never depend on the failing PROXY listener for recovery.
        entry_handshake(SITE.portal(STAGE), SITE.gateway_vip, source, False)
    else:
        if args.action in ('entry-check', 'entry-switch'):
            identity_entry.require_ready(get, kubectl, SITE, vips['keycloak'], identity_workload.layouts(SITE, lock, run))
        if STAGE in selected and STAGE not in current:
            entry_handshake(SITE.portal(STAGE), SITE.gateway_vip, source, False)
        for stage in selected:
            ns = 'lw-' + stage
            entry.check_policy(get('networkpolicy', 'stage-services', ns),
                               get('ciliumnetworkpolicy', 'gateway-public-proxy-v2', ns))
            kubectl('-n', ns, 'rollout', 'status', 'deployment/access-gateway', '--timeout=1m')
            prepare = args.action == 'entry-prepare' and stage == STAGE
            if prepare:
                unchanged()
            entry_service(stage, vips[stage], source, prepare)
            entry_handshake(SITE.portal(stage), vips[stage], source, True)
    unchanged()
    if args.action in ('entry-prepare', 'entry-check'):
        print(entry.revision(cm))
        return

    def patch(observed, changes):
        result = kubectl('-n', name, 'patch', 'configmap', name, '--type=json', '--patch-file=/dev/stdin', '-o', 'json',
                         data=json.dumps(entry.patch(observed, changes)).encode())
        return json.loads(result)

    def reload(target):
        kubectl(*exec_entry, r'''
            cfg=/usr/local/etc/haproxy/haproxy.cfg
            for i in $(seq 1 150); do
                if [ "$(sha256sum "$cfg" | cut -d' ' -f1)" = "$1" ]; then
                    haproxy -c -f "$cfg"
                    old=$(cat /proc/1/task/1/children)
                    kill -USR2 1
                    for j in $(seq 1 10); do
                        sleep 1
                        for pid in $(cat /proc/1/task/1/children); do
                            case " $old " in *" $pid "*) continue;; esac
                            test "$(cat /proc/$pid/comm)" = haproxy && exit 0
                        done
                    done
                    exit 1
                fi
                sleep 1
            done
            exit 1
        ''', 'reload', entry.digest(target))

    # Patch and compensate with the exact versions returned by the API.
    # Never re-fetch a fresh resourceVersion to overwrite a concurrent edit.
    change = {'op': 'replace', 'path': '/data/haproxy.cfg', 'value': text}
    written = patch(cm, [change]) if text != previous else cm
    try:
        if text != previous:
            reload(text)
            if not initial:
                entry_handshake(SITE.portal(STAGE), source, source, False)
        annotations = {**written['metadata'].get('annotations', {}), entry.RELOADED: entry.digest(text),
                       'labweaver.io/managed-by': 'v3-bootstrap'}
        confirmed = patch(written, [{'op': 'add', 'path': '/metadata/annotations', 'value': annotations}])
    except (RuntimeError, ValueError, OSError):
        if text != previous:
            patch(written, [{**change, 'value': previous}])
            reload(previous)
        raise
    print(entry.revision(confirmed))

# Production apply/promote starts with s3, then service-configs: both
# require the ready relay. Full bootstrap may maintain a recognized, healthy
# legacy identity without authorizing its release or silently upgrading it.
# Isolated dev/test stages and portal recovery remain independent.
if ((STAGE == 'prod' and args.action in ('s3', 'stage', 'service-configs', 'verify'))
        or (args.action in ('prepare', 'ingress', 'identity') and get('deployment', 'keycloak', 'lw-identity'))):
    vips = entry_vips(())
    cm = get('configmap', entry.ENTRY, entry.ENTRY)
    if not cm:
        raise ValueError('missing public entry; refusing an unprotected release')
    adoptable(cm, cm)
    daemon = get('daemonset', entry.ENTRY, entry.ENTRY)
    if not daemon:
        raise ValueError('missing public entry controller')
    adoptable(daemon, daemon)
    entry.active_pod(daemon, SITE, kubectl)
    entry.current(cm, SITE, vips, SITE.local_node['address'], entry.revision(cm))
    identity_entry.require_ready(get, kubectl, SITE, vips['keycloak'], identity_workload.layouts(SITE, lock, run),
                                 preserve_legacy=args.action in ('prepare', 'ingress', 'identity', 'stage', 'verify'))

if args.action == 'cri-restart':
    from cluster_cri_restart import restart_cri
    restart_cri(kubectl, get, run, private, receipt, SITE.node(args.node), SITE.registry)

elif args.action in ('prepare', 'prepare-stage'):
    kubectl('get', '--raw=/readyz')
    nodes = json.loads(kubectl('get', 'nodes', '-o', 'json'))['items']
    if len(nodes) != len(SITE.nodes) or not all(any(c['type'] == 'Ready' and c['status'] == 'True' for c in n['status']['conditions']) for n in nodes):
        raise ValueError('every deployment-site node must be Ready')
    names = {o['metadata']['name'] for o in json.loads(kubectl('get', 'namespaces', '-o', 'json'))['items']}
    forbidden = {'labweaver-system', 'labweaver-data', 'labweaver-demo', 'labweaver-evaluation', 'labweaver-build', 'labweaver-llm', 'labweaver-gpu-license', 'keycloak-system', 'harbor'}
    if names & forbidden or any(n.startswith('lw-env-') for n in names):
        raise ValueError('old business namespaces remain; bootstrap never deletes them')
    for name in ('cert-manager', 'cilium-operator', 'coredns'):
        ns = 'cert-manager' if name == 'cert-manager' else 'kube-system'
        kubectl('-n', ns, 'rollout', 'status', 'deployment/' + name, '--timeout=2m')
    if args.action == 'prepare-stage':
        from cluster_stage_bootstrap import check_shared
        check_shared(kubectl, get, run, save, private, lock, config, STAGE)
        namespace(NS, STAGE)
        public_dns([SITE.portal(STAGE)])
    else:
        namespace(NS, STAGE)
        for ns in ('lw-ingress', 'lw-registry', 'lw-identity', 'lw-monitoring'):
            namespace(ns)

elif args.action == 'runtimeclass':
    # Keep all other KubeVirt configuration, adopting only the recorded KubeVirt UID.
    virt = json.loads(kubectl('get', 'kubevirt', '-A', '-o', 'json'))['items']
    if len(virt) != 1:
        raise ValueError('one inventoried KubeVirt installation is required')
    current = virt[0]
    adoptable(current, current)
    permitted = current['spec'].setdefault('configuration', {}).setdefault('permittedHostDevices', {}).setdefault('pciHostDevices', [])
    entry = {'pciVendorSelector': '10DE:1DB5', 'resourceName': 'nvidia.com/Tesla_V100', 'externalResourceProvider': False}
    existing = next((d for d in permitted if d['resourceName'] == entry['resourceName']), None)
    if existing is not None and existing != entry:
        raise ValueError('existing V100 hostDevice configuration differs from the authorized mapping')
    if existing is None:
        permitted.append(entry)
    # KubeVirt 1.8 requires explicit gates for PCI passthrough and PVC-backed shared directories.
    developer = current['spec']['configuration'].setdefault('developerConfiguration', {})
    gates = developer.setdefault('featureGates', [])
    for gate in ('HostDevices', 'EnableVirtioFsStorageVolumes'):
        if gate in developer.get('disabledFeatureGates', []):
            raise ValueError(f'required KubeVirt feature gate is explicitly disabled: {gate}')
        if gate not in gates:
            gates.append(gate)
    apply({'apiVersion': current['apiVersion'], 'kind': current['kind'], 'metadata': {'name': current['metadata']['name'], 'namespace': current['metadata']['namespace']}, 'spec': current['spec']})
    from cluster_platform import runtimeclasses, node_labels
    runtimeclasses(apply)
    facts = json.loads(private_file(args.facts).read_text())
    save(private / 'node-runtime-labels.json', node_labels(kubectl, receipt, facts))

elif args.action == 'data-disk':
    from cluster_platform import data_disk
    data_disk(apply, SITE, get, kubectl)

elif args.action == 'rawfile':
    from cluster_platform import rawfile
    rawfile(lock, private, download, run, save, namespace, helm, apply, SITE)

elif args.action == 'docker-mirror':
    from cluster_platform import docker_mirror
    docker_mirror(lock, apply, kubectl, SITE)

elif args.action == 'backup':
    # M12 backup infrastructure (plan 4.4): the lw-backup namespace, its
    # local-path repository volume pinned to backupNodeAddress, the encrypted
    # restic password and the daily full-backup CronJob; the offsite copy
    # CronJob appears only with the offsite deployment inputs. Database
    # backups stay with CNPG/Barman - this action never touches them.
    cluster_backup.backup(apply, namespace, secret, credentials, lock, config, SITE, private_file)

elif args.action == 'artifact-restore':
    images = cluster_backup.artifact_images(lock, REGISTRY, ROOT / '.tmp/cluster' / STAGE / 'digests.json')
    cluster_backup.restore_artifact(STAGE, private_file(args.artifact_request), config, SITE, images, get, kubectl)

elif args.action == 'cilium':
    cilium = lock['cilium']
    releases = json.loads(run(['helm', 'list', '-n', 'kube-system', '-o', 'json']))
    if not any(r['name'] == 'cilium' and r['chart'] == 'cilium-' + cilium['chart'] for r in releases):
        raise ValueError('only the existing locked Cilium release may be changed')
    values = yaml.safe_load(run(['helm', 'get', 'values', 'cilium', '-n', 'kube-system', '-o', 'yaml'])) or {}
    # Explicit values on top of the retained release: node CIDR matching; never rename
    # other CNI configs (Multus/Kube-OVN are secondary); restart agents one node at a time.
    desired = {'policyCIDRMatchMode': ['nodes'], 'cni.exclusive': False, 'updateStrategy.rollingUpdate.maxUnavailable': 1}
    def current(key):
        node = values
        for part in key.split('.'):
            if not isinstance(node, dict) or part not in node:
                return None
            node = node[part]
        return node
    previous = {key: current(key) for key in desired}
    chart = download(cilium['chart_url'], cilium['chart_sha256'], 'cilium.tgz')
    def upgrade(overrides):
        argv = ['helm', 'upgrade', 'cilium', str(chart), '-n', 'kube-system', '--reuse-values', '--wait', '--timeout', '10m']
        for key, value in overrides.items():
            argv += ['--set-json', key + '=' + json.dumps(value)]
        run(argv)
        kubectl('-n', 'kube-system', 'rollout', 'restart', 'daemonset/cilium')
        kubectl('-n', 'kube-system', 'rollout', 'status', 'daemonset/cilium', '--timeout=15m')
    try:
        if previous != desired:
            upgrade(desired)
        agents = json.loads(kubectl('-n', 'kube-system', 'get', 'pods', '-l', 'k8s-app=cilium', '-o', 'json'))['items']
        if len(agents) != len(SITE.nodes):
            raise ValueError('a Cilium agent is required on every deployment-site node')
        for agent in agents:
            until = time.monotonic() + 120
            while True:
                try:
                    status = kubectl('-n', 'kube-system', 'exec', agent['metadata']['name'], '--', 'cilium-health', 'status', '--probe').decode()
                    if 'unreachable' in status.lower():
                        raise RuntimeError('Cilium connectivity probe reports unreachable nodes')
                    break
                except RuntimeError:
                    if time.monotonic() >= until:
                        raise
                    time.sleep(3)
            save(private / ('cilium-connectivity-' + agent['spec']['nodeName'] + '.json'), {'podUid': agent['metadata']['uid'], 'status': status})
        config = get('configmap', 'cilium-config', 'kube-system')['data']
        if config.get('policy-cidr-match-mode') != 'nodes' or config.get('cni-exclusive') != 'false':
            raise ValueError('Cilium node CIDR matching or non-exclusive CNI did not activate')
    except Exception:
        if previous != desired:
            upgrade(previous)
        raise

elif args.action == 'barman-operator':
    if STAGE not in cluster_barman.STAGES:
        raise ValueError('Barman is only used by the test and prod stages')
    cluster_barman.install_plugin(lock, download, helm, get)

elif args.action == 'barman-supervise':
    cluster_barman.require_plugin(lock, get)
    cluster_barman.supervise_prod(str(args.source_uid), args.source_resource_version, config, SITE, private, get, kubectl)

elif args.action == 'barman-test':
    # Upgrade an existing stage without reconciling unrelated foundation
    # releases, OIDC, roles or service credentials. A normal Helm upgrade
    # preserves these fields via the archive annotation.
    cluster_barman.require_plugin(lock, get)
    source = get(cluster_barman.CLUSTER, cluster_barman.DATABASE, NS)
    if not source or source['metadata']['uid'] != str(args.source_uid):
        raise ValueError('test database UID mismatch')
    stage_ca = get('configmap', 'stage-ca', NS)['data']['ca.crt']
    cluster_barman.prepare_archive(STAGE, source, config, SITE, lock, stage_ca, private, credentials,
                                   get, apply, cert, secret, kubectl, download, save)
    if args.enable_wal:
        cluster_barman.enable_test_archive(str(args.source_uid), lock, get, kubectl)
        cluster_barman.schedule_backups(STAGE, str(args.source_uid), lock, get, kubectl, apply)

elif args.action == 'operators':
    cnpg = lock['high_availability']['cnpg']
    chart = download(cnpg['chart_url'], cnpg['chart_sha256'], 'cnpg.tgz')
    namespace('cnpg-system')
    helm('cnpg', chart, 'cnpg-system', {'image': {'repository': cnpg['image'].split('@')[0].rsplit(':', 1)[0], 'tag': cnpg['version'], 'digest': cnpg['image'].split('@')[1]}})
    if STAGE in cluster_barman.STAGES:
        cluster_barman.install_plugin(lock, download, helm, get)
    monitoring = lock['cluster_tooling']['prometheus']
    chart = download(monitoring['chart_url'], monitoring['chart_sha256'], 'prometheus.tgz')
    def pinned_image(key):
        repository, digest = monitoring['images'][key].split('@')
        registry, repository = repository.split('/', 1)
        return {'registry': registry, 'repository': repository, 'sha': digest.removeprefix('sha256:')}
    operator_values = {'image': pinned_image('operator'), 'prometheusConfigReloader': {'image': pinned_image('reloader')}, 'admissionWebhooks': {'deployment': {'image': pinned_image('admission')}, 'certManager': {'enabled': True}, 'patch': {'enabled': False}}}
    alertmanager_spec = {'image': pinned_image('alertmanager')}
    if alertmanager_trust_bundle():
        # Go reads /etc/ssl/certs/ca-certificates.crt by default; mounting the
        # system bundle plus the stage service CAs there lets Alertmanager
        # verify the Supervisor internal endpoint without extra config.
        alertmanager_spec['volumes'] = [{'name': 'lw-trust', 'secret': {'secretName': 'lw-alertmanager-trust'}}]
        alertmanager_spec['volumeMounts'] = [{'name': 'lw-trust', 'mountPath': '/etc/ssl/certs/ca-certificates.crt', 'subPath': 'ca-bundle.pem', 'readOnly': True}]
    monitoring_values = {
        'crds': {'upgradeJob': {'enabled': False}},
        'prometheusOperator': operator_values,
        'prometheus': {'prometheusSpec': {'image': pinned_image('prometheus'), 'retention': '7d', 'storageSpec': {'volumeClaimTemplate': {'spec': {'storageClassName': 'local-path', 'accessModes': ['ReadWriteOnce'], 'resources': {'requests': {'storage': '20Gi'}}}}}}},
        'alertmanager': {'alertmanagerSpec': alertmanager_spec, 'config': alertmanager_configuration()},
        'prometheus-node-exporter': {'image': {**{k: v for k, v in pinned_image('node_exporter').items() if k != 'sha'}, 'digest': monitoring['images']['node_exporter'].split('@')[1]}},
        'kube-state-metrics': {'image': {**pinned_image('kube_state_metrics'), 'sha': monitoring['images']['kube_state_metrics'].split('@')[1]}},
        'grafana': {'enabled': False},
    }
    # Rules call the admission webhook. Install its serving certificate/operator
    # first on a fresh cluster, then enable the rules without weakening admission.
    if get('deployment', 'monitoring-kube-prometheus-operator', 'lw-monitoring') is None:
        helm('monitoring', chart, 'lw-monitoring', {**monitoring_values, 'defaultRules': {'create': False}})
    helm('monitoring', chart, 'lw-monitoring', monitoring_values)
    # M12 platform alerts and the Kueue scrape target: shared objects applied
    # idempotently on every operators run (the apply helper fences divergence).
    apply(yaml.safe_load((ROOT / 'deploy/monitoring/lw-platform-rules.yaml').read_text()))
    apply({'apiVersion': 'monitoring.coreos.com/v1', 'kind': 'ServiceMonitor', 'metadata': {'name': 'lw-kueue', 'namespace': 'kueue-system'}, 'spec': {'selector': {'matchLabels': {'control-plane': 'controller-manager'}}, 'endpoints': [{'port': 'https', 'scheme': 'https', 'path': '/metrics', 'tlsConfig': {'insecureSkipVerify': True}}]}})

elif args.action in ENTRY_ACTIONS:
    public_entry()
    # Inspection and preview stdout carry an approval token, not a step receipt.
    raise SystemExit(0)

elif args.action == 'ingress':
    public_entry()
    token = public_dns(SITE.public_hostnames())
    # Namespaced issuer credentials must live beside the Issuer.
    secret('lw-cloudflare', 'lw-ingress', {'api-token': token})
    apply({'apiVersion': 'cert-manager.io/v1', 'kind': 'Issuer', 'metadata': {'name': 'public-acme', 'namespace': 'lw-ingress'}, 'spec': {'acme': {'email': config['acmeEmail'], 'server': 'https://acme-v02.api.letsencrypt.org/directory', 'privateKeySecretRef': {'name': 'public-acme-account'}, 'solvers': [{'dns01': {'cloudflare': {'apiTokenSecretRef': {'name': 'lw-cloudflare', 'key': 'api-token'}}}}]}}})
    listeners = [{'name': 'http', 'port': 80, 'protocol': 'HTTP', 'allowedRoutes': {'namespaces': {'from': 'Same'}}}]
    hosts = SITE.gateway_hosts()
    for name, hostname in hosts.items():
        listeners.append({'name': name, 'hostname': hostname, 'port': 443, 'protocol': 'TLS', 'tls': {'mode': 'Passthrough'}, 'allowedRoutes': {'namespaces': {'from': 'All'}, 'kinds': [{'group': 'gateway.networking.k8s.io', 'kind': 'TLSRoute'}]}})
    previous = get('gateway', 'labweaver-public', 'lw-ingress')
    if previous:
        # s3-* stage listeners and the showcase static-tls listener are
        # CAS-managed outside this rebuild (public_s3 / showcase.py) and
        # must survive it byte-for-byte.
        listeners.extend(item for item in previous['spec']['listeners'] if item['name'].startswith(('s3-', 'static-')))
    apply({'apiVersion': 'gateway.networking.k8s.io/v1', 'kind': 'Gateway', 'metadata': {'name': 'labweaver-public', 'namespace': 'lw-ingress'}, 'spec': {'gatewayClassName': 'cilium', 'infrastructure': {'annotations': {'metallb.io/loadBalancerIPs': config['gatewayVip']}}, 'listeners': listeners}})
    wait('gateway', 'labweaver-public', 'lw-ingress', 'Programmed')
    apply({'apiVersion': 'gateway.networking.k8s.io/v1', 'kind': 'HTTPRoute', 'metadata': {'name': 'https-redirect', 'namespace': 'lw-ingress'}, 'spec': {'parentRefs': [{'name': 'labweaver-public', 'sectionName': 'http'}], 'rules': [{'filters': [{'type': 'RequestRedirect', 'requestRedirect': {'scheme': 'https', 'port': 443, 'statusCode': 301}}]}]}})

elif args.action == 'harbor':
    harbor = lock['harbor']
    chart = download(lock['cluster_tooling']['harbor_chart_url'], harbor['chart_archive_sha256'], 'harbor.tgz')
    public_issuer('lw-registry')
    cert('harbor-public', 'lw-registry', [REGISTRY], 'public-acme')
    values = {'expose': {'type': 'clusterIP', 'tls': {'enabled': True, 'certSource': 'secret', 'secret': {'secretName': 'harbor-public-tls'}}}, 'externalURL': 'https://' + REGISTRY, 'harborAdminPassword': shared['harborAdmin'], 'secretKey': shared['harborSecretKey'], 'persistence': {'persistentVolumeClaim': {key: {'storageClass': 'nfs-rwx' if key in ('registry', 'trivy') else 'local-path', 'accessMode': 'ReadWriteMany' if key in ('registry', 'trivy') else 'ReadWriteOnce'} for key in ('registry', 'trivy', 'database', 'redis', 'jobservice')}}, 'notary': {'enabled': False}}
    # The existing role's reviewed upstream component identities remain the sole image pins.
    paths = {'nginx': ('nginx',), 'portal': ('portal',), 'core': ('core',), 'jobservice': ('jobservice',), 'registry': ('registry', 'registry'), 'registryctl': ('registry', 'controller'), 'trivy': ('trivy',), 'database': ('database', 'internal'), 'redis': ('redis', 'internal'), 'exporter': ('exporter',)}
    image_names = {'nginx': 'nginx-photon', 'portal': 'harbor-portal', 'core': 'harbor-core', 'jobservice': 'harbor-jobservice', 'registry': 'registry-photon', 'registryctl': 'harbor-registryctl', 'trivy': 'trivy-adapter-photon', 'database': 'harbor-db', 'redis': 'redis-photon', 'exporter': 'harbor-exporter'}
    for key, path in paths.items():
        target = values
        for part in path:
            target = target.setdefault(part, {})
        target['image'] = {'repository': 'goharbor/' + image_names[key], 'tag': 'v' + harbor['app'] + '@' + harbor['images'][key]}
    vendored = ROOT / 'deploy/helm/labweaver-foundation/charts/harbor-1.19.1.tgz'
    if hashlib.sha256(vendored.read_bytes()).hexdigest() != harbor['chart_archive_sha256'].removeprefix('sha256:'):
        raise ValueError('vendored Harbor dependency differs from versions.lock.yml')
    helm('harbor', ROOT / 'deploy/helm/labweaver-foundation', 'lw-registry', {'postgres': {'enabled': False}, 'minio': {'enabled': False}, 'identity': {'enabled': False}, 'registry': {'enabled': True, **values}})
    remove_bootstrap('HTTPRoute', 'harbor', 'lw-registry')
    remove_bootstrap('BackendTLSPolicy', 'harbor', 'lw-registry')
    route('harbor', 'lw-registry', REGISTRY, 'harbor', 443)
    # Wait for the HTTPS route and discovery, not merely Running Pods.
    until = time.monotonic() + 180
    while True:
        try:
            http('https://' + REGISTRY + '/api/v2.0/systeminfo')
            break
        except (urllib.error.URLError, TimeoutError):
            if time.monotonic() >= until:
                raise
            time.sleep(3)
    # The pinned chart enables the supported adapters in Core; it has no values
    # to create registry endpoints/projects. Harbor API v2.0 owns those objects.
    admin = ('admin', shared['harborAdmin'])
    api = 'https://' + REGISTRY + '/api/v2.0/'
    projects = http(api + 'projects?name=labweaver', basic=admin) or []
    if not any(p['name'] == 'labweaver' for p in projects):
        http(api + 'projects', 'POST', {'project_name': 'labweaver', 'metadata': {'public': 'false'}}, basic=admin)

    def find_record(path, name):
        return next((item for item in http(path + '?name=' + name, basic=admin) or [] if item['name'] == name), None)

    for upstream, project in sorted(SITE.harbor_proxy_projects.items()):
        provider, url = HARBOR_PROXY_UPSTREAMS[upstream]
        endpoint_name = 'labweaver-' + project
        endpoint = find_record(api + 'registries', endpoint_name)
        if endpoint is None:
            http(api + 'registries', 'POST', {'name': endpoint_name, 'type': provider, 'url': url, 'insecure': False}, basic=admin)
            endpoint = find_record(api + 'registries', endpoint_name)
        if (endpoint is None or endpoint['type'] != provider or endpoint['url'].rstrip('/') != url
                or endpoint.get('insecure') or endpoint.get('ca_certificate')
                or any((endpoint.get('credential') or {}).get(key) for key in ('access_key', 'access_secret'))):
            raise ValueError('Harbor proxy endpoint identity or trust differs: ' + endpoint_name)
        existing = find_record(api + 'projects', project)
        if existing is None:
            http(api + 'projects', 'POST', {'project_name': project, 'registry_id': endpoint['id'], 'metadata': {'public': 'false'}}, basic=admin)
        elif existing.get('registry_id') != endpoint['id'] or (existing.get('metadata') or {}).get('public') != 'false':
            raise ValueError('Harbor proxy project is not private or is bound to another endpoint: ' + project)
    robot_file = private / 'v3-registry-robot.json'
    business_access = {'kind': 'project', 'namespace': 'labweaver', 'access': [{'resource': 'repository', 'action': 'pull'}, {'resource': 'repository', 'action': 'push'}]}
    mirror_names = {'harbor-proxy-' + upstream for upstream in HARBOR_PROXY_UPSTREAMS}
    mirror_access = [{'kind': 'project', 'namespace': project, 'access': [{'resource': 'repository', 'action': 'pull'}]}
                     for project in sorted(SITE.harbor_proxy_projects.values())]
    if not robot_file.exists():
        robot = http(api + 'robots', 'POST', {'name': 'v3-bootstrap', 'description': 'LabWeaver v3 node and local build access', 'level': 'system', 'duration': -1, 'permissions': [business_access, *mirror_access]}, basic=admin)
        save(robot_file, {'username': robot['name'], 'password': robot['secret']})
    elif 'harborProxyCache' in config['site']:
        # Retain the existing credentials and non-mirror scopes. The reserved
        # mirror project scopes are pull-only and follow the enabled set.
        username = json.loads(private_file(robot_file).read_text())['username']
        page = 1
        while True:
            accounts = http(api + f'robots?page_size=100&page={page}', basic=admin) or []
            robot = next((r for r in accounts if r['name'] == username), None)
            if robot is not None or len(accounts) < 100:
                break
            page += 1
        if robot is None:
            raise ValueError('Harbor bootstrap robot not found; credentials not rotated')
        existing_access = robot['permissions']
        def mirror_scope(permission):
            return permission['kind'] == 'project' and permission['namespace'] in mirror_names

        old_scopes = {p['namespace']: {(a['resource'], a['action']) for a in p['access']}
                      for p in existing_access if mirror_scope(p)}
        desired_scopes = {p['namespace']: {('repository', 'pull')} for p in mirror_access}
        if old_scopes != desired_scopes:
            keep = [p for p in existing_access if not mirror_scope(p)]
            http(api + 'robots/' + str(robot['id']), 'PUT', {**{key: robot[key] for key in ('name', 'level', 'disable', 'duration')},
                 'description': robot.get('description', ''), 'permissions': keep + mirror_access}, basic=admin)
    # Public CA chain is reused verbatim on all CRIs, never insecure_skip_verify.
    chain = base64.b64decode(get('secret', 'harbor-public-tls', 'lw-registry')['data']['tls.crt'])
    path = private / 'harbor-ca.crt'
    path.write_bytes(chain)
    path.chmod(0o600)
    # Harbor now exists: remove only the three retired business host mappings.
    import re
    coredns = get('configmap', 'coredns', 'kube-system')
    corefile = coredns['data']['Corefile']
    legacy = {'harbor.lab.lan', 'keycloak.labweaver.internal', 'portal.labweaver.internal'}
    lines = []
    for line in corefile.splitlines(keepends=True):
        fields = line.split()
        if len(fields) > 1 and legacy.intersection(fields[1:]):
            aliases = [host for host in fields[1:] if host not in legacy]
            if aliases:
                lines.append('    ' + fields[0] + ' ' + ' '.join(aliases) + '\n')
        else:
            lines.append(line)
    cleaned = re.sub(r'(?m)^\s*hosts\s*\{\s*fallthrough\s*\}\s*', '', ''.join(lines))
    if cleaned != corefile:
        apply({'apiVersion': 'v1', 'kind': 'ConfigMap', 'metadata': {'name': 'coredns', 'namespace': 'kube-system'}, 'data': {**coredns['data'], 'Corefile': cleaned}})
        kubectl('-n', 'kube-system', 'rollout', 'restart', 'deployment/coredns')
        kubectl('-n', 'kube-system', 'rollout', 'status', 'deployment/coredns', '--timeout=3m')

elif args.action == 'identity':
    # Reconcile an existing deployment in its current layout. Only an
    # approved workload transition may change how the public port is bound.
    previous_identity = get('deployment', 'keycloak', 'lw-identity')
    mode = identity_workload.mode(previous_identity, identity_workload.layouts(SITE, lock, run)) if previous_identity else 'relay'
    namespace('lw-identity')
    secret('lw-postgres-superuser', 'lw-identity', {'username': 'postgres', 'password': shared['keycloakPostgresSuperuser']})
    secret('lw-postgres-provisioner', 'lw-identity', {'username': 'keycloak', 'password': shared['keycloakDatabase']})
    secret('lw-keycloak', 'lw-identity', {'KC_BOOTSTRAP_ADMIN_USERNAME': 'admin', 'KC_BOOTSTRAP_ADMIN_PASSWORD': shared['keycloakAdmin'], 'KC_DB_URL': 'jdbc:postgresql://business-db-rw.lw-identity.svc:5432/labweaver', 'KC_DB_USERNAME': 'keycloak', 'KC_DB_PASSWORD': shared['keycloakDatabase']})
    public_issuer('lw-identity')
    cert('keycloak', 'lw-identity', [SITE.keycloak], 'public-acme')
    helm('identity', ROOT / 'deploy/helm/labweaver-foundation', 'lw-identity', {'stage': 'identity', 'postgres': {'enabled': True, 'owner': 'keycloak', 'instances': 1, 'image': lock['high_availability']['cnpg']['postgres_image']}, 'minio': {'enabled': False}, 'identity': identity_workload.values(SITE, lock, mode), 'registry': {'enabled': False}})
    remove_bootstrap('HTTPRoute', 'keycloak', 'lw-identity')
    remove_bootstrap('BackendTLSPolicy', 'keycloak', 'lw-identity')
    route('keycloak', 'lw-identity', SITE.keycloak, 'keycloak', 8443)

elif args.action == 's3':
    public_s3()

elif args.action == 's3-cors':
    hostname = SITE.s3(STAGE)
    origin = SITE.portal_url(STAGE)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), urllib.request.HTTPSHandler(context=ssl.create_default_context()))
    def probe(method, path, request_origin, requested='GET'):
        request = urllib.request.Request('https://' + hostname + path, method=method, headers={'Origin': request_origin, 'Access-Control-Request-Method': requested})
        # The site resolver intermittently fails lookups; only that is retried.
        for attempt in range(5):
            try:
                response = opener.open(request, timeout=30)
            except urllib.error.HTTPError as response:
                return response.code, dict(response.headers)
            except urllib.error.URLError as error:
                if not isinstance(error.reason, socket.gaierror) or attempt == 4:
                    raise
                time.sleep(5)
                continue
            with response:
                return response.status, dict(response.headers)
    status, headers = probe('OPTIONS', '/artifacts/_verification_probe', origin)
    headers = {key.lower(): value for key, value in headers.items()}
    if status != 204 or headers.get('access-control-allow-origin') != origin or {value.strip() for value in headers.get('access-control-allow-methods', '').split(',')} != {'GET', 'HEAD'}:
        raise ValueError('public S3 exact-origin GET/HEAD CORS verification failed')
    _, foreign = probe('OPTIONS', '/artifacts/_verification_probe', 'https://untrusted.invalid')
    if any(key.lower() == 'access-control-allow-origin' for key in foreign):
        raise ValueError('public S3 unexpectedly permits a foreign origin')
    if probe('PUT', '/artifacts/_verification_probe', origin)[0] != 405:
        raise ValueError('public S3 unexpectedly accepts uploads outside the browser-upload keys')
    # Resource-issued browser upload keys accept a PUT preflight from the portal only.
    upload = '/' + ARTIFACT_STORE['bucket'] + '/' + ARTIFACT_STORE['objectPrefix'] + 'images/' + '0' * 32 + '/upload'
    upload_status, upload_headers = probe('OPTIONS', upload, origin, 'PUT')
    upload_headers = {key.lower(): value for key, value in upload_headers.items()}
    if upload_status != 204 or upload_headers.get('access-control-allow-origin') != origin or upload_headers.get('access-control-allow-methods') != 'PUT':
        raise ValueError('public S3 browser-upload PUT preflight verification failed')
    if probe('GET', upload, origin)[0] != 405:
        raise ValueError('public S3 browser-upload location unexpectedly serves reads')
    if probe('GET', '/minio/admin/v3/info', origin)[0] != 404:
        raise ValueError('public S3 unexpectedly exposes MinIO administration')
    save(private / ('s3-public-cors-' + STAGE + '.json'), {'hostname': hostname, 'portalOrigin': origin, 'methods': ['GET', 'HEAD'], 'preflightStatus': status, 'foreignOriginDenied': True, 'putStatus': 405, 'uploadPreflightStatus': upload_status, 'adminStatus': 404})

elif args.action == 'stage-template':
    from cluster_stage_bootstrap import migrate_template
    migrate_template(kubectl, get, apply, save, private, ROOT, receipt, STAGE, args.config)

elif args.action == 'priorityclasses':
    # M9 classroom reservations: the four contract-fixed PriorityClasses (all
    # preemptionPolicy Never) and the stage reservations namespace. A divergent
    # existing PriorityClass is an error, never silently rewritten: changing a
    # value would alter preemption semantics for Pods already scheduled.
    for name, value in PRIORITY_CLASSES.items():
        existing = get('priorityclass', name)
        if existing:
            if existing.get('value') != value or existing.get('preemptionPolicy') != 'Never':
                raise ValueError('existing PriorityClass ' + name + ' diverges from the platform contract; refusing to change it')
            continue
        apply({'apiVersion': 'scheduling.k8s.io/v1', 'kind': 'PriorityClass', 'metadata': {'name': name}, 'value': value, 'preemptionPolicy': 'Never'})
    reservations_namespace()

elif args.action in VPN_ACTIONS:
    transition = VpnUpgrade(STAGE, receipt['clusterUid'], SITE, lock, ROOT / '.tmp/cluster' / STAGE,
                            get, kubectl, adoptable, isolated=True)
    if args.action == 'vpn-inspect':
        print(json.dumps(transition.inspect(), indent=2))
    else:
        approval = private_file(args.vpn_approval)
        if approval.stat().st_mode & 0o777 != 0o600:
            raise ValueError('VPN operator approval must be a 0600 file')
        transition.start(approval=json.loads(approval.read_text()))
        print('VPN image transition confirmed for ' + NS)

elif args.action == 'vpn':
    # Refuse foreign ownership and unknown historical rules before mutating
    # the namespace, listener, secrets or controllers.
    transition = VpnUpgrade(STAGE, receipt['clusterUid'], SITE, lock, ROOT / '.tmp/cluster' / STAGE,
                            get, kubectl, adoptable, isolated=False)
    # M10 experiment access network: the Headscale coordination server pinned
    # to the control-plane node, two access-router subnet routers attached to
    # the route subnet, the stage access Vpc (its first /27 is the route
    # subnet) and the public TLS listener for the stage VPN hostname. Project
    # access subnets and the tailnet policy are created at runtime by the
    # Resource tailnet loop through the existing attached-network compile
    # path; the reusable tagged preauth key it registers lives in the
    # placeholder Secret below, which bootstrap never rewrites once filled in.
    vpn_ns = NS + '-vpn'
    # The VPN images live in the private Harbor project, so the namespace needs
    # the same robot pull secret the business services use.
    robot = json.loads(private_file(private / 'v3-registry-robot.json').read_text())
    vpn_hostname = SITE.vpn(STAGE)
    access_block = ipaddress.ip_network(SITE.access_network(STAGE))
    route_network = next(access_block.subnets(new_prefix=27))
    route_cidr = str(route_network)
    route_name = NS + '-access-route'
    route_provider = route_name + '.' + vpn_ns + '.ovn'
    route_gateway = str(route_network.network_address + 1)
    control = SITE.local_node
    stun_port = {'dev': 3480, 'test': 3479, 'prod': 3478}[STAGE]
    base_domain = 'labweaver.internal' if STAGE == 'prod' else STAGE + '.labweaver.internal'
    headscale_image = lock['platform_container_images']['headscale']
    tailscale_image = lock['platform_container_images']['tailscale']
    labels = {'app.kubernetes.io/part-of': 'labweaver-infrastructure', 'labweaver.io/stage': STAGE}
    # The OIDC client secret comes from the stage identity bootstrap.
    clients_path = private / ('v3-' + STAGE + '-clients.json')
    if not clients_path.exists():
        raise ValueError('the stage identity bootstrap must run before the vpn action')
    clients = json.loads(private_file(clients_path).read_text())
    if 'headscale' not in clients:
        raise ValueError('the headscale OIDC client is missing; re-run the stage identity bootstrap first')
    public_dns([vpn_hostname])
    namespace(vpn_ns, STAGE, enforce='privileged')
    secret('harbor-pull', vpn_ns, {'.dockerconfigjson': json.dumps({'auths': {REGISTRY: {'auth': base64.b64encode((robot['username'] + ':' + robot['password']).encode()).decode()}}})}, 'kubernetes.io/dockerconfigjson')
    public_issuer(vpn_ns)
    cert('headscale-public', vpn_ns, [vpn_hostname], 'public-acme')
    # Shared Gateway listener: identical to the one the ingress action builds
    # from SITE.gateway_hosts(); only added here when still absent.
    gateway = get('gateway', 'labweaver-public', 'lw-ingress')
    if STAGE_ONLY:
        baseline = json.loads((private / ('shared-prerequisites-' + STAGE + '.json')).read_text())['before']
        if gateway['metadata']['uid'] != baseline['gatewayUid']:
            raise ValueError('STOP: shared Gateway identity changed since the read-only preflight')
    listener = {'name': 'vpn-' + STAGE, 'hostname': vpn_hostname, 'port': 443, 'protocol': 'TLS', 'tls': {'mode': 'Passthrough'}, 'allowedRoutes': {'namespaces': {'from': 'All'}, 'kinds': [{'group': 'gateway.networking.k8s.io', 'kind': 'TLSRoute'}]}}
    previous = next((i for i, item in enumerate(gateway['spec']['listeners']) if item['name'] == listener['name']), None)
    if previous is not None and gateway['spec']['listeners'][previous] != listener:
        raise ValueError('existing stage VPN listener differs; shared listener replacement is forbidden')
    if previous is None:
        patch = [{'op': 'test', 'path': '/metadata/uid', 'value': gateway['metadata']['uid']}, {'op': 'test', 'path': '/metadata/resourceVersion', 'value': gateway['metadata']['resourceVersion']}, {'op': 'add', 'path': '/spec/listeners/-', 'value': listener}]
        kubectl('-n', 'lw-ingress', 'patch', 'gateway', 'labweaver-public', '--type=json', '-p', json.dumps(patch))
    wait('gateway', 'labweaver-public', 'lw-ingress', 'Programmed')
    # Stage identity precedes VPN, but the first apply follows bootstrap.
    # No sidecar or credentials are installed until its full release is live.
    sidecars = transition.sidecars
    sidecar_checksums = {}
    if sidecars:
        path = private / ('tailnet-clients-' + STAGE + '.json')
        if not path.is_file():
            raise ValueError('bootstrap the stage identities before enabling VPN sidecars')
        sidecar_checksums = cluster_tailnet.configure(SITE, STAGE, json.loads(private_file(path).read_text()), get, secret)
    transition.start(apply=apply)
    # Kube-OVN access Vpc for the stage. A divergent existing object is an
    # error, never silently rewritten (the same contract as priorityclasses).
    vpc_name = NS + '-access'
    vpc_spec = {'namespaces': [vpn_ns], 'staticRoutes': []}
    existing = get('vpc', vpc_name)
    if existing:
        # Resource binds live project namespaces after bootstrap. Validate those
        # bindings against stage/project labels without overwriting the list.
        bound = set(existing['spec'].get('namespaces', []))
        projects = json.loads(kubectl('get', 'namespaces', '-l', 'labweaver.io/stage=' + STAGE + ',labweaver.io/project-id', '-o', 'json'))
        permitted = {vpn_ns}
        for item in projects['items']:
            metadata = item['metadata']
            project = uuid.UUID(metadata['labels']['labweaver.io/project-id'])
            if metadata['name'] == NS + '-p-' + project.hex:
                permitted.add(metadata['name'])
        if vpn_ns not in bound or not bound <= permitted or existing['spec'].get('staticRoutes'):
            raise ValueError('existing access Vpc ' + vpc_name + ' diverges from the platform contract; refusing to change it')
    else:
        apply({'apiVersion': 'kubeovn.io/v1', 'kind': 'Vpc', 'metadata': {'name': vpc_name, 'labels': labels}, 'spec': vpc_spec})
    route_spec = {'vpc': vpc_name, 'cidrBlock': route_cidr, 'gateway': route_gateway, 'provider': route_provider, 'protocol': 'IPv4', 'default': False, 'private': False, 'namespaces': [vpn_ns], 'excludeIps': [route_gateway], 'enableDHCP': False, 'natOutgoing': False}
    existing = get('subnet', route_name)
    if existing:
        # Kube-OVN prunes false-valued and empty fields on creation, so absence
        # means the same as the desired default here.
        defaulted = lambda spec: {key: value for key, value in spec.items() if value not in (None, [], {}) and value is not False}
        if defaulted({key: existing.get('spec', {}).get(key) for key in route_spec}) != defaulted(route_spec):
            raise ValueError('existing access route subnet ' + route_name + ' diverges from the platform contract; refusing to change it')
    else:
        apply({'apiVersion': 'kubeovn.io/v1', 'kind': 'Subnet', 'metadata': {'name': route_name, 'labels': labels}, 'spec': route_spec})
    # Multus definition the access-router attaches to the route subnet, and
    # the grant letting the stage-namespace TLSRoute reach the headscale Service.
    # Kube-OVN derives a Multus provider from the NAD name and namespace, so the
    # NAD must carry the routing subnet's name for its provider to resolve.
    apply({'apiVersion': 'k8s.cni.cncf.io/v1', 'kind': 'NetworkAttachmentDefinition', 'metadata': {'name': route_name, 'namespace': vpn_ns, 'labels': labels}, 'spec': {'config': json.dumps({'cniVersion': '0.3.1', 'type': 'kube-ovn', 'server_socket': '/run/openvswitch/kube-ovn-daemon.sock', 'provider': route_provider})}})
    apply({'apiVersion': 'gateway.networking.k8s.io/v1beta1', 'kind': 'ReferenceGrant', 'metadata': {'name': 'headscale-vpn', 'namespace': vpn_ns, 'labels': labels}, 'spec': {'from': [{'group': 'gateway.networking.k8s.io', 'kind': 'TLSRoute', 'namespace': NS}], 'to': [{'group': '', 'kind': 'Service', 'name': 'headscale'}]}})
    # Placeholder for the reusable tagged preauth key the Resource tailnet
    # loop generates; an already-filled Secret is never rewritten here.
    if get('secret', 'lw-tailnet-router-key', vpn_ns) is None:
        secret('lw-tailnet-router-key', vpn_ns, {'authkey': 'pending-resource-tailnet-loop'})
    secret('headscale-oidc', vpn_ns, {'client-secret': clients['headscale']})
    headscale_config = yaml.safe_dump({
        'server_url': 'https://' + vpn_hostname, 'listen_addr': '0.0.0.0:8443',
        'noise': {'private_key_path': '/var/lib/headscale/noise_private.key'}, 'prefixes': {'v4': '100.64.0.0/10'},
        'derp': {'server': {'enabled': True, 'region_id': 999, 'region_code': 'labweaver', 'region_name': 'LabWeaver DERP', 'stun_listen_addr': '0.0.0.0:' + str(stun_port), 'ipv4': control['address'], 'private_key_path': '/var/lib/headscale/derp_server_private.key'}},
        'node': {'expiry': '90d'}, 'database': {'type': 'sqlite', 'sqlite': {'path': '/var/lib/headscale/db.sqlite', 'write_ahead_log': True}},
        'policy': {'mode': 'database'},
        'dns': {'magic_dns': True, 'base_domain': base_domain, 'override_local_dns': True, 'nameservers': {'global': ['1.1.1.1']}, 'extra_records_path': cluster_tailnet.RECORDS},
        'tls_cert_path': '/etc/headscale/tls/tls.crt', 'tls_key_path': '/etc/headscale/tls/tls.key',
        'unix_socket': '/var/lib/headscale/headscale.sock',
        'oidc': {
            'only_start_if_oidc_is_available': False, 'issuer': SITE.issuer(STAGE), 'client_id': 'headscale',
            'client_secret_path': '/etc/headscale/oidc/client-secret', 'pkce': {'enabled': True, 'method': 'S256'},
        },
    }, sort_keys=False)
    apply({'apiVersion': 'v1', 'kind': 'ConfigMap', 'metadata': {'name': 'headscale', 'namespace': vpn_ns, 'labels': labels}, 'data': {'config.yaml': headscale_config}})
    headscale_template = {'labels': {**labels, 'app': 'headscale'}, 'annotations': {'labweaver.io/config-sha256': hashlib.sha256(headscale_config.encode()).hexdigest()}}
    apply({'apiVersion': 'v1', 'kind': 'PersistentVolumeClaim', 'metadata': {'name': 'headscale-data', 'namespace': vpn_ns, 'labels': labels}, 'spec': {'accessModes': ['ReadWriteOnce'], 'storageClassName': 'local-path', 'resources': {'requests': {'storage': '2Gi'}}}})
    apply({'apiVersion': 'v1', 'kind': 'Service', 'metadata': {'name': 'headscale', 'namespace': vpn_ns, 'labels': {**labels, 'app': 'headscale'}}, 'spec': {'selector': {'app': 'headscale'}, 'ports': [{'name': 'https', 'port': 8443, 'targetPort': 8443}]}})
    headscale = {'apiVersion': 'apps/v1', 'kind': 'Deployment', 'metadata': {'name': 'headscale', 'namespace': vpn_ns, 'labels': {**labels, 'app': 'headscale'}}, 'spec': {'replicas': 1, 'strategy': {'type': 'Recreate'}, 'selector': {'matchLabels': {'app': 'headscale'}}, 'template': {'metadata': headscale_template, 'spec': {
        'automountServiceAccountToken': False,
        'imagePullSecrets': [{'name': 'harbor-pull'}], 'nodeSelector': {'kubernetes.io/hostname': control['name']},
        'tolerations': [{'key': 'node-role.kubernetes.io/control-plane', 'operator': 'Exists', 'effect': 'NoSchedule'}],
        'initContainers': [{'name': 'shared-init', 'image': tailscale_image, 'command': ['sh', '-c', 'test -f /var/lib/headscale/shared/extra-records.json || printf "[]" > /var/lib/headscale/shared/extra-records.json'], 'volumeMounts': [{'name': 'shared', 'mountPath': '/var/lib/headscale/shared'}]}],
        'containers': [{
            'name': 'headscale', 'image': headscale_image, 'args': ['serve'],
            'ports': [{'name': 'https', 'containerPort': 8443}, {'name': 'stun', 'containerPort': stun_port, 'hostPort': stun_port, 'protocol': 'UDP'}],
            'volumeMounts': [
                {'name': 'config', 'mountPath': '/etc/headscale', 'readOnly': True},
                {'name': 'tls', 'mountPath': '/etc/headscale/tls', 'readOnly': True},
                {'name': 'oidc', 'mountPath': '/etc/headscale/oidc', 'readOnly': True},
                {'name': 'data', 'mountPath': '/var/lib/headscale'},
                {'name': 'shared', 'mountPath': cluster_tailnet.SHARED, 'readOnly': True}, {'name': 'tmp', 'mountPath': '/tmp'},
            ],
            'securityContext': {'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True, 'capabilities': {'drop': ['ALL']}},
        }],
        'volumes': [
            {'name': 'config', 'configMap': {'name': 'headscale'}}, {'name': 'tls', 'secret': {'secretName': 'headscale-public-tls'}},
            {'name': 'oidc', 'secret': {'secretName': 'headscale-oidc', 'defaultMode': 0o400}},
            {'name': 'data', 'persistentVolumeClaim': {'claimName': 'headscale-data'}},
            {'name': 'shared', 'emptyDir': {}}, {'name': 'tmp', 'emptyDir': {}},
        ],
    }}}}
    cluster_tailnet.attach(headscale, cluster_tailnet.DNS, sidecars, sidecar_checksums, STAGE)
    apply(headscale)
    apply({'apiVersion': 'v1', 'kind': 'ServiceAccount', 'metadata': {'name': 'access-router', 'namespace': vpn_ns, 'labels': labels}})
    # An existing pair used one shared machine identity. Keep that identity
    # on ordinal zero only. New installations need no Kubernetes state access.
    previous_router = get('statefulset', 'access-router', vpn_ns)
    legacy_state = previous_router is not None and any(
        env['name'] == 'TS_KUBE_SECRET' and env.get('value') == 'tailscale'
        for container in previous_router['spec']['template']['spec']['containers']
        if container['name'] == 'tailscale' for env in container.get('env', [])
    )
    if legacy_state:
        apply({'apiVersion': 'rbac.authorization.k8s.io/v1', 'kind': 'Role', 'metadata': {'name': 'access-router', 'namespace': vpn_ns, 'labels': labels}, 'rules': [
            {'apiGroups': [''], 'resources': ['secrets'], 'verbs': ['create']},
            {'apiGroups': [''], 'resources': ['secrets'], 'resourceNames': ['tailscale'], 'verbs': ['get', 'update', 'patch']},
            {'apiGroups': [''], 'resources': ['events'], 'verbs': ['get', 'create', 'patch']},
        ]})
        apply({'apiVersion': 'rbac.authorization.k8s.io/v1', 'kind': 'RoleBinding', 'metadata': {'name': 'access-router', 'namespace': vpn_ns, 'labels': labels}, 'roleRef': {'apiGroup': 'rbac.authorization.k8s.io', 'kind': 'Role', 'name': 'access-router'}, 'subjects': [{'kind': 'ServiceAccount', 'name': 'access-router', 'namespace': vpn_ns}]})
    # The Resource worker's tailnet loop rotates the router auth key; the Secret
    # lives in the VPN namespace, so the worker's ServiceAccount needs a narrow
    # grant on that one Secret.
    apply({'apiVersion': 'rbac.authorization.k8s.io/v1', 'kind': 'Role', 'metadata': {'name': 'tailnet-router-key', 'namespace': vpn_ns, 'labels': labels}, 'rules': [{'apiGroups': [''], 'resources': ['secrets'], 'resourceNames': ['lw-tailnet-router-key'], 'verbs': ['get', 'patch', 'update']}]})
    apply({'apiVersion': 'rbac.authorization.k8s.io/v1', 'kind': 'RoleBinding', 'metadata': {'name': 'tailnet-router-key', 'namespace': vpn_ns, 'labels': labels}, 'roleRef': {'apiGroup': 'rbac.authorization.k8s.io', 'kind': 'Role', 'name': 'tailnet-router-key'}, 'subjects': [{'kind': 'ServiceAccount', 'name': 'resource-worker', 'namespace': NS}]})
    apply({'apiVersion': 'v1', 'kind': 'Service', 'metadata': {'name': 'access-router', 'namespace': vpn_ns, 'labels': {**labels, 'app': 'access-router'}}, 'spec': {'clusterIP': 'None', 'selector': {'app': 'access-router'}}})
    router = {
        'name': 'tailscale', 'image': tailscale_image,
        'env': [
            {'name': 'TS_AUTHKEY', 'valueFrom': {'secretKeyRef': {'name': 'lw-tailnet-router-key', 'key': 'authkey'}}},
            {'name': 'TS_AUTH_ONCE', 'value': 'true'},
            {'name': 'TS_HOSTNAME', 'valueFrom': {'fieldRef': {'fieldPath': 'metadata.name'}}},
            {'name': 'TS_STATE_DIR', 'value': '/var/lib/tailscale'},
            {'name': 'TS_KUBE_SECRET', 'value': 'tailscale' if legacy_state else ''},
            {'name': 'TS_USERSPACE', 'value': 'false'},
            {'name': 'TS_EXTRA_ARGS', 'value': '--login-server=https://' + vpn_hostname + ' --advertise-routes=' + str(access_block) + ' --snat-subnet-routes=true'},
        ],
        'readinessProbe': {'exec': {'command': ['tailscale', 'ip', '-4']}, 'timeoutSeconds': 5},
        'securityContext': {'capabilities': {'add': ['NET_ADMIN']}},
        'volumeMounts': [{'name': 'state', 'mountPath': '/var/lib/tailscale'}, {'name': 'tun', 'mountPath': '/dev/net/tun'}],
    }
    router_volumes = [{'name': 'tun', 'hostPath': {'path': '/dev/net/tun', 'type': 'CharDevice'}}]
    if legacy_state:
        # Mount the API token only in containerboot, never the audit sidecar.
        router_volumes.append({'name': 'router-identity', 'projected': {'defaultMode': 0o400, 'sources': [
            {'serviceAccountToken': {'path': 'token', 'expirationSeconds': 3600}},
            {'configMap': {'name': 'kube-root-ca.crt', 'items': [{'key': 'ca.crt', 'path': 'ca.crt'}]}},
            {'downwardAPI': {'items': [{'path': 'namespace', 'fieldRef': {'fieldPath': 'metadata.namespace'}}]}},
        ]}})
        router['volumeMounts'].append({'name': 'router-identity', 'mountPath': '/var/run/secrets/kubernetes.io/serviceaccount', 'readOnly': True})
        # StatefulSet rolls out the highest ordinal first. An explicitly empty
        # TS_KUBE_SECRET selects that replica's PVC instead of the shared Secret.
        router['command'] = ['sh', '-ec', 'if [ "$TS_HOSTNAME" != access-router-0 ]; then export TS_KUBE_SECRET=""; fi\nexec /usr/local/bin/containerboot']
    # Multus only installs the connected /27. Forward the rest of this stage's
    # access block via OVN in the router Pod, never via eth0 or a host route.
    router_init = {
        'name': 'sysctl', 'image': tailscale_image, 'securityContext': {'privileged': True},
        'command': ['sh', '-ec', 'echo 1 > /proc/sys/net/ipv4/ip_forward\n'
                    f'ip -4 route replace {access_block} via {route_gateway} dev access0'],
    }
    access_router = {'apiVersion': 'apps/v1', 'kind': 'StatefulSet', 'metadata': {'name': 'access-router', 'namespace': vpn_ns, 'labels': {**labels, 'app': 'access-router'}}, 'spec': {
        'serviceName': 'access-router', 'replicas': 2, 'selector': {'matchLabels': {'app': 'access-router'}},
        'template': {
            'metadata': {'labels': {**labels, 'app': 'access-router'}, 'annotations': {
                'k8s.v1.cni.cncf.io/networks': json.dumps([{'name': route_name, 'namespace': vpn_ns, 'interface': 'access0'}]),
                route_provider + '.kubernetes.io/logical_switch': route_name,
            }},
            'spec': {
                'imagePullSecrets': [{'name': 'harbor-pull'}], 'serviceAccountName': 'access-router',
                'automountServiceAccountToken': False,
                'affinity': {'podAntiAffinity': {'requiredDuringSchedulingIgnoredDuringExecution': [{'labelSelector': {'matchLabels': {'app': 'access-router'}}, 'topologyKey': 'kubernetes.io/hostname'}]}},
                'initContainers': [router_init], 'containers': [router],
                'volumes': router_volumes,
            },
        },
        'volumeClaimTemplates': [{'metadata': {'name': 'state'}, 'spec': {'accessModes': ['ReadWriteOnce'], 'storageClassName': 'local-path', 'resources': {'requests': {'storage': '1Gi'}}}}],
    }}
    cluster_tailnet.attach(access_router, cluster_tailnet.AUDIT, sidecars, sidecar_checksums, STAGE)
    apply(access_router)

    # M12 backup: consistent Headscale SQLite copy on the control-plane node,
    # uploaded to the stage object store (the VPN namespace cannot reach
    # the backup node's local-path repository).
    cluster_backup.headscale_backup(apply, secret, NS,
                                   credentials('backup-restic', lambda: {'password': secrets.token_urlsafe(32)})['password'],
                                   get, transition.cron)
    transition.finish()

    # First installation precedes the Helm TLSRoute. Verify the serving Pod
    # over a loopback tunnel with the public certificate and exact stage SNI.
    kubectl('-n', vpn_ns, 'rollout', 'status', 'deployment/headscale', '--timeout=5m')
    headscale_authority().ensure(new_install=True)

elif args.action == 'stage':
    if STAGE in cluster_barman.STAGES:
        cluster_barman.require_plugin(lock, get)
    if STAGE == 'prod':
        existing = get(cluster_barman.CLUSTER, cluster_barman.DATABASE, NS)
        if existing and existing['spec'].get('primaryUpdateStrategy') != 'supervised':
            raise ValueError('approve and run barman-supervise before production stage bootstrap')
    stage_authorization()
    namespace(NS, STAGE)
    from cluster_platform import images_namespace
    images_namespace(apply, STAGE)
    stage_ca = ca(NS)
    public_issuer(NS)
    values = SITE.stage_values(yaml.safe_load((ROOT / ('deploy/profiles/' + STAGE + '.yaml')).read_text()), STAGE)
    # Written for every stage: the file is inert until a full apply renders the
    # workspace-service configuration that reads it.
    agent_profile()
    cert('access-gateway-public', NS, [values['portalHostname']], 'public-acme')
    public_s3()
    account = credentials('v3-' + STAGE, lambda: {'postgres': secrets.token_urlsafe(36), 'provisioner': secrets.token_urlsafe(36), 'minioRoot': secrets.token_urlsafe(36), 'roles': {name: secrets.token_urlsafe(36) for name in [*(f'lw_{d}_{r}' for d in DOMAINS for r in ('migration', 'runtime')), 'lw_release_coordinator', 'lw_test']}, 'adminPassword': secrets.token_urlsafe(36), 'testPasswords': [secrets.token_urlsafe(36) for _ in range(2)]})
    secret('lw-postgres-superuser', NS, {'username': 'postgres', 'password': account['postgres']})
    secret('lw-postgres-provisioner', NS, {'username': 'lw_provisioner', 'password': account['provisioner']})
    secret('lw-minio-root', NS, {'MINIO_ROOT_USER': 'lw-root', 'MINIO_ROOT_PASSWORD': account['minioRoot']})
    values['postgres']['image'] = lock['high_availability']['cnpg']['postgres_image']
    values['minio']['image'] = lock['platform_foundation']['minio']
    foundation = ROOT / 'deploy/helm/labweaver-foundation'
    if STAGE in cluster_barman.STAGES:
        # A fresh deployment needs the real database UID and primary placement
        # before allocating its archive. Never disable WAL during a rerun.
        if not get(cluster_barman.CLUSTER, 'business-db', NS):
            helm('labweaver-foundation', foundation, NS, values)
        wait(cluster_barman.CLUSTER, 'business-db', NS)
        source = get(cluster_barman.CLUSTER, 'business-db', NS)
        cluster_barman.prepare_archive(STAGE, source, config, SITE, lock, stage_ca, private, credentials,
                                       get, apply, cert, secret, kubectl, download, save)
        cluster_barman.register_sidecars(STAGE, source['metadata']['uid'], lock, get, kubectl)
        values['postgres']['barman'] = True
    helm('labweaver-foundation', foundation, NS, values)
    if STAGE in cluster_barman.STAGES:
        cluster_barman.schedule_backups(STAGE, source['metadata']['uid'], lock, get, kubectl, apply)
    wait('cluster.postgresql.cnpg.io', 'business-db', NS)
    cluster = get('cluster.postgresql.cnpg.io', 'business-db', NS)
    primary = cluster['status']['currentPrimary']
    sql = (ROOT / 'migrations/bootstrap/0001_roles_and_schemas.sql').read_text()
    # Bootstrap SQL is reentrant and checks existing role/schema owners (B1 owns its content).
    for name, password in account['roles'].items():
        if name == 'lw_test':
            continue
        sql += '\nALTER ROLE "' + name + '" PASSWORD \'' + password.replace("'", "''") + "';\n"
    if STAGE != 'prod':
        sql += "\nDO $$ BEGIN IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname='lw_test') THEN CREATE ROLE lw_test LOGIN CREATEDB NOSUPERUSER NOCREATEROLE NOREPLICATION NOBYPASSRLS; END IF; END $$;\n"
        sql += "ALTER ROLE lw_test PASSWORD '" + account['roles']['lw_test'] + "';\n"
    kubectl('-n', NS, 'exec', '-i', primary, '--', 'psql', '--no-psqlrc', '--set=ON_ERROR_STOP=1', '-d', 'labweaver', data=sql.encode())
    database_ca = base64.b64decode(get('secret', 'business-db-ca', NS)['data']['ca.crt']).decode()
    secret('lw-database-ca', NS, {'ca.crt': database_ca})
    def db_url(role):
        return 'postgresql://' + role + ':' + urllib.parse.quote(account['roles'][role], safe='') + '@business-db-rw.' + NS + '.svc:5432/labweaver?sslmode=verify-full&sslrootcert=/run/database/ca.crt'
    migration_env = {'LABWEAVER_COORDINATOR_DATABASE_URL': db_url('lw_release_coordinator')}
    migration_env.update({f'LABWEAVER_{d.upper()}_MIGRATION_DATABASE_URL': db_url('lw_' + d + '_migration') for d in DOMAINS})
    secret('lw-migration-database', NS, migration_env)
    if STAGE != 'prod':
        test_url = urllib.parse.urlsplit(db_url('lw_test'))._replace(path='/postgres')
        secret('lw-test-database', NS, {'url': urllib.parse.urlunsplit(test_url)})
    for name in ('verification', 'migration'):
        apply({'apiVersion': 'v1', 'kind': 'ServiceAccount', 'metadata': {'name': name, 'namespace': NS}, 'automountServiceAccountToken': False})
    # Object store credentials/bucket must be configured through the real MinIO Admin API.
    mc_lock = lock['platform_foundation']['admin_tools']['minio_client']
    mc = download(mc_lock['linux_amd64_url'], mc_lock['linux_amd64_sha256'], 'mc')
    mc.chmod(0o700)
    # Use a short-lived, stage-local port-forward only for the trusted bootstrap tool.
    forward_port = {'dev': 19000, 'test': 19001, 'prod': 19002}[STAGE]
    forward = subprocess.Popen(['kubectl', '--kubeconfig', os.environ['KUBECONFIG'], '-n', NS, 'port-forward', '--address=127.0.0.1', 'service/minio', str(forward_port) + ':9000'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        wait_forwarded_port(forward, forward_port)
        cluster_backup.configure_minio(mc, STAGE, forward_port, stage_ca, account, private, credentials, save, get, secret,
                                       cluster_barman.scoped_account)
    finally:
        forward.terminate()
        forward.wait(timeout=10)
    secret('lw-artifact-store', NS, {'access-key': account['s3Access'], 'secret-key': account['s3Secret'], 'bucket': ARTIFACT_STORE['bucket'], 'endpoint': 'https://minio.' + NS + '.svc:9000'})
    run([sys.executable, '-I', str(ROOT / 'deploy/cluster-bootstrap.py'), 's3-cors', '--stage', STAGE, '--config', str(args.config)])
    robot = json.loads(private_file(private / 'v3-registry-robot.json').read_text())
    secret('harbor-pull', NS, {'.dockerconfigjson': json.dumps({'auths': {REGISTRY: {'auth': base64.b64encode((robot['username'] + ':' + robot['password']).encode()).decode()}}})}, 'kubernetes.io/dockerconfigjson')
    if STAGE != 'prod':
        # dev/test mail (Keycloak and Supervisor) only ever reaches this stage's Mailpit.
        mailbox = credentials('mailpit-' + STAGE, cluster_identity.mailpit_credentials)
        cluster_identity.deploy_mailpit(apply, kubectl, cert, lock['platform_foundation']['mailpit'], STAGE, mailbox)
    smtp = cluster_identity.smtp_settings(config, SITE, STAGE, private)
    # Register realm, clients, service audiences, and initial admin through HTTPS Keycloak Admin API.
    token = http(IDENTITY + '/realms/master/protocol/openid-connect/token', 'POST', {'grant_type': 'password', 'client_id': 'admin-cli', 'username': 'admin', 'password': shared['keycloakAdmin']}, form=True)['access_token']
    realms = http(IDENTITY + '/admin/realms', token=token)
    if not any(r['realm'] == NS for r in realms):
        http(IDENTITY + '/admin/realms', 'POST', {'realm': NS, 'enabled': True, 'sslRequired': 'all', 'registrationAllowed': False, 'attributes': {'labweaver-managed-by': 'v3-bootstrap'}}, token=token)
    admin_url = IDENTITY + '/admin/realms/' + NS
    if http(admin_url, token=token).get('attributes', {}).get('labweaver-managed-by') != 'v3-bootstrap':
        raise ValueError('refusing to adopt an unowned Keycloak realm')
    realm_evidence = cluster_identity.configure_realm(http, admin_url, token, cluster_identity.realm_smtp_server(smtp, STAGE))
    for role in ('platform_admin', 'teacher'):
        cluster_identity.ensure_role(http, admin_url, role, token)
    # Campus attributes (IdP import, admin edits) must be declared in the user profile to persist.
    # Email is optional for platform accounts and Supervisor derives the names from the display
    # name, so none of the three may force VERIFY_PROFILE; first login only requires UPDATE_PASSWORD.
    cluster_identity.ensure_profile_attributes(http, admin_url, token, cluster_identity.CAMPUS_ATTRIBUTES, optional=('email', 'firstName', 'lastName'))
    clients = http(admin_url + '/clients', token=token)
    portal = SITE.portal(STAGE)
    client_defs = [
        # The gateway's RP-initiated logout returns the browser to the portal root.
        {'clientId': 'labweaver-web', 'publicClient': False, 'standardFlowEnabled': True, 'redirectUris': ['https://' + portal + '/auth/callback'], 'attributes': {'pkce.code.challenge.method': 'S256', 'post.logout.redirect.uris': 'https://' + portal + '/'}},
        {'clientId': 'labweaver-cli', 'publicClient': True, 'standardFlowEnabled': False, 'attributes': {'oauth2.device.authorization.grant.enabled': 'true'}},
        {'clientId': 'labweaver-pi', 'publicClient': True, 'standardFlowEnabled': True, 'redirectUris': ['http://127.0.0.1:8765/callback'], 'attributes': {'pkce.code.challenge.method': 'S256'}},
        # Personal access tokens: the gateway runs code + PKCE and keeps only the offline refresh token.
        {'clientId': cluster_identity.PAT_CLIENT, 'publicClient': True, 'standardFlowEnabled': True, 'redirectUris': ['https://' + portal + cluster_identity.PAT_CALLBACK_PATH], 'optionalClientScopes': ['offline_access'], 'attributes': {'pkce.code.challenge.method': 'S256', 'client.offline.session.max.lifespan': str(cluster_identity.PAT_MAX_SECONDS), 'client.offline.session.idle.timeout': str(cluster_identity.PAT_MAX_SECONDS)}},
        # M10 experiment network: Headscale SSO client. Confidential with PKCE
        # S256; the wildcard redirect covers the VPN host's OIDC callback path.
        {'clientId': 'headscale', 'publicClient': False, 'standardFlowEnabled': True, 'redirectUris': ['https://' + SITE.vpn(STAGE) + '/*'], 'attributes': {'pkce.code.challenge.method': 'S256'}},
    ]
    client_defs += [{'clientId': 'labweaver-' + d, 'publicClient': False, 'serviceAccountsEnabled': True, 'standardFlowEnabled': False} for d in ('resource', 'sandbox', 'supervisor', 'workspace', 'experiment', 'access-gateway', 'alertmanager')]
    client_defs += [{'clientId': 'labweaver-smoke', 'publicClient': False, 'serviceAccountsEnabled': True, 'standardFlowEnabled': False}]
    client_defs += [{'clientId': 'labweaver-supervisor-admin', 'publicClient': False, 'serviceAccountsEnabled': True, 'standardFlowEnabled': False}]
    if STAGE != 'prod':
        client_defs += [{'clientId': 'labweaver-verification', 'publicClient': False, 'standardFlowEnabled': False, 'directAccessGrantsEnabled': True}]
    backup_client = cluster_backup.artifacts.CLIENT
    restricted = {cid: 'v3-tailnet' for cid in cluster_tailnet.CLIENTS.values()}
    restricted[backup_client] = 'v3-artifact-backup'
    client_defs += [{'clientId': cid, 'publicClient': False, 'serviceAccountsEnabled': True, 'standardFlowEnabled': False}
                    for cid in sorted(restricted)]
    edges = {'labweaver-resource': ['supervisor', 'sandbox', 'workspace', 'experiment'], 'labweaver-sandbox': ['supervisor', 'resource'], 'labweaver-workspace': ['supervisor', 'resource', 'experiment'], 'labweaver-experiment': ['supervisor', 'resource', 'workspace'], 'labweaver-supervisor': ['resource', 'sandbox', 'workspace', 'experiment'], 'labweaver-access-gateway': ['resource', 'sandbox', 'supervisor', 'workspace', 'experiment'], 'labweaver-alertmanager': ['supervisor']}
    callers = {**edges, **{cid: ['resource'] for cid in restricted}}
    client_secrets = {}
    restricted_secrets = {}
    available_scopes = {scope['name']: scope['id'] for scope in http(admin_url + '/client-scopes', token=token)}
    scope_evidence = {}
    interactive = ('labweaver-web', 'labweaver-cli', 'labweaver-pi', cluster_identity.PAT_CLIENT, 'labweaver-verification')
    realm_roles = {name: http(admin_url + '/roles/' + name, token=token) for name in ('platform_admin', 'teacher', 'offline_access')}
    for definition in client_defs:
        cid = definition['clientId']
        password_grant = cid == 'labweaver-verification' and STAGE != 'prod'
        definition.update({'enabled': True, 'protocol': 'openid-connect', 'directAccessGrantsEnabled': password_grant, 'fullScopeAllowed': False, 'consentRequired': False, 'defaultClientScopes': ['basic', 'profile', 'email', 'roles']})
        definition.setdefault('optionalClientScopes', [])
        if cid in restricted:
            definition['defaultClientScopes'] = ['basic', 'roles']
            definition['attributes'] = {'labweaver-managed-by': restricted[cid]}
        audiences = ['labweaver-' + d for d in callers[cid]] if cid in callers else ['labweaver-api']
        if cid == 'labweaver-supervisor-admin':
            audiences = ['realm-management']
        definition['protocolMappers'] = [{'name': 'audience-' + audience, 'protocol': 'openid-connect', 'protocolMapper': 'oidc-audience-mapper', 'config': {'included.custom.audience': audience, 'access.token.claim': 'true'}} for audience in audiences]
        if cid in interactive:
            # Supervisor reads campus attributes from user tokens on first sight (organization rules, teacher grant).
            definition['protocolMappers'] += [cluster_identity.attribute_claim(attribute) for attribute in cluster_identity.CAMPUS_ATTRIBUTES]
        found = next((c for c in clients if c['clientId'] == cid), None)
        if found:
            if cid in restricted and found.get('attributes', {}).get('labweaver-managed-by') != restricted[cid]:
                raise ValueError('refusing to adopt an unowned restricted service client')
            definition['id'] = found['id']
            http(admin_url + '/clients/' + found['id'], 'PUT', definition, token=token)
        else:
            http(admin_url + '/clients', 'POST', definition, token=token)
            found = http(admin_url + '/clients?clientId=' + cid, token=token)[0]
        # Client PUT ignores protocolMappers; reconcile them so existing clients gain new mappers.
        cluster_identity.ensure_named(http, admin_url + '/clients/' + found['id'] + '/protocol-mappers/models', token, definition['protocolMappers'], 'protocolMapper')
        scope_evidence[cid] = bind_default_scopes(http, admin_url, found['id'], definition['defaultClientScopes'], available_scopes, token, exact=cid in restricted)
        if cid == cluster_identity.PAT_CLIENT or cid in restricted:
            scope_evidence[cid]['optional'] = cluster_identity.bind_optional_scopes(http, admin_url, found['id'], definition['optionalClientScopes'], available_scopes, token)
        if not definition['publicClient']:
            target_secrets = restricted_secrets if cid in restricted else client_secrets
            target_secrets[cid] = http(admin_url + '/clients/' + found['id'] + '/client-secret', token=token)['value']
        if cid in interactive:
            # fullScopeAllowed=false: tokens carry only scope-mapped realm roles; offline_access is PAT-only.
            mapped = ['platform_admin', 'teacher'] + (['offline_access'] if cid == cluster_identity.PAT_CLIENT else [])
            http(admin_url + '/clients/' + found['id'] + '/scope-mappings/realm', 'POST', [realm_roles[name] for name in mapped], token=token)
    save(private / ('client-scopes-' + STAGE + '.json'), scope_evidence)
    # Map only actual service call edges; audience alone does not confer invocation authority.
    registered = {c['clientId']: c for c in http(admin_url + '/clients', token=token)}
    cli = registered['labweaver-cli']
    pi = registered['labweaver-pi']
    web = registered['labweaver-web']
    if web.get('attributes', {}).get('post.logout.redirect.uris') != 'https://' + portal + '/':
        raise ValueError('portal post-logout redirect registration differs from the plan')
    if not cli['publicClient'] or cli.get('attributes', {}).get('oauth2.device.authorization.grant.enabled') != 'true':
        raise ValueError('CLI device authorization grant registration differs from the plan')
    if not pi['publicClient'] or not pi['standardFlowEnabled'] or pi.get('redirectUris') != ['http://127.0.0.1:8765/callback'] or pi.get('attributes', {}).get('pkce.code.challenge.method') != 'S256':
        raise ValueError('native pi loopback PKCE registration differs from the plan')
    pat = registered[cluster_identity.PAT_CLIENT]
    if not pat['publicClient'] or not pat['standardFlowEnabled'] or pat.get('directAccessGrantsEnabled') or pat.get('consentRequired') or pat.get('redirectUris') != ['https://' + portal + cluster_identity.PAT_CALLBACK_PATH] or pat.get('attributes', {}).get('pkce.code.challenge.method') != 'S256' or pat.get('attributes', {}).get('client.offline.session.max.lifespan') != str(cluster_identity.PAT_MAX_SECONDS) \
            or not {'basic', 'roles'} <= set(scope_evidence[cluster_identity.PAT_CLIENT]['after']) or scope_evidence[cluster_identity.PAT_CLIENT]['optional']['after'] != ['offline_access']:
        raise ValueError('personal access token PKCE/offline registration differs from the plan')
    save(private / ('oauth-clients-' + STAGE + '.json'), {c['clientId']: {k: c.get(k) for k in ('id', 'publicClient', 'standardFlowEnabled', 'redirectUris', 'attributes')} for c in (cli, pi, pat)})
    invoke_roles = {}
    for target in edges:
        target_id = registered[target]['id']
        role_url = admin_url + '/clients/' + target_id + '/roles'
        if not any(r['name'] == 'invoke' for r in http(role_url, token=token)):
            http(role_url, 'POST', {'name': 'invoke'}, token=token)
        invoke_roles[target] = http(role_url + '/invoke', token=token)
    for caller, targets in callers.items():
        caller_id = registered[caller]['id']
        service_user = http(admin_url + '/clients/' + caller_id + '/service-account-user', token=token)['id']
        for target in targets:
            target = 'labweaver-' + target
            target_id = registered[target]['id']
            role = invoke_roles[target]
            http(admin_url + '/users/' + service_user + '/role-mappings/clients/' + target_id, 'POST', [role], token=token)
            http(admin_url + '/clients/' + caller_id + '/scope-mappings/clients/' + target_id, 'POST', [role], token=token)
        if caller in restricted:
            cluster_identity.verify_resource_grants(http, admin_url, token, caller_id, service_user, registered['labweaver-resource']['id'])
    management_id = registered['realm-management']['id']
    management_client = registered['labweaver-supervisor-admin']['id']
    management_user = http(admin_url + '/clients/' + management_client + '/service-account-user', token=token)['id']
    # Client registration (consumers) plus M8 account lifecycle: users, realm roles, login events.
    management_roles = [http(admin_url + '/clients/' + management_id + '/roles/' + role, token=token) for role in ('manage-clients', 'view-clients', 'manage-users', 'view-events')]
    http(admin_url + '/users/' + management_user + '/role-mappings/clients/' + management_id, 'POST', management_roles, token=token)
    http(admin_url + '/clients/' + management_client + '/scope-mappings/clients/' + management_id, 'POST', management_roles, token=token)
    # Grants no service uses are removed from realms bootstrapped while they existed.
    for mapping in ('/users/' + management_user + '/role-mappings/clients/', '/clients/' + management_client + '/scope-mappings/clients/'):
        retired = [r for r in http(admin_url + mapping + management_id, token=token) if r['name'] == 'manage-identity-providers']
        if retired:
            http(admin_url + mapping + management_id, 'DELETE', retired, token=token)
    if (len(set(restricted_secrets.values())) != len(restricted)
            or set(restricted_secrets.values()).intersection(client_secrets.values())):
        raise ValueError('restricted credentials must not be shared with other services')
    backup_secret = restricted_secrets.pop(backup_client)
    backup_receipt = 'artifact-client-' + STAGE
    if credentials(backup_receipt, lambda: {'secret': backup_secret}) != {'secret': backup_secret}:
        raise ValueError('artifact client secret changed; refusing implicit rotation')
    save(private / ('v3-' + STAGE + '-clients.json'), client_secrets)
    # Preserve the existing client receipt byte-for-byte on an additive rollout.
    vpn_credentials = 'tailnet-clients-' + STAGE + '.json'
    save(private / vpn_credentials, restricted_secrets)
    users = [('admin', account['adminPassword'])]
    if STAGE != 'prod':
        users += [('user-' + str(i + 1), p) for i, p in enumerate(account['testPasswords'])]
    user_ids = {}
    for username, password in users:
        found = http(admin_url + '/users?exact=true&username=' + username, token=token)
        if not found:
            email = config['acmeEmail'] if username == 'admin' else username + '@verification.invalid'
            http(admin_url + '/users', 'POST', {'username': username, 'enabled': True, 'email': email, 'emailVerified': True, 'firstName': 'LabWeaver', 'lastName': username, 'credentials': [{'type': 'password', 'value': password, 'temporary': False}]}, token=token)
            found = http(admin_url + '/users?exact=true&username=' + username, token=token)
        if username == 'admin':
            role = http(admin_url + '/roles/platform_admin', token=token)
            http(admin_url + '/users/' + found[0]['id'] + '/role-mappings/realm', 'POST', [role], token=token)
        user_ids[username] = found[0]['id']
    if STAGE != 'prod':
        campus_users = credentials('campus-mock-' + STAGE, cluster_identity.mock_users)['users']
        upstream = cluster_identity.campus_mock(http, IDENTITY, token, STAGE, campus_users)
    else:
        campus_users = []
        upstream = cluster_identity.campus_upstream(config)
    campus = cluster_identity.campus_identity_provider(http, admin_url, token, upstream) if upstream else None
    save(private / ('realm-policy-' + STAGE + '.json'), {**realm_evidence, 'campusIdentityProvider': campus})
    identities = {'realmId': http(admin_url, token=token)['id'], 'clients': {d['clientId']: registered[d['clientId']]['id'] for d in client_defs}, 'users': user_ids, 'credentialSha256': {name: hashlib.sha256((private / name).read_bytes()).hexdigest() for name in ('v3-shared.json', 'v3-registry-robot.json', 'v3-' + STAGE + '.json', 'v3-' + STAGE + '-clients.json', vpn_credentials)}}
    backup_file = backup_receipt + '.json'
    identities['credentialSha256'][backup_file] = hashlib.sha256(private_file(private / backup_file).read_bytes()).hexdigest()
    identity_path = private / ('identities-' + STAGE + '.json')
    if identity_path.exists() and cluster_identity.identity_drift(json.loads(private_file(identity_path).read_text()), identities):
        raise ValueError('bootstrap re-run changed a recorded identity or credential')
    save(identity_path, identities)
    images = cluster_backup.artifact_images(lock, REGISTRY, ROOT / '.tmp/cluster' / STAGE / 'digests.json')
    cluster_backup.artifact_backup(apply, secret, credentials, private, STAGE, config, SITE, images, get, backup_secret)
    if STAGE != 'prod':
        verification = {'issuer': IDENTITY + '/realms/' + NS, 'passwordClient': {'clientId': 'labweaver-verification', 'clientSecret': client_secrets['labweaver-verification']}, 'admin': {'username': 'admin', 'password': account['adminPassword']}, 'users': [{'username': 'user-' + str(i + 1), 'password': p} for i, p in enumerate(account['testPasswords'])], 'serviceClientIds': list(edges)}
        # Acceptance reads delivered mail from the Mailpit API and signs in through the campus mock.
        verification['mailpit'] = {'apiBase': cluster_identity.mailpit_api_base(STAGE), 'username': mailbox['apiUsername'], 'password': mailbox['apiPassword']}
        verification['campus'] = {'identityProvider': cluster_identity.CAMPUS_ALIAS, 'issuer': upstream['issuer'], 'users': campus_users}
        # cluster-verification.py owns the consumer credentials and billing fields; dropping
        # them here would force a rotation that revokes secrets other runs still hold.
        current = get('secret', 'lw-verification-auth', NS)
        if current and 'auth.json' in current.get('data', {}):
            stored = json.loads(base64.b64decode(current['data']['auth.json']))
            verification.update({key: stored[key] for key in ('consumers', 'billingProjectId', 'defaultClusterId') if key in stored})
        secret('lw-verification-auth', NS, {'auth.json': json.dumps(verification)})
    directory_client()

elif args.action == 'service-configs':
    services = ['resource-service', 'resource-worker', 'sandbox-service', 'supervisor-service', 'access-gateway']
    directory_client()
    stage_authorization()
    from cluster_platform import virtiofs_admission
    virtiofs_admission(apply, get, STAGE, SITE.local_node['name'])
    # Apply/promote can precede the next VPN reconciliation. Preserve and
    # verify the effective legacy key *before* SSA replaces any startup copy.
    headscale = headscale_authority()
    check_mirrors = args.features == 'full' or headscale.has_mirrors()
    if check_mirrors:
        headscale.ensure(new_install=False)
    if args.features == 'full':
        services += ['workspace-service', 'experiment-service']
    configured = config.get('serviceConfigFiles', {}).get(STAGE, {})
    if configured:
        sources = {service: private_file(configured[service]) for service in services}
        client_secrets = json.loads(private_file(private / ('v3-' + STAGE + '-clients.json')).read_text())
        for service, source in sources.items():
            client = 'labweaver-' + service.removesuffix('-service')
            if service == 'resource-worker':
                client = 'labweaver-resource'
            values = {'config.yaml': source.read_text(), 'service-client-secret': client_secrets[client]}
            if service in cluster_headscale_key.RESOURCES:
                settings = cluster_headscale_key.configure_external(yaml.safe_load(values['config.yaml']), SITE,
                                                                   STAGE, args.features)
                values['config.yaml'] = yaml.safe_dump(settings, sort_keys=False)
            if service == 'supervisor-service':
                values['keycloak-admin-client-id'] = 'labweaver-supervisor-admin'
                values['keycloak-admin-client-secret'] = client_secrets['labweaver-supervisor-admin']
                smtp = cluster_identity.smtp_settings(config, SITE, STAGE, private)
                if smtp:
                    values['smtp-password'] = smtp['password']
            secret(service + '-configuration', NS, values)
    else:
        # `render` derives every setting from the stage inputs and the image
        # receipt; requiring per-stage copies for a full deployment would make
        # the same values maintainable in two places.
        from cluster_service_configs import render
        for service, values in render(ROOT, STAGE, private, config, get, kubectl, save, credentials, args.features).items():
            secret(service + '-configuration', NS, values)
    if check_mirrors:
        headscale.retire_copies()

elif args.action in ('template-open', 'template-seal'):
    if STAGE == 'prod':
        raise ValueError('test template is forbidden in prod')
    cluster = get('cluster.postgresql.cnpg.io', 'business-db', NS)
    primary = cluster['status']['currentPrimary']
    def postgres(database, statement):
        return kubectl('-n', NS, 'exec', '-i', primary, '--', 'psql', '--no-psqlrc', '--set=ON_ERROR_STOP=1', '--tuples-only', '--no-align', '-d', database, data=statement.encode())
    exists = postgres('postgres', "SELECT datname FROM pg_database WHERE datname='lw_test_template';").strip()
    if args.action == 'template-open':
        if not exists:
            postgres('postgres', 'CREATE DATABASE lw_test_template OWNER postgres;')
        else:
            postgres('postgres', 'ALTER DATABASE lw_test_template ALLOW_CONNECTIONS true;')
        postgres('lw_test_template', (ROOT / 'migrations/bootstrap/0001_roles_and_schemas.sql').read_text())
    else:
        if not exists:
            raise ValueError('migrated test template is missing')
        statements = []
        for schema in (*DOMAINS, 'platform_meta'):
            statements += [f'GRANT USAGE, CREATE ON SCHEMA {schema} TO lw_test;', f'GRANT ALL ON ALL TABLES IN SCHEMA {schema} TO lw_test;', f'GRANT ALL ON ALL SEQUENCES IN SCHEMA {schema} TO lw_test;', f'GRANT ALL ON ALL FUNCTIONS IN SCHEMA {schema} TO lw_test;']
        postgres('lw_test_template', '\n'.join(statements))
        postgres('postgres', 'ALTER DATABASE lw_test_template IS_TEMPLATE true; ALTER DATABASE lw_test_template ALLOW_CONNECTIONS false;')

elif args.action == 'verify':
    discovery = http(IDENTITY + '/realms/' + NS + '/.well-known/openid-configuration')
    if discovery['issuer'] != IDENTITY + '/realms/' + NS:
        raise ValueError('OIDC realm isolation mismatch')
    robot = json.loads(private_file(private / 'v3-registry-robot.json').read_text())
    docker_dir = private / 'docker'
    docker_dir.mkdir(mode=0o700, exist_ok=True)
    # Do not restart or rewrite the host Docker daemon/proxy: it may own KEEP
    # workloads. Skopeo verifies the same registry API directly and shares its
    # protected auth file with later Docker/BuildKit clients.
    auth_file = docker_dir / 'config.json'
    if STAGE_ONLY:
        artifacts = http('https://' + REGISTRY + '/api/v2.0/projects/labweaver/repositories/bootstrap-probe/artifacts?page_size=1', basic=('admin', shared['harborAdmin']))
        if not artifacts or not artifacts[0]['digest'].startswith('sha256:'):
            raise ValueError('shared registry has no previously pushed bootstrap probe')
        reference = REGISTRY + '/labweaver/bootstrap-probe@' + artifacts[0]['digest']
        run(['skopeo', 'inspect', '--authfile', str(auth_file), 'docker://' + reference])
    else:
        run(['skopeo', 'login', '--authfile', str(auth_file), '--username', robot['username'], '--password-stdin', REGISTRY], robot['password'].encode())
        source = lock['test_images']['busybox']
        target = REGISTRY + '/labweaver/bootstrap-probe:' + uuid.uuid4().hex
        run(['skopeo', 'copy', '--override-os=linux', '--override-arch=amd64', '--dest-authfile', str(auth_file), 'docker://' + source, 'docker://' + target])
        inspect = json.loads(run(['skopeo', 'inspect', '--authfile', str(auth_file), 'docker://' + target]))
        reference = REGISTRY + '/labweaver/bootstrap-probe@' + inspect['Digest']
        run(['skopeo', 'copy', '--src-authfile', str(auth_file), 'docker://' + reference, 'oci:' + str(private / ('bootstrap-probe-' + STAGE)) + ':verified'])
    # Require every site node's real CRI to pull the same pushed digest with its own configuration.
    for node in config['nodes']:
        remote = ['sudo', '-n', 'crictl', '--runtime-endpoint', node['criEndpoint'], 'pull', reference]
        if SITE.is_local(node):
            run(remote)
        else:
            run(['ssh', '-o', 'BatchMode=yes', node['user'] + '@' + node['address'], *remote])
    from cluster_bootstrap_checks import verify, verify_platform
    verify_platform(kubectl, get, apply, wait, private, STAGE, reference, lock, SITE, mutate=STAGE != 'prod')
    if STAGE != 'prod':
        verify(kubectl, get, apply, wait, private, STAGE, reference, SITE, stage_only=STAGE_ONLY, node_admin_stage=NODE_ADMIN_STAGE)
    if STAGE_ONLY:
        from cluster_stage_bootstrap import check_shared
        check_shared(kubectl, get, run, save, private, lock, config, STAGE, compare=True)
    output = ROOT / '.tmp/cluster' / STAGE
    output.mkdir(parents=True, exist_ok=True)
    (output / 'bootstrap.json').write_text(json.dumps({'stage': STAGE, 'registry': REGISTRY, 'clusterUid': receipt['clusterUid'], 'registryPushPullVerified': not STAGE_ONLY, 'registryReadPullVerified': True, 'sharedComponentsReused': STAGE_ONLY, 'oidcDiscoveryVerified': True, 'probeImage': reference}))
    # Do not write secrets to the receipt or copy them to the repository Docker configuration.

# vpn-inspect emits the one JSON document that the operator reviews and
# supplies to --vpn-approval. A trailing step receipt would invalidate it.
if args.action != 'vpn-inspect':
    print(json.dumps({'stage': STAGE, 'step': args.action, 'clusterUid': receipt['clusterUid']}))
