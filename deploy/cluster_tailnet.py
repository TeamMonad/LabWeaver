"""Stage-local Headscale DNS and router audit clients for the full release."""
import hashlib
import json
from pathlib import Path
import re

import yaml

DNS = 'tailnet-dns'
AUDIT = 'access-audit'
CLIENTS = {DNS: 'labweaver-tailnet-dns', AUDIT: 'labweaver-access-audit'}
COMPONENTS = {DNS: 'resource-service', AUDIT: 'access-audit'}
SHARED = '/var/lib/headscale/shared'
RECORDS = SHARED + '/extra-records.json'
CONFIG = '/etc/labweaver'


def images_for_stage(stage_dir, registry, ns, get):
    """Only use an applied full release, never a build in progress. A bootstrap
    before the first apply still has to bring up Headscale for API key creation.
    A controller without local receipts must not uninstall existing sidecars.
    """
    release_path = stage_dir / 'release-values.json'
    images = {}
    if release_path.is_file():
        release = json.loads(release_path.read_text())
        if release['features'] == 'sandbox':
            return {}
        if release['features'] != 'full':
            raise ValueError('unknown VPN release features')
        if AUDIT in release['images']:
            deployed = get('deployment', 'resource-service', ns)
            if not deployed:
                return {}
            images = {mode: release['images'][component] for mode, component in COMPONENTS.items()}
            template = deployed['spec']['template']
            if (template['metadata']['annotations'].get('labweaver.io/source-commit') != release['sourceCommit']
                    or not any(c['name'] == 'service' and c['image'] == images[DNS] for c in template['spec']['containers'])):
                raise ValueError('the VPN release does not match the deployed Resource service')
    if not images:
        for mode, kind, name in ((DNS, 'deployment', 'headscale'), (AUDIT, 'statefulset', 'access-router')):
            workload = get(kind, name, ns + '-vpn')
            if workload:
                for container in workload['spec']['template']['spec']['containers']:
                    if container['name'] == mode:
                        images[mode] = container['image']
        if images and images.keys() != COMPONENTS.keys():
            raise ValueError('incomplete VPN sidecars; bootstrap from the applied full release')
    for mode, image in images.items():
        prefix = registry + '/labweaver/' + COMPONENTS[mode] + '@sha256:'
        if not re.fullmatch(re.escape(prefix) + '[0-9a-f]{64}', image):
            raise ValueError('untrusted VPN sidecar image for ' + mode)
    return images


def image_fence(base, backup, images):
    allowed = ['c.image in ' + json.dumps(base)]
    if images:
        for mode, app, names in ((DNS, 'headscale', [DNS, DNS + '-config']), (AUDIT, 'access-router', [AUDIT])):
            allowed.append("(has(object.metadata.labels) && 'app' in object.metadata.labels && "
                           f"object.metadata.labels['app'] == '{app}' && c.name in {json.dumps(names)} && "
                           f"c.image == {json.dumps(images[mode])})")
    return ('variables.containers.all(c, ' + ' || '.join(allowed) + ') || '
            "(has(object.metadata.labels) && 'labweaver.io/backup' in object.metadata.labels && "
            "object.metadata.labels['labweaver.io/backup'] == 'true' && "
            'variables.containers.all(c, c.image in ' + json.dumps([*base, *backup]) + '))')


def configure(site, stage, clients, get, secret):
    """Project just the individual client, public OIDC roots and stage service CA."""
    ns = 'lw-' + stage
    if set(clients) != set(CLIENTS.values()) or not all(clients.values()) or len(set(clients.values())) != 2:
        raise ValueError('two distinct VPN service credentials from the stage bootstrap are required')
    trust = Path('/etc/ssl/certs/ca-certificates.crt').read_text() + '\n' + get('configmap', 'stage-ca', ns)['data']['ca.crt']
    checksums = {}
    for mode, client in CLIENTS.items():
        config = {
            'issuer': site.issuer(stage), 'serviceClientId': client,
            'serviceClientSecretRef': CONFIG + '/service-client-secret', 'caSecretRef': CONFIG + '/ca.pem',
            'internalBase': 'https://resource-service.' + ns + '.svc:8443/',
        }
        if mode == DNS:
            config['dnsRecordsPath'] = RECORDS
        else:
            config['network'] = site.access_network(stage)
        files = {'config.yaml': yaml.safe_dump(config), 'ca.pem': trust, 'service-client-secret': clients[client]}
        secret(mode + '-configuration', ns + '-vpn', files)
        checksums[mode] = hashlib.sha256(json.dumps(files, sort_keys=True).encode()).hexdigest()
    return checksums


def attach(workload, mode, images, checksums, stage):
    if not images:
        return
    template = workload['spec']['template']
    template['metadata'].setdefault('annotations', {})['labweaver.io/' + mode + '-config-sha256'] = checksums[mode]
    pod = template['spec']
    name = mode + '-configuration'
    security = {'allowPrivilegeEscalation': False, 'readOnlyRootFilesystem': True,
                'capabilities': {'drop': ['ALL']}, 'seccompProfile': {'type': 'RuntimeDefault'}}
    mounts = [{'name': name, 'mountPath': CONFIG, 'readOnly': True}]
    if mode == DNS:
        # Headscale must be able to read records atomically replaced as 0640.
        # A supplemental group does not chgrp the existing SQLite volume.
        pod.setdefault('securityContext', {})['supplementalGroups'] = [65532]
        # The standard installer reads a group-readable projection, then writes
        # 0600 files as the sidecar UID. Do not change ownership of Headscale's PVC.
        pod['volumes'].extend([
            {'name': name + '-source', 'secret': {'secretName': name, 'defaultMode': 0o440}},
            {'name': name, 'emptyDir': {'medium': 'Memory'}},
        ])
        pod['initContainers'].append({
            'name': mode + '-config', 'image': images[mode], 'command': ['/usr/local/bin/lw-config-install'],
            'securityContext': {**security, 'runAsUser': 65532, 'runAsGroup': 0, 'runAsNonRoot': True},
            'volumeMounts': [{'name': name + '-source', 'mountPath': '/run/config-source', 'readOnly': True},
                             {'name': name, 'mountPath': CONFIG}],
        })
        security.update(runAsUser=65532, runAsGroup=65532, runAsNonRoot=True)
        mounts.append({'name': 'shared', 'mountPath': SHARED})
    else:
        # conntrack is exec'd as a child. A non-root exec would discard the
        # effective capability. Limit the bounding set to this Pod's NET_ADMIN.
        security.update(runAsUser=0, runAsGroup=0, capabilities={'drop': ['ALL'], 'add': ['NET_ADMIN']})
        pod['volumes'].append({'name': name, 'secret': {'secretName': name, 'defaultMode': 0o400}})
    pod['containers'].append({
        'name': mode, 'image': images[mode], 'args': ['--mode', mode],
        'env': [{'name': 'LABWEAVER_STAGE', 'value': stage}, {'name': 'LABWEAVER_RESOURCE_CONFIG', 'value': CONFIG + '/config.yaml'}],
        'securityContext': security, 'volumeMounts': mounts,
        'resources': {'requests': {'cpu': '20m', 'memory': '32Mi'}, 'limits': {'cpu': '500m', 'memory': '256Mi'}},
    })
