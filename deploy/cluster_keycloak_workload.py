"""Use the identity chart as the sole source of both permitted Pod layouts."""
import copy
import hashlib
import json
from pathlib import Path

import yaml

import cluster_entry

NAME = 'keycloak'
NS = 'lw-identity'
PREVIOUS = 'labweaver.io/entry-legacy-template-sha256'
ACTIONS = ('entry-keycloak-upgrade', 'entry-keycloak-restore')


def values(site, lock, mode):
    return {'enabled': True, 'hostname': site.keycloak, 'entryMode': mode,
            'entrySource': site.local_node['address'], 'image': lock['identity_foundation']['images']['keycloak'],
            'relayImage': lock['platform_images']['bases']['web_runtime']}


def layouts(site, lock, run):
    chart = Path(__file__).with_name('helm') / 'labweaver-foundation'
    result = {}
    for mode in ('legacy', 'relay'):
        inputs = {'stage': 'identity', 'identity': values(site, lock, mode), 'registry': {'enabled': False},
                  'postgres': {'enabled': False}, 'minio': {'enabled': False}}
        rendered = run(['helm', 'template', 'identity', str(chart), '--namespace', NS, '-f', '-'],
                       data=json.dumps(inputs).encode())
        deployment, = (o for o in yaml.safe_load_all(rendered) if o and o['kind'] == 'Deployment'
                       and o['metadata']['name'] == NAME)
        result[mode] = deployment['spec']
    return result


def normalized(template):
    """Ignore only API defaults, never alternate commands, mounts, probes or ports."""
    pod = copy.deepcopy(template['spec'])
    for key, default in (('dnsPolicy', 'ClusterFirst'), ('restartPolicy', 'Always'),
                         ('schedulerName', 'default-scheduler'), ('terminationGracePeriodSeconds', 30)):
        if pod.get(key) == default:
            del pod[key]
    for volume in pod['volumes']:
        if volume.get('secret', {}).get('defaultMode') == 0o644:
            del volume['secret']['defaultMode']
    for container in pod['containers']:
        for key, default in (('terminationMessagePath', '/dev/termination-log'),
                             ('terminationMessagePolicy', 'File'), ('imagePullPolicy', 'IfNotPresent')):
            if container.get(key) == default:
                del container[key]
        for port in container.get('ports', []):
            port.setdefault('protocol', 'TCP')
        probe = container.get('readinessProbe')
        if probe:
            for key, default in (('timeoutSeconds', 1), ('successThreshold', 1), ('failureThreshold', 3)):
                probe.setdefault(key, default)
    return pod


def mode(deployment, plans):
    meta, spec = deployment['metadata'], deployment['spec']
    ann = meta.get('annotations', {})
    if (meta['name'] != NAME or meta['namespace'] != NS or meta.get('deletionTimestamp')
            or ann.get('labweaver.io/managed-by') != 'v3-bootstrap'
            or ann.get('meta.helm.sh/release-name') != 'identity' or ann.get('meta.helm.sh/release-namespace') != NS
            or spec.get('paused') or spec.get('replicas') != 1 or spec.get('selector') != plans['relay']['selector']
            or spec['template']['metadata']['labels'] != plans['relay']['template']['metadata']['labels']):
        raise ValueError('unexpected identity Deployment owner, scale or selector')
    actual = normalized(spec['template'])
    for layout, expected in plans.items():
        if actual == normalized(expected['template']):
            if layout == 'relay' and (spec.get('strategy') != expected['strategy']
                                      or spec.get('minReadySeconds') != expected['minReadySeconds']):
                raise ValueError('identity must keep its old ready Pod until the new Pod is available')
            return layout
    raise ValueError('identity Pod differs from both pinned chart layouts')


def ready(deployment):
    status = deployment.get('status', {})
    return (status.get('observedGeneration') == deployment['metadata']['generation']
            and all(status.get(k) == 1 for k in ('replicas', 'updatedReplicas', 'readyReplicas', 'availableReplicas'))
            and not status.get('unavailableReplicas') and not status.get('terminatingReplicas'))


def digest(data):
    return hashlib.sha256(json.dumps(data, sort_keys=True, separators=(',', ':')).encode()).hexdigest()


def revision(deployment, plans):
    meta = deployment['metadata']
    return ':'.join((meta['uid'], meta['resourceVersion'], digest([deployment['spec'], plans])))


def changes(deployment, plans, target):
    current = mode(deployment, plans)
    if (current, target) not in (('legacy', 'relay'), ('relay', 'legacy')):
        raise ValueError('identity transition must change exactly one recognized layout')
    previous = deployment['metadata']['annotations'].get(PREVIOUS)
    path = '/metadata/annotations/' + PREVIOUS.replace('/', '~1')
    if target == 'relay':
        if previous is not None or not ready(deployment):
            raise ValueError('upgrade requires the stable legacy identity revision')
        marker = {'op': 'add', 'path': path, 'value': digest(deployment['spec']['template'])}
    else:
        if not previous:
            raise ValueError('a fresh installation has no approved legacy template to restore')
        marker = {'op': 'remove', 'path': path}
    # Keep rollout safeguards even on an explicitly approved return to the
    # old listener. Never change the database, realm, TLS Secret or Service.
    pod = plans[target]['template']['spec']
    return cluster_entry.patch(deployment, [marker,
        {'op': 'add', 'path': '/spec/strategy', 'value': plans['relay']['strategy']},
        {'op': 'add', 'path': '/spec/minReadySeconds', 'value': plans['relay']['minReadySeconds']},
        {'op': 'replace', 'path': '/spec/template/spec/containers', 'value': pod['containers']},
        {'op': 'replace', 'path': '/spec/template/spec/volumes', 'value': pod['volumes']}])


def transition(deployment, plans, target, kubectl, *, preview):
    patch = json.dumps(changes(deployment, plans, target)).encode()
    previous = deployment['metadata']['annotations'].get(PREVIOUS)
    result = json.loads(kubectl('-n', NS, 'patch', 'deployment', NAME, '--type=json', '--field-manager=lw-v3-bootstrap',
                                '--patch-file=/dev/stdin', '-o', 'json', *(['--dry-run=server'] if preview else []), data=patch))
    if (result['metadata']['uid'] != deployment['metadata']['uid'] or mode(result, plans) != target
            or result['spec']['strategy'] != plans['relay']['strategy']
            or result['spec']['minReadySeconds'] != plans['relay']['minReadySeconds']):
        raise ValueError('identity patch did not preserve the approved deployment')
    if target == 'legacy' and digest(result['spec']['template']) != previous:
        raise ValueError('restored template would differ from the original; review drift')
    if target == 'relay' and result['metadata']['annotations'].get(PREVIOUS) != digest(deployment['spec']['template']):
        raise ValueError('identity recovery fingerprint missing')
    return result
