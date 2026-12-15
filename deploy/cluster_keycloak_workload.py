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
    strategy, min_ready = rollout_guard(result)
    if any(result[layout].get('strategy') != strategy
           or result[layout].get('minReadySeconds') != min_ready for layout in result):
        raise ValueError('both identity layouts must keep the old ready Pod until the new Pod is available')
    return result


DEFAULT_LEGACY_STRATEGY = {
    'type': 'RollingUpdate',
    'rollingUpdate': {'maxSurge': '25%', 'maxUnavailable': '25%'},
}


def rollout_guard(plans):
    strategy = plans['relay'].get('strategy')
    min_ready = plans['relay'].get('minReadySeconds')
    if not strategy or min_ready is None:
        raise ValueError('identity rollout guard is missing from the pinned chart')
    return strategy, min_ready


def guard_operations(plans):
    strategy, min_ready = rollout_guard(plans)
    return [
        {'op': 'add', 'path': '/spec/strategy', 'value': strategy},
        {'op': 'add', 'path': '/spec/minReadySeconds', 'value': min_ready},
    ]


def guarded(spec, plans):
    strategy, min_ready = rollout_guard(plans)
    return spec.get('strategy') == strategy and spec.get('minReadySeconds') == min_ready


def pre_guard_legacy(spec):
    """Recognize the old chart's server-defaulted legacy spec for compatibility.

    Existing legacy Deployments must remain upgradable, but any later update
    must install and retain maxUnavailable=0 and minReadySeconds=10.
    """
    return (spec.get('minReadySeconds') in (None, 0)
            and spec.get('strategy') in (None, DEFAULT_LEGACY_STRATEGY))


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
            if layout == 'relay' and not guarded(spec, plans):
                raise ValueError('identity must keep its old ready Pod until the new Pod is available')
            if layout == 'legacy' and not (guarded(spec, plans) or pre_guard_legacy(spec)):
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


def _layout_operations(deployment, plans, target):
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
    return [marker, *guard_operations(plans),
            {'op': 'replace', 'path': '/spec/template/spec/containers', 'value': pod['containers']},
            {'op': 'replace', 'path': '/spec/template/spec/volumes', 'value': pod['volumes']}]


def changes(deployment, plans, target):
    return cluster_entry.patch(deployment, _layout_operations(deployment, plans, target))


def _patch(document, operations, kubectl, *, preview):
    patch = json.dumps(cluster_entry.patch(document, operations)).encode()
    return json.loads(kubectl('-n', NS, 'patch', 'deployment', NAME, '--type=json', '--field-manager=lw-v3-bootstrap',
                              '--patch-file=/dev/stdin', '-o', 'json', *(['--dry-run=server'] if preview else []),
                              data=patch))


def transition(deployment, plans, target, kubectl, *, preview):
    full = changes(deployment, plans, target)
    previous = deployment['metadata']['annotations'].get(PREVIOUS)
    if preview:
        result = json.loads(kubectl('-n', NS, 'patch', 'deployment', NAME, '--type=json',
                                    '--field-manager=lw-v3-bootstrap', '--patch-file=/dev/stdin', '-o', 'json',
                                    '--dry-run=server', data=json.dumps(full).encode()))
    else:
        current = deployment
        if not guarded(current['spec'], plans):
            # Install the rollout guard in its own CAS update first so the
            # controller cannot start the Pod-template rollout with the old
            # server-defaulted 25% maxUnavailable strategy.
            current = _patch(current, guard_operations(plans), kubectl, preview=False)
            if (current['metadata']['uid'] != deployment['metadata']['uid']
                    or current['spec'].get('replicas') != deployment['spec'].get('replicas')
                    or current['spec'].get('selector') != deployment['spec'].get('selector')
                    or current['spec'].get('template') != deployment['spec'].get('template')
                    or not guarded(current['spec'], plans)):
                raise ValueError('identity rollout guard changed the approved Pod layout')
        result = _patch(current, _layout_operations(deployment, plans, target), kubectl, preview=False)
    if (result['metadata']['uid'] != deployment['metadata']['uid'] or mode(result, plans) != target
            or not guarded(result['spec'], plans)):
        raise ValueError('identity patch did not preserve the approved deployment')
    if target == 'legacy' and digest(result['spec']['template']) != previous:
        raise ValueError('restored template would differ from the original; review drift')
    if target == 'relay' and result['metadata']['annotations'].get(PREVIOUS) != digest(deployment['spec']['template']):
        raise ValueError('identity recovery fingerprint missing')
    return result
